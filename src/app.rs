use std::collections::HashMap;
use std::time::{Duration, Instant};

use image::DynamicImage;
use rand::Rng;
use ratatui::layout::Rect;
use ratatui::widgets::ListState;

use crate::config::{AppConfig, AudioQuality};
use crate::cover::{CoverArtState, CoverProtocol};
use crate::media_keys::{MediaControlEvent, MediaMetadataSnapshot};
use crate::model::{LibraryEntry, Playlist, RepeatMode, Track, demo_library};

/// Top-level application state machine.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AppScreen {
    /// Animated dynamic startup splash ("rustify") — any key skips it.
    Splash,
    /// ncspot-style browser OAuth PKCE login screen (no manual API key setup).
    Login,
    /// Clean minimal Bento Box music player + right-side album cover art.
    Main,
}

/// Active focus pane inside the left-side Bento Box layout.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FocusPane {
    Library,
    Tracks,
}

/// Login progress states shown cleanly in the Login modal.
#[derive(Debug, Clone)]
pub enum LoginState {
    CheckingCache,
    Ready,
    WaitingForBrowser { auth_url: String },
    Connecting { detail: String },
    Error(String),
}

/// Actions available in the right-side homerow (`;`) TUI interaction popup.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InteractionAction {
    AddToPlaylist,
    CreatePlaylist,
    RemoveFromCurrentPlaylist {
        playlist_id: String,
        playlist_name: String,
    },
    ToggleLike,
    PlayNext,
    AddToQueue,
    SearchArtist,
}

impl InteractionAction {
    pub fn label(&self, target_liked: bool) -> String {
        match self {
            Self::AddToPlaylist => "＋  Add to Playlist...".to_string(),
            Self::CreatePlaylist => "✦  Create New Playlist...".to_string(),
            Self::RemoveFromCurrentPlaylist { playlist_name, .. } => {
                format!("−  Remove from \"{playlist_name}\"")
            }
            Self::ToggleLike => {
                if target_liked {
                    "♡  Remove from Liked Songs".to_string()
                } else {
                    "♥  Save to Liked Songs".to_string()
                }
            }
            Self::PlayNext => "⏭  Play Next (Front of Queue)".to_string(),
            Self::AddToQueue => "☰  Add to End of Queue".to_string(),
            Self::SearchArtist => "⌕  Search More by Artist".to_string(),
        }
    }
}

/// Active step inside the TUI interaction popup.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InteractionStep {
    Menu {
        actions: Vec<InteractionAction>,
        selected: usize,
    },
    PickPlaylist {
        playlists: Vec<Playlist>,
        /// `selected == playlists.len()` represents the inline "+ Create New Playlist..." item.
        selected: usize,
    },
    CreatePlaylist {
        name_input: String,
        add_target_track: bool,
    },
}

/// State for the centered TUI interaction modal popup (`;` hotkey).
#[derive(Debug, Clone)]
pub struct InteractionModal {
    pub target_track: Option<Track>,
    pub step: InteractionStep,
}

/// Asynchronous messages delivered from background tasks to the TUI state machine.
pub enum AppMessage {
    CachedSessionReady {
        user_name: String,
        backend_name: String,
    },
    NoCachedSession,
    AuthUrlReady(String),
    LoginSucceeded {
        user_name: String,
        backend_name: String,
    },
    LoginFailed(String),
    PlaylistsLoaded(Vec<Playlist>),
    TracksLoaded {
        key: String,
        tracks: Vec<Track>,
    },
    SearchLoaded {
        query: String,
        tracks: Vec<Track>,
    },
    CoverLoaded {
        track_key: String,
        image: DynamicImage,
    },
    LikeToggled {
        track_id: String,
        liked: bool,
    },
    PlaylistCreated {
        playlist: Playlist,
        added_track: Option<Track>,
    },
    TrackAddedToPlaylist {
        playlist_id: String,
        playlist_name: String,
        track: Track,
    },
    TrackRemovedFromPlaylist {
        playlist_id: String,
        playlist_name: String,
        track_id: String,
    },
    Toast(String),
}

/// Commands emitted by the UI state machine for the async runtime to execute.
#[derive(Debug, Clone)]
pub enum AppCommand {
    StartBrowserLogin,
    ReopenAuthBrowser(String),
    LoadLibraryKey(String),
    SearchMusic(String),
    PlayTrack {
        track: Track,
        position_ms: u32,
    },
    ReconnectAndPlay {
        track: Track,
        position_ms: u32,
    },
    RecoverPlayback {
        track: Track,
        position_ms: u32,
        play: bool,
        force_reconnect: bool,
    },
    EnsureSessionAlive,
    TogglePlayPause {
        play: bool,
    },
    SeekMs(u32),
    SetVolume(u8),
    SetQuality {
        quality: AudioQuality,
        position_ms: u32,
        was_playing: bool,
    },
    FetchCover {
        track_key: String,
        url: String,
    },
    ToggleLike {
        track_id: String,
        liked: bool,
    },
    CreatePlaylist {
        name: String,
        initial_track: Option<Track>,
    },
    AddTrackToPlaylist {
        playlist_id: String,
        playlist_name: String,
        track: Track,
    },
    RemoveTrackFromPlaylist {
        playlist_id: String,
        playlist_name: String,
        track: Track,
    },
}

pub struct App {
    pub screen: AppScreen,
    pub should_quit: bool,
    pub demo_mode: bool,

    // Splash animation timing
    pub splash_started: Instant,
    pub splash_duration: Duration,
    pub tick_count: u64,

    // Auth & account
    pub login_state: LoginState,
    pub user_name: String,
    pub backend_name: String,
    pub session_authenticated: bool,

    // Config & audio
    pub config: AppConfig,
    pub quality: AudioQuality,
    pub volume: u8,
    pub shuffle: bool,
    pub repeat: RepeatMode,

    // Bento UI state
    pub focus: FocusPane,
    pub library: Vec<LibraryEntry>,
    pub library_state: ListState,
    pub active_library_idx: usize,
    pub tracks_by_key: HashMap<String, Vec<Track>>,
    pub track_state: ListState,
    pub loading_tracks: bool,

    // Music search
    pub search_mode: bool,
    pub search_input: String,
    pub last_search_query: String,

    // Playback state
    pub current_track: Option<Track>,
    pub queue: Vec<Track>,
    pub queue_index: usize,
    pub is_playing: bool,
    pub position_ms: u32,
    pub last_tick_instant: Instant,
    pub retried_current_track: bool,
    pub consecutive_unavailable: u8,
    pub playback_stalled_by_errors: bool,
    pub playback_buffering: bool,
    pub last_audio_progress: Instant,
    pub last_recovery_attempt: Option<Instant>,
    pub consecutive_stall_recoveries: u8,
    pub seek_pending_since: Option<Instant>,
    pub pre_mute_volume: Option<u8>,

    // Interaction box popup (`;` hotkey)
    pub interaction_modal: Option<InteractionModal>,

    // Cover art window state (right pane)
    pub cover: CoverArtState,
    pub cover_inner_rect: Rect,
    pub cover_cache: HashMap<String, DynamicImage>,

    // Status toast
    pub toast: Option<(String, Instant)>,

    // Pending async commands drained by main loop
    pub pending_commands: Vec<AppCommand>,
}

