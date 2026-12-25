use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow};
use reqwest::{Client, StatusCode};
use serde::Deserialize;
use tokio::sync::RwLock;

use crate::auth::{StoredToken, refresh_stored_token};
use crate::model::{Playlist, Track};

const API_BASE: &str = "https://api.spotify.com/v1";
const USER_AGENT: &str = concat!("rustify/", env!("CARGO_PKG_VERSION"));

/// Optional music-only Spotify Web API client with `429 Retry-After` circuit-breaking.
#[derive(Clone)]
pub struct SpotifyApi {
    http: Client,
    token: Arc<RwLock<StoredToken>>,
    rate_limited_until: Arc<RwLock<Option<Instant>>>,
}

impl SpotifyApi {
    pub fn new(token: StoredToken) -> Self {
        let http = Client::builder()
            .user_agent(USER_AGENT)
            .timeout(Duration::from_secs(15))
            .build()
            .unwrap_or_else(|_| Client::new());
        Self {
            http,
            token: Arc::new(RwLock::new(token)),
            rate_limited_until: Arc::new(RwLock::new(None)),
        }
    }

    async fn check_rate_limit(&self) -> Result<()> {
        let until = *self.rate_limited_until.read().await;
        if let Some(deadline) = until {
            let now = Instant::now();
            if now < deadline {
                let remaining = (deadline - now).as_secs().max(1);
                return Err(anyhow!(
                    "Spotify Web API rate-limited (429); cooling down for {remaining}s"
                ));
            }
        }
        Ok(())
    }

    async fn record_rate_limit(&self, retry_after_secs: u64) {
        let wait = retry_after_secs.clamp(5, 300);
        *self.rate_limited_until.write().await = Some(Instant::now() + Duration::from_secs(wait));
    }

    pub async fn access_token(&self) -> Result<String> {
        {
            let guard = self.token.read().await;
            if !guard.is_expired() {
                return Ok(guard.access_token.clone());
            }
        }
        let mut guard = self.token.write().await;
        if !guard.is_expired() {
            return Ok(guard.access_token.clone());
        }
        let refreshed = refresh_stored_token(&guard).await?;
        let access = refreshed.access_token.clone();
        *guard = refreshed;
        Ok(access)
    }

    async fn get_json<T: for<'de> Deserialize<'de>>(&self, path_and_query: &str) -> Result<T> {
        self.check_rate_limit().await?;
        let token = self.access_token().await?;
        let url = format!("{API_BASE}{path_and_query}");

        for attempt in 0..=1 {
            let resp = self
                .http
                .get(&url)
                .bearer_auth(&token)
                .send()
                .await
                .with_context(|| format!("Spotify API GET failed: {path_and_query}"))?;

            if resp.status().is_success() {
                return resp.json::<T>().await.with_context(|| {
                    format!("Failed to decode Spotify API response: {path_and_query}")
                });
            }

            let status = resp.status();
            if status == StatusCode::TOO_MANY_REQUESTS {
                let retry_after = resp
                    .headers()
                    .get(reqwest::header::RETRY_AFTER)
                    .and_then(|v| v.to_str().ok())
                    .and_then(|s| s.parse::<u64>().ok())
                    .unwrap_or(30);

                if attempt == 0 && retry_after <= 3 {
                    tokio::time::sleep(Duration::from_secs(retry_after.max(1))).await;
                    continue;
                }

                self.record_rate_limit(retry_after).await;
                return Err(anyhow!(
                    "Spotify Web API rate-limited (429, Retry-After {retry_after}s)"
                ));
            }

            let body = resp.text().await.unwrap_or_default();
            return Err(anyhow!("Spotify API {path_and_query} error ({status}): {body}"));
        }

        unreachable!()
    }

    pub async fn current_user_name(&self) -> Result<String> {
        let me: UserProfile = self.get_json("/me").await?;
        Ok(me
            .display_name
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(me.id))
    }

    pub async fn current_user_id(&self) -> Result<String> {
        let me: UserProfile = self.get_json("/me").await?;
        Ok(me.id)
    }

