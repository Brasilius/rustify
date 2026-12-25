mod app;
mod audio;
mod auth;
mod config;
mod cover;
mod logging;
mod media_keys;
mod model;
mod spclient_library;
mod spotify_api;
mod ui;

use std::io::{self, Stdout, Write};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Result;
use clap::Parser;
use crossterm::event::{
    Event, EventStream, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MediaKeyCode,
};
use crossterm::execute;
use crossterm::terminal::{
    EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
};
use futures_util::StreamExt;
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;
use tokio::sync::{Mutex, mpsc};
use tokio_util::sync::CancellationToken;

use crate::app::{App, AppCommand, AppMessage, AppScreen, InteractionStep, LoginState};
use crate::audio::{AudioEngine, AudioEvent};
use crate::auth::{
    PendingBrowserAuth, StoredToken, has_cached_librespot_credentials, try_load_valid_token,
};
use crate::config::AppConfig;
use crate::media_keys::{MediaControlEvent, MediaControlsBridge};
use crate::spclient_library::SpClientLibrary;
use crate::spotify_api::SpotifyApi;

#[derive(Parser, Debug)]
#[command(
    name = "rustify",
    version,
    about = "Minimal terminal Spotify music player with OAuth login and Kitty/Ghostty album art"
)]
struct Cli {
    /// Launch directly in offline Demo Mode (no Spotify account required)
    #[arg(long)]
    demo: bool,

    /// Clear cached Spotify OAuth and librespot credentials before launching
    #[arg(long)]
    logout: bool,

    /// Override the raw PCM audio output command (default auto-detects pw-cat / paplay / aplay)
    #[arg(long)]
    audio_cmd: Option<String>,

    /// Path to write structured diagnostic logs (default: ~/.cache/rustify/rustify.log)
    #[arg(long)]
    log_file: Option<PathBuf>,
}

struct SharedServices {
    api: Mutex<Option<SpotifyApi>>,
    audio: Mutex<Option<AudioEngine>>,
    audio_cmd_override: Option<String>,
    client_id: String,
    initial_quality: config::AudioQuality,
    initial_volume: u8,
}

impl SharedServices {
    async fn shutdown(&self) {
        let mut guard = self.audio.lock().await;
        if let Some(mut engine) = guard.take() {
            engine.shutdown();
        }
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();
    let _log_path = logging::init(cli.log_file.as_deref());
    if cli.logout {
        log::info!("Clearing cached Spotify credentials (--logout)");
        let _ = StoredToken::clear();
    }

    let config = AppConfig::load();
    let audio_cmd_override = config.effective_audio_cmd(cli.audio_cmd.as_deref());
    let client_id = config.effective_client_id();

    let services = Arc::new(SharedServices {
        api: Mutex::new(None),
        audio: Mutex::new(None),
        audio_cmd_override,
        client_id,
        initial_quality: config.quality,
        initial_volume: config.volume,
    });

    // Install panic hook that logs the full panic + backtrace to file and restores terminal cleanly.
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let payload = info
            .payload()
            .downcast_ref::<&str>()
            .copied()
            .or_else(|| info.payload().downcast_ref::<String>().map(String::as_str))
            .unwrap_or("<non-string panic payload>");
        let location = info
            .location()
            .map(|l| format!("{}:{}:{}", l.file(), l.line(), l.column()))
            .unwrap_or_else(|| "<unknown>".to_string());
        let bt = std::backtrace::Backtrace::force_capture().to_string();
        logging::log_panic(payload, &location, &bt);
        restore_terminal_best_effort();
        default_hook(info);
    }));

    let mut terminal = init_terminal()?;
    let cancel = CancellationToken::new();

    let (msg_tx, mut msg_rx) = mpsc::unbounded_channel::<AppMessage>();
    let (audio_tx, mut audio_rx) = mpsc::unbounded_channel::<AudioEvent>();
    let (media_tx, mut media_rx) = mpsc::unbounded_channel::<MediaControlEvent>();
    let mut media_bridge = MediaControlsBridge::spawn(media_tx, cancel.clone());

    let mut app = App::new(config, cli.demo);

    // Background task: reconnect from cached librespot credentials first (zero Web API / OAuth HTTP
    // calls!), falling back to cached OAuth token if present.
    if !cli.demo {
        let svc = services.clone();
        let tx = msg_tx.clone();
        let atx = audio_tx.clone();
        let token_cancel = cancel.clone();
        tokio::spawn(async move {
            tokio::select! {
                _ = token_cancel.cancelled() => {}
                _ = async {
                    if has_cached_librespot_credentials() {
                        let cached_token = StoredToken::load().filter(|t| !t.is_expired());
                        connect_and_bootstrap(cached_token, svc, tx, atx, true).await;
                    } else if let Some(token) = try_load_valid_token().await {
                        connect_and_bootstrap(Some(token), svc, tx, atx, true).await;
                    } else {
                        let _ = tx.send(AppMessage::NoCachedSession);
                    }
                } => {}
            }
        });
    }

    let run_result = run_event_loop(
        &mut terminal,
        &mut app,
        services.clone(),
        cancel.clone(),
        msg_tx,
        &mut msg_rx,
        audio_tx,
        &mut audio_rx,
        &mut media_rx,
        &mut media_bridge,
    )
    .await;

    log::info!("Shutting down rustify cleanly");
    // Guaranteed clean teardown: cancel all tasks, kill librespot + audio subprocess, clear Kitty gfx, restore TTY.
    cancel.cancel();
    services.shutdown().await;
    app.cover.clear_kitty(terminal.backend_mut());
    restore_terminal(&mut terminal)?;

    run_result
}

