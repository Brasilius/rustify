use tokio::sync::{mpsc, watch};
use tokio_util::sync::CancellationToken;

use crate::model::{RepeatMode, Track};

/// Unified media-key / OS media-control events delivered to the TUI event loop.
/// Produced by both terminal media key events (`crossterm::event::MediaKeyCode`)
/// and OS-level media sessions (MPRIS2 D-Bus on Linux, etc.).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MediaControlEvent {
    Play,
    Pause,
    Toggle,
    Stop,
    Next,
    Previous,
    SeekDeltaMs(i32),
    SetPositionMs(u32),
    VolumeUp,
    VolumeDown,
    SetVolumePct(u8),
    ToggleMute,
    SetShuffle(bool),
    SetRepeat(RepeatMode),
    Quit,
}

/// Snapshot of playback & track metadata exported to the OS media controller.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MediaMetadataSnapshot {
    pub track_id: Option<String>,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub duration_ms: u32,
    pub position_ms: u32,
    pub cover_url: Option<String>,
    pub is_playing: bool,
    pub volume_pct: u8,
    pub shuffle: bool,
    pub repeat: RepeatMode,
}

impl Default for MediaMetadataSnapshot {
    fn default() -> Self {
        Self {
            track_id: None,
            title: String::new(),
            artist: String::new(),
            album: String::new(),
            duration_ms: 0,
            position_ms: 0,
            cover_url: None,
            is_playing: false,
            volume_pct: 80,
            shuffle: false,
            repeat: RepeatMode::Off,
        }
    }
}

impl MediaMetadataSnapshot {
    pub fn from_state(
        track: Option<&Track>,
        is_playing: bool,
        position_ms: u32,
        volume_pct: u8,
        shuffle: bool,
        repeat: RepeatMode,
    ) -> Self {
        match track {
            Some(t) => {
                let art_url = t.cover_url.as_ref().map(|u| {
                    if let Some(hex) = u.strip_prefix("spfile:") {
                        format!("https://i.scdn.co/image/{hex}")
                    } else {
                        u.clone()
                    }
                });
                Self {
                    track_id: Some(t.id.clone()),
                    title: t.title.clone(),
                    artist: t.artist.clone(),
                    album: t.album.clone(),
                    duration_ms: t.duration_ms,
                    position_ms,
                    cover_url: art_url,
                    is_playing,
                    volume_pct,
                    shuffle,
                    repeat,
                }
            }
            None => Self {
                track_id: None,
                title: String::new(),
                artist: String::new(),
                album: String::new(),
                duration_ms: 0,
                position_ms: 0,
                cover_url: None,
                is_playing: false,
                volume_pct,
                shuffle,
                repeat,
            },
        }
    }

    pub fn playback_status_str(&self) -> &'static str {
        if self.track_id.is_none() {
            "Stopped"
        } else if self.is_playing {
            "Playing"
        } else {
            "Paused"
        }
    }
}

/// Handle held by the main loop to push state updates to the OS media controller.
pub struct MediaControlsBridge {
    state_tx: watch::Sender<MediaMetadataSnapshot>,
    last_published: MediaMetadataSnapshot,
}

impl MediaControlsBridge {
    /// Starts the OS media-key listener in the background (non-fatal if unavailable, e.g. headless SSH).
    pub fn spawn(
        event_tx: mpsc::UnboundedSender<MediaControlEvent>,
        cancel: CancellationToken,
    ) -> Self {
        let initial = MediaMetadataSnapshot::default();
        let (state_tx, state_rx) = watch::channel(initial.clone());

        #[cfg(target_os = "linux")]
        {
            tokio::spawn(async move {
                if let Err(e) = mpris::run_mpris_server(event_tx, state_rx, cancel).await {
                    log::info!(
                        "Linux MPRIS2 D-Bus media keys unavailable (falling back to terminal media keys): {e}"
                    );
                }
            });
        }

        #[cfg(not(target_os = "linux"))]
        {
            let _ = (event_tx, state_rx, cancel);
            log::info!(
                "System media keys active via terminal MediaKeyCode events on this platform"
            );
        }

        Self {
            state_tx,
            last_published: initial,
        }
    }

    /// Publishes updated track/playback metadata to the OS media controller when changed.
    pub fn update(&mut self, snapshot: MediaMetadataSnapshot) {
        // Avoid flooding D-Bus with identical state or tiny position-only ticks.
        let significant_change = snapshot.track_id != self.last_published.track_id
            || snapshot.is_playing != self.last_published.is_playing
            || snapshot.volume_pct != self.last_published.volume_pct
            || snapshot.shuffle != self.last_published.shuffle
            || snapshot.repeat != self.last_published.repeat
            || snapshot.title != self.last_published.title;

        // Always keep the watch value reasonably fresh for Position queries,
        // and notify subscribers on significant state transitions.
        if significant_change
            || snapshot
                .position_ms
                .abs_diff(self.last_published.position_ms)
                >= 2_000
        {
            let _ = self.state_tx.send(snapshot.clone());
            self.last_published = snapshot;
        }
    }
}

/// Native pure-Rust Linux MPRIS2 D-Bus server (`org.mpris.MediaPlayer2.rustify`).
/// Speaks the standard D-Bus wire protocol directly over the session bus Unix socket
/// so hardware media keys (GNOME, KDE, Sway, Hyprland, `playerctl`, etc.) control rustify
/// globally without requiring C `libdbus` headers or external daemon processes.
#[cfg(target_os = "linux")]
pub mod mpris {
    use std::path::PathBuf;

    use anyhow::{Context, Result, anyhow};
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
    use tokio::net::UnixStream;
    use tokio::sync::{mpsc, watch};
    use tokio_util::sync::CancellationToken;

    use super::{MediaControlEvent, MediaMetadataSnapshot};
    use crate::model::RepeatMode;

    const MPRIS_PATH: &str = "/org/mpris/MediaPlayer2";
    const IFACE_MPRIS: &str = "org.mpris.MediaPlayer2";
    const IFACE_PLAYER: &str = "org.mpris.MediaPlayer2.Player";
    const IFACE_PROPERTIES: &str = "org.freedesktop.DBus.Properties";
    const IFACE_INTROSPECTABLE: &str = "org.freedesktop.DBus.Introspectable";
    const IFACE_PEER: &str = "org.freedesktop.DBus.Peer";

