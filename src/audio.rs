use std::io::{ErrorKind, Write};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context, Result, anyhow};
use librespot_core::authentication::Credentials;
use librespot_core::cache::Cache;
use librespot_core::config::SessionConfig;
use librespot_core::session::Session;
use librespot_core::spotify_uri::SpotifyUri;
use librespot_playback::audio_backend::{Sink, SinkError, SinkResult};
use librespot_playback::config::{AudioFormat, PlayerConfig};
use librespot_playback::convert::Converter;
use librespot_playback::decoder::AudioPacket;
use librespot_playback::mixer::softmixer::SoftMixer;
use librespot_playback::mixer::{Mixer, MixerConfig};
use librespot_playback::player::{Player, PlayerEvent};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

use crate::config::{AppConfig, AudioQuality};

/// Events forwarded from the librespot audio player into the TUI loop.
#[derive(Debug, Clone)]
pub enum AudioEvent {
    Loading { uri: String, position_ms: u32 },
    Playing { position_ms: u32 },
    Paused { position_ms: u32 },
    Position { position_ms: u32 },
    Seeked { position_ms: u32 },
    EndOfTrack,
    Unavailable { uri: String },
    Stopped,
    SessionDisconnected,
}

/// Shared handle to the active audio output child process so exit (`q` / `Ctrl-C`) always reaps it.
#[derive(Clone, Default)]
pub struct ChildProcessGuard {
    active_child: Arc<Mutex<Option<Child>>>,
}