    /// Creates a new private playlist owned by the current user.
    pub async fn create_playlist(&self, name: &str) -> Result<Playlist> {
        self.check_rate_limit().await?;
        let user_id = self.current_user_id().await?;
        let token = self.access_token().await?;
        let url = format!("{API_BASE}/users/{user_id}/playlists");
        let payload = serde_json::json!({
            "name": name,
            "public": false,
            "description": "Created from rustify"
        });
        let resp = self
            .http
            .post(&url)
            .bearer_auth(&token)
            .json(&payload)
            .send()
            .await
            .context("Failed to create Spotify playlist")?;
        let status = resp.status();
        if status == StatusCode::TOO_MANY_REQUESTS {
            let retry_after = resp
                .headers()
                .get(reqwest::header::RETRY_AFTER)
                .and_then(|v| v.to_str().ok())
                .and_then(|s| s.parse::<u64>().ok())
                .unwrap_or(30);
            self.record_rate_limit(retry_after).await;
            return Err(anyhow!(
                "Spotify Web API rate-limited (429, Retry-After {retry_after}s)"
            ));
        }
        if status == StatusCode::FORBIDDEN {
            return Err(anyhow!(
                "Missing playlist-modify permission — run `rustify --logout` once to re-authorize"
            ));
        }
        if !status.is_success() {
            let body = resp.text().await.unwrap_or_default();
            return Err(anyhow!("Failed to create playlist ({status}): {body}"));
        }
        let created: ApiPlaylist = resp.json().await?;
        Ok(Playlist {
            id: created.id,
            name: created.name,
            owner: created
                .owner
                .and_then(|o| o.display_name.or(Some(o.id)))
                .unwrap_or_else(|| "You".to_string()),
            total_tracks: created.tracks.map(|t| t.total).unwrap_or(0),
            cover_url: pick_cover(&created.images),
        })
    }

    /// Adds a track URI (`spotify:track:...`) to a Spotify playlist.
    pub async fn add_track_to_playlist(&self, playlist_id: &str, track_uri: &str) -> Result<()> {
        self.check_rate_limit().await?;
        let token = self.access_token().await?;
        let url = format!("{API_BASE}/playlists/{playlist_id}/tracks");
        let payload = serde_json::json!({ "uris": [track_uri] });
        let resp = self
            .http
            .post(&url)
            .bearer_auth(&token)
            .json(&payload)
            .send()
            .await
            .context("Failed to add track to playlist")?;
        let status = resp.status();
        if status == StatusCode::TOO_MANY_REQUESTS {
            let retry_after = resp
                .headers()
                .get(reqwest::header::RETRY_AFTER)
                .and_then(|v| v.to_str().ok())
                .and_then(|s| s.parse::<u64>().ok())
                .unwrap_or(30);
            self.record_rate_limit(retry_after).await;
            return Err(anyhow!(
                "Spotify Web API rate-limited (429, Retry-After {retry_after}s)"
            ));
        }
        if status == StatusCode::FORBIDDEN {
            return Err(anyhow!(
                "Missing playlist-modify permission — run `rustify --logout` once to re-authorize"
            ));
        }
        if !status.is_success() {
            let body = resp.text().await.unwrap_or_default();
            return Err(anyhow!("Failed to add track to playlist ({status}): {body}"));
        }
        Ok(())
    }

    /// Removes a track URI (`spotify:track:...`) from a Spotify playlist.
    pub async fn remove_track_from_playlist(
        &self,
        playlist_id: &str,
        track_uri: &str,
    ) -> Result<()> {
        self.check_rate_limit().await?;
        let token = self.access_token().await?;
        let url = format!("{API_BASE}/playlists/{playlist_id}/tracks");
        let payload = serde_json::json!({ "tracks": [{ "uri": track_uri }] });
        let resp = self
            .http
            .delete(&url)
            .bearer_auth(&token)
            .json(&payload)
            .send()
            .await
            .context("Failed to remove track from playlist")?;
        let status = resp.status();
        if status == StatusCode::TOO_MANY_REQUESTS {
            let retry_after = resp
                .headers()
                .get(reqwest::header::RETRY_AFTER)
                .and_then(|v| v.to_str().ok())
                .and_then(|s| s.parse::<u64>().ok())
                .unwrap_or(30);
            self.record_rate_limit(retry_after).await;
            return Err(anyhow!(
                "Spotify Web API rate-limited (429, Retry-After {retry_after}s)"
            ));
        }
        if status == StatusCode::FORBIDDEN {
            return Err(anyhow!(
                "Missing playlist-modify permission — run `rustify --logout` once to re-authorize"
            ));
        }
        if !status.is_success() {
            let body = resp.text().await.unwrap_or_default();
            return Err(anyhow!(
                "Failed to remove track from playlist ({status}): {body}"
            ));
        }
        Ok(())
    }

