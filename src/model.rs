use serde::{Deserialize, Serialize};

/// Music-only track metadata (podcasts, audiobooks, episodes, and video are intentionally excluded).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Track {
    pub id: String,
    pub uri: String,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub duration_ms: u32,
    pub cover_url: Option<String>,
    pub liked: bool,
    pub explicit: bool,
    /// Optional palette seed used in demo mode to generate crisp procedural album art.
    pub demo_art_seed: Option<u32>,
}

impl Track {
    pub fn duration_formatted(&self) -> String {
        format_ms(self.duration_ms)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Playlist {
    pub id: String,
    pub name: String,
    pub owner: String,
    pub total_tracks: u32,
    pub cover_url: Option<String>,
}

/// Items shown in the left-hand Library Bento box.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LibraryEntry {
    LikedSongs,
    RecentlyPlayed,
    TopTracks,
    SearchResults,
    Playlist(Playlist),
}

impl LibraryEntry {
    pub fn label(&self) -> String {
        match self {
            Self::LikedSongs => "♥  Liked Songs".to_string(),
            Self::RecentlyPlayed => "↻  Recently Played".to_string(),
            Self::TopTracks => "★  Top Tracks".to_string(),
            Self::SearchResults => "⌕  Search Music".to_string(),
            Self::Playlist(p) => format!("♪  {}", p.name),
        }
    }

    pub fn heading(&self) -> String {
        match self {
            Self::LikedSongs => "Liked Songs".to_string(),
            Self::RecentlyPlayed => "Recently Played".to_string(),
            Self::TopTracks => "Top Tracks".to_string(),
            Self::SearchResults => "Music Search".to_string(),
            Self::Playlist(p) => format!("{}  ·  {}", p.name, p.owner),
        }
    }