    const MSG_METHOD_CALL: u8 = 1;
    const MSG_METHOD_RETURN: u8 = 2;
    const MSG_ERROR: u8 = 3;
    const MSG_SIGNAL: u8 = 4;

    const HDR_PATH: u8 = 1;
    const HDR_INTERFACE: u8 = 2;
    const HDR_MEMBER: u8 = 3;
    const HDR_ERROR_NAME: u8 = 4;
    const HDR_REPLY_SERIAL: u8 = 5;
    const HDR_DESTINATION: u8 = 6;
    const HDR_SENDER: u8 = 7;
    const HDR_SIGNATURE: u8 = 8;

    const INTROSPECT_XML: &str = r#"<!DOCTYPE node PUBLIC "-//freedesktop//DTD D-BUS Object Introspection 1.0//EN"
"http://www.freedesktop.org/standards/dbus/1.0/introspect.dtd">
<node>
  <interface name="org.freedesktop.DBus.Introspectable">
    <method name="Introspect"><arg name="data" direction="out" type="s"/></method>
  </interface>
  <interface name="org.freedesktop.DBus.Properties">
    <method name="Get">
      <arg name="interface" direction="in" type="s"/>
      <arg name="property" direction="in" type="s"/>
      <arg name="value" direction="out" type="v"/>
    </method>
    <method name="GetAll">
      <arg name="interface" direction="in" type="s"/>
      <arg name="props" direction="out" type="a{sv}"/>
    </method>
    <method name="Set">
      <arg name="interface" direction="in" type="s"/>
      <arg name="property" direction="in" type="s"/>
      <arg name="value" direction="in" type="v"/>
    </method>
    <signal name="PropertiesChanged">
      <arg name="interface" type="s"/>
      <arg name="changed_properties" type="a{sv}"/>
      <arg name="invalidated_properties" type="as"/>
    </signal>
  </interface>
  <interface name="org.mpris.MediaPlayer2">
    <method name="Raise"/>
    <method name="Quit"/>
    <property name="CanQuit" type="b" access="read"/>
    <property name="CanRaise" type="b" access="read"/>
    <property name="HasTrackList" type="b" access="read"/>
    <property name="Identity" type="s" access="read"/>
    <property name="DesktopEntry" type="s" access="read"/>
    <property name="SupportedUriSchemes" type="as" access="read"/>
    <property name="SupportedMimeTypes" type="as" access="read"/>
  </interface>
  <interface name="org.mpris.MediaPlayer2.Player">
    <method name="Next"/>
    <method name="Previous"/>
    <method name="Pause"/>
    <method name="PlayPause"/>
    <method name="Stop"/>
    <method name="Play"/>
    <method name="Seek"><arg name="Offset" direction="in" type="x"/></method>
    <method name="SetPosition">
      <arg name="TrackId" direction="in" type="o"/>
      <arg name="Position" direction="in" type="x"/>
    </method>
    <property name="PlaybackStatus" type="s" access="read"/>
    <property name="LoopStatus" type="s" access="readwrite"/>
    <property name="Rate" type="d" access="readwrite"/>
    <property name="Shuffle" type="b" access="readwrite"/>
    <property name="Metadata" type="a{sv}" access="read"/>
    <property name="Volume" type="d" access="readwrite"/>
    <property name="Position" type="x" access="read"/>
    <property name="MinimumRate" type="d" access="read"/>
    <property name="MaximumRate" type="d" access="read"/>
    <property name="CanGoNext" type="b" access="read"/>
    <property name="CanGoPrevious" type="b" access="read"/>
    <property name="CanPlay" type="b" access="read"/>
    <property name="CanPause" type="b" access="read"/>
    <property name="CanSeek" type="b" access="read"/>
    <property name="CanControl" type="b" access="read"/>
  </interface>
</node>"#;