impl App {
    pub fn new(config: AppConfig, demo_mode: bool) -> Self {
        let protocol = CoverProtocol::detect(config.enable_kitty_graphics);
        let quality = config.quality;
        let volume = config.volume.min(100);

        let mut library_state = ListState::default();
        library_state.select(Some(0));
        let mut track_state = ListState::default();
        track_state.select(Some(0));

        let mut app = Self {
            screen: AppScreen::Splash,
            should_quit: false,
            demo_mode,
            splash_started: Instant::now(),
            splash_duration: Duration::from_millis(2800),
            tick_count: 0,
            login_state: if demo_mode {
                LoginState::Ready
            } else {
                LoginState::CheckingCache
            },
            user_name: if demo_mode {
                "Demo Listener".to_string()
            } else {
                String::new()
            },
            backend_name: if demo_mode {
                "demo-synth".to_string()
            } else {
                "librespot".to_string()
            },
            session_authenticated: demo_mode,
            config,
            quality,
            volume,
            shuffle: false,
            repeat: RepeatMode::Off,
            focus: FocusPane::Library,
            library: vec![
                LibraryEntry::LikedSongs,
                LibraryEntry::RecentlyPlayed,
                LibraryEntry::TopTracks,
                LibraryEntry::SearchResults,
            ],
            library_state,
            active_library_idx: 0,
            tracks_by_key: HashMap::new(),
            track_state,
            loading_tracks: false,
            search_mode: false,
            search_input: String::new(),
            last_search_query: String::new(),
            current_track: None,
            queue: Vec::new(),
            queue_index: 0,
            is_playing: false,
            position_ms: 0,
            last_tick_instant: Instant::now(),
            retried_current_track: false,
            consecutive_unavailable: 0,
            playback_stalled_by_errors: false,
            playback_buffering: false,
            last_audio_progress: Instant::now(),
            last_recovery_attempt: None,
            consecutive_stall_recoveries: 0,
            seek_pending_since: None,
            pre_mute_volume: None,
            interaction_modal: None,
            cover: CoverArtState::new(protocol),
            cover_inner_rect: Rect::default(),
            cover_cache: HashMap::new(),
            toast: None,
            pending_commands: Vec::new(),
        };

        if demo_mode {
            app.activate_demo_mode();
        }

        app
    }

    pub fn activate_demo_mode(&mut self) {
        self.demo_mode = true;
        self.session_authenticated = true;
        self.user_name = "Demo Listener".to_string();
        self.backend_name = "offline-preview".to_string();

        let (entries, map) = demo_library();
        self.library = entries;
        self.tracks_by_key = map.into_iter().collect();
        self.active_library_idx = 0;
        self.library_state.select(Some(0));
        self.track_state.select(Some(0));
        self.loading_tracks = false;

        if let Some(tracks) = self.tracks_by_key.get("builtin:liked").cloned()
            && let Some(first) = tracks.first().cloned()
        {
            self.queue = tracks;
            self.queue_index = 0;
            self.position_ms = 42_000;
            self.is_playing = true;
            self.set_current_track(first);
        }

        self.set_toast("Demo mode active — press Shift+Q to cycle quality, / to filter music");
    }

    /// Skip splash screen immediately on any key press (or when splash animation finishes).
    pub fn skip_splash(&mut self) {
        if self.screen != AppScreen::Splash {
            return;
        }
        if self.session_authenticated || self.demo_mode {
            self.screen = AppScreen::Main;
        } else {
            self.screen = AppScreen::Login;
        }
    }

    pub fn on_tick(&mut self) {
        self.tick_count = self.tick_count.wrapping_add(1);
        let now = Instant::now();
        let elapsed_ms = now
            .duration_since(self.last_tick_instant)
            .as_millis()
            .min(1000) as u32;
        self.last_tick_instant = now;

        if self.screen == AppScreen::Splash && self.splash_started.elapsed() >= self.splash_duration
        {
            self.skip_splash();
        }

        if let Some((_, expires)) = &self.toast
            && now >= *expires
        {
            self.toast = None;
        }

        // Smooth local progress interpolation between player updates (and in demo mode).
        // Pause optimistic interpolation while live playback is buffering/stalled so the scrubber stays honest.
        if self.screen == AppScreen::Main
            && self.is_playing
            && !self.playback_buffering
            && let Some(track) = &self.current_track
        {
            let next_pos = self.position_ms.saturating_add(elapsed_ms);
            if next_pos >= track.duration_ms && track.duration_ms > 0 {
                if self.demo_mode {
                    self.play_next();
                } else {
                    self.position_ms = track.duration_ms;
                }
            } else {
                self.position_ms = next_pos;
            }
        }

        self.check_playback_stall(now);
    }

    /// Watchdog for mid-play buffering/stalls during long-duration listening.
    /// If audio progress events stop arriving while playing (or a seek hangs), marks buffering
    /// and triggers a clean player/session recovery instead of letting the stream wedge.
    pub fn check_playback_stall(&mut self, now: Instant) {
        const BUFFERING_THRESHOLD: Duration = Duration::from_secs(5);
        const STALL_RECOVER_THRESHOLD: Duration = Duration::from_secs(8);
        const SEEK_HANG_THRESHOLD: Duration = Duration::from_secs(4);
        const RECOVERY_COOLDOWN: Duration = Duration::from_secs(10);
        const MAX_STALL_RECOVERIES: u8 = 3;

        if self.screen != AppScreen::Main || self.demo_mode || !self.is_playing {
            return;
        }
        let Some(track) = self.current_track.clone() else {
            return;
        };

        let since_progress = now.saturating_duration_since(self.last_audio_progress);
        let seek_hung = self
            .seek_pending_since
            .is_some_and(|t| now.saturating_duration_since(t) >= SEEK_HANG_THRESHOLD);

        if since_progress >= BUFFERING_THRESHOLD || seek_hung {
            if !self.playback_buffering {
                log::warn!(
                    "Playback buffering/stalled detected: track=\"{}\" pos={}ms since_progress={}ms seek_hung={}",
                    track.title,
                    self.position_ms,
                    since_progress.as_millis(),
                    seek_hung
                );
            }
            self.playback_buffering = true;
        }

        if since_progress < STALL_RECOVER_THRESHOLD && !seek_hung {
            return;
        }

        if let Some(last) = self.last_recovery_attempt
            && now.saturating_duration_since(last) < RECOVERY_COOLDOWN
        {
            return;
        }

        if self.consecutive_stall_recoveries >= MAX_STALL_RECOVERIES {
            log::error!(
                "Playback stalled repeatedly ({} recoveries) on \"{}\"; pausing cleanly",
                self.consecutive_stall_recoveries,
                track.title
            );
            self.is_playing = false;
            self.playback_buffering = false;
            self.playback_stalled_by_errors = true;
            self.seek_pending_since = None;
            self.set_toast(
                "Stream stalled after multiple reconnects — press Space to retry playback",
            );
            return;
        }

        self.consecutive_stall_recoveries = self.consecutive_stall_recoveries.saturating_add(1);
        self.last_recovery_attempt = Some(now);
        self.seek_pending_since = None;
        log::warn!(
            "Triggering automatic stall recovery #{}/{} for \"{}\" at {}ms",
            self.consecutive_stall_recoveries,
            MAX_STALL_RECOVERIES,
            track.title,
            self.position_ms
        );
        self.set_toast(format!(
            "Stream buffered — refreshing connection for \"{}\"...",
            track.title
        ));
        self.queue_recover_playback(track, self.position_ms, true, true);
    }