impl ChildProcessGuard {
    pub fn kill_all(&self) {
        let mut slot = self.active_child.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(mut child) = slot.take() {
            drop(child.stdin.take());
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

/// Detects the best available system PCM audio command (PipeWire -> PulseAudio -> ALSA).
pub fn detect_audio_command(custom_override: Option<String>) -> Vec<String> {
    if let Some(cmd) = custom_override {
        let parts: Vec<String> = cmd.split_whitespace().map(str::to_string).collect();
        if !parts.is_empty() {
            return parts;
        }
    }

    let candidates: &[(&str, &[&str])] = &[
        (
            "pw-cat",
            &[
                "pw-cat",
                "--playback",
                "--raw",
                "--rate",
                "44100",
                "--channels",
                "2",
                "--format",
                "s16",
                "-",
            ],
        ),
        (
            "paplay",
            &[
                "paplay",
                "--raw",
                "--rate=44100",
                "--channels=2",
                "--format=s16le",
            ],
        ),
        (
            "aplay",
            &[
                "aplay", "-q", "-f", "S16_LE", "-c", "2", "-r", "44100", "-t", "raw", "-",
            ],
        ),
    ];

    for (bin, args) in candidates {
        if command_exists(bin) {
            return args.iter().map(|s| (*s).to_string()).collect();
        }
    }

    // Fallback default if PATH inspection didn't find them
    vec![
        "pw-cat".into(),
        "--playback".into(),
        "--raw".into(),
        "--rate".into(),
        "44100".into(),
        "--channels".into(),
        "2".into(),
        "--format".into(),
        "s16".into(),
        "-".into(),
    ]
}

fn command_exists(binary: &str) -> bool {
    let Some(path_var) = std::env::var_os("PATH") else {
        return false;
    };
    std::env::split_paths(&path_var).any(|dir| {
        let full = dir.join(binary);
        full.is_file()
    })
}

/// Custom silent, leak-free subprocess PCM sink for `librespot-playback`.
/// Redirects child stdout/stderr to `/dev/null` so the Ratatui screen is never corrupted,
/// and kills/reaps its child cleanly on `stop()` and `Drop`.
struct ManagedSubprocessSink {
    cmd: Vec<String>,
    registry: ChildProcessGuard,
}

impl ManagedSubprocessSink {
    fn new(cmd: Vec<String>, registry: ChildProcessGuard) -> Self {
        Self { cmd, registry }
    }

    fn kill_child(&mut self) {
        self.registry.kill_all();
    }

    fn ensure_started(&mut self) -> SinkResult<()> {
        let mut slot = self
            .registry
            .active_child
            .lock()
            .unwrap_or_else(|e| e.into_inner());

        if let Some(child) = slot.as_mut() {
            match child.try_wait() {
                Ok(None) => return Ok(()),
                Ok(Some(status)) => {
                    log::warn!("Audio subprocess exited unexpectedly ({status}); respawning");
                }
                Err(e) => {
                    log::warn!("Audio subprocess wait error ({e}); respawning");
                }
            }
            if let Some(mut dead) = slot.take() {
                drop(dead.stdin.take());
                let _ = dead.kill();
                let _ = dead.wait();
            }
        }

        let Some((program, args)) = self.cmd.split_first() else {
            return Err(SinkError::InvalidParams("Empty audio output command".into()));
        };

        log::debug!("Spawning audio subprocess: {} {:?}", program, args);
        let child = Command::new(program)
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| {
                log::error!("Failed to launch audio backend `{program}`: {e}");
                SinkError::NotConnected(format!("Failed to launch audio backend `{program}`: {e}"))
            })?;

        *slot = Some(child);
        Ok(())
    }

    fn write_bytes(&mut self, data: &[u8]) -> SinkResult<()> {
        let mut restarted = false;
        let mut offset = 0;

        while offset < data.len() {
            self.ensure_started()?;
            let write_res = {
                let mut slot = self
                    .registry
                    .active_child
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                let stdin = slot
                    .as_mut()
                    .and_then(|c| c.stdin.as_mut())
                    .ok_or_else(|| SinkError::NotConnected("Audio sink stdin closed".into()))?;
                stdin.write(&data[offset..])
            };

            match write_res {
                Ok(0) => {
                    if restarted {
                        log::error!("Audio subprocess closed stdin repeatedly; aborting write");
                        return Err(SinkError::OnWrite("Audio subprocess closed stdin".into()));
                    }
                    log::warn!("Audio subprocess closed stdin; restarting sink");
                    self.kill_child();
                    restarted = true;
                }
                Ok(n) => {
                    offset += n;
                }
                Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                Err(e) => {
                    if restarted {
                        log::error!("Audio write failed after sink restart: {e}");
                        return Err(SinkError::OnWrite(format!("Audio write failed: {e}")));
                    }
                    log::warn!("Audio write error ({e}); restarting audio subprocess");
                    self.kill_child();
                    restarted = true;
                }
            }
        }
        Ok(())
    }
}

impl Sink for ManagedSubprocessSink {
    fn start(&mut self) -> SinkResult<()> {
        self.ensure_started()
    }

    fn stop(&mut self) -> SinkResult<()> {
        self.kill_child();
        Ok(())
    }

    fn write(&mut self, packet: AudioPacket, converter: &mut Converter) -> SinkResult<()> {
        match packet {
            AudioPacket::Samples(samples) => {
                let pcm_s16 = converter.f64_to_s16(&samples);
                let mut bytes = Vec::with_capacity(pcm_s16.len() * 2);
                for sample in pcm_s16.iter() {
                    bytes.extend_from_slice(&sample.to_le_bytes());
                }
                self.write_bytes(&bytes)
            }
            AudioPacket::Raw(raw) => self.write_bytes(&raw),
        }
    }
}

impl Drop for ManagedSubprocessSink {
    fn drop(&mut self) {
        self.kill_child();
        // Also ensure registry has no stale entries if this sink dies.
        let _ = &self.registry;
    }
}

/// Manages the live `librespot` session, player, soft volume mixer, and dynamic bitrate switching.
pub struct AudioEngine {
    session: Session,
    cache: Option<Cache>,
    player: Arc<Player>,
    mixer: SoftMixer,
    audio_cmd: Vec<String>,
    quality: AudioQuality,
    event_tx: mpsc::UnboundedSender<AudioEvent>,
    event_task: Option<JoinHandle<()>>,
    child_guard: ChildProcessGuard,
    current_uri: Option<String>,
}

impl AudioEngine {
    /// Connects a `librespot` session using either a fresh OAuth access token or cached
    /// reusable librespot credentials (`~/.cache/rustify/librespot/credentials.json`).
    pub async fn connect(
        access_token: Option<&str>,
        quality: AudioQuality,
        volume_pct: u8,
        audio_cmd_override: Option<String>,
        event_tx: mpsc::UnboundedSender<AudioEvent>,
    ) -> Result<Self> {
        let cache_dir = AppConfig::librespot_cache_dir()?;
        let audio_cache = cache_dir.join("audio");
        let cache = Cache::new(
            Some(&cache_dir),
            Some(&cache_dir),
            Some(&audio_cache),
            Some(256 * 1024 * 1024),
        )
        .ok();

        let session_config = SessionConfig::default();
        let session = Session::new(session_config, cache.clone());

        let creds = if let Some(tok) = access_token.filter(|t| !t.is_empty()) {
            Credentials::with_access_token(tok)
        } else if let Some(cached) = cache.as_ref().and_then(|c| c.credentials()) {
            cached
        } else {
            return Err(anyhow!("No Spotify credentials available for audio engine"));
        };

        session
            .connect(creds, true)
            .await
            .context("Failed to connect librespot streaming session (Spotify Premium required)")?;

        let mixer = SoftMixer::open(MixerConfig::default())
            .map_err(|e| anyhow!("Failed to initialize software mixer: {e}"))?;
        mixer.set_volume(percent_to_u16(volume_pct));

        let audio_cmd = detect_audio_command(audio_cmd_override);
        let child_guard = ChildProcessGuard::default();

        let (player, event_task) = spawn_player(
            &session,
            &mixer,
            quality,
            audio_cmd.clone(),
            child_guard.clone(),
            event_tx.clone(),
        );

        Ok(Self {
            session,
            cache,
            player,
            mixer,
            audio_cmd,
            quality,
            event_tx,
            event_task: Some(event_task),
            child_guard,
            current_uri: None,
        })
    }

    pub fn backend_name(&self) -> String {
        self.audio_cmd
            .first()
            .cloned()
            .unwrap_or_else(|| "subprocess".to_string())
    }

    pub fn session(&self) -> Session {
        self.session.clone()
    }

    pub fn is_session_invalid(&self) -> bool {
        self.session.is_invalid()
    }

    pub fn is_unhealthy(&self) -> bool {
        self.session.is_invalid() || self.player.is_invalid()
    }

    /// Tears down the current `Player` (and any wedged decoder/audio subprocess) and spawns a fresh one.
    pub fn rebuild_player(&mut self) {
        log::info!(
            "Rebuilding librespot Player (quality={:?}, session_invalid={}, player_invalid={})",
            self.quality,
            self.session.is_invalid(),
            self.player.is_invalid()
        );
        self.player.stop();
        if let Some(handle) = self.event_task.take() {
            handle.abort();
        }
        self.child_guard.kill_all();

        let (player, event_task) = spawn_player(
            &self.session,
            &self.mixer,
            self.quality,
            self.audio_cmd.clone(),
            self.child_guard.clone(),
            self.event_tx.clone(),
        );
        self.player = player;
        self.event_task = Some(event_task);
    }

    /// Re-establishes a fresh `librespot` session and hot-swaps it into the active `Player`
    /// (rebuilding the player if its internal thread exited).
    pub async fn reconnect(&mut self, fallback_access_token: Option<&str>) -> Result<()> {
        log::info!("Reconnecting librespot session...");
        let creds = if let Some(cached) = self.cache.as_ref().and_then(|c| c.credentials()) {
            cached
        } else if let Some(tok) = fallback_access_token.filter(|t| !t.is_empty()) {
            Credentials::with_access_token(tok)
        } else {
            return Err(anyhow!(
                "No cached Spotify credentials or access token available to reconnect"
            ));
        };

        let new_session = Session::new(SessionConfig::default(), self.cache.clone());
        new_session
            .connect(creds, true)
            .await
            .context("Failed to reconnect librespot session")?;

        if !self.session.is_invalid() {
            self.session.shutdown();
        }
        self.session = new_session.clone();
        if self.player.is_invalid() {
            log::warn!("librespot Player thread had terminated; respawning Player");
            self.rebuild_player();
        } else {
            self.player.set_session(new_session);
        }
        log::info!("librespot session reconnected successfully");
        Ok(())
    }

    /// Full crash-proof recovery for mid-play buffering stalls or seeks during a stall:
    /// optionally reconnects the session, rebuilds the `Player` to discard any wedged CDN stream
    /// or decoder state, and cleanly reloads the track at `position_ms`.
    pub async fn recover_and_load(
        &mut self,
        uri: &str,
        position_ms: u32,
        start_playing: bool,
        force_reconnect: bool,
        fallback_access_token: Option<&str>,
    ) -> Result<()> {
        log::warn!(
            "Recovering playback: uri={uri}, position_ms={position_ms}, start_playing={start_playing}, force_reconnect={force_reconnect}, session_invalid={}, player_invalid={}",
            self.session.is_invalid(),
            self.player.is_invalid()
        );
        if force_reconnect || self.session.is_invalid() {
            self.reconnect(fallback_access_token).await?;
        }
        self.rebuild_player();
        self.load_and_play(uri, position_ms, start_playing)
    }

    /// Reconnects automatically if the current `librespot` session has been invalidated.
    /// Returns `Ok(true)` if a reconnection occurred.
    pub async fn ensure_session(&mut self, fallback_access_token: Option<&str>) -> Result<bool> {
        if self.session.is_invalid() {
            self.reconnect(fallback_access_token).await?;
            return Ok(true);
        }
        if self.player.is_invalid() {
            log::warn!("ensure_session detected dead Player thread; rebuilding");
            self.rebuild_player();
            return Ok(true);
        }
        Ok(false)
    }

    pub fn username(&self) -> String {
        let name = self.session.username();
        if name.trim().is_empty() {
            "Spotify User".to_string()
        } else {
            name
        }
    }

    pub fn load_and_play(&mut self, uri: &str, position_ms: u32, start_playing: bool) -> Result<()> {
        if self.player.is_invalid() {
            log::warn!("Player invalid before load_and_play; rebuilding");
            self.rebuild_player();
        }
        let spotify_uri = SpotifyUri::from_uri(uri)
            .map_err(|e| anyhow!("Invalid Spotify track URI `{uri}`: {e}"))?;
        log::info!(
            "Loading track uri={uri} at position_ms={position_ms} (play={start_playing})"
        );
        self.current_uri = Some(uri.to_string());
        self.player.load(spotify_uri, start_playing, position_ms);
        Ok(())
    }

    pub fn play(&self) {
        log::debug!("Player command: play");
        self.player.play();
    }

    pub fn pause(&self) {
        log::debug!("Player command: pause");
        self.player.pause();
    }

    pub fn seek(&self, position_ms: u32) {
        log::debug!("Player command: seek({position_ms}ms)");
        self.player.seek(position_ms);
    }

    pub fn set_volume_pct(&self, volume_pct: u8) {
        self.mixer.set_volume(percent_to_u16(volume_pct));
    }

    /// Reconfigures the librespot player bitrate live and resumes the current track seamlessly.
    pub fn set_quality(
        &mut self,
        quality: AudioQuality,
        resume_position_ms: u32,
        was_playing: bool,
    ) {
        if self.quality == quality {
            return;
        }
        self.quality = quality;

        // Tear down old player & forwarder cleanly.
        self.player.stop();
        if let Some(handle) = self.event_task.take() {
            handle.abort();
        }

        let (player, event_task) = spawn_player(
            &self.session,
            &self.mixer,
            quality,
            self.audio_cmd.clone(),
            self.child_guard.clone(),
            self.event_tx.clone(),
        );
        self.player = player;
        self.event_task = Some(event_task);

        if let Some(uri) = self.current_uri.clone() {
            let _ = self.load_and_play(&uri, resume_position_ms, was_playing);
        }
    }

    /// Explicitly stops audio playback, shuts down librespot, and kills any lingering audio child.
    pub fn shutdown(&mut self) {
        self.player.stop();
        if let Some(handle) = self.event_task.take() {
            handle.abort();
        }
        self.session.shutdown();
        self.child_guard.kill_all();
    }
}

impl Drop for AudioEngine {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn spawn_player(
    session: &Session,
    mixer: &SoftMixer,
    quality: AudioQuality,
    audio_cmd: Vec<String>,
    child_guard: ChildProcessGuard,
    event_tx: mpsc::UnboundedSender<AudioEvent>,
) -> (Arc<Player>, JoinHandle<()>) {
    let player_config = PlayerConfig {
        bitrate: quality.to_librespot_bitrate(),
        gapless: true,
        position_update_interval: Some(Duration::from_millis(500)),
        ..Default::default()
    };

    let _format = AudioFormat::S16;
    let volume_getter = mixer.get_soft_volume();
    let player = Player::new(player_config, session.clone(), volume_getter, move || {
        Box::new(ManagedSubprocessSink::new(audio_cmd, child_guard))
    });

    let mut channel = player.get_player_event_channel();
    let handle = tokio::spawn(async move {
        while let Some(ev) = channel.recv().await {
            let mapped = match ev {
                PlayerEvent::Loading {
                    track_id,
                    position_ms,
                    ..
                } => {
                    let uri = track_id.to_uri().unwrap_or_default();
                    log::debug!("PlayerEvent::Loading uri={uri} position_ms={position_ms}");
                    Some(AudioEvent::Loading { uri, position_ms })
                }
                PlayerEvent::Playing { position_ms, .. } => {
                    log::debug!("PlayerEvent::Playing position_ms={position_ms}");
                    Some(AudioEvent::Playing { position_ms })
                }
                PlayerEvent::Paused { position_ms, .. } => {
                    log::debug!("PlayerEvent::Paused position_ms={position_ms}");
                    Some(AudioEvent::Paused { position_ms })
                }
                PlayerEvent::Seeked { position_ms, .. } => {
                    log::debug!("PlayerEvent::Seeked position_ms={position_ms}");
                    Some(AudioEvent::Seeked { position_ms })
                }
                PlayerEvent::PositionChanged { position_ms, .. }
                | PlayerEvent::PositionCorrection { position_ms, .. } => {
                    Some(AudioEvent::Position { position_ms })
                }
                PlayerEvent::EndOfTrack { .. } => {
                    log::info!("PlayerEvent::EndOfTrack");
                    Some(AudioEvent::EndOfTrack)
                }
                PlayerEvent::Unavailable { track_id, .. } => {
                    let uri = track_id.to_uri().unwrap_or_default();
                    log::warn!("PlayerEvent::Unavailable uri={uri}");
                    Some(AudioEvent::Unavailable { uri })
                }
                PlayerEvent::Stopped { .. } => {
                    log::debug!("PlayerEvent::Stopped");
                    Some(AudioEvent::Stopped)
                }
                PlayerEvent::SessionDisconnected { .. } => {
                    log::warn!("PlayerEvent::SessionDisconnected");
                    Some(AudioEvent::SessionDisconnected)
                }
                _ => None,
            };
            if let Some(msg) = mapped
                && event_tx.send(msg).is_err()
            {
                break;
            }
        }
        log::debug!("Player event forwarder task exited");
    });

    (player, handle)
}

fn percent_to_u16(pct: u8) -> u16 {
    let clamped = pct.min(100) as u32;
    ((clamped * u16::MAX as u32) / 100) as u16
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn child_process_guard_kills_and_reaps_background_process() {
        let guard = ChildProcessGuard::default();
        let child = Command::new("sleep")
            .arg("30")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn sleep");
        {
            let mut slot = guard.active_child.lock().unwrap();
            *slot = Some(child);
        }
        guard.kill_all();
        assert!(guard.active_child.lock().unwrap().is_none());
    }

    #[test]
    fn managed_subprocess_sink_recovers_after_unexpected_child_exit() {
        let guard = ChildProcessGuard::default();
        // `cat` with stdout redirected to /dev/null accepts PCM bytes cleanly.
        let mut sink = ManagedSubprocessSink::new(vec!["cat".into()], guard.clone());
        sink.start().expect("start sink");
        sink.write_bytes(&[0u8; 256]).expect("initial write");

        // Simulate the audio subprocess dying mid-stream (e.g. PipeWire/PulseAudio restart).
        guard.kill_all();

        // Next write must transparently respawn the subprocess and succeed without panicking.
        sink.write_bytes(&[1u8; 256])
            .expect("write should recover after subprocess exit");
        sink.stop().expect("stop sink");
        assert!(guard.active_child.lock().unwrap().is_none());
    }
}