    pub async fn run_mpris_server(
        event_tx: mpsc::UnboundedSender<MediaControlEvent>,
        mut state_rx: watch::Receiver<MediaMetadataSnapshot>,
        cancel: CancellationToken,
    ) -> Result<()> {
        let stream = connect_session_bus().await?;
        let (read_half, mut write_half) = stream.into_split();
        let mut reader = BufReader::new(read_half);

        // 1. D-Bus SASL EXTERNAL authentication
        let uid_str = current_uid_string();
        let uid_hex = hex_encode(uid_str.as_bytes());
        write_half
            .write_all(format!("\0AUTH EXTERNAL {uid_hex}\r\n").as_bytes())
            .await
            .context("Failed to send D-Bus AUTH EXTERNAL")?;
        write_half.flush().await?;

        let mut auth_reply = String::new();
        reader.read_line(&mut auth_reply).await?;
        if !auth_reply.starts_with("OK ") {
            return Err(anyhow!("D-Bus AUTH EXTERNAL rejected: {}", auth_reply.trim()));
        }
        write_half.write_all(b"BEGIN\r\n").await?;
        write_half.flush().await?;

        let mut next_serial: u32 = 1;
        let alloc_serial = |s: &mut u32| -> u32 {
            let cur = *s;
            *s = s.wrapping_add(1).max(1);
            cur
        };

        // 2. Call org.freedesktop.DBus.Hello
        let hello_msg = encode_dbus_message(
            MSG_METHOD_CALL,
            alloc_serial(&mut next_serial),
            &[
                (HDR_PATH, HeaderVal::ObjectPath("/org/freedesktop/DBus")),
                (HDR_INTERFACE, HeaderVal::Str("org.freedesktop.DBus")),
                (HDR_MEMBER, HeaderVal::Str("Hello")),
                (HDR_DESTINATION, HeaderVal::Str("org.freedesktop.DBus")),
            ],
            &[],
        );
        write_half.write_all(&hello_msg).await?;

        // 3. Request primary MPRIS2 bus name
        let bus_name = format!("org.mpris.MediaPlayer2.rustify.instance{}", std::process::id());
        let primary_name = "org.mpris.MediaPlayer2.rustify";

        let mut req_primary_body = DbusEncoder::new();
        req_primary_body.write_str(primary_name);
        req_primary_body.write_u32(0); // flags = 0
        let req_primary_msg = encode_dbus_message(
            MSG_METHOD_CALL,
            alloc_serial(&mut next_serial),
            &[
                (HDR_PATH, HeaderVal::ObjectPath("/org/freedesktop/DBus")),
                (HDR_INTERFACE, HeaderVal::Str("org.freedesktop.DBus")),
                (HDR_MEMBER, HeaderVal::Str("RequestName")),
                (HDR_DESTINATION, HeaderVal::Str("org.freedesktop.DBus")),
                (HDR_SIGNATURE, HeaderVal::Sig("su")),
            ],
            &req_primary_body.buf,
        );
        write_half.write_all(&req_primary_msg).await?;

        // Also claim per-PID instance name (standard MPRIS2 fallback if multiple instances run).
        let mut req_inst_body = DbusEncoder::new();
        req_inst_body.write_str(&bus_name);
        req_inst_body.write_u32(0);
        let req_inst_msg = encode_dbus_message(
            MSG_METHOD_CALL,
            alloc_serial(&mut next_serial),
            &[
                (HDR_PATH, HeaderVal::ObjectPath("/org/freedesktop/DBus")),
                (HDR_INTERFACE, HeaderVal::Str("org.freedesktop.DBus")),
                (HDR_MEMBER, HeaderVal::Str("RequestName")),
                (HDR_DESTINATION, HeaderVal::Str("org.freedesktop.DBus")),
                (HDR_SIGNATURE, HeaderVal::Sig("su")),
            ],
            &req_inst_body.buf,
        );
        write_half.write_all(&req_inst_msg).await?;
        write_half.flush().await?;

        log::info!(
            "Linux MPRIS2 D-Bus media controls active ({primary_name}, {bus_name})"
        );

        let mut last_signaled = state_rx.borrow().clone();

        loop {
            tokio::select! {
                _ = cancel.cancelled() => {
                    log::debug!("MPRIS2 D-Bus server shutting down");
                    break;
                }
                changed = state_rx.changed() => {
                    if changed.is_err() {
                        break;
                    }
                    let snap = state_rx.borrow_and_update().clone();
                    if should_emit_properties_changed(&last_signaled, &snap) {
                        let sig = build_properties_changed_signal(alloc_serial(&mut next_serial), &snap);
                        if let Err(e) = write_half.write_all(&sig).await {
                            log::warn!("MPRIS2 write failed: {e}");
                            break;
                        }
                        let _ = write_half.flush().await;
                        last_signaled = snap;
                    }
                }
                msg_res = read_dbus_message(&mut reader) => {
                    let msg = match msg_res {
                        Ok(m) => m,
                        Err(e) => {
                            log::warn!("MPRIS2 D-Bus read ended: {e}");
                            break;
                        }
                    };
                    if msg.msg_type != MSG_METHOD_CALL {
                        continue;
                    }
                    let snap = state_rx.borrow().clone();
                    if let Some(reply) = handle_method_call(
                        &msg,
                        &snap,
                        &event_tx,
                        alloc_serial(&mut next_serial),
                    ) {
                        if let Err(e) = write_half.write_all(&reply).await {
                            log::warn!("MPRIS2 reply write failed: {e}");
                            break;
                        }
                        let _ = write_half.flush().await;
                    }
                }
            }
        }

        Ok(())
    }

    fn should_emit_properties_changed(
        prev: &MediaMetadataSnapshot,
        next: &MediaMetadataSnapshot,
    ) -> bool {
        prev.track_id != next.track_id
            || prev.is_playing != next.is_playing
            || prev.title != next.title
            || prev.volume_pct != next.volume_pct
            || prev.shuffle != next.shuffle
            || prev.repeat != next.repeat
    }

    fn build_properties_changed_signal(serial: u32, snap: &MediaMetadataSnapshot) -> Vec<u8> {
        let mut body = DbusEncoder::new();
        body.write_str(IFACE_PLAYER);
        write_player_properties_dict(&mut body, snap);
        body.write_string_array(&[]);
        encode_dbus_message(
            MSG_SIGNAL,
            serial,
            &[
                (HDR_PATH, HeaderVal::ObjectPath(MPRIS_PATH)),
                (HDR_INTERFACE, HeaderVal::Str(IFACE_PROPERTIES)),
                (HDR_MEMBER, HeaderVal::Str("PropertiesChanged")),
                (HDR_SIGNATURE, HeaderVal::Sig("sa{sv}as")),
            ],
            &body.buf,
        )
    }