    fn queue_recover_playback(
        &mut self,
        track: Track,
        position_ms: u32,
        play: bool,
        force_reconnect: bool,
    ) {
        // Coalesce any pending seeks/recoveries so rapid user input cannot flood the player thread.
        self.pending_commands.retain(|c| {
            !matches!(
                c,
                AppCommand::SeekMs(_) | AppCommand::RecoverPlayback { .. }
            )
        });
        self.pending_commands.push(AppCommand::RecoverPlayback {
            track,
            position_ms,
            play,
            force_reconnect,
        });
    }

    pub fn set_toast(&mut self, msg: impl Into<String>) {
        self.toast = Some((msg.into(), Instant::now() + Duration::from_secs(4)));
    }

    pub fn active_library_entry(&self) -> Option<&LibraryEntry> {
        self.library.get(self.active_library_idx)
    }

    pub fn current_tracks(&self) -> &[Track] {
        let Some(entry) = self.active_library_entry() else {
            return &[];
        };
        self.tracks_by_key
            .get(&entry.key())
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }

    pub fn selected_track(&self) -> Option<Track> {
        let idx = self.track_state.selected()?;
        self.current_tracks().get(idx).cloned()
    }

    pub fn cycle_focus(&mut self) {
        self.focus = match self.focus {
            FocusPane::Library => FocusPane::Tracks,
            FocusPane::Tracks => FocusPane::Library,
        };
    }

    pub fn move_up(&mut self) {
        match self.focus {
            FocusPane::Library => {
                if self.library.is_empty() {
                    return;
                }
                let idx = self.library_state.selected().unwrap_or(0);
                let next = if idx == 0 {
                    self.library.len() - 1
                } else {
                    idx - 1
                };
                self.library_state.select(Some(next));
                self.select_library_index(next);
            }
            FocusPane::Tracks => {
                let len = self.current_tracks().len();
                if len == 0 {
                    return;
                }
                let idx = self.track_state.selected().unwrap_or(0);
                let next = if idx == 0 { len - 1 } else { idx - 1 };
                self.track_state.select(Some(next));
            }
        }
    }

    pub fn move_down(&mut self) {
        match self.focus {
            FocusPane::Library => {
                if self.library.is_empty() {
                    return;
                }
                let idx = self.library_state.selected().unwrap_or(0);
                let next = (idx + 1) % self.library.len();
                self.library_state.select(Some(next));
                self.select_library_index(next);
            }
            FocusPane::Tracks => {
                let len = self.current_tracks().len();
                if len == 0 {
                    return;
                }
                let idx = self.track_state.selected().unwrap_or(0);
                let next = (idx + 1) % len;
                self.track_state.select(Some(next));
            }
        }
    }

    pub fn select_library_index(&mut self, idx: usize) {
        if idx >= self.library.len() {
            return;
        }
        self.active_library_idx = idx;
        self.track_state.select(Some(0));

        let key = self.library[idx].key();
        if !self.demo_mode && key != "builtin:search" && !self.tracks_by_key.contains_key(&key) {
            self.loading_tracks = true;
            self.pending_commands.push(AppCommand::LoadLibraryKey(key));
        } else {
            self.loading_tracks = false;
        }
    }

    pub fn activate_selection(&mut self) {
        match self.focus {
            FocusPane::Library => {
                if let Some(idx) = self.library_state.selected() {
                    self.select_library_index(idx);
                    if matches!(self.library.get(idx), Some(LibraryEntry::SearchResults)) {
                        self.search_mode = true;
                    } else {
                        self.focus = FocusPane::Tracks;
                    }
                }
            }
            FocusPane::Tracks => {
                let tracks = self.current_tracks().to_vec();
                if tracks.is_empty() {
                    return;
                }
                let idx = self.track_state.selected().unwrap_or(0).min(tracks.len() - 1);
                let chosen = tracks[idx].clone();
                self.queue = tracks;
                self.queue_index = idx;
                self.start_playing_track(chosen, 0);
            }
        }
    }

    pub fn start_playing_track(&mut self, track: Track, position_ms: u32) {
        self.position_ms = position_ms;
        self.is_playing = true;
        self.retried_current_track = false;
        self.playback_stalled_by_errors = false;
        self.playback_buffering = !self.demo_mode;
        self.last_audio_progress = Instant::now();
        self.seek_pending_since = None;
        self.consecutive_stall_recoveries = 0;
        self.set_current_track(track.clone());
        if !self.demo_mode {
            self.pending_commands.push(AppCommand::PlayTrack {
                track,
                position_ms,
            });
        }
    }

    pub fn on_audio_loading(&mut self, _uri: &str, position_ms: u32) {
        self.playback_buffering = true;
        self.position_ms = position_ms;
        self.last_audio_progress = Instant::now();
    }

    pub fn on_playback_started(&mut self, position_ms: u32) {
        self.is_playing = true;
        self.position_ms = position_ms;
        self.retried_current_track = false;
        self.consecutive_unavailable = 0;
        self.playback_stalled_by_errors = false;
        self.playback_buffering = false;
        self.consecutive_stall_recoveries = 0;
        self.seek_pending_since = None;
        self.last_audio_progress = Instant::now();
    }

    pub fn on_playback_paused(&mut self, position_ms: u32) {
        self.is_playing = false;
        self.playback_buffering = false;
        self.seek_pending_since = None;
        self.position_ms = position_ms;
        self.last_audio_progress = Instant::now();
    }

    pub fn on_position_update(&mut self, position_ms: u32) {
        self.position_ms = position_ms;
        self.playback_buffering = false;
        self.consecutive_stall_recoveries = 0;
        self.last_audio_progress = Instant::now();
    }

    pub fn on_seek_confirmed(&mut self, position_ms: u32) {
        self.position_ms = position_ms;
        self.playback_buffering = false;
        self.seek_pending_since = None;
        self.last_audio_progress = Instant::now();
    }

    pub fn on_session_disconnected(&mut self) {
        log::warn!("App received SessionDisconnected event");
        if self.is_playing && !self.demo_mode {
            self.playback_buffering = true;
            if let Some(track) = self.current_track.clone() {
                self.last_recovery_attempt = Some(Instant::now());
                self.set_toast("Spotify connection dropped — reconnecting...");
                self.queue_recover_playback(track, self.position_ms, true, true);
            }
        }
    }

    /// Handles `PlayerEvent::Unavailable` without causing a runaway skip cascade:
    /// 1. First failure on a track triggers a fresh `librespot` session reconnect and retries once.
    /// 2. If it still fails after reconnecting, skips that single track.
    /// 3. Trips a circuit breaker after 3 consecutive failures so playback pauses cleanly.
    pub fn on_track_unavailable(&mut self, uri: &str) {
        const MAX_CONSECUTIVE_UNAVAILABLE: u8 = 3;

        let track_opt = self
            .current_track
            .as_ref()
            .filter(|t| t.uri == uri)
            .cloned();
        let display_name = track_opt
            .as_ref()
            .map(|t| t.title.clone())
            .unwrap_or_else(|| uri.to_string());

        if !self.demo_mode
            && !self.retried_current_track
            && let Some(track) = track_opt
        {
            self.retried_current_track = true;
            self.set_toast(format!(
                "Session hiccup on \"{display_name}\" — reconnecting to Spotify..."
            ));
            self.pending_commands.push(AppCommand::ReconnectAndPlay {
                track,
                position_ms: self.position_ms,
            });
            return;
        }

        self.retried_current_track = false;
        self.consecutive_unavailable = self.consecutive_unavailable.saturating_add(1);

        if self.consecutive_unavailable >= MAX_CONSECUTIVE_UNAVAILABLE {
            self.is_playing = false;
            self.playback_stalled_by_errors = true;
            self.set_toast(
                "Playback paused after repeated track errors — press Space or Enter to reconnect",
            );
            return;
        }

        self.set_toast(format!("Skipping unavailable track: \"{display_name}\""));
        self.play_next();
    }