    pub fn key(&self) -> String {
        match self {
            Self::LikedSongs => "builtin:liked".to_string(),
            Self::RecentlyPlayed => "builtin:recent".to_string(),
            Self::TopTracks => "builtin:top".to_string(),
            Self::SearchResults => "builtin:search".to_string(),
            Self::Playlist(p) => format!("playlist:{}", p.id),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RepeatMode {
    #[default]
    Off,
    Context,
    Track,
}

impl RepeatMode {
    pub fn next(self) -> Self {
        match self {
            Self::Off => Self::Context,
            Self::Context => Self::Track,
            Self::Track => Self::Off,
        }
    }

    pub fn badge(self) -> &'static str {
        match self {
            Self::Off => "RPT OFF",
            Self::Context => "RPT ALL",
            Self::Track => "RPT ONE",
        }
    }
}

pub fn format_ms(ms: u32) -> String {
    let total_secs = ms / 1000;
    let mins = total_secs / 60;
    let secs = total_secs % 60;
    format!("{mins}:{secs:02}")
}

/// Curated offline demo catalog so users can explore the UI, album art, and hotkeys immediately.
pub fn demo_library() -> (Vec<LibraryEntry>, Vec<(String, Vec<Track>)>) {
    let liked_tracks = vec![
        Track {
            id: "demo-1".into(),
            uri: "spotify:track:4cOdK2wGLETKBW3PvgPWqT".into(),
            title: "Midnight City".into(),
            artist: "M83".into(),
            album: "Hurry Up, We're Dreaming".into(),
            duration_ms: 243_960,
            cover_url: None,
            liked: true,
            explicit: false,
            demo_art_seed: Some(0x10A8F0),
        },
        Track {
            id: "demo-2".into(),
            uri: "spotify:track:2Fxmhks0bxGSBdJ92vM42m".into(),
            title: "Instant Crush".into(),
            artist: "Daft Punk, Julian Casablancas".into(),
            album: "Random Access Memories".into(),
            duration_ms: 337_560,
            cover_url: None,
            liked: true,
            explicit: false,
            demo_art_seed: Some(0xE89B3C),
        },
        Track {
            id: "demo-3".into(),
            uri: "spotify:track:5CQ30WqJwcep0pYcV4AMNc".into(),
            title: "Resonance".into(),
            artist: "HOME".into(),
            album: "Odyssey".into(),
            duration_ms: 212_880,
            cover_url: None,
            liked: true,
            explicit: false,
            demo_art_seed: Some(0xFF4D88),
        },
        Track {
            id: "demo-4".into(),
            uri: "spotify:track:7azo4rpSUh8nXgtonC6Pkq".into(),
            title: "Nightcall".into(),
            artist: "Kavinsky".into(),
            album: "OutRun".into(),
            duration_ms: 258_413,
            cover_url: None,
            liked: true,
            explicit: false,
            demo_art_seed: Some(0x9C36FF),
        },
        Track {
            id: "demo-5".into(),
            uri: "spotify:track:0VjIjW4GlUZAMYd2vXMi3b".into(),
            title: "Breathe Deeper".into(),
            artist: "Tame Impala".into(),
            album: "The Slow Rush".into(),
            duration_ms: 372_000,
            cover_url: None,
            liked: true,
            explicit: false,
            demo_art_seed: Some(0xFF6B35),
        },
        Track {
            id: "demo-6".into(),
            uri: "spotify:track:3AJwUDP919kvQ9QcozQPxg".into(),
            title: "Everything In Its Right Place".into(),
            artist: "Radiohead".into(),
            album: "Kid A".into(),
            duration_ms: 251_426,
            cover_url: None,
            liked: true,
            explicit: false,
            demo_art_seed: Some(0x2EC4B6),
        },
    ];

    let synth_playlist = Playlist {
        id: "demo-pl-synth".into(),
        name: "Late Night Terminal".into(),
        owner: "rustify".into(),
        total_tracks: 4,
        cover_url: None,
    };

    let focus_playlist = Playlist {
        id: "demo-pl-focus".into(),
        name: "Deep Focus Hi-Fi".into(),
        owner: "rustify".into(),
        total_tracks: 3,
        cover_url: None,
    };

    let synth_tracks = vec![
        liked_tracks[2].clone(),
        liked_tracks[3].clone(),
        liked_tracks[0].clone(),
        Track {
            id: "demo-7".into(),
            uri: "spotify:track:1dGr1c8CrMLDpV6mPbImSI".into(),
            title: "Tech Noir".into(),
            artist: "GUNSHIP".into(),
            album: "GUNSHIP".into(),
            duration_ms: 297_000,
            cover_url: None,
            liked: false,
            explicit: false,
            demo_art_seed: Some(0x38B6FF),
        },
    ];

    let focus_tracks = vec![
        liked_tracks[5].clone(),
        Track {
            id: "demo-8".into(),
            uri: "spotify:track:6b2oQwSGFkzsMtQruIWm2p".into(),
            title: "Awake".into(),
            artist: "Tycho".into(),
            album: "Awake".into(),
            duration_ms: 283_500,
            cover_url: None,
            liked: false,
            explicit: false,
            demo_art_seed: Some(0xF4A261),
        },
        Track {
            id: "demo-9".into(),
            uri: "spotify:track:4uLU6hMCjMI75M1A2tKUQC".into(),
            title: "A Walk".into(),
            artist: "Tycho".into(),
            album: "Dive".into(),
            duration_ms: 316_000,
            cover_url: None,
            liked: true,
            explicit: false,
            demo_art_seed: Some(0x2A9D8F),
        },
    ];

    let entries = vec![
        LibraryEntry::LikedSongs,
        LibraryEntry::RecentlyPlayed,
        LibraryEntry::TopTracks,
        LibraryEntry::SearchResults,
        LibraryEntry::Playlist(synth_playlist.clone()),
        LibraryEntry::Playlist(focus_playlist.clone()),
    ];

    let tracks_map = vec![
        ("builtin:liked".to_string(), liked_tracks.clone()),
        (
            "builtin:recent".to_string(),
            vec![
                liked_tracks[1].clone(),
                liked_tracks[4].clone(),
                liked_tracks[0].clone(),
            ],
        ),
        (
            "builtin:top".to_string(),
            vec![
                liked_tracks[0].clone(),
                liked_tracks[2].clone(),
                liked_tracks[5].clone(),
            ],
        ),
        ("builtin:search".to_string(), vec![]),
        (format!("playlist:{}", synth_playlist.id), synth_tracks),
        (format!("playlist:{}", focus_playlist.id), focus_tracks),
    ];

    (entries, tracks_map)
}