#[allow(clippy::too_many_arguments)]
async fn run_event_loop(
    terminal: &mut Terminal<CrosstermBackend<Stdout>>,
    app: &mut App,
    services: Arc<SharedServices>,
    cancel: CancellationToken,
    msg_tx: mpsc::UnboundedSender<AppMessage>,
    msg_rx: &mut mpsc::UnboundedReceiver<AppMessage>,
    audio_tx: mpsc::UnboundedSender<AudioEvent>,
    audio_rx: &mut mpsc::UnboundedReceiver<AudioEvent>,
    media_rx: &mut mpsc::UnboundedReceiver<MediaControlEvent>,
    media_bridge: &mut MediaControlsBridge,
) -> Result<()> {
    let mut events = EventStream::new();
    let mut tick = tokio::time::interval(Duration::from_millis(60));
    let mut watchdog = tokio::time::interval(Duration::from_secs(15));
    // Skip the immediate zero-delay first tick.
    watchdog.tick().await;

    loop {
        terminal.draw(|f| ui::render(f, app))?;

        let show_cover = app.screen == AppScreen::Main && app.interaction_modal.is_none();
        let rect = app.cover_inner_rect;
        app.cover
            .sync_kitty(terminal.backend_mut(), rect, show_cover);
        media_bridge.update(app.media_snapshot());

        if app.should_quit {
            break;
        }

        tokio::select! {
            _ = tokio::signal::ctrl_c() => {
                app.should_quit = true;
            }
            _ = tick.tick() => {
                app.on_tick();
            }
            _ = watchdog.tick() => {
                if app.screen == AppScreen::Main && !app.demo_mode && app.session_authenticated {
                    app.pending_commands.push(AppCommand::EnsureSessionAlive);
                }
            }
            Some(msg) = msg_rx.recv() => {
                app.handle_message(msg);
            }
            Some(audio_ev) = audio_rx.recv() => {
                handle_audio_event(app, audio_ev);
            }
            Some(media_ev) = media_rx.recv() => {
                app.handle_media_control(media_ev);
            }
            maybe_event = events.next() => {
                match maybe_event {
                    Some(Ok(Event::Key(key))) if key.kind == KeyEventKind::Press => {
                        handle_key_event(app, key, terminal.backend_mut());
                    }
                    Some(Ok(Event::Resize(_, _))) => {
                        // Kitty cover will automatically re-sync to the new rect on next frame.
                    }
                    Some(Err(e)) => {
                        log::error!("Terminal event stream error: {e}");
                        app.should_quit = true;
                    }
                    None => {
                        app.should_quit = true;
                    }
                    _ => {}
                }
            }
        }

        // Dispatch any async commands queued by the state machine.
        let commands = std::mem::take(&mut app.pending_commands);
        for cmd in commands {
            dispatch_command(
                cmd,
                services.clone(),
                cancel.clone(),
                msg_tx.clone(),
                audio_tx.clone(),
            );
        }
    }

    Ok(())
}

fn handle_audio_event(app: &mut App, ev: AudioEvent) {
    match ev {
        AudioEvent::Loading { uri, position_ms } => {
            app.on_audio_loading(&uri, position_ms);
        }
        AudioEvent::Playing { position_ms } => {
            app.on_playback_started(position_ms);
        }
        AudioEvent::Paused { position_ms } => {
            app.on_playback_paused(position_ms);
        }
        AudioEvent::Position { position_ms } => {
            app.on_position_update(position_ms);
        }
        AudioEvent::Seeked { position_ms } => {
            app.on_seek_confirmed(position_ms);
        }
        AudioEvent::EndOfTrack => {
            app.play_next();
        }
        AudioEvent::Unavailable { uri } => {
            app.on_track_unavailable(&uri);
        }
        AudioEvent::Stopped => {
            app.is_playing = false;
            app.playback_buffering = false;
            app.seek_pending_since = None;
        }
        AudioEvent::SessionDisconnected => {
            app.on_session_disconnected();
        }
    }
}