    /// Fetches user's music playlists.
    pub async fn user_playlists(&self) -> Result<Vec<Playlist>> {
        let page: Paging<ApiPlaylist> = self.get_json("/me/playlists?limit=50").await?;
        Ok(page
            .items
            .into_iter()
            .flatten()
            .map(|p| Playlist {
                id: p.id,
                name: p.name,
                owner: p
                    .owner
                    .and_then(|o| o.display_name.or(Some(o.id)))
                    .unwrap_or_else(|| "Spotify".to_string()),
                total_tracks: p.tracks.map(|t| t.total).unwrap_or(0),
                cover_url: pick_cover(&p.images),
            })
            .collect())
    }

    /// Fetches user's Liked Songs (tracks only).
    pub async fn liked_songs(&self) -> Result<Vec<Track>> {
        let page: Paging<SavedTrackItem> = self.get_json("/me/tracks?limit=50").await?;
        Ok(page
            .items
            .into_iter()
            .flatten()
            .filter_map(|item| item.track.and_then(|t| t.into_music_track(true)))
            .collect())
    }

    /// Fetches recently played music tracks (deduplicated by track ID).
    pub async fn recently_played(&self) -> Result<Vec<Track>> {
        let page: RecentlyPlayedResponse =
            self.get_json("/me/player/recently-played?limit=40").await?;
        let mut seen = std::collections::HashSet::new();
        let mut tracks = Vec::new();
        for item in page.items {
            if let Some(track) = item.track.and_then(|t| t.into_music_track(false))
                && seen.insert(track.id.clone())
            {
                tracks.push(track);
            }
        }
        Ok(tracks)
    }

    /// Fetches user's top music tracks.
    pub async fn top_tracks(&self) -> Result<Vec<Track>> {
        let page: Paging<ApiTrack> = self
            .get_json("/me/top/tracks?limit=40&time_range=short_term")
            .await?;
        Ok(page
            .items
            .into_iter()
            .flatten()
            .filter_map(|t| t.into_music_track(false))
            .collect())
    }

    /// Fetches tracks inside a playlist, strictly filtering to music tracks (`type == "track"`).
    pub async fn playlist_tracks(&self, playlist_id: &str) -> Result<Vec<Track>> {
        let path = format!(
            "/playlists/{playlist_id}/tracks?limit=100&additional_types=track"
        );
        let page: Paging<PlaylistTrackItem> = self.get_json(&path).await?;
        Ok(page
            .items
            .into_iter()
            .flatten()
            .filter_map(|item| item.track.and_then(|t| t.into_music_track(false)))
            .collect())
    }

    /// Music-only search (`type=track` — excludes podcasts, episodes, audiobooks, and video).
    pub async fn search_tracks(&self, query: &str) -> Result<Vec<Track>> {
        let encoded: String = url::form_urlencoded::byte_serialize(query.as_bytes()).collect();
        let path = format!("/search?q={encoded}&type=track&limit=35");
        let resp: SearchResponse = self.get_json(&path).await?;
        Ok(resp
            .tracks
            .map(|p| {
                p.items
                    .into_iter()
                    .flatten()
                    .filter_map(|t| t.into_music_track(false))
                    .collect()
            })
            .unwrap_or_default())
    }

    /// Save or remove a track from Liked Songs.
    pub async fn set_track_liked(&self, track_id: &str, liked: bool) -> Result<()> {
        self.check_rate_limit().await?;
        let token = self.access_token().await?;
        let url = format!("{API_BASE}/me/tracks?ids={track_id}");
        let req = if liked {
            self.http.put(&url)
        } else {
            self.http.delete(&url)
        };
        let resp = req
            .bearer_auth(&token)
            .header(reqwest::header::CONTENT_LENGTH, 0)
            .send()
            .await?;
        if resp.status() == StatusCode::TOO_MANY_REQUESTS {
            let retry_after = resp
                .headers()
                .get(reqwest::header::RETRY_AFTER)
                .and_then(|v| v.to_str().ok())
                .and_then(|s| s.parse::<u64>().ok())
                .unwrap_or(30);
            self.record_rate_limit(retry_after).await;
            return Err(anyhow!(
                "Spotify Web API rate-limited (429, Retry-After {retry_after}s)"
            ));
        }
        if !resp.status().is_success() {
            let status = resp.status();
            let body = resp.text().await.unwrap_or_default();
            return Err(anyhow!("Failed to update liked state ({status}): {body}"));
        }
        Ok(())
    }

