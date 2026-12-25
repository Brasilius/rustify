use anyhow::{Context, Result, anyhow};
use futures_util::stream::{self, StreamExt};
use librespot_core::file_id::FileId;
use librespot_core::session::Session;
use librespot_core::spotify_id::SpotifyId;
use librespot_core::spotify_uri::SpotifyUri;
use librespot_metadata::{Metadata, Playlist as MetaPlaylist, Track as MetaTrack};
use librespot_protocol::playlist4_external::SelectedListContent as SelectedListContentProto;
use protobuf::Message;

use crate::model::{Playlist, Track};

const MAX_HYDRATED_TRACKS: usize = 50;
const METADATA_CONCURRENCY: usize = 4;

/// Native Spotify `spclient` + `librespot-metadata` library client.
/// Bypasses `api.spotify.com` public Web API rate limits (`429 Too Many Requests`).
pub struct SpClientLibrary;

impl SpClientLibrary {
    /// Fetches the logged-in user's playlists from Spotify's native rootlist in a single request.
    pub async fn user_playlists(session: &Session) -> Result<Vec<Playlist>> {
        let raw = session
            .spclient()
            .get_rootlist(0, Some(60))
            .await
            .map_err(|e| anyhow!("spclient rootlist error: {e}"))?;

        let proto = SelectedListContentProto::parse_from_bytes(&raw)
            .context("Failed to parse Spotify rootlist protobuf")?;

        let mut playlists = Vec::new();
        for (idx, item) in proto.contents.items.iter().enumerate() {
            let Ok(parsed_uri) = SpotifyUri::from_uri(item.uri()) else {
                continue;
            };
            let SpotifyUri::Playlist { id, user } = parsed_uri else {
                continue;
            };
            let Ok(base62_id) = id.to_base62() else {
                continue;
            };

            let meta = proto.contents.meta_items.get(idx);
            let name = meta
                .map(|m| m.attributes.name().trim().to_string())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| format!("Playlist {}", idx + 1));
            let owner = meta
                .map(|m| m.owner_username().to_string())
                .filter(|s| !s.is_empty())
                .or(user)
                .unwrap_or_else(|| session.username());
            let total_tracks = meta.map(|m| m.length().max(0) as u32).unwrap_or(0);

            playlists.push(Playlist {
                id: base62_id,
                name,
                owner,
                total_tracks,
                cover_url: None,
            });
        }

        Ok(playlists)
    }

    /// Fetches the user's Liked Songs via `spotify:user:<username>:collection` context.
    pub async fn liked_songs(session: &Session) -> Result<Vec<Track>> {
        let username = session.username();
        let ctx_uri = format!("spotify:user:{username}:collection");
        let uris = context_track_uris(session, &ctx_uri, MAX_HYDRATED_TRACKS).await?;
        Ok(hydrate_tracks(session, uris, true).await)
    }

    /// Fetches music-only tracks for a playlist via native `librespot-metadata`.
    pub async fn playlist_tracks(session: &Session, playlist_id: &str) -> Result<Vec<Track>> {
        let id = SpotifyId::from_base62(playlist_id)
            .map_err(|e| anyhow!("Invalid playlist id `{playlist_id}`: {e}"))?;
        let uri = SpotifyUri::Playlist { user: None, id };
        let playlist = MetaPlaylist::get(session, &uri)
            .await
            .map_err(|e| anyhow!("Failed to load playlist metadata: {e}"))?;

        let uris: Vec<SpotifyUri> = playlist
            .tracks()
            .filter(|u| matches!(u, SpotifyUri::Track { .. }))
            .take(MAX_HYDRATED_TRACKS)
            .cloned()
            .collect();

        Ok(hydrate_tracks(session, uris, false).await)
    }

    /// Music-only search via native `spotify:search:<query>` context.
    pub async fn search_tracks(session: &Session, query: &str) -> Result<Vec<Track>> {
        let cleaned = query
            .split_whitespace()
            .collect::<Vec<_>>()
            .join("+");
        let encoded: String = url::form_urlencoded::byte_serialize(cleaned.as_bytes()).collect();
        let ctx_uri = format!("spotify:search:{encoded}");
        let uris = context_track_uris(session, &ctx_uri, 30).await?;
        Ok(hydrate_tracks(session, uris, false).await)
    }

    /// Downloads album artwork directly via `spclient.get_image` (for `spfile:<hex>` references).
    pub async fn fetch_spfile_image(session: &Session, spfile_ref: &str) -> Result<Vec<u8>> {
        let hex = spfile_ref
            .strip_prefix("spfile:")
            .ok_or_else(|| anyhow!("Not an spfile image reference"))?;
        let raw_bytes = decode_hex(hex).ok_or_else(|| anyhow!("Invalid cover FileId `{hex}`"))?;
        let file_id = FileId::from_raw(&raw_bytes);
        let bytes = session
            .spclient()
            .get_image(&file_id)
            .await
            .map_err(|e| anyhow!("spclient get_image failed: {e}"))?;
        Ok(bytes.to_vec())
    }
}