    fn handle_method_call(
        msg: &DbusMessage,
        snap: &MediaMetadataSnapshot,
        event_tx: &mpsc::UnboundedSender<MediaControlEvent>,
        reply_serial: u32,
    ) -> Option<Vec<u8>> {
        let sender = msg.sender.as_deref()?;
        let iface = msg.interface.as_deref().unwrap_or("");
        let member = msg.member.as_deref().unwrap_or("");

        match (iface, member) {
            (IFACE_PEER, "Ping") => Some(empty_reply(reply_serial, msg.serial, sender)),
            (IFACE_INTROSPECTABLE, "Introspect") => {
                let mut body = DbusEncoder::new();
                body.write_str(INTROSPECT_XML);
                Some(encode_dbus_message(
                    MSG_METHOD_RETURN,
                    reply_serial,
                    &[
                        (HDR_REPLY_SERIAL, HeaderVal::U32(msg.serial)),
                        (HDR_DESTINATION, HeaderVal::Str(sender)),
                        (HDR_SIGNATURE, HeaderVal::Sig("s")),
                    ],
                    &body.buf,
                ))
            }
            (IFACE_MPRIS, "Raise") => Some(empty_reply(reply_serial, msg.serial, sender)),
            (IFACE_MPRIS, "Quit") => {
                let _ = event_tx.send(MediaControlEvent::Quit);
                Some(empty_reply(reply_serial, msg.serial, sender))
            }
            (IFACE_PLAYER, "Play") => {
                log::info!("MPRIS2 command: Play");
                let _ = event_tx.send(MediaControlEvent::Play);
                Some(empty_reply(reply_serial, msg.serial, sender))
            }
            (IFACE_PLAYER, "Pause") => {
                log::info!("MPRIS2 command: Pause");
                let _ = event_tx.send(MediaControlEvent::Pause);
                Some(empty_reply(reply_serial, msg.serial, sender))
            }
            (IFACE_PLAYER, "PlayPause") => {
                log::info!("MPRIS2 command: PlayPause");
                let _ = event_tx.send(MediaControlEvent::Toggle);
                Some(empty_reply(reply_serial, msg.serial, sender))
            }
            (IFACE_PLAYER, "Stop") => {
                log::info!("MPRIS2 command: Stop");
                let _ = event_tx.send(MediaControlEvent::Stop);
                Some(empty_reply(reply_serial, msg.serial, sender))
            }
            (IFACE_PLAYER, "Next") => {
                log::info!("MPRIS2 command: Next");
                let _ = event_tx.send(MediaControlEvent::Next);
                Some(empty_reply(reply_serial, msg.serial, sender))
            }
            (IFACE_PLAYER, "Previous") => {
                log::info!("MPRIS2 command: Previous");
                let _ = event_tx.send(MediaControlEvent::Previous);
                Some(empty_reply(reply_serial, msg.serial, sender))
            }
            (IFACE_PLAYER, "Seek") => {
                let mut dec = DbusDecoder::new(&msg.body, msg.big_endian);
                if let Ok(offset_us) = dec.read_i64() {
                    let delta_ms = (offset_us / 1000).clamp(i32::MIN as i64, i32::MAX as i64) as i32;
                    log::info!("MPRIS2 command: Seek({delta_ms}ms)");
                    let _ = event_tx.send(MediaControlEvent::SeekDeltaMs(delta_ms));
                }
                Some(empty_reply(reply_serial, msg.serial, sender))
            }
            (IFACE_PLAYER, "SetPosition") => {
                let mut dec = DbusDecoder::new(&msg.body, msg.big_endian);
                let _ = dec.read_str(); // track_id object path
                if let Ok(pos_us) = dec.read_i64() {
                    let pos_ms = (pos_us.max(0) / 1000).min(u32::MAX as i64) as u32;
                    log::info!("MPRIS2 command: SetPosition({pos_ms}ms)");
                    let _ = event_tx.send(MediaControlEvent::SetPositionMs(pos_ms));
                }
                Some(empty_reply(reply_serial, msg.serial, sender))
            }
            (IFACE_PROPERTIES, "Get") => {
                let mut dec = DbusDecoder::new(&msg.body, msg.big_endian);
                let req_iface = dec.read_str().unwrap_or_default();
                let req_prop = dec.read_str().unwrap_or_default();
                let mut body = DbusEncoder::new();
                if write_single_property_variant(&mut body, &req_iface, &req_prop, snap) {
                    Some(encode_dbus_message(
                        MSG_METHOD_RETURN,
                        reply_serial,
                        &[
                            (HDR_REPLY_SERIAL, HeaderVal::U32(msg.serial)),
                            (HDR_DESTINATION, HeaderVal::Str(sender)),
                            (HDR_SIGNATURE, HeaderVal::Sig("v")),
                        ],
                        &body.buf,
                    ))
                } else {
                    Some(error_reply(
                        reply_serial,
                        msg.serial,
                        sender,
                        "org.freedesktop.DBus.Error.UnknownProperty",
                        &format!("Unknown property {req_iface}.{req_prop}"),
                    ))
                }
            }
            (IFACE_PROPERTIES, "GetAll") => {
                let mut dec = DbusDecoder::new(&msg.body, msg.big_endian);
                let req_iface = dec.read_str().unwrap_or_default();
                let mut body = DbusEncoder::new();
                if req_iface == IFACE_MPRIS {
                    write_root_properties_dict(&mut body);
                } else {
                    write_player_properties_dict(&mut body, snap);
                }
                Some(encode_dbus_message(
                    MSG_METHOD_RETURN,
                    reply_serial,
                    &[
                        (HDR_REPLY_SERIAL, HeaderVal::U32(msg.serial)),
                        (HDR_DESTINATION, HeaderVal::Str(sender)),
                        (HDR_SIGNATURE, HeaderVal::Sig("a{sv}")),
                    ],
                    &body.buf,
                ))
            }
            (IFACE_PROPERTIES, "Set") => {
                let mut dec = DbusDecoder::new(&msg.body, msg.big_endian);
                let req_iface = dec.read_str().unwrap_or_default();
                let req_prop = dec.read_str().unwrap_or_default();
                if req_iface == IFACE_PLAYER
                    && let Ok(sig) = dec.read_sig()
                {
                    match (req_prop.as_str(), sig.as_str()) {
                        ("Volume", "d") => {
                            if let Ok(v) = dec.read_f64() {
                                let pct = (v.clamp(0.0, 1.0) * 100.0).round() as u8;
                                let _ = event_tx.send(MediaControlEvent::SetVolumePct(pct));
                            }
                        }
                        ("Shuffle", "b") => {
                            if let Ok(b) = dec.read_bool() {
                                let _ = event_tx.send(MediaControlEvent::SetShuffle(b));
                            }
                        }
                        ("LoopStatus", "s") => {
                            if let Ok(s) = dec.read_str() {
                                let mode = match s.as_str() {
                                    "Track" => RepeatMode::Track,
                                    "Playlist" => RepeatMode::Context,
                                    _ => RepeatMode::Off,
                                };
                                let _ = event_tx.send(MediaControlEvent::SetRepeat(mode));
                            }
                        }
                        _ => {}
                    }
                }
                Some(empty_reply(reply_serial, msg.serial, sender))
            }
            _ => Some(error_reply(
                reply_serial,
                msg.serial,
                sender,
                "org.freedesktop.DBus.Error.UnknownMethod",
                &format!("Unsupported method {iface}.{member}"),
            )),
        }
    }

    fn empty_reply(reply_serial: u32, in_reply_to: u32, dest: &str) -> Vec<u8> {
        encode_dbus_message(
            MSG_METHOD_RETURN,
            reply_serial,
            &[
                (HDR_REPLY_SERIAL, HeaderVal::U32(in_reply_to)),
                (HDR_DESTINATION, HeaderVal::Str(dest)),
            ],
            &[],
        )
    }