    pub fn set_current_track(&mut self, track: Track) {
        let key = track.id.clone();
        self.current_track = Some(track.clone());

        if let Some(cached) = self.cover_cache.get(&key).cloned() {
            self.cover.set_image(key, cached);
        } else if let Some(seed) = track.demo_art_seed {
            self.cover.set_procedural_demo(key, seed);
        } else if let Some(url) = track.cover_url {
            self.pending_commands.push(AppCommand::FetchCover {
                track_key: key,
                url,
            });
        } else {
            // Clean deterministic cover fallback when a Spotify track has no artwork URL.
            let hash = track
                .album
                .bytes()
                .fold(0x2B99u32, |acc, b| acc.wrapping_mul(31).wrapping_add(b as u32));
            self.cover.set_procedural_demo(key, hash);
        }
    }

    pub fn toggle_play_pause(&mut self) {
        if self.current_track.is_none() {
            let tracks = self.current_tracks().to_vec();
            if let Some(first) = tracks.first().cloned() {
                self.queue = tracks;
                self.queue_index = 0;
                self.start_playing_track(first, 0);
            }
            return;
        }
        if self.playback_stalled_by_errors
            && !self.demo_mode
            && let Some(track) = self.current_track.clone()
        {
            self.playback_stalled_by_errors = false;
            self.consecutive_unavailable = 0;
            self.retried_current_track = true;
            self.is_playing = true;
            self.set_toast(format!("Reconnecting to play \"{}\"...", track.title));
            self.pending_commands.push(AppCommand::ReconnectAndPlay {
                track,
                position_ms: self.position_ms,
            });
            return;
        }
        self.is_playing = !self.is_playing;
        if !self.demo_mode {
            self.pending_commands.push(AppCommand::TogglePlayPause {
                play: self.is_playing,
            });
        }
    }

    pub fn play_next(&mut self) {
        if self.queue.is_empty() {
            return;
        }
        if self.repeat == RepeatMode::Track
            && let Some(cur) = self.current_track.clone()
        {
            self.start_playing_track(cur, 0);
            return;
        }

        let next_idx = if self.shuffle && self.queue.len() > 1 {
            let mut rng = rand::rng();
            let mut candidate = rng.random_range(0..self.queue.len());
            if candidate == self.queue_index {
                candidate = (candidate + 1) % self.queue.len();
            }
            candidate
        } else if self.queue_index + 1 < self.queue.len() {
            self.queue_index + 1
        } else if self.repeat == RepeatMode::Context {
            0
        } else {
            self.is_playing = false;
            return;
        };

        self.queue_index = next_idx;
        let next_track = self.queue[next_idx].clone();
        self.start_playing_track(next_track, 0);
    }

    pub fn play_previous(&mut self) {
        if self.queue.is_empty() {
            return;
        }
        // Standard Spotify behavior: restart current song if more than 3 seconds in.
        if self.position_ms > 3000
            && let Some(cur) = self.current_track.clone()
        {
            self.start_playing_track(cur, 0);
            return;
        }

        let prev_idx = if self.queue_index > 0 {
            self.queue_index - 1
        } else if self.repeat == RepeatMode::Context {
            self.queue.len() - 1
        } else {
            0
        };
        self.queue_index = prev_idx;
        let prev_track = self.queue[prev_idx].clone();
        self.start_playing_track(prev_track, 0);
    }

    pub fn seek_relative(&mut self, delta_ms: i32) {
        let Some(track) = &self.current_track else {
            return;
        };
        let max_ms = track.duration_ms.saturating_sub(500) as i64;
        let target = (self.position_ms as i64 + delta_ms as i64).clamp(0, max_ms) as u32;
        self.seek_to(target);
    }

    /// Crash-proof seek: if playback is currently buffering/stalled (or audio progress has
    /// stopped arriving), routes through a clean player/session recovery + track reload at
    /// `target_ms` instead of issuing a raw `player.seek()` into a wedged stream decoder.
    pub fn seek_to(&mut self, target_ms: u32) {
        let Some(track) = self.current_track.clone() else {
            return;
        };
        let max_ms = track.duration_ms.saturating_sub(500);
        let clamped = target_ms.min(max_ms);
        self.position_ms = clamped;

        if self.demo_mode {
            return;
        }

        let stream_appears_stalled = self.playback_buffering
            || self.playback_stalled_by_errors
            || (self.is_playing
                && self.last_audio_progress.elapsed() >= Duration::from_secs(3));

        if stream_appears_stalled {
            log::warn!(
                "Safe-seek triggered during buffering/stall: reloading \"{}\" at {}ms",
                track.title,
                clamped
            );
            self.playback_buffering = true;
            self.playback_stalled_by_errors = false;
            self.seek_pending_since = None;
            self.last_recovery_attempt = Some(Instant::now());
            self.set_toast(format!("Re-syncing stream at {}...", crate::model::format_ms(clamped)));
            self.queue_recover_playback(track, clamped, self.is_playing, false);
        } else {
            // Coalesce queued raw seeks so rapid arrow-key presses only dispatch the latest target.
            self.pending_commands
                .retain(|c| !matches!(c, AppCommand::SeekMs(_)));
            self.seek_pending_since = Some(Instant::now());
            self.pending_commands.push(AppCommand::SeekMs(clamped));
        }
    }

    pub fn set_volume_pct(&mut self, volume: u8) {
        let next = volume.min(100);
        if next == self.volume {
            return;
        }
        self.volume = next;
        if next > 0 {
            self.pre_mute_volume = None;
        }
        self.config.volume = next;
        let _ = self.config.save();
        if !self.demo_mode {
            self.pending_commands.push(AppCommand::SetVolume(next));
        }
    }

    pub fn toggle_mute(&mut self) {
        if self.volume == 0 {
            let restore = self.pre_mute_volume.take().unwrap_or(80).max(5);
            self.set_volume_pct(restore);
            self.set_toast(format!("Unmuted ({restore}%)"));
        } else {
            self.pre_mute_volume = Some(self.volume);
            self.set_volume_pct(0);
            self.set_toast("Muted");
        }
    }

    /// Unified handler for hardware/OS media keys (MPRIS2 D-Bus and terminal MediaKeyCode).
    pub fn handle_media_control(&mut self, ev: MediaControlEvent) {
        log::debug!("MediaControlEvent: {ev:?}");
        if self.screen == AppScreen::Splash {
            self.skip_splash();
        }
        if self.screen != AppScreen::Main {
            if matches!(ev, MediaControlEvent::Quit) {
                self.should_quit = true;
            }
            return;
        }

        match ev {
            MediaControlEvent::Play => {
                if !self.is_playing || self.playback_stalled_by_errors {
                    self.toggle_play_pause();
                }
            }
            MediaControlEvent::Pause => {
                if self.is_playing {
                    self.toggle_play_pause();
                }
            }
            MediaControlEvent::Toggle => self.toggle_play_pause(),
            MediaControlEvent::Stop => {
                if self.is_playing {
                    self.toggle_play_pause();
                }
                self.position_ms = 0;
            }
            MediaControlEvent::Next => self.play_next(),
            MediaControlEvent::Previous => self.play_previous(),
            MediaControlEvent::SeekDeltaMs(delta) => self.seek_relative(delta),
            MediaControlEvent::SetPositionMs(pos) => self.seek_to(pos),
            MediaControlEvent::VolumeUp => self.adjust_volume(5),
            MediaControlEvent::VolumeDown => self.adjust_volume(-5),
            MediaControlEvent::SetVolumePct(pct) => self.set_volume_pct(pct),
            MediaControlEvent::ToggleMute => self.toggle_mute(),
            MediaControlEvent::SetShuffle(val) => {
                self.shuffle = val;
                self.set_toast(if val { "Shuffle: ON" } else { "Shuffle: OFF" });
            }
            MediaControlEvent::SetRepeat(mode) => {
                self.repeat = mode;
                self.set_toast(format!("Repeat: {}", mode.badge()));
            }
            MediaControlEvent::Quit => self.should_quit = true,
        }
    }