fn map_terminal_media_key(media: MediaKeyCode) -> Option<MediaControlEvent> {
    match media {
        MediaKeyCode::Play => Some(MediaControlEvent::Play),
        MediaKeyCode::Pause => Some(MediaControlEvent::Pause),
        MediaKeyCode::PlayPause => Some(MediaControlEvent::Toggle),
        MediaKeyCode::Stop => Some(MediaControlEvent::Stop),
        MediaKeyCode::TrackNext => Some(MediaControlEvent::Next),
        MediaKeyCode::TrackPrevious => Some(MediaControlEvent::Previous),
        MediaKeyCode::FastForward => Some(MediaControlEvent::SeekDeltaMs(10_000)),
        MediaKeyCode::Rewind => Some(MediaControlEvent::SeekDeltaMs(-10_000)),
        MediaKeyCode::RaiseVolume => Some(MediaControlEvent::VolumeUp),
        MediaKeyCode::LowerVolume => Some(MediaControlEvent::VolumeDown),
        MediaKeyCode::MuteVolume => Some(MediaControlEvent::ToggleMute),
        _ => None,
    }
}

fn handle_key_event(app: &mut App, key: KeyEvent, out: &mut impl Write) {
    // Ctrl+C ALWAYS kills rustify and all background processes immediately from any screen/mode.
    if key.modifiers.contains(KeyModifiers::CONTROL) && matches!(key.code, KeyCode::Char('c' | 'C'))
    {
        app.should_quit = true;
        return;
    }

    // Hardware/terminal media keys work globally regardless of modal/search state.
    if let KeyCode::Media(media_code) = key.code {
        if let Some(ev) = map_terminal_media_key(media_code) {
            app.handle_media_control(ev);
        }
        return;
    }

    match app.screen {
        AppScreen::Splash => {
            // Any key press skips the splash screen immediately.
            app.skip_splash();
        }
        AppScreen::Login => match key.code {
            KeyCode::Char('q') => app.should_quit = true,
            KeyCode::Char('d' | 'D') => {
                app.activate_demo_mode();
                app.screen = AppScreen::Main;
            }
            KeyCode::Char('o' | 'O') => {
                if let LoginState::WaitingForBrowser { auth_url } = &app.login_state {
                    app.pending_commands
                        .push(AppCommand::ReopenAuthBrowser(auth_url.clone()));
                }
            }
            KeyCode::Enter => {
                if matches!(app.login_state, LoginState::Ready | LoginState::Error(_)) {
                    app.login_state = LoginState::Connecting {
                        detail: "Starting local OAuth callback listener...".into(),
                    };
                    app.pending_commands.push(AppCommand::StartBrowserLogin);
                }
            }
            _ => {}
        },
        AppScreen::Main => {
            // Centered TUI interaction modal (`;` right-side homerow hotkey) captures keys while open.
            if let Some(modal) = &app.interaction_modal {
                let is_text_input = matches!(modal.step, InteractionStep::CreatePlaylist { .. });
                if is_text_input {
                    match key.code {
                        KeyCode::Esc => app.interaction_back(),
                        KeyCode::Enter => app.interaction_confirm(),
                        KeyCode::Backspace => app.interaction_pop_char(),
                        KeyCode::Char(c) => app.interaction_push_char(c),
                        _ => {}
                    }
                } else {
                    match key.code {
                        KeyCode::Esc | KeyCode::Char(';') => app.interaction_back(),
                        KeyCode::Up | KeyCode::Char('k') => app.interaction_move_up(),
                        KeyCode::Down | KeyCode::Char('j') => app.interaction_move_down(),
                        KeyCode::Enter => app.interaction_confirm(),
                        KeyCode::Char('q') => app.close_interaction_modal(),
                        _ => {}
                    }
                }
                return;
            }

            if app.search_mode {
                match key.code {
                    KeyCode::Esc => {
                        app.search_mode = false;
                    }
                    KeyCode::Enter => {
                        app.submit_search();
                    }
                    KeyCode::Backspace => {
                        app.search_input.pop();
                    }
                    KeyCode::Char(c) => {
                        app.search_input.push(c);
                    }
                    _ => {}
                }
                return;
            }

            match key.code {
                KeyCode::Char('q') => app.should_quit = true,
                // Audio quality hotkey: Shift+Q (uppercase 'Q') or F2
                KeyCode::Char('Q') | KeyCode::F(2) => app.cycle_audio_quality(),
                // Right-side homerow hotkey (`;`) opens the TUI track/playlist interaction popup
                KeyCode::Char(';') => app.open_interaction_modal(),
                KeyCode::Tab | KeyCode::BackTab => app.cycle_focus(),
                KeyCode::Up | KeyCode::Char('k') => app.move_up(),
                KeyCode::Down | KeyCode::Char('j') => app.move_down(),
                KeyCode::Enter => app.activate_selection(),
                KeyCode::Char(' ') => app.toggle_play_pause(),
                KeyCode::Char('n') => app.play_next(),
                KeyCode::Char('p') => app.play_previous(),
                KeyCode::Right => app.seek_relative(10_000),
                KeyCode::Left => app.seek_relative(-10_000),
                KeyCode::Char('+' | '=') => app.adjust_volume(5),
                KeyCode::Char('-') => app.adjust_volume(-5),
                KeyCode::Char('s') => app.toggle_shuffle(),
                KeyCode::Char('r') => app.cycle_repeat(),
                KeyCode::Char('l') => app.toggle_like_selected(),
                KeyCode::Char('/') => {
                    app.search_mode = true;
                    app.search_input.clear();
                }
                KeyCode::Char('g' | 'G') => {
                    app.cover.toggle_protocol(out);
                    app.set_toast(format!("Cover art renderer: {}", app.cover.protocol.label()));
                }
                _ => {}
            }
        }
    }
}

