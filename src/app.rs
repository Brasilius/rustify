use std::collections::HashMap;
use std::time::{Duration, Instant};

use image::DynamicImage;
use rand::Rng;
use ratatui::layout::Rect;
use ratatui::widgets::ListState;

use crate::config::{AppConfig, AudioQuality};
use crate::cover::{CoverArtState, CoverProtocol};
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
        if self.screen == AppScreen::Main
            && self.is_playing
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
        self.set_current_track(track.clone());
        if !self.demo_mode {
            self.pending_commands.push(AppCommand::PlayTrack {
                track,
                position_ms,
            });
        }
    }

    pub fn on_playback_started(&mut self, position_ms: u32) {
        self.is_playing = true;
        self.position_ms = position_ms;
        self.retried_current_track = false;
        self.consecutive_unavailable = 0;
        self.playback_stalled_by_errors = false;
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
        let target = (self.position_ms as i64 + delta_ms as i64)
            .clamp(0, track.duration_ms.saturating_sub(500) as i64) as u32;
        self.position_ms = target;
        if !self.demo_mode {
            self.pending_commands.push(AppCommand::SeekMs(target));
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
        let mut cfg = AppConfig::default();
        cfg.quality = AudioQuality::High;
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
}