    pub fn media_snapshot(&self) -> MediaMetadataSnapshot {
        MediaMetadataSnapshot::from_state(
            self.current_track.as_ref(),
            self.is_playing,
            self.position_ms,
            self.volume,
            self.shuffle,
            self.repeat,
        )
    }

    // --- TUI Interaction Box (`;` hotkey) ---

    pub fn user_playlists(&self) -> Vec<Playlist> {
        self.library
            .iter()
            .filter_map(|e| match e {
                LibraryEntry::Playlist(p) => Some(p.clone()),
                _ => None,
            })
            .collect()
    }

    pub fn open_interaction_modal(&mut self) {
        let target_track = if self.focus == FocusPane::Tracks {
            self.selected_track().or_else(|| self.current_track.clone())
        } else {
            self.current_track.clone().or_else(|| self.selected_track())
        };

        let mut actions = Vec::new();
        if target_track.is_some() {
            actions.push(InteractionAction::AddToPlaylist);
        }
        actions.push(InteractionAction::CreatePlaylist);

        if target_track.is_some()
            && self.focus == FocusPane::Tracks
            && let Some(LibraryEntry::Playlist(pl)) = self.active_library_entry()
        {
            actions.push(InteractionAction::RemoveFromCurrentPlaylist {
                playlist_id: pl.id.clone(),
                playlist_name: pl.name.clone(),
            });
        }

        if target_track.is_some() {
            actions.push(InteractionAction::ToggleLike);
            actions.push(InteractionAction::PlayNext);
            actions.push(InteractionAction::AddToQueue);
            actions.push(InteractionAction::SearchArtist);
        }

        self.interaction_modal = Some(InteractionModal {
            target_track,
            step: InteractionStep::Menu {
                actions,
                selected: 0,
            },
        });
    }

    pub fn close_interaction_modal(&mut self) {
        self.interaction_modal = None;
    }

    pub fn interaction_move_up(&mut self) {
        let Some(modal) = self.interaction_modal.as_mut() else {
            return;
        };
        match &mut modal.step {
            InteractionStep::Menu { actions, selected } => {
                if !actions.is_empty() {
                    *selected = if *selected == 0 {
                        actions.len() - 1
                    } else {
                        *selected - 1
                    };
                }
            }
            InteractionStep::PickPlaylist {
                playlists,
                selected,
            } => {
                let total = playlists.len() + 1; // +1 for "+ Create New Playlist..."
                *selected = if *selected == 0 {
                    total - 1
                } else {
                    *selected - 1
                };
            }
            InteractionStep::CreatePlaylist { .. } => {}
        }
    }

    pub fn interaction_move_down(&mut self) {
        let Some(modal) = self.interaction_modal.as_mut() else {
            return;
        };
        match &mut modal.step {
            InteractionStep::Menu { actions, selected } => {
                if !actions.is_empty() {
                    *selected = (*selected + 1) % actions.len();
                }
            }
            InteractionStep::PickPlaylist {
                playlists,
                selected,
            } => {
                let total = playlists.len() + 1;
                *selected = (*selected + 1) % total;
            }
            InteractionStep::CreatePlaylist { .. } => {}
        }
    }

    pub fn interaction_back(&mut self) {
        let is_menu = matches!(
            self.interaction_modal.as_ref().map(|m| &m.step),
            Some(InteractionStep::Menu { .. })
        );
        if is_menu {
            self.interaction_modal = None;
        } else {
            self.open_interaction_modal();
        }
    }

    pub fn interaction_push_char(&mut self, c: char) {
        if let Some(modal) = self.interaction_modal.as_mut()
            && let InteractionStep::CreatePlaylist { name_input, .. } = &mut modal.step
            && name_input.chars().count() < 80
        {
            name_input.push(c);
        }
    }

    pub fn interaction_pop_char(&mut self) {
        if let Some(modal) = self.interaction_modal.as_mut()
            && let InteractionStep::CreatePlaylist { name_input, .. } = &mut modal.step
        {
            name_input.pop();
        }
    }