    fn error_reply(
        reply_serial: u32,
        in_reply_to: u32,
        dest: &str,
        error_name: &str,
        message: &str,
    ) -> Vec<u8> {
        let mut body = DbusEncoder::new();
        body.write_str(message);
        encode_dbus_message(
            MSG_ERROR,
            reply_serial,
            &[
                (HDR_ERROR_NAME, HeaderVal::Str(error_name)),
                (HDR_REPLY_SERIAL, HeaderVal::U32(in_reply_to)),
                (HDR_DESTINATION, HeaderVal::Str(dest)),
                (HDR_SIGNATURE, HeaderVal::Sig("s")),
            ],
            &body.buf,
        )
    }

    fn write_root_properties_dict(enc: &mut DbusEncoder) {
        enc.write_dict(|d| {
            d.write_dict_entry("CanQuit", |v| v.write_variant_bool(true));
            d.write_dict_entry("CanRaise", |v| v.write_variant_bool(false));
            d.write_dict_entry("HasTrackList", |v| v.write_variant_bool(false));
            d.write_dict_entry("Identity", |v| v.write_variant_str("Rustify"));
            d.write_dict_entry("DesktopEntry", |v| v.write_variant_str("rustify"));
            d.write_dict_entry("SupportedUriSchemes", |v| {
                v.write_variant_str_array(&["spotify"])
            });
            d.write_dict_entry("SupportedMimeTypes", |v| v.write_variant_str_array(&[]));
        });
    }

    fn write_player_properties_dict(enc: &mut DbusEncoder, snap: &MediaMetadataSnapshot) {
        let loop_status = match snap.repeat {
            RepeatMode::Off => "None",
            RepeatMode::Context => "Playlist",
            RepeatMode::Track => "Track",
        };
        enc.write_dict(|d| {
            d.write_dict_entry("PlaybackStatus", |v| {
                v.write_variant_str(snap.playback_status_str())
            });
            d.write_dict_entry("LoopStatus", |v| v.write_variant_str(loop_status));
            d.write_dict_entry("Rate", |v| v.write_variant_f64(1.0));
            d.write_dict_entry("Shuffle", |v| v.write_variant_bool(snap.shuffle));
            d.write_dict_entry("Metadata", |v| write_metadata_variant(v, snap));
            d.write_dict_entry("Volume", |v| {
                v.write_variant_f64((snap.volume_pct as f64) / 100.0)
            });
            d.write_dict_entry("Position", |v| {
                v.write_variant_i64(snap.position_ms as i64 * 1000)
            });
            d.write_dict_entry("MinimumRate", |v| v.write_variant_f64(1.0));
            d.write_dict_entry("MaximumRate", |v| v.write_variant_f64(1.0));
            d.write_dict_entry("CanGoNext", |v| v.write_variant_bool(true));
            d.write_dict_entry("CanGoPrevious", |v| v.write_variant_bool(true));
            d.write_dict_entry("CanPlay", |v| v.write_variant_bool(true));
            d.write_dict_entry("CanPause", |v| v.write_variant_bool(true));
            d.write_dict_entry("CanSeek", |v| v.write_variant_bool(true));
            d.write_dict_entry("CanControl", |v| v.write_variant_bool(true));
        });
    }

    fn write_metadata_variant(enc: &mut DbusEncoder, snap: &MediaMetadataSnapshot) {
        enc.write_sig("a{sv}");
        enc.write_dict(|d| {
            if let Some(id) = &snap.track_id {
                let safe_id: String = id
                    .chars()
                    .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
                    .collect();
                let obj_path = format!("/org/mpris/MediaPlayer2/rustify/track/{safe_id}");
                d.write_dict_entry("mpris:trackid", |v| v.write_variant_object_path(&obj_path));
                d.write_dict_entry("mpris:length", |v| {
                    v.write_variant_i64(snap.duration_ms as i64 * 1000)
                });
                d.write_dict_entry("xesam:title", |v| v.write_variant_str(&snap.title));
                d.write_dict_entry("xesam:artist", |v| {
                    v.write_variant_str_array(&[snap.artist.as_str()])
                });
                d.write_dict_entry("xesam:album", |v| v.write_variant_str(&snap.album));
                if let Some(url) = &snap.cover_url {
                    d.write_dict_entry("mpris:artUrl", |v| v.write_variant_str(url));
                }
            }
        });
    }

    fn write_single_property_variant(
        enc: &mut DbusEncoder,
        iface: &str,
        prop: &str,
        snap: &MediaMetadataSnapshot,
    ) -> bool {
        if iface == IFACE_MPRIS {
            match prop {
                "CanQuit" => enc.write_variant_bool(true),
                "CanRaise" | "HasTrackList" => enc.write_variant_bool(false),
                "Identity" => enc.write_variant_str("Rustify"),
                "DesktopEntry" => enc.write_variant_str("rustify"),
                "SupportedUriSchemes" => enc.write_variant_str_array(&["spotify"]),
                "SupportedMimeTypes" => enc.write_variant_str_array(&[]),
                _ => return false,
            }
            return true;
        }
        if iface == IFACE_PLAYER {
            match prop {
                "PlaybackStatus" => enc.write_variant_str(snap.playback_status_str()),
                "LoopStatus" => {
                    let s = match snap.repeat {
                        RepeatMode::Off => "None",
                        RepeatMode::Context => "Playlist",
                        RepeatMode::Track => "Track",
                    };
                    enc.write_variant_str(s);
                }
                "Rate" | "MinimumRate" | "MaximumRate" => enc.write_variant_f64(1.0),
                "Shuffle" => enc.write_variant_bool(snap.shuffle),
                "Metadata" => write_metadata_variant(enc, snap),
                "Volume" => enc.write_variant_f64((snap.volume_pct as f64) / 100.0),
                "Position" => enc.write_variant_i64(snap.position_ms as i64 * 1000),
                "CanGoNext" | "CanGoPrevious" | "CanPlay" | "CanPause" | "CanSeek"
                | "CanControl" => enc.write_variant_bool(true),
                _ => return false,
            }
            return true;
        }
        false
    }