fn dispatch_command(
    cmd: AppCommand,
    services: Arc<SharedServices>,
    cancel: CancellationToken,
    msg_tx: mpsc::UnboundedSender<AppMessage>,
    audio_tx: mpsc::UnboundedSender<AudioEvent>,
) {
    match cmd {
        AppCommand::StartBrowserLogin => {
            tokio::spawn(async move {
                let pending = match PendingBrowserAuth::start(services.client_id.clone()).await {
                    Ok(p) => p,
                    Err(e) => {
                        let _ = msg_tx.send(AppMessage::LoginFailed(e.to_string()));
                        return;
                    }
                };
                let url = pending.auth_url.clone();
                pending.open_browser();
                let _ = msg_tx.send(AppMessage::AuthUrlReady(url));

                match pending.finish(cancel).await {
                    Ok(token) => {
                        connect_and_bootstrap(Some(token), services, msg_tx, audio_tx, false).await;
                    }
                    Err(e) => {
                        let _ = msg_tx.send(AppMessage::LoginFailed(e.to_string()));
                    }
                }
            });
        }
        AppCommand::ReopenAuthBrowser(url) => {
            open::that_in_background(url);
        }
        AppCommand::LoadLibraryKey(key) => {
            tokio::spawn(async move {
                let session = {
                    services
                        .audio
                        .lock()
                        .await
                        .as_ref()
                        .map(|e| e.session())
                };
                let api = { services.api.lock().await.clone() };

                let res = if key == "builtin:liked" {
                    match session.as_ref() {
                        Some(sess) => match SpClientLibrary::liked_songs(sess).await {
                            Ok(t) if !t.is_empty() => Ok(t),
                            native_res => {
                                if let Some(api) = api.as_ref() {
                                    api.liked_songs().await.or(native_res)
                                } else {
                                    native_res
                                }
                            }
                        },
                        None => match api.as_ref() {
                            Some(api) => api.liked_songs().await,
                            None => Ok(vec![]),
                        },
                    }
                } else if key == "builtin:recent" {
                    match api.as_ref() {
                        Some(api) => api.recently_played().await,
                        None => Err(anyhow::anyhow!(
                            "Recently Played requires an active Web API token"
                        )),
                    }
                } else if key == "builtin:top" {
                    match api.as_ref() {
                        Some(api) => api.top_tracks().await,
                        None => Err(anyhow::anyhow!(
                            "Top Tracks requires an active Web API token"
                        )),
                    }
                } else if let Some(pid) = key.strip_prefix("playlist:") {
                    match session.as_ref() {
                        Some(sess) => match SpClientLibrary::playlist_tracks(sess, pid).await {
                            Ok(t) => Ok(t),
                            Err(native_err) => {
                                if let Some(api) = api.as_ref() {
                                    api.playlist_tracks(pid).await.or(Err(native_err))
                                } else {
                                    Err(native_err)
                                }
                            }
                        },
                        None => match api.as_ref() {
                            Some(api) => api.playlist_tracks(pid).await,
                            None => Ok(vec![]),
                        },
                    }
                } else {
                    return;
                };

                match res {
                    Ok(tracks) => {
                        let _ = msg_tx.send(AppMessage::TracksLoaded { key, tracks });
                    }
                    Err(e) => {
                        let _ = msg_tx.send(AppMessage::Toast(format!("Load notice: {e}")));
                        let _ = msg_tx.send(AppMessage::TracksLoaded {
                            key,
                            tracks: vec![],
                        });
                    }
                }
            });
        }
        AppCommand::SearchMusic(query) => {
            tokio::spawn(async move {
                let session = {
                    services
                        .audio
                        .lock()
                        .await
                        .as_ref()
                        .map(|e| e.session())
                };
                let api = { services.api.lock().await.clone() };

                let res = match session.as_ref() {
                    Some(sess) => match SpClientLibrary::search_tracks(sess, &query).await {
                        Ok(t) if !t.is_empty() => Ok(t),
                        native_res => {
                            if let Some(api) = api.as_ref() {
                                api.search_tracks(&query).await.or(native_res)
                            } else {
                                native_res
                            }
                        }
                    },
                    None => match api.as_ref() {
                        Some(api) => api.search_tracks(&query).await,
                        None => Ok(vec![]),
                    },
                };

                match res {
                    Ok(tracks) => {
                        let _ = msg_tx.send(AppMessage::SearchLoaded { query, tracks });
                    }
                    Err(e) => {
                        let _ = msg_tx.send(AppMessage::Toast(format!("Search failed: {e}")));
                        let _ = msg_tx.send(AppMessage::SearchLoaded {
                            query,
                            tracks: vec![],
                        });
                    }
                }
            });
        }
        AppCommand::PlayTrack { track, position_ms } => {
            tokio::spawn(async move {
                let needs_reconnect = {
                    let guard = services.audio.lock().await;
                    guard.as_ref().is_some_and(|e| e.is_session_invalid())
                };
                let fallback_token = if needs_reconnect {
                    fetch_fallback_access_token(&services).await
                } else {
                    None
                };
                let mut guard = services.audio.lock().await;
                if let Some(engine) = guard.as_mut() {
                    if let Err(e) = engine.ensure_session(fallback_token.as_deref()).await {
                        let _ = msg_tx.send(AppMessage::Toast(format!(
                            "Spotify reconnect failed: {e}"
                        )));
                        return;
                    }
                    if let Err(e) = engine.load_and_play(&track.uri, position_ms, true) {
                        let _ = msg_tx.send(AppMessage::Toast(format!("Playback error: {e}")));
                    }
                } else {
                    let _ = msg_tx.send(AppMessage::Toast(
                        "Audio engine not connected (Spotify Premium required)".into(),
                    ));
                }
            });
        }
        AppCommand::ReconnectAndPlay { track, position_ms } => {
            tokio::spawn(async move {
                let fallback_token = fetch_fallback_access_token(&services).await;
                let mut guard = services.audio.lock().await;
                if let Some(engine) = guard.as_mut() {
                    match engine.reconnect(fallback_token.as_deref()).await {
                        Ok(()) => {
                            let _ = msg_tx.send(AppMessage::Toast(format!(
                                "Reconnected — playing \"{}\"",
                                track.title
                            )));
                            if let Err(e) = engine.load_and_play(&track.uri, position_ms, true) {
                                let _ = msg_tx.send(AppMessage::Toast(format!(
                                    "Playback error: {e}"
                                )));
                            }
                        }
                        Err(e) => {
                            let _ = msg_tx.send(AppMessage::Toast(format!(
                                "Spotify reconnect failed: {e}"
                            )));
                            let _ = audio_tx.send(AudioEvent::Stopped);
                        }
                    }
                }
            });
        }
        AppCommand::RecoverPlayback {
            track,
            position_ms,
            play,
            force_reconnect,
        } => {
            tokio::spawn(async move {
                let needs_token = {
                    let guard = services.audio.lock().await;
                    force_reconnect || guard.as_ref().is_some_and(|e| e.is_session_invalid())
                };
                let fallback_token = if needs_token {
                    fetch_fallback_access_token(&services).await
                } else {
                    None
                };
                let mut guard = services.audio.lock().await;
                if let Some(engine) = guard.as_mut()
                    && let Err(e) = engine
                        .recover_and_load(
                            &track.uri,
                            position_ms,
                            play,
                            force_reconnect,
                            fallback_token.as_deref(),
                        )
                        .await
                {
                    log::error!("Playback recovery failed for {}: {e}", track.uri);
                    let _ = msg_tx.send(AppMessage::Toast(format!(
                        "Playback recovery failed: {e}"
                    )));
                    let _ = audio_tx.send(AudioEvent::Stopped);
                }
            });
        }
        AppCommand::EnsureSessionAlive => {
            tokio::spawn(async move {
                let unhealthy = {
                    let guard = services.audio.lock().await;
                    guard.as_ref().is_some_and(|e| e.is_unhealthy())
                };
                if !unhealthy {
                    return;
                }
                log::warn!("Watchdog detected unhealthy audio engine; refreshing session/player");
                let fallback_token = fetch_fallback_access_token(&services).await;
                let mut guard = services.audio.lock().await;
                if let Some(engine) = guard.as_mut()
                    && engine.is_unhealthy()
                {
                    match engine.ensure_session(fallback_token.as_deref()).await {
                        Ok(true) => {
                            let _ = msg_tx.send(AppMessage::Toast(
                                "Spotify session refreshed in background".into(),
                            ));
                        }
                        Ok(false) => {}
                        Err(e) => {
                            log::warn!("Background session refresh failed: {e}");
                            let _ = msg_tx.send(AppMessage::Toast(format!(
                                "Session dropped (will retry on next track): {e}"
                            )));
                        }
                    }
                }
            });
        }
        AppCommand::TogglePlayPause { play } => {
            tokio::spawn(async move {
                let guard = services.audio.lock().await;
                if let Some(engine) = guard.as_ref() {
                    if play {
                        engine.play();
                    } else {
                        engine.pause();
                    }
                }
            });
        }
        AppCommand::SeekMs(position_ms) => {
            tokio::spawn(async move {
                let unhealthy = {
                    let guard = services.audio.lock().await;
                    guard.as_ref().is_some_and(|e| e.is_unhealthy())
                };
                if unhealthy {
                    log::warn!(
                        "SeekMs({position_ms}) intercepted unhealthy engine; rebuilding session/player"
                    );
                    let fallback_token = fetch_fallback_access_token(&services).await;
                    let mut guard = services.audio.lock().await;
                    if let Some(engine) = guard.as_mut() {
                        if let Err(e) = engine.ensure_session(fallback_token.as_deref()).await {
                            log::error!("Seek recovery failed: {e}");
                            let _ = msg_tx.send(AppMessage::Toast(format!(
                                "Seek reconnect failed: {e}"
                            )));
                            return;
                        }
                        engine.seek(position_ms);
                    }
                    return;
                }
                let guard = services.audio.lock().await;
                if let Some(engine) = guard.as_ref() {
                    engine.seek(position_ms);
                }
            });
        }
        AppCommand::SetVolume(vol) => {
            tokio::spawn(async move {
                let guard = services.audio.lock().await;
                if let Some(engine) = guard.as_ref() {
                    engine.set_volume_pct(vol);
                }
            });
        }
        AppCommand::SetQuality {
            quality,
            position_ms,
            was_playing,
        } => {
            tokio::spawn(async move {
                let needs_reconnect = {
                    let guard = services.audio.lock().await;
                    guard.as_ref().is_some_and(|e| e.is_session_invalid())
                };
                let fallback_token = if needs_reconnect {
                    fetch_fallback_access_token(&services).await
                } else {
                    None
                };
                let mut guard = services.audio.lock().await;
                if let Some(engine) = guard.as_mut() {
                    let _ = engine.ensure_session(fallback_token.as_deref()).await;
                    engine.set_quality(quality, position_ms, was_playing);
                }
            });
        }
        AppCommand::FetchCover { track_key, url } => {
            tokio::spawn(async move {
                let bytes = if url.starts_with("spfile:") {
                    let session = {
                        services
                            .audio
                            .lock()
                            .await
                            .as_ref()
                            .map(|e| e.session())
                    };
                    let via_spclient = match session.as_ref() {
                        Some(sess) => SpClientLibrary::fetch_spfile_image(sess, &url).await.ok(),
                        None => None,
                    };
                    if let Some(b) = via_spclient {
                        Some(b)
                    } else if let Some(hex) = url.strip_prefix("spfile:") {
                        let cdn_url = format!("https://i.scdn.co/image/{hex}");
                        if let Ok(resp) = reqwest::get(&cdn_url).await
                            && resp.status().is_success()
                        {
                            resp.bytes().await.ok().map(|b| b.to_vec())
                        } else {
                            None
                        }
                    } else {
                        None
                    }
                } else {
                    let api = { services.api.lock().await.clone() };
                    match api {
                        Some(api) => api.fetch_image_bytes(&url).await.ok(),
                        None => None,
                    }
                };

                if let Some(bytes) = bytes
                    && let Ok(img) = image::load_from_memory(&bytes)
                {
                    let _ = msg_tx.send(AppMessage::CoverLoaded {
                        track_key,
                        image: img,
                    });
                }
            });
        }
        AppCommand::ToggleLike { track_id, liked } => {
            tokio::spawn(async move {
                let api = { services.api.lock().await.clone() };
                let Some(api) = api else {
                    let _ = msg_tx.send(AppMessage::Toast(
                        "Like requires an active Spotify Web API session".into(),
                    ));
                    return;
                };
                match api.set_track_liked(&track_id, liked).await {
                    Ok(()) => {
                        let _ = msg_tx.send(AppMessage::LikeToggled { track_id, liked });
                    }
                    Err(e) => {
                        log::warn!("ToggleLike failed: {e}");
                        let _ = msg_tx.send(AppMessage::Toast(format!("Like failed: {e}")));
                    }
                }
            });
        }
        AppCommand::CreatePlaylist {
            name,
            initial_track,
        } => {
            tokio::spawn(async move {
                let api = { services.api.lock().await.clone() };
                let Some(api) = api else {
                    let _ = msg_tx.send(AppMessage::Toast(
                        "Creating playlists requires a Web API login (run `rustify --logout` to re-auth)".into(),
                    ));
                    return;
                };
                match api.create_playlist(&name).await {
                    Ok(mut playlist) => {
                        let mut added_track = None;
                        if let Some(track) = initial_track {
                            match api.add_track_to_playlist(&playlist.id, &track.uri).await {
                                Ok(()) => {
                                    playlist.total_tracks = 1;
                                    added_track = Some(track);
                                }
                                Err(e) => {
                                    log::warn!("Created playlist but failed to add track: {e}");
                                    let _ = msg_tx.send(AppMessage::Toast(format!(
                                        "Created \"{name}\", but failed to add track: {e}"
                                    )));
                                }
                            }
                        }
                        let _ = msg_tx.send(AppMessage::PlaylistCreated {
                            playlist,
                            added_track,
                        });
                    }
                    Err(e) => {
                        log::warn!("CreatePlaylist failed: {e}");
                        let _ = msg_tx.send(AppMessage::Toast(format!(
                            "Create playlist failed: {e}"
                        )));
                    }
                }
            });
        }
        AppCommand::AddTrackToPlaylist {
            playlist_id,
            playlist_name,
            track,
        } => {
            tokio::spawn(async move {
                let api = { services.api.lock().await.clone() };
                let Some(api) = api else {
                    let _ = msg_tx.send(AppMessage::Toast(
                        "Playlist edits require a Web API login (run `rustify --logout` to re-auth)".into(),
                    ));
                    return;
                };
                match api.add_track_to_playlist(&playlist_id, &track.uri).await {
                    Ok(()) => {
                        let _ = msg_tx.send(AppMessage::TrackAddedToPlaylist {
                            playlist_id,
                            playlist_name,
                            track,
                        });
                    }
                    Err(e) => {
                        log::warn!("AddTrackToPlaylist failed: {e}");
                        let _ = msg_tx.send(AppMessage::Toast(format!(
                            "Add to playlist failed: {e}"
                        )));
                    }
                }
            });
        }
        AppCommand::RemoveTrackFromPlaylist {
            playlist_id,
            playlist_name,
            track,
        } => {
            tokio::spawn(async move {
                let api = { services.api.lock().await.clone() };
                let Some(api) = api else {
                    let _ = msg_tx.send(AppMessage::Toast(
                        "Playlist edits require a Web API login (run `rustify --logout` to re-auth)".into(),
                    ));
                    return;
                };
                match api
                    .remove_track_from_playlist(&playlist_id, &track.uri)
                    .await
                {
                    Ok(()) => {
                        let _ = msg_tx.send(AppMessage::TrackRemovedFromPlaylist {
                            playlist_id,
                            playlist_name,
                            track_id: track.id,
                        });
                    }
                    Err(e) => {
                        log::warn!("RemoveTrackFromPlaylist failed: {e}");
                        let _ = msg_tx.send(AppMessage::Toast(format!(
                            "Remove from playlist failed: {e}"
                        )));
                    }
                }
            });
        }
    }
}