    pub fn interaction_confirm(&mut self) {
        let Some(modal) = self.interaction_modal.clone() else {
            return;
        };

        match modal.step {
            InteractionStep::Menu { actions, selected } => {
                let Some(action) = actions.get(selected).cloned() else {
                    self.close_interaction_modal();
                    return;
                };
                match action {
                    InteractionAction::AddToPlaylist => {
                        let playlists = self.user_playlists();
                        if let Some(m) = self.interaction_modal.as_mut() {
                            m.step = InteractionStep::PickPlaylist {
                                playlists,
                                selected: 0,
                            };
                        }
                    }
                    InteractionAction::CreatePlaylist => {
                        if let Some(m) = self.interaction_modal.as_mut() {
                            m.step = InteractionStep::CreatePlaylist {
                                name_input: String::new(),
                                add_target_track: m.target_track.is_some(),
                            };
                        }
                    }
                    InteractionAction::RemoveFromCurrentPlaylist {
                        playlist_id,
                        playlist_name,
                    } => {
                        self.close_interaction_modal();
                        if let Some(track) = modal.target_track {
                            if self.demo_mode {
                                self.apply_remove_track_from_playlist(&playlist_id, &track.id);
                                self.set_toast(format!(
                                    "Removed \"{}\" from \"{}\"",
                                    track.title, playlist_name
                                ));
                            } else {
                                self.pending_commands.push(AppCommand::RemoveTrackFromPlaylist {
                                    playlist_id,
                                    playlist_name,
                                    track,
                                });
                            }
                        }
                    }
                    InteractionAction::ToggleLike => {
                        self.close_interaction_modal();
                        if let Some(track) = modal.target_track {
                            let new_liked = !track.liked;
                            self.apply_like_locally(&track.id, new_liked);
                            if self.demo_mode {
                                self.set_toast(if new_liked {
                                    format!("Saved \"{}\" to Liked Songs", track.title)
                                } else {
                                    format!("Removed \"{}\" from Liked Songs", track.title)
                                });
                            } else {
                                self.pending_commands.push(AppCommand::ToggleLike {
                                    track_id: track.id,
                                    liked: new_liked,
                                });
                            }
                        }
                    }
                    InteractionAction::PlayNext => {
                        self.close_interaction_modal();
                        if let Some(track) = modal.target_track {
                            if self.queue.is_empty() {
                                self.queue.push(track.clone());
                                self.queue_index = 0;
                            } else {
                                let insert_pos = (self.queue_index + 1).min(self.queue.len());
                                self.queue.insert(insert_pos, track.clone());
                            }
                            self.set_toast(format!("Up next: \"{}\"", track.title));
                        }
                    }
                    InteractionAction::AddToQueue => {
                        self.close_interaction_modal();
                        if let Some(track) = modal.target_track {
                            self.queue.push(track.clone());
                            self.set_toast(format!("Added \"{}\" to queue", track.title));
                        }
                    }
                    InteractionAction::SearchArtist => {
                        self.close_interaction_modal();
                        if let Some(track) = modal.target_track {
                            let primary_artist = track
                                .artist
                                .split(',')
                                .next()
                                .unwrap_or(&track.artist)
                                .trim()
                                .to_string();
                            self.search_input = primary_artist;
                            self.submit_search();
                        }
                    }
                }
            }
            InteractionStep::PickPlaylist {
                playlists,
                selected,
            } => {
                if selected >= playlists.len() {
                    // User chose "+ Create New Playlist..."
                    if let Some(m) = self.interaction_modal.as_mut() {
                        m.step = InteractionStep::CreatePlaylist {
                            name_input: String::new(),
                            add_target_track: true,
                        };
                    }
                    return;
                }
                let playlist = playlists[selected].clone();
                self.close_interaction_modal();
                if let Some(track) = modal.target_track {
                    if self.demo_mode {
                        self.apply_add_track_to_playlist(&playlist.id, track.clone());
                        self.set_toast(format!(
                            "Added \"{}\" to \"{}\"",
                            track.title, playlist.name
                        ));
                    } else {
                        self.pending_commands.push(AppCommand::AddTrackToPlaylist {
                            playlist_id: playlist.id,
                            playlist_name: playlist.name,
                            track,
                        });
                    }
                }
            }
            InteractionStep::CreatePlaylist {
                name_input,
                add_target_track,
            } => {
                let name = name_input.trim().to_string();
                if name.is_empty() {
                    self.set_toast("Playlist name cannot be empty");
                    return;
                }
                let initial_track = if add_target_track {
                    modal.target_track
                } else {
                    None
                };
                self.close_interaction_modal();

                if self.demo_mode {
                    let id = format!("demo-pl-{}", self.library.len() + 1);
                    let total_tracks = u32::from(initial_track.is_some());
                    let playlist = Playlist {
                        id: id.clone(),
                        name: name.clone(),
                        owner: self.user_name.clone(),
                        total_tracks,
                        cover_url: None,
                    };
                    let key = format!("playlist:{id}");
                    let tracks = initial_track.iter().cloned().collect::<Vec<_>>();
                    self.library.push(LibraryEntry::Playlist(playlist));
                    self.tracks_by_key.insert(key, tracks);
                    if let Some(t) = initial_track {
                        self.set_toast(format!("Created \"{name}\" with \"{}\"", t.title));
                    } else {
                        self.set_toast(format!("Created playlist \"{name}\""));
                    }
                } else {
                    self.set_toast(format!("Creating playlist \"{name}\"..."));
                    self.pending_commands.push(AppCommand::CreatePlaylist {
                        name,
                        initial_track,
                    });
                }
            }
        }
    }

    fn apply_add_track_to_playlist(&mut self, playlist_id: &str, track: Track) {
        let key = format!("playlist:{playlist_id}");
        if let Some(list) = self.tracks_by_key.get_mut(&key) {
            list.push(track);
        }
        for entry in &mut self.library {
            if let LibraryEntry::Playlist(p) = entry
                && p.id == playlist_id
            {
                p.total_tracks = p.total_tracks.saturating_add(1);
            }
        }
    }

    fn apply_remove_track_from_playlist(&mut self, playlist_id: &str, track_id: &str) {
        let key = format!("playlist:{playlist_id}");
        if let Some(list) = self.tracks_by_key.get_mut(&key)
            && let Some(pos) = list.iter().position(|t| t.id == track_id)
        {
            list.remove(pos);
            let new_len = list.len();
            if let Some(sel) = self.track_state.selected() {
                if new_len == 0 {
                    self.track_state.select(None);
                } else if sel >= new_len {
                    self.track_state.select(Some(new_len - 1));
                }
            }
        }
        for entry in &mut self.library {
            if let LibraryEntry::Playlist(p) = entry
                && p.id == playlist_id
            {
                p.total_tracks = p.total_tracks.saturating_sub(1);
            }
        }
    }

    pub fn adjust_volume(&mut self, delta: i8) {
        let next = (self.volume as i16 + delta as i16).clamp(0, 100) as u8;
        if next == self.volume {
            return;
        }
        self.volume = next;
        self.config.volume = next;
        let _ = self.config.save();
        if !self.demo_mode {
            self.pending_commands.push(AppCommand::SetVolume(next));
        }
    }

    /// Hotkey (`Shift+Q` / `F2`): cycles High -> Medium -> Low -> High.
    pub fn cycle_audio_quality(&mut self) {
        self.quality = self.quality.next();
        self.config.quality = self.quality;
        let _ = self.config.save();
        self.set_toast(self.quality.toast_message());

        if !self.demo_mode {
            self.pending_commands.push(AppCommand::SetQuality {
                quality: self.quality,
                position_ms: self.position_ms,
                was_playing: self.is_playing,
            });
        }
    }

    pub fn toggle_shuffle(&mut self) {
        self.shuffle = !self.shuffle;
        self.set_toast(if self.shuffle {
            "Shuffle: ON"
        } else {
            "Shuffle: OFF"
        });
    }

    pub fn cycle_repeat(&mut self) {
        self.repeat = self.repeat.next();
        self.set_toast(format!("Repeat: {}", self.repeat.badge()));
    }

    pub fn toggle_like_selected(&mut self) {
        let target = if self.focus == FocusPane::Tracks {
            self.selected_track()
        } else {
            self.current_track.clone()
        };
        let Some(track) = target else {
            return;
        };
        let new_liked = !track.liked;
        self.apply_like_locally(&track.id, new_liked);
        if self.demo_mode {
            self.set_toast(if new_liked {
                format!("Saved \"{}\" to Liked Songs", track.title)
            } else {
                format!("Removed \"{}\" from Liked Songs", track.title)
            });
        } else {
            self.pending_commands.push(AppCommand::ToggleLike {
                track_id: track.id,
                liked: new_liked,
            });
        }
    }

    fn apply_like_locally(&mut self, track_id: &str, liked: bool) {
        for tracks in self.tracks_by_key.values_mut() {
            for t in tracks.iter_mut() {
                if t.id == track_id {
                    t.liked = liked;
                }
            }
        }
        if let Some(cur) = self.current_track.as_mut()
            && cur.id == track_id
        {
            cur.liked = liked;
        }
        for q in self.queue.iter_mut() {
            if q.id == track_id {
                q.liked = liked;
            }
        }
    }

    pub fn submit_search(&mut self) {
        let query = self.search_input.trim().to_string();
        self.search_mode = false;
        if query.is_empty() {
            return;
        }
        self.last_search_query = query.clone();
        if let Some(pos) = self
            .library
            .iter()
            .position(|e| matches!(e, LibraryEntry::SearchResults))
        {
            self.active_library_idx = pos;
            self.library_state.select(Some(pos));
        }
        self.focus = FocusPane::Tracks;
        self.track_state.select(Some(0));

        if self.demo_mode {
            let needle = query.to_lowercase();
            let mut results = Vec::new();
            let mut seen = std::collections::HashSet::new();
            for (k, list) in &self.tracks_by_key {
                if k == "builtin:search" {
                    continue;
                }
                for track in list {
                    let hay = format!("{} {} {}", track.title, track.artist, track.album)
                        .to_lowercase();
                    if hay.contains(&needle) && seen.insert(track.id.clone()) {
                        results.push(track.clone());
                    }
                }
            }
            let count = results.len();
            self.tracks_by_key.insert("builtin:search".into(), results);
            self.set_toast(format!("Found {count} tracks matching \"{query}\""));
        } else {
            self.loading_tracks = true;
            self.pending_commands.push(AppCommand::SearchMusic(query));
        }
    }