    async fn connect_session_bus() -> Result<UnixStream> {
        let addr = std::env::var("DBUS_SESSION_BUS_ADDRESS").ok();
        if let Some(raw) = addr {
            for entry in raw.split(';') {
                if let Some(rest) = entry.strip_prefix("unix:") {
                    for kv in rest.split(',') {
                        if let Some(path) = kv.strip_prefix("path=") {
                            let decoded = percent_decode(path);
                            if let Ok(s) = UnixStream::connect(&decoded).await {
                                return Ok(s);
                            }
                        } else if let Some(abs) = kv.strip_prefix("abstract=") {
                            let decoded = percent_decode(abs);
                            let mut abs_path = Vec::with_capacity(decoded.len() + 1);
                            abs_path.push(0u8);
                            abs_path.extend_from_slice(decoded.as_bytes());
                            use std::ffi::OsStr;
                            use std::os::unix::ffi::OsStrExt;
                            let path = PathBuf::from(OsStr::from_bytes(&abs_path));
                            if let Ok(s) = UnixStream::connect(&path).await {
                                return Ok(s);
                            }
                        }
                    }
                }
            }
        }

        if let Ok(runtime_dir) = std::env::var("XDG_RUNTIME_DIR") {
            let fallback = PathBuf::from(runtime_dir).join("bus");
            if fallback.exists() {
                return UnixStream::connect(&fallback)
                    .await
                    .context("Failed to connect to XDG_RUNTIME_DIR/bus");
            }
        }

        Err(anyhow!("No D-Bus session bus socket found"))
    }