async fn fetch_fallback_access_token(services: &SharedServices) -> Option<String> {
    let api = { services.api.lock().await.clone() };
    if let Some(api) = api
        && let Ok(tok) = api.access_token().await
    {
        return Some(tok);
    }
    try_load_valid_token().await.map(|t| t.access_token)
}

async fn connect_and_bootstrap(
    token: Option<StoredToken>,
    services: Arc<SharedServices>,
    msg_tx: mpsc::UnboundedSender<AppMessage>,
    audio_tx: mpsc::UnboundedSender<AudioEvent>,
    from_cache: bool,
) {
    let access_token = token.as_ref().map(|t| t.access_token.clone());
    let api = token.map(SpotifyApi::new);
    if let Some(api_client) = api.clone() {
        *services.api.lock().await = Some(api_client);
    }

    // 1. Connect native librespot session FIRST (zero public Web API /me calls -> avoids 429!).
    let (session, user_name, backend_name) = match AudioEngine::connect(
        access_token.as_deref(),
        services.initial_quality,
        services.initial_volume,
        services.audio_cmd_override.clone(),
        audio_tx,
    )
    .await
    {
        Ok(engine) => {
            let sess = engine.session();
            let uname = engine.username();
            let bname = engine.backend_name();
            *services.audio.lock().await = Some(engine);
            (Some(sess), uname, bname)
        }
        Err(librespot_err) => {
            // Fallback to Web API browse-only only if librespot fails (e.g. non-Premium account).
            if let Some(api_client) = api.as_ref() {
                match api_client.current_user_name().await {
                    Ok(uname) => {
                        let _ = msg_tx.send(AppMessage::Toast(format!(
                            "Streaming unavailable ({librespot_err}); browse-only mode"
                        )));
                        (None, uname, "browse-only".to_string())
                    }
                    Err(api_err) => {
                        if from_cache {
                            let _ = msg_tx.send(AppMessage::NoCachedSession);
                        } else {
                            let _ = msg_tx.send(AppMessage::LoginFailed(format!(
                                "{librespot_err} | Web API fallback: {api_err}"
                            )));
                        }
                        return;
                    }
                }
            } else {
                if from_cache {
                    let _ = msg_tx.send(AppMessage::NoCachedSession);
                } else {
                    let _ = msg_tx.send(AppMessage::LoginFailed(librespot_err.to_string()));
                }
                return;
            }
        }
    };

    if from_cache {
        let _ = msg_tx.send(AppMessage::CachedSessionReady {
            user_name,
            backend_name,
        });
    } else {
        let _ = msg_tx.send(AppMessage::LoginSucceeded {
            user_name,
            backend_name,
        });
    }

    // 2. Load playlists & Liked Songs sequentially via native spclient (zero api.spotify.com 429 burst).
    if let Some(sess) = session.as_ref() {
        match SpClientLibrary::user_playlists(sess).await {
            Ok(playlists) if !playlists.is_empty() => {
                let _ = msg_tx.send(AppMessage::PlaylistsLoaded(playlists));
            }
            _ => {
                if let Some(api_client) = api.as_ref()
                    && let Ok(playlists) = api_client.user_playlists().await
                {
                    let _ = msg_tx.send(AppMessage::PlaylistsLoaded(playlists));
                }
            }
        }

        match SpClientLibrary::liked_songs(sess).await {
            Ok(liked) if !liked.is_empty() => {
                let _ = msg_tx.send(AppMessage::TracksLoaded {
                    key: "builtin:liked".to_string(),
                    tracks: liked,
                });
            }
            _ => {
                if let Some(api_client) = api.as_ref()
                    && let Ok(liked) = api_client.liked_songs().await
                {
                    let _ = msg_tx.send(AppMessage::TracksLoaded {
                        key: "builtin:liked".to_string(),
                        tracks: liked,
                    });
                }
            }
        }
    } else if let Some(api_client) = api.as_ref() {
        if let Ok(playlists) = api_client.user_playlists().await {
            let _ = msg_tx.send(AppMessage::PlaylistsLoaded(playlists));
        }
        if let Ok(liked) = api_client.liked_songs().await {
            let _ = msg_tx.send(AppMessage::TracksLoaded {
                key: "builtin:liked".to_string(),
                tracks: liked,
            });
        }
    }
}