    pub fn handle_message(&mut self, msg: AppMessage) {
        match msg {
            AppMessage::CachedSessionReady {
                user_name,
                backend_name,
            } => {
                self.session_authenticated = true;
                self.user_name = user_name;
                self.backend_name = backend_name;
                if self.screen == AppScreen::Login {
                    self.screen = AppScreen::Main;
                }
                self.set_toast(format!("Welcome back, {}", self.user_name));
            }
            AppMessage::NoCachedSession => {
                self.login_state = LoginState::Ready;
            }
            AppMessage::AuthUrlReady(auth_url) => {
                self.login_state = LoginState::WaitingForBrowser { auth_url };
            }
            AppMessage::LoginSucceeded {
                user_name,
                backend_name,
            } => {
                self.session_authenticated = true;
                self.user_name = user_name;
                self.backend_name = backend_name;
                self.screen = AppScreen::Main;
                self.set_toast(format!("Connected to Spotify as {}", self.user_name));
            }
            AppMessage::LoginFailed(err) => {
                self.login_state = LoginState::Error(err);
            }
            AppMessage::PlaylistsLoaded(playlists) => {
                self.library = vec![
                    LibraryEntry::LikedSongs,
                    LibraryEntry::RecentlyPlayed,
                    LibraryEntry::TopTracks,
                    LibraryEntry::SearchResults,
                ];
                for p in playlists {
                    self.library.push(LibraryEntry::Playlist(p));
                }
            }
            AppMessage::TracksLoaded { key, tracks } => {
                let is_active = self
                    .active_library_entry()
                    .map(|e| e.key() == key)
                    .unwrap_or(false);
                self.tracks_by_key.insert(key, tracks);
                if is_active {
                    self.loading_tracks = false;
                    self.track_state.select(Some(0));
                }
            }
            AppMessage::SearchLoaded { query, tracks } => {
                let count = tracks.len();
                self.tracks_by_key.insert("builtin:search".into(), tracks);
                self.loading_tracks = false;
                self.track_state.select(Some(0));
                self.set_toast(format!("Search \"{query}\": {count} music tracks"));
            }
            AppMessage::CoverLoaded { track_key, image } => {
                self.cover_cache.insert(track_key.clone(), image.clone());
                if self
                    .current_track
                    .as_ref()
                    .map(|t| t.id == track_key)
                    .unwrap_or(false)
                {
                    self.cover.set_image(track_key, image);
                }
            }
            AppMessage::LikeToggled { track_id, liked } => {
                self.apply_like_locally(&track_id, liked);
                self.set_toast(if liked {
                    "Added to Liked Songs"
                } else {
                    "Removed from Liked Songs"
                });
            }
            AppMessage::PlaylistCreated {
                playlist,
                added_track,
            } => {
                let name = playlist.name.clone();
                let key = format!("playlist:{}", playlist.id);
                let tracks: Vec<Track> = added_track.iter().cloned().collect();
                self.library.push(LibraryEntry::Playlist(playlist));
                self.tracks_by_key.insert(key, tracks);
                if let Some(track) = added_track {
                    self.set_toast(format!("Created \"{name}\" and added \"{}\"", track.title));
                } else {
                    self.set_toast(format!("Created playlist \"{name}\""));
                }
            }
            AppMessage::TrackAddedToPlaylist {
                playlist_id,
                playlist_name,
                track,
            } => {
                let title = track.title.clone();
                self.apply_add_track_to_playlist(&playlist_id, track);
                self.set_toast(format!("Added \"{title}\" to \"{playlist_name}\""));
            }
            AppMessage::TrackRemovedFromPlaylist {
                playlist_id,
                playlist_name,
                track_id,
            } => {
                self.apply_remove_track_from_playlist(&playlist_id, &track_id);
                self.set_toast(format!("Removed track from \"{playlist_name}\""));
            }
            AppMessage::Toast(text) => {
                self.set_toast(text);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splash_skips_to_login_or_main() {
        let mut app = App::new(AppConfig::default(), false);
        assert_eq!(app.screen, AppScreen::Splash);
        app.skip_splash();
        assert_eq!(app.screen, AppScreen::Login);

        let mut demo_app = App::new(AppConfig::default(), true);
        assert_eq!(demo_app.screen, AppScreen::Splash);
        demo_app.skip_splash();
        assert_eq!(demo_app.screen, AppScreen::Main);
    }

    #[test]
    fn quality_hotkey_cycles_all_three_presets() {
        let cfg = AppConfig {
            quality: AudioQuality::High,
            ..Default::default()
        };
        let mut app = App::new(cfg, true);
        app.skip_splash();

        assert_eq!(app.quality, AudioQuality::High);
        app.cycle_audio_quality();
        assert_eq!(app.quality, AudioQuality::Medium);
        app.cycle_audio_quality();
        assert_eq!(app.quality, AudioQuality::Low);
        app.cycle_audio_quality();
        assert_eq!(app.quality, AudioQuality::High);
    }

    #[test]
    fn demo_search_filters_tracks() {
        let mut app = App::new(AppConfig::default(), true);
        app.skip_splash();
        app.search_input = "Daft".to_string();
        app.submit_search();
        assert_eq!(app.current_tracks().len(), 1);
        assert_eq!(app.current_tracks()[0].title, "Instant Crush");
    }

    #[test]
    fn unavailable_retries_once_then_skips_and_trips_circuit_breaker() {
        let mut app = App::new(AppConfig::default(), true);
        app.skip_splash();
        // Switch demo_mode off to exercise live reconnect/retry state machine.
        app.demo_mode = false;
        app.pending_commands.clear();

        let first_uri = app.current_track.as_ref().unwrap().uri.clone();
        let initial_idx = app.queue_index;

        // 1st failure on track 0 -> reconnects & retries same track (no skip!)
        app.on_track_unavailable(&first_uri);
        assert_eq!(app.queue_index, initial_idx);
        assert!(app.retried_current_track);
        assert_eq!(app.consecutive_unavailable, 0);
        assert!(matches!(
            app.pending_commands.last(),
            Some(AppCommand::ReconnectAndPlay { .. })
        ));

        // 2nd failure on track 0 (after retry) -> increments counter & skips to track 1
        app.on_track_unavailable(&first_uri);
        assert_eq!(app.consecutive_unavailable, 1);
        assert_eq!(app.queue_index, initial_idx + 1);

        // Track 1 fails twice -> counter becomes 2, skips to track 2
        let second_uri = app.current_track.as_ref().unwrap().uri.clone();
        app.on_track_unavailable(&second_uri); // retry
        app.on_track_unavailable(&second_uri); // skip
        assert_eq!(app.consecutive_unavailable, 2);
        assert_eq!(app.queue_index, initial_idx + 2);

        // Track 2 fails twice -> counter hits 3 -> circuit breaker pauses & stops skipping
        let third_uri = app.current_track.as_ref().unwrap().uri.clone();
        app.on_track_unavailable(&third_uri); // retry
        app.on_track_unavailable(&third_uri); // trips breaker
        assert_eq!(app.consecutive_unavailable, 3);
        assert_eq!(app.queue_index, initial_idx + 2);
        assert!(!app.is_playing);
        assert!(app.playback_stalled_by_errors);

        // Successful playback resets failure counters cleanly
        app.on_playback_started(1000);
        assert_eq!(app.consecutive_unavailable, 0);
        assert!(!app.retried_current_track);
        assert!(!app.playback_stalled_by_errors);
    }

    #[test]
    fn long_duration_playback_and_seek_during_midplay_stall_never_crashes() {
        let mut app = App::new(AppConfig::default(), true);
        app.skip_splash();
        // Exercise live-mode state machine for long-duration playback + mid-play buffering stall.
        app.demo_mode = false;
        app.pending_commands.clear();
        app.on_playback_started(10_000);

        // Simulate thousands of ticks (~100 minutes of playback ticks) with periodic progress heartbeats.
        for i in 0..5_000u32 {
            app.on_tick();
            if i % 20 == 0 {
                app.on_position_update((i * 50) % 200_000);
            }
        }
        assert!(!app.playback_buffering);
        assert!(app.is_playing);

        // Simulate a mid-play buffering stall: no audio progress for 9 seconds.
        let stalled_at = Instant::now() + Duration::from_secs(9);
        app.check_playback_stall(stalled_at);
        assert!(app.playback_buffering);
        assert_eq!(app.consecutive_stall_recoveries, 1);
        assert!(matches!(
            app.pending_commands.last(),
            Some(AppCommand::RecoverPlayback {
                force_reconnect: true,
                ..
            })
        ));

        // During the stall, mash seek forward/backward/extremes 100 times.
        // Must never panic, must clamp safely, and must coalesce into a single RecoverPlayback.
        for i in 0..100 {
            match i % 4 {
                0 => app.seek_relative(10_000),
                1 => app.seek_relative(-10_000),
                2 => app.seek_to(0),
                _ => app.seek_to(u32::MAX),
            }
        }
        let duration = app.current_track.as_ref().unwrap().duration_ms;
        assert!(app.position_ms <= duration.saturating_sub(500));
        let recover_count = app
            .pending_commands
            .iter()
            .filter(|c| matches!(c, AppCommand::RecoverPlayback { .. }))
            .count();
        let raw_seek_count = app
            .pending_commands
            .iter()
            .filter(|c| matches!(c, AppCommand::SeekMs(_)))
            .count();
        assert_eq!(recover_count, 1, "rapid seeks during stall must coalesce");
        assert_eq!(
            raw_seek_count, 0,
            "must not issue raw SeekMs into a stalled decoder"
        );

        // Simulate repeated stalls tripping the circuit breaker cleanly instead of looping forever.
        app.last_recovery_attempt = None;
        app.check_playback_stall(stalled_at + Duration::from_secs(20));
        assert_eq!(app.consecutive_stall_recoveries, 2);
        app.last_recovery_attempt = None;
        app.check_playback_stall(stalled_at + Duration::from_secs(40));
        assert_eq!(app.consecutive_stall_recoveries, 3);
        app.last_recovery_attempt = None;
        app.check_playback_stall(stalled_at + Duration::from_secs(60));
        assert!(!app.is_playing);
        assert!(app.playback_stalled_by_errors);

        // Recovery succeeds once Playing arrives.
        app.on_playback_started(42_000);
        assert!(!app.playback_buffering);
        assert_eq!(app.consecutive_stall_recoveries, 0);
        assert!(!app.playback_stalled_by_errors);
    }

    #[test]
    fn interaction_modal_creates_playlists_adds_removes_and_queues_tracks() {
        let mut app = App::new(AppConfig::default(), true);
        app.skip_splash();
        app.focus = FocusPane::Tracks;
        app.track_state.select(Some(1)); // Instant Crush
        let initial_playlist_count = app.user_playlists().len();

        // 1. Open modal -> Create New Playlist -> type name -> confirm
        app.open_interaction_modal();
        assert!(app.interaction_modal.is_some());
        app.interaction_move_down(); // CreatePlaylist
        app.interaction_confirm();
        for ch in "Night Drive".chars() {
            app.interaction_push_char(ch);
        }
        app.interaction_confirm();
        assert!(app.interaction_modal.is_none());
        assert_eq!(app.user_playlists().len(), initial_playlist_count + 1);
        let new_pl = app.user_playlists().last().unwrap().clone();
        assert_eq!(new_pl.name, "Night Drive");
        assert_eq!(new_pl.total_tracks, 1);

        // 2. Select track 2 -> Add to Playlist -> pick "Night Drive"
        app.track_state.select(Some(2)); // Resonance
        app.open_interaction_modal();
        app.interaction_confirm(); // AddToPlaylist
        let target_idx = app.user_playlists().len() - 1;
        for _ in 0..target_idx {
            app.interaction_move_down();
        }
        app.interaction_confirm();
        let pl_tracks = app
            .tracks_by_key
            .get(&format!("playlist:{}", new_pl.id))
            .unwrap();
        assert_eq!(pl_tracks.len(), 2);
        assert_eq!(pl_tracks[1].title, "Resonance");

        // 3. Switch to "Night Drive" playlist and remove track 0 via modal
        let pl_lib_idx = app.library.len() - 1;
        app.select_library_index(pl_lib_idx);
        app.focus = FocusPane::Tracks;
        app.track_state.select(Some(0));
        app.open_interaction_modal();
        // Menu: AddToPlaylist(0), CreatePlaylist(1), RemoveFromCurrentPlaylist(2)
        app.interaction_move_down();
        app.interaction_move_down();
        app.interaction_confirm();
        let pl_tracks_after = app
            .tracks_by_key
            .get(&format!("playlist:{}", new_pl.id))
            .unwrap();
        assert_eq!(pl_tracks_after.len(), 1);
        assert_eq!(pl_tracks_after[0].title, "Resonance");

        // 4. Play Next inserts right after queue_index
        let queue_len_before = app.queue.len();
        app.open_interaction_modal();
        // AddToPlaylist(0), CreatePlaylist(1), Remove(2), ToggleLike(3), PlayNext(4)
        for _ in 0..4 {
            app.interaction_move_down();
        }
        app.interaction_confirm();
        assert_eq!(app.queue.len(), queue_len_before + 1);
        assert_eq!(app.queue[app.queue_index + 1].title, "Resonance");
    }

    #[test]
    fn media_controls_manipulate_playback_volume_and_mute() {
        let mut app = App::new(AppConfig::default(), true);
        app.skip_splash();
        assert!(app.is_playing);
        let initial_id = app.current_track.as_ref().unwrap().id.clone();

        app.handle_media_control(MediaControlEvent::Pause);
        assert!(!app.is_playing);

        app.handle_media_control(MediaControlEvent::Play);
        assert!(app.is_playing);

        app.handle_media_control(MediaControlEvent::Next);
        assert_ne!(app.current_track.as_ref().unwrap().id, initial_id);

        app.handle_media_control(MediaControlEvent::Previous);
        assert_eq!(app.current_track.as_ref().unwrap().id, initial_id);

        let before_mute = app.volume;
        app.handle_media_control(MediaControlEvent::ToggleMute);
        assert_eq!(app.volume, 0);
        app.handle_media_control(MediaControlEvent::ToggleMute);
        assert_eq!(app.volume, before_mute);

        app.handle_media_control(MediaControlEvent::Stop);
        assert!(!app.is_playing);
        assert_eq!(app.position_ms, 0);
    }
}