    fn percent_decode(s: &str) -> String {
        let mut out = Vec::with_capacity(s.len());
        let bytes = s.as_bytes();
        let mut i = 0;
        while i < bytes.len() {
            if bytes[i] == b'%'
                && i + 2 < bytes.len()
                && let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2]))
            {
                out.push((hi << 4) | lo);
                i += 3;
                continue;
            }
            out.push(bytes[i]);
            i += 1;
        }
        String::from_utf8_lossy(&out).into_owned()
    }

    fn hex_val(b: u8) -> Option<u8> {
        match b {
            b'0'..=b'9' => Some(b - b'0'),
            b'a'..=b'f' => Some(b - b'a' + 10),
            b'A'..=b'F' => Some(b - b'A' + 10),
            _ => None,
        }
    }

    fn hex_encode(bytes: &[u8]) -> String {
        const HEX: &[u8; 16] = b"0123456789abcdef";
        let mut out = String::with_capacity(bytes.len() * 2);
        for &b in bytes {
            out.push(HEX[(b >> 4) as usize] as char);
            out.push(HEX[(b & 0x0f) as usize] as char);
        }
        out
    }

    fn current_uid_string() -> String {
        if let Ok(status) = std::fs::read_to_string("/proc/self/status") {
            for line in status.lines() {
                if let Some(rest) = line.strip_prefix("Uid:")
                    && let Some(uid) = rest.split_whitespace().next()
                {
                    return uid.to_string();
                }
            }
        }
        "1000".to_string()
    }

    // --- Minimal D-Bus wire encoder & decoder ---

    enum HeaderVal<'a> {
        ObjectPath(&'a str),
        Str(&'a str),
        Sig(&'a str),
        U32(u32),
    }

    struct DbusEncoder {
        buf: Vec<u8>,
    }

    impl DbusEncoder {
        fn new() -> Self {
            Self { buf: Vec::new() }
        }

        fn align(&mut self, alignment: usize) {
            let rem = self.buf.len() % alignment;
            if rem != 0 {
                self.buf.resize(self.buf.len() + (alignment - rem), 0);
            }
        }

        fn write_u8(&mut self, v: u8) {
            self.buf.push(v);
        }

        fn write_u32(&mut self, v: u32) {
            self.align(4);
            self.buf.extend_from_slice(&v.to_le_bytes());
        }

        fn write_i64(&mut self, v: i64) {
            self.align(8);
            self.buf.extend_from_slice(&v.to_le_bytes());
        }

        fn write_f64(&mut self, v: f64) {
            self.align(8);
            self.buf.extend_from_slice(&v.to_le_bytes());
        }

        fn write_bool(&mut self, v: bool) {
            self.write_u32(u32::from(v));
        }

        fn write_str(&mut self, s: &str) {
            self.write_u32(s.len() as u32);
            self.buf.extend_from_slice(s.as_bytes());
            self.buf.push(0);
        }

        fn write_sig(&mut self, s: &str) {
            self.buf.push(s.len() as u8);
            self.buf.extend_from_slice(s.as_bytes());
            self.buf.push(0);
        }

        fn write_string_array(&mut self, items: &[&str]) {
            self.align(4);
            let len_pos = self.buf.len();
            self.buf.extend_from_slice(&0u32.to_le_bytes());
            let start = self.buf.len();
            for item in items {
                self.write_str(item);
            }
            let byte_len = (self.buf.len() - start) as u32;
            self.buf[len_pos..len_pos + 4].copy_from_slice(&byte_len.to_le_bytes());
        }

        fn write_dict(&mut self, f: impl FnOnce(&mut Self)) {
            self.align(4);
            let len_pos = self.buf.len();
            self.buf.extend_from_slice(&0u32.to_le_bytes());
            // D-Bus spec: array of dict entries aligns to 8 bytes even if empty!
            self.align(8);
            let start = self.buf.len();
            f(self);
            let byte_len = (self.buf.len() - start) as u32;
            self.buf[len_pos..len_pos + 4].copy_from_slice(&byte_len.to_le_bytes());
        }

        fn write_dict_entry(&mut self, key: &str, f: impl FnOnce(&mut Self)) {
            self.align(8);
            self.write_str(key);
            f(self);
        }

        fn write_variant_bool(&mut self, v: bool) {
            self.write_sig("b");
            self.write_bool(v);
        }

        fn write_variant_str(&mut self, v: &str) {
            self.write_sig("s");
            self.write_str(v);
        }

        fn write_variant_object_path(&mut self, v: &str) {
            self.write_sig("o");
            self.write_str(v);
        }

        fn write_variant_f64(&mut self, v: f64) {
            self.write_sig("d");
            self.write_f64(v);
        }

        fn write_variant_i64(&mut self, v: i64) {
            self.write_sig("x");
            self.write_i64(v);
        }

        fn write_variant_str_array(&mut self, items: &[&str]) {
            self.write_sig("as");
            self.write_string_array(items);
        }
    }

    fn encode_dbus_message(
        msg_type: u8,
        serial: u32,
        headers: &[(u8, HeaderVal<'_>)],
        body: &[u8],
    ) -> Vec<u8> {
        let mut enc = DbusEncoder::new();
        enc.write_u8(b'l'); // little-endian
        enc.write_u8(msg_type);
        enc.write_u8(0); // flags
        enc.write_u8(1); // protocol version
        enc.write_u32(body.len() as u32);
        enc.write_u32(serial);

        // Header fields array a(yv)
        let len_pos = enc.buf.len();
        enc.buf.extend_from_slice(&0u32.to_le_bytes());
        let start = enc.buf.len();
        for (code, val) in headers {
            enc.align(8);
            enc.write_u8(*code);
            match val {
                HeaderVal::ObjectPath(s) => {
                    enc.write_sig("o");
                    enc.write_str(s);
                }
                HeaderVal::Str(s) => {
                    enc.write_sig("s");
                    enc.write_str(s);
                }
                HeaderVal::Sig(s) => {
                    enc.write_sig("g");
                    enc.write_sig(s);
                }
                HeaderVal::U32(n) => {
                    enc.write_sig("u");
                    enc.write_u32(*n);
                }
            }
        }
        let fields_len = (enc.buf.len() - start) as u32;
        enc.buf[len_pos..len_pos + 4].copy_from_slice(&fields_len.to_le_bytes());

        // Header ends on an 8-byte boundary before the body.
        enc.align(8);
        enc.buf.extend_from_slice(body);
        enc.buf
    }

    struct DbusMessage {
        big_endian: bool,
        msg_type: u8,
        serial: u32,
        interface: Option<String>,
        member: Option<String>,
        sender: Option<String>,
        body: Vec<u8>,
    }

    struct DbusDecoder<'a> {
        buf: &'a [u8],
        pos: usize,
        big_endian: bool,
    }

    impl<'a> DbusDecoder<'a> {
        fn new(buf: &'a [u8], big_endian: bool) -> Self {
            Self {
                buf,
                pos: 0,
                big_endian,
            }
        }

        fn align(&mut self, alignment: usize) -> Result<()> {
            let rem = self.pos % alignment;
            if rem != 0 {
                let pad = alignment - rem;
                if self.pos + pad > self.buf.len() {
                    return Err(anyhow!("Unexpected EOF aligning D-Bus stream"));
                }
                self.pos += pad;
            }
            Ok(())
        }

        fn read_u8(&mut self) -> Result<u8> {
            let b = *self.buf.get(self.pos).ok_or_else(|| anyhow!("EOF u8"))?;
            self.pos += 1;
            Ok(b)
        }

        fn read_u32(&mut self) -> Result<u32> {
            self.align(4)?;
            let slice = self
                .buf
                .get(self.pos..self.pos + 4)
                .ok_or_else(|| anyhow!("EOF u32"))?;
            self.pos += 4;
            let arr: [u8; 4] = slice.try_into().unwrap();
            Ok(if self.big_endian {
                u32::from_be_bytes(arr)
            } else {
                u32::from_le_bytes(arr)
            })
        }

        fn read_i64(&mut self) -> Result<i64> {
            self.align(8)?;
            let slice = self
                .buf
                .get(self.pos..self.pos + 8)
                .ok_or_else(|| anyhow!("EOF i64"))?;
            self.pos += 8;
            let arr: [u8; 8] = slice.try_into().unwrap();
            Ok(if self.big_endian {
                i64::from_be_bytes(arr)
            } else {
                i64::from_le_bytes(arr)
            })
        }

        fn read_f64(&mut self) -> Result<f64> {
            self.align(8)?;
            let slice = self
                .buf
                .get(self.pos..self.pos + 8)
                .ok_or_else(|| anyhow!("EOF f64"))?;
            self.pos += 8;
            let arr: [u8; 8] = slice.try_into().unwrap();
            Ok(if self.big_endian {
                f64::from_be_bytes(arr)
            } else {
                f64::from_le_bytes(arr)
            })
        }

        fn read_bool(&mut self) -> Result<bool> {
            Ok(self.read_u32()? != 0)
        }

        fn read_str(&mut self) -> Result<String> {
            let len = self.read_u32()? as usize;
            let slice = self
                .buf
                .get(self.pos..self.pos + len)
                .ok_or_else(|| anyhow!("EOF str"))?;
            self.pos += len + 1; // + NUL
            Ok(String::from_utf8_lossy(slice).into_owned())
        }

        fn read_sig(&mut self) -> Result<String> {
            let len = self.read_u8()? as usize;
            let slice = self
                .buf
                .get(self.pos..self.pos + len)
                .ok_or_else(|| anyhow!("EOF sig"))?;
            self.pos += len + 1; // + NUL
            Ok(String::from_utf8_lossy(slice).into_owned())
        }
    }

    async fn read_dbus_message<R: tokio::io::AsyncRead + Unpin>(
        reader: &mut R,
    ) -> Result<DbusMessage> {
        let mut fixed = [0u8; 16];
        reader.read_exact(&mut fixed).await?;
        let big_endian = match fixed[0] {
            b'l' => false,
            b'B' => true,
            other => return Err(anyhow!("Invalid D-Bus endianness byte: {other}")),
        };
        let msg_type = fixed[1];
        let u32_from = |bytes: [u8; 4]| {
            if big_endian {
                u32::from_be_bytes(bytes)
            } else {
                u32::from_le_bytes(bytes)
            }
        };
        let body_len = u32_from(fixed[4..8].try_into().unwrap()) as usize;
        let serial = u32_from(fixed[8..12].try_into().unwrap());
        let fields_len = u32_from(fixed[12..16].try_into().unwrap()) as usize;

        let header_pad = (8 - (fields_len % 8)) % 8;
        let mut fields_buf = vec![0u8; fields_len + header_pad];
        reader.read_exact(&mut fields_buf).await?;

        let mut body = vec![0u8; body_len];
        if body_len > 0 {
            reader.read_exact(&mut body).await?;
        }

        let mut dec = DbusDecoder::new(&fields_buf[..fields_len], big_endian);
        let mut interface = None;
        let mut member = None;
        let mut sender = None;

        while dec.pos < fields_len {
            dec.align(8)?;
            if dec.pos >= fields_len {
                break;
            }
            let code = dec.read_u8()?;
            let sig = dec.read_sig()?;
            match sig.as_str() {
                "o" | "s" => {
                    let val = dec.read_str()?;
                    match code {
                        HDR_INTERFACE => interface = Some(val),
                        HDR_MEMBER => member = Some(val),
                        HDR_SENDER => sender = Some(val),
                        _ => {}
                    }
                }
                "g" => {
                    let _ = dec.read_sig()?;
                }
                "u" => {
                    let _ = dec.read_u32()?;
                }
                _ => break,
            }
        }

        Ok(DbusMessage {
            big_endian,
            msg_type,
            serial,
            interface,
            member,
            sender,
            body,
        })
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn mpris_method_calls_dispatch_media_control_events() {
            let (tx, mut rx) = mpsc::unbounded_channel();
            let snap = MediaMetadataSnapshot::default();

            for (member, expected) in [
                ("PlayPause", MediaControlEvent::Toggle),
                ("Play", MediaControlEvent::Play),
                ("Pause", MediaControlEvent::Pause),
                ("Next", MediaControlEvent::Next),
                ("Previous", MediaControlEvent::Previous),
                ("Stop", MediaControlEvent::Stop),
            ] {
                let msg = DbusMessage {
                    big_endian: false,
                    msg_type: MSG_METHOD_CALL,
                    serial: 42,
                    interface: Some(IFACE_PLAYER.into()),
                    member: Some(member.into()),
                    sender: Some(":1.99".into()),
                    body: vec![],
                };
                let reply = handle_method_call(&msg, &snap, &tx, 7);
                assert!(reply.is_some(), "{member} should return a D-Bus reply");
                assert_eq!(rx.try_recv().unwrap(), expected);
            }
        }

        #[test]
        fn mpris_get_all_encodes_valid_dbus_reply() {
            let (tx, _rx) = mpsc::unbounded_channel();
            let snap = MediaMetadataSnapshot {
                track_id: Some("demo-1".into()),
                title: "Midnight City".into(),
                artist: "M83".into(),
                album: "Hurry Up".into(),
                is_playing: true,
                ..Default::default()
            };

            let mut req_body = DbusEncoder::new();
            req_body.write_str(IFACE_PLAYER);
            let msg = DbusMessage {
                big_endian: false,
                msg_type: MSG_METHOD_CALL,
                serial: 9,
                interface: Some(IFACE_PROPERTIES.into()),
                member: Some("GetAll".into()),
                sender: Some(":1.10".into()),
                body: req_body.buf,
            };
            let reply_bytes = handle_method_call(&msg, &snap, &tx, 100).unwrap();
            assert_eq!(reply_bytes[0], b'l');
            assert_eq!(reply_bytes[1], MSG_METHOD_RETURN);
            // Verify the reply parses cleanly with our own D-Bus decoder.
            let rt = tokio::runtime::Runtime::new().unwrap();
            let parsed = rt
                .block_on(read_dbus_message(&mut std::io::Cursor::new(reply_bytes)))
                .expect("reply must be valid D-Bus wire format");
            assert_eq!(parsed.msg_type, MSG_METHOD_RETURN);
            assert!(!parsed.body.is_empty());
        }

        #[tokio::test]
        async fn mpris_live_dbus_roundtrip_when_session_bus_present() {
            if std::env::var("DBUS_SESSION_BUS_ADDRESS").is_err() {
                return;
            }
            let (tx, mut rx) = mpsc::unbounded_channel();
            let cancel = CancellationToken::new();
            let snap = MediaMetadataSnapshot {
                track_id: Some("demo-1".into()),
                title: "Midnight City".into(),
                artist: "M83".into(),
                album: "Hurry Up".into(),
                duration_ms: 243_960,
                position_ms: 42_000,
                is_playing: true,
                ..Default::default()
            };
            let (_stx, srx) = watch::channel(snap);
            let server_cancel = cancel.clone();
            let server = tokio::spawn(async move {
                let _ = run_mpris_server(tx, srx, server_cancel).await;
            });

            // Give the server a moment to claim org.mpris.MediaPlayer2.rustify on the bus.
            tokio::time::sleep(std::time::Duration::from_millis(200)).await;

            // 1. Verify Properties.GetAll returns our track metadata & Playing status.
            let get_all = tokio::process::Command::new("gdbus")
                .args([
                    "call",
                    "--session",
                    "--dest",
                    "org.mpris.MediaPlayer2.rustify",
                    "--object-path",
                    "/org/mpris/MediaPlayer2",
                    "--method",
                    "org.freedesktop.DBus.Properties.GetAll",
                    "org.mpris.MediaPlayer2.Player",
                ])
                .output()
                .await
                .expect("run gdbus GetAll");
            let stdout = String::from_utf8_lossy(&get_all.stdout);
            assert!(
                get_all.status.success(),
                "gdbus GetAll failed: {}",
                String::from_utf8_lossy(&get_all.stderr)
            );
            assert!(stdout.contains("Midnight City"), "stdout={stdout}");
            assert!(stdout.contains("Playing"), "stdout={stdout}");

            // 2. Call PlayPause, Next, Previous over D-Bus and verify MediaControlEvents arrive.
            for (method, expected) in [
                ("PlayPause", MediaControlEvent::Toggle),
                ("Next", MediaControlEvent::Next),
                ("Previous", MediaControlEvent::Previous),
            ] {
                let out = tokio::process::Command::new("gdbus")
                    .args([
                        "call",
                        "--session",
                        "--dest",
                        "org.mpris.MediaPlayer2.rustify",
                        "--object-path",
                        "/org/mpris/MediaPlayer2",
                        "--method",
                        &format!("org.mpris.MediaPlayer2.Player.{method}"),
                    ])
                    .output()
                    .await
                    .expect("run gdbus media method");
                assert!(
                    out.status.success(),
                    "gdbus {method} failed: {}",
                    String::from_utf8_lossy(&out.stderr)
                );
                let ev = tokio::time::timeout(std::time::Duration::from_secs(2), rx.recv())
                    .await
                    .expect("timed out waiting for MPRIS event")
                    .expect("channel closed");
                assert_eq!(ev, expected);
            }

            cancel.cancel();
            let _ = server.await;
        }
    }
}