fn decode_hex(hex: &str) -> Option<Vec<u8>> {
    if !hex.len().is_multiple_of(2) {
        return None;
    }
    let mut out = Vec::with_capacity(hex.len() / 2);
    let bytes = hex.as_bytes();
    for pair in bytes.as_chunks::<2>().0 {
        let hi = hex_nibble(pair[0])?;
        let lo = hex_nibble(pair[1])?;
        out.push((hi << 4) | lo);
    }
    Some(out)
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

async fn context_track_uris(
    session: &Session,
    context_uri: &str,
    limit: usize,
) -> Result<Vec<SpotifyUri>> {
    let ctx = session
        .spclient()
        .get_context(context_uri)
        .await
        .map_err(|e| anyhow!("spclient context error for `{context_uri}`: {e}"))?;

    let mut uris = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for page in &ctx.pages {
        for item in &page.tracks {
            let raw_uri = item.uri();
            if !raw_uri.starts_with("spotify:track:") {
                continue;
            }
            if let Ok(parsed) = SpotifyUri::from_uri(raw_uri)
                && matches!(parsed, SpotifyUri::Track { .. })
                && seen.insert(raw_uri.to_string())
            {
                uris.push(parsed);
                if uris.len() >= limit {
                    return Ok(uris);
                }
            }
        }
    }
    Ok(uris)
}

async fn hydrate_tracks(
    session: &Session,
    uris: Vec<SpotifyUri>,
    mark_liked: bool,
) -> Vec<Track> {
    stream::iter(uris.into_iter().enumerate())
        .map(|(idx, uri)| async move {
            let meta = MetaTrack::get(session, &uri).await.ok()?;
            let track = meta_to_track(meta, mark_liked)?;
            Some((idx, track))
        })
        .buffer_unordered(METADATA_CONCURRENCY)
        .collect::<Vec<_>>()
        .await
        .into_iter()
        .flatten()
        .fold(Vec::new(), |mut acc, pair| {
            acc.push(pair);
            acc
        })
        .into_iter()
        .collect::<Vec<_>>()
        .tap_sort_by_key(|(idx, _)| *idx)
        .into_iter()
        .map(|(_, t)| t)
        .collect()
}

trait TapSort<T> {
    fn tap_sort_by_key<K: Ord, F: FnMut(&T) -> K>(self, f: F) -> Self;
}

impl<T> TapSort<T> for Vec<T> {
    fn tap_sort_by_key<K: Ord, F: FnMut(&T) -> K>(mut self, f: F) -> Self {
        self.sort_by_key(f);
        self
    }
}

fn meta_to_track(meta: MetaTrack, liked: bool) -> Option<Track> {
    let uri = meta.id.to_uri().ok()?;
    let id = match &meta.id {
        SpotifyUri::Track { id } => id.to_base62().ok()?,
        _ => return None,
    };

    let artist = if !meta.artists.is_empty() {
        meta.artists
            .iter()
            .map(|a| a.name.as_str())
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(", ")
    } else if !meta.artists_with_role.is_empty() {
        meta.artists_with_role
            .iter()
            .map(|a| a.name.as_str())
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(", ")
    } else {
        "Unknown Artist".to_string()
    };

    let album = if meta.album.name.is_empty() {
        "Single".to_string()
    } else {
        meta.album.name.clone()
    };

    // Pick a crisp 300-640px cover image FileId from the album metadata.
    let cover_images = if !meta.album.cover_group.is_empty() {
        &meta.album.cover_group
    } else {
        &meta.album.covers
    };
    let cover_url = cover_images
        .iter()
        .find(|img| img.width >= 300 && img.width <= 640)
        .or_else(|| cover_images.first())
        .and_then(|img| img.id.to_base16().ok())
        .map(|hex| format!("spfile:{hex}"));

    Some(Track {
        id,
        uri,
        title: meta.name,
        artist,
        album,
        duration_ms: meta.duration.max(0) as u32,
        cover_url,
        liked,
        explicit: meta.is_explicit,
        demo_art_seed: None,
    })
}
