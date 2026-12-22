use std::fs;
use std::path::PathBuf;

use anyhow::{Context, Result};
use librespot_playback::config::Bitrate;
use serde::{Deserialize, Serialize};

/// Default Spotify desktop public client ID (same zero-config PKCE approach as ncspot/librespot).
pub const DEFAULT_SPOTIFY_CLIENT_ID: &str = "65b708073fc0480ea92a077233ca87bd";

/// Audio quality presets cycled by hotkey (`Shift+Q` or `F2`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum AudioQuality {
    Lossless,
    #[default]
    High,
    Medium,
    Low,
}

impl AudioQuality {
    /// Cycle through quality levels: Lossless -> High -> Medium -> Low -> Lossless.
    pub fn next(self) -> Self {
        match self {
            Self::Lossless => Self::High,
            Self::High => Self::Medium,
            Self::Medium => Self::Low,
            Self::Low => Self::Lossless,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Lossless => "LOSSLESS",
            Self::High => "HIGH",
            Self::Medium => "MEDIUM",
            Self::Low => "LOW",
        }
    }

    pub fn detail(self) -> &'static str {
        match self {
            Self::Lossless => "FLAC req / 320k max*",
            Self::High => "320 kbps Ogg",
            Self::Medium => "160 kbps Ogg",
            Self::Low => "96 kbps Ogg",
        }
    }

    pub fn toast_message(self) -> &'static str {
        match self {
            Self::Lossless => {
                "Audio quality: Lossless (streams max 320kbps Ogg via librespot; Spotify restricts Connect FLAC DRM)"
            }
            Self::High => "Audio quality: High (320 kbps)",
            Self::Medium => "Audio quality: Medium (160 kbps)",
            Self::Low => "Audio quality: Low (96 kbps)",
        }
    }

    pub fn to_librespot_bitrate(self) -> Bitrate {
        match self {
            // librespot 0.8 streams up to 320 kbps Ogg Vorbis; Lossless requests highest tier.
            Self::Lossless | Self::High => Bitrate::Bitrate320,
            Self::Medium => Bitrate::Bitrate160,
            Self::Low => Bitrate::Bitrate96,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    pub quality: AudioQuality,
    pub volume: u8,
    pub client_id: Option<String>,
    pub audio_cmd: Option<String>,
    pub enable_kitty_graphics: Option<bool>,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            quality: AudioQuality::High,
            volume: 80,
            client_id: None,
            audio_cmd: None,
            enable_kitty_graphics: None,
        }
    }
}

impl AppConfig {
    pub fn effective_client_id(&self) -> String {
        if let Ok(env_id) = std::env::var("RUSTIFY_CLIENT_ID")
            && !env_id.trim().is_empty()
        {
            return env_id.trim().to_string();
        }
        self.client_id
            .clone()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| DEFAULT_SPOTIFY_CLIENT_ID.to_string())
    }

    pub fn effective_audio_cmd(&self, cli_override: Option<&str>) -> Option<String> {
        if let Some(cmd) = cli_override
            && !cmd.trim().is_empty()
        {
            return Some(cmd.trim().to_string());
        }
        if let Ok(env_cmd) = std::env::var("RUSTIFY_AUDIO_CMD")
            && !env_cmd.trim().is_empty()
        {
            return Some(env_cmd.trim().to_string());
        }
        self.audio_cmd.clone().filter(|s| !s.trim().is_empty())
    }

    pub fn config_dir() -> Result<PathBuf> {
        let base = dirs::config_dir()
            .or_else(|| dirs::home_dir().map(|h| h.join(".config")))
            .context("Could not determine config directory")?;
        Ok(base.join("rustify"))
    }

    pub fn cache_dir() -> Result<PathBuf> {
        let base = dirs::cache_dir()
            .or_else(|| dirs::home_dir().map(|h| h.join(".cache")))
            .context("Could not determine cache directory")?;
        Ok(base.join("rustify"))
    }

    pub fn config_path() -> Result<PathBuf> {
        Ok(Self::config_dir()?.join("config.toml"))
    }

    pub fn token_path() -> Result<PathBuf> {
        Ok(Self::cache_dir()?.join("oauth_token.json"))
    }

    pub fn librespot_cache_dir() -> Result<PathBuf> {
        Ok(Self::cache_dir()?.join("librespot"))
    }

    pub fn load() -> Self {
        let Ok(path) = Self::config_path() else {
            return Self::default();
        };
        match fs::read_to_string(&path) {
            Ok(raw) => toml::from_str(&raw).unwrap_or_default(),
            Err(_) => Self::default(),
        }
    }

    pub fn save(&self) -> Result<()> {
        let path = Self::config_path()?;
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let content = toml::to_string_pretty(self)?;
        fs::write(&path, content)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn audio_quality_cycles_in_order() {
        assert_eq!(AudioQuality::Lossless.next(), AudioQuality::High);
        assert_eq!(AudioQuality::High.next(), AudioQuality::Medium);
        assert_eq!(AudioQuality::Medium.next(), AudioQuality::Low);
        assert_eq!(AudioQuality::Low.next(), AudioQuality::Lossless);
    }

    #[test]
    fn audio_quality_maps_to_librespot_bitrate() {
        assert_eq!(AudioQuality::Lossless.to_librespot_bitrate(), Bitrate::Bitrate320);
        assert_eq!(AudioQuality::High.to_librespot_bitrate(), Bitrate::Bitrate320);
        assert_eq!(AudioQuality::Medium.to_librespot_bitrate(), Bitrate::Bitrate160);
        assert_eq!(AudioQuality::Low.to_librespot_bitrate(), Bitrate::Bitrate96);
    }
}