    /// Downloads raw image bytes for album cover artwork.
    pub async fn fetch_image_bytes(&self, image_url: &str) -> Result<Vec<u8>> {
        let resp = self
            .http
            .get(image_url)
            .send()
            .await
            .with_context(|| format!("Failed to fetch cover art {image_url}"))?;
        if !resp.status().is_success() {
            return Err(anyhow!("Cover art HTTP {}", resp.status()));
        }
        Ok(resp.bytes().await?.to_vec())
    }
}

fn pick_cover(images: &[ApiImage]) -> Option<String> {
    // Prefer medium-to-high square cover (around 300-640px) for fast & crisp Kitty/Ghostty display.
    images
        .iter()
        .find(|img| img.width.unwrap_or(0) >= 300 && img.width.unwrap_or(9999) <= 640)
        .or_else(|| images.first())
        .map(|img| img.url.clone())
}

#[derive(Debug, Deserialize)]
struct UserProfile {
    id: String,
    display_name: Option<String>,
}

#[derive(Debug, Deserialize)]
struct Paging<T> {
    items: Vec<Option<T>>,
}

#[derive(Debug, Deserialize)]
struct ApiImage {
    url: String,
    width: Option<u32>,
}

#[derive(Debug, Deserialize)]
struct ApiOwner {
    id: String,
    display_name: Option<String>,
}

#[derive(Debug, Deserialize)]
struct ApiTrackCount {
    total: u32,
}

#[derive(Debug, Deserialize)]
struct ApiPlaylist {
    id: String,
    name: String,
    owner: Option<ApiOwner>,
    tracks: Option<ApiTrackCount>,
    #[serde(default)]
    images: Vec<ApiImage>,
}

#[derive(Debug, Deserialize)]
struct SavedTrackItem {
    track: Option<ApiTrack>,
}

#[derive(Debug, Deserialize)]
struct PlaylistTrackItem {
    track: Option<ApiTrack>,
}

#[derive(Debug, Deserialize)]
struct RecentlyPlayedResponse {
    items: Vec<RecentlyPlayedItem>,
}

#[derive(Debug, Deserialize)]
struct RecentlyPlayedItem {
    track: Option<ApiTrack>,
}

#[derive(Debug, Deserialize)]
struct SearchResponse {
    tracks: Option<Paging<ApiTrack>>,
}

#[derive(Debug, Deserialize)]
struct ApiArtist {
    name: String,
}

#[derive(Debug, Deserialize)]
struct ApiAlbum {
    name: String,
    #[serde(default)]
    images: Vec<ApiImage>,
}

#[derive(Debug, Deserialize)]
struct ApiTrack {
    id: Option<String>,
    uri: Option<String>,
    name: String,
    #[serde(rename = "type")]
    item_type: Option<String>,
    #[serde(default)]
    is_local: bool,
    #[serde(default)]
    duration_ms: u32,
    #[serde(default)]
    explicit: bool,
    #[serde(default)]
    artists: Vec<ApiArtist>,
    album: Option<ApiAlbum>,
}

impl ApiTrack {
    /// Converts API track into our music-only `Track`, rejecting episodes/podcasts/audiobooks/local files.
    fn into_music_track(self, liked: bool) -> Option<Track> {
        if self.is_local {
            return None;
        }
        if let Some(kind) = self.item_type.as_deref()
            && kind != "track"
        {
            return None;
        }
        let id = self.id?;
        let uri = self
            .uri
            .unwrap_or_else(|| format!("spotify:track:{id}"));
        if !uri.starts_with("spotify:track:") {
            return None;
        }
        let artist = if self.artists.is_empty() {
            "Unknown Artist".to_string()
        } else {
            self.artists
                .into_iter()
                .map(|a| a.name)
                .collect::<Vec<_>>()
                .join(", ")
        };
        let (album, cover_url) = match self.album {
            Some(alb) => (alb.name, pick_cover(&alb.images)),
            None => ("Single".to_string(), None),
        };
        Some(Track {
            id,
            uri,
            title: self.name,
            artist,
            album,
            duration_ms: self.duration_ms,
            cover_url,
            liked,
            explicit: self.explicit,
            demo_art_seed: None,
        })
    }
}