fn init_terminal() -> Result<Terminal<CrosstermBackend<Stdout>>> {
    enable_raw_mode()?;
    let mut stdout = io::stdout();
    execute!(stdout, EnterAlternateScreen)?;
    let backend = CrosstermBackend::new(stdout);
    let mut terminal = Terminal::new(backend)?;
    terminal.clear()?;
    Ok(terminal)
}

fn restore_terminal(terminal: &mut Terminal<CrosstermBackend<Stdout>>) -> Result<()> {
    disable_raw_mode()?;
    execute!(terminal.backend_mut(), LeaveAlternateScreen)?;
    terminal.show_cursor()?;
    Ok(())
}

fn restore_terminal_best_effort() {
    let _ = disable_raw_mode();
    let mut stdout = io::stdout();
    let _ = write!(stdout, "\x1b_Ga=d,d=a,q=2\x1b\\");
    let _ = execute!(stdout, LeaveAlternateScreen);
    let _ = stdout.flush();
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::AudioQuality;

    #[test]
    fn key_events_follow_spec_state_machine() {
        let mut out = Vec::new();
        let cfg = AppConfig {
            quality: AudioQuality::High,
            ..Default::default()
        };
        let mut app = App::new(cfg, true);

        // Splash -> any key skips to Main (in demo mode)
        assert_eq!(app.screen, AppScreen::Splash);
        handle_key_event(
            &mut app,
            KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE),
            &mut out,
        );
        assert_eq!(app.screen, AppScreen::Main);
        assert!(!app.should_quit);

        // Shift+Q cycles audio quality
        handle_key_event(
            &mut app,
            KeyEvent::new(KeyCode::Char('Q'), KeyModifiers::SHIFT),
            &mut out,
        );
        assert_eq!(app.quality, AudioQuality::Medium);

        // Lowercase q quits cleanly
        handle_key_event(
            &mut app,
            KeyEvent::new(KeyCode::Char('q'), KeyModifiers::NONE),
            &mut out,
        );
        assert!(app.should_quit);

        // Ctrl+C quits immediately even from Splash
        let mut app2 = App::new(AppConfig::default(), false);
        handle_key_event(
            &mut app2,
            KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL),
            &mut out,
        );
        assert!(app2.should_quit);
    }

    #[test]
    fn terminal_media_keys_and_interaction_hotkey_work_end_to_end() {
        let mut out = Vec::new();
        let mut app = App::new(AppConfig::default(), true);
        app.skip_splash();
        assert!(app.is_playing);

        // Terminal MediaKeyCode::PlayPause toggles playback
        handle_key_event(
            &mut app,
            KeyEvent::new(KeyCode::Media(MediaKeyCode::PlayPause), KeyModifiers::NONE),
            &mut out,
        );
        assert!(!app.is_playing);

        // Terminal MediaKeyCode::TrackNext advances to next track
        let prev_id = app.current_track.as_ref().unwrap().id.clone();
        handle_key_event(
            &mut app,
            KeyEvent::new(KeyCode::Media(MediaKeyCode::TrackNext), KeyModifiers::NONE),
            &mut out,
        );
        assert_ne!(app.current_track.as_ref().unwrap().id, prev_id);
        assert!(app.is_playing);

        // Right-side homerow hotkey `;` opens interaction modal; Esc closes it
        handle_key_event(
            &mut app,
            KeyEvent::new(KeyCode::Char(';'), KeyModifiers::NONE),
            &mut out,
        );
        assert!(app.interaction_modal.is_some());
        handle_key_event(
            &mut app,
            KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE),
            &mut out,
        );
        assert!(app.interaction_modal.is_none());
    }
}
