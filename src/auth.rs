use std::fs;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, anyhow};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use rand::RngCore;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;
use url::Url;

use crate::config::AppConfig;

const SPOTIFY_AUTH_URL: &str = "https://accounts.spotify.com/authorize";
const SPOTIFY_TOKEN_URL: &str = "https://accounts.spotify.com/api/token";
const USER_AGENT: &str = concat!("rustify/", env!("CARGO_PKG_VERSION"));

/// Music-only scopes (streaming for native librespot + music library/playlists).
pub const SPOTIFY_SCOPES: &[&str] = &[
    "streaming",
    "user-library-read",
    "user-library-modify",
    "playlist-read-private",
    "playlist-read-collaborative",
    "playlist-modify-public",
    "playlist-modify-private",
    "user-read-recently-played",
    "user-top-read",
];

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StoredToken {
    pub access_token: String,
    pub refresh_token: String,
    pub expires_at_unix: u64,
    pub client_id: String,
}

impl StoredToken {
    pub fn is_expired(&self) -> bool {
        let now = unix_now();
        // Refresh 90 seconds early to avoid mid-request expiry.
        now + 90 >= self.expires_at_unix
    }

    pub fn load() -> Option<Self> {
        let path = AppConfig::token_path().ok()?;
        let data = fs::read_to_string(path).ok()?;
        serde_json::from_str(&data).ok()
    }

    pub fn save(&self) -> Result<()> {
        let path = AppConfig::token_path()?;
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let json = serde_json::to_string_pretty(self)?;
        fs::write(&path, json)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&path, fs::Permissions::from_mode(0o600));
        }
        Ok(())
    }

    pub fn clear() -> Result<()> {
        if let Ok(path) = AppConfig::token_path()
            && path.exists()
        {
            fs::remove_file(path)?;
        }
        if let Ok(librespot_dir) = AppConfig::librespot_cache_dir() {
            let creds = librespot_dir.join("credentials.json");
            if creds.exists() {
                let _ = fs::remove_file(creds);
            }
        }
        Ok(())
    }
}

/// Returns true if librespot already cached reusable Spotify credentials on disk.
pub fn has_cached_librespot_credentials() -> bool {
    AppConfig::librespot_cache_dir()
        .map(|d| d.join("credentials.json").is_file())
        .unwrap_or(false)
}

#[derive(Debug, Deserialize)]
struct SpotifyTokenResponse {
    access_token: String,
    refresh_token: Option<String>,
    expires_in: Option<u64>,
}

/// Active PKCE OAuth2 browser session, cancellable cleanly on `q` or `Ctrl-C`.
pub struct PendingBrowserAuth {
    pub auth_url: String,
    listener: TcpListener,
    redirect_uri: String,
    client_id: String,
    pkce_verifier: String,
    expected_state: String,
}

impl PendingBrowserAuth {
    /// Bind an ephemeral loopback port (`127.0.0.1:<port>/login`) and generate the Spotify PKCE URL.
    pub async fn start(client_id: String) -> Result<Self> {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .context("Failed to bind local OAuth callback listener on 127.0.0.1")?;
        let port = listener.local_addr()?.port();
        let redirect_uri = format!("http://127.0.0.1:{port}/login");

        let pkce_verifier = random_urlsafe(64);
        let challenge_hash = Sha256::digest(pkce_verifier.as_bytes());
        let pkce_challenge = URL_SAFE_NO_PAD.encode(challenge_hash);
        let expected_state = random_urlsafe(24);

        let mut url = Url::parse(SPOTIFY_AUTH_URL)?;
        url.query_pairs_mut()
            .append_pair("response_type", "code")
            .append_pair("client_id", &client_id)
            .append_pair("scope", &SPOTIFY_SCOPES.join(" "))
            .append_pair("redirect_uri", &redirect_uri)
            .append_pair("code_challenge_method", "S256")
            .append_pair("code_challenge", &pkce_challenge)
            .append_pair("state", &expected_state);

        Ok(Self {
            auth_url: url.to_string(),
            listener,
            redirect_uri,
            client_id,
            pkce_verifier,
            expected_state,
        })
    }

    pub fn open_browser(&self) {
        open::that_in_background(&self.auth_url);
    }

    /// Wait for the browser `/login` callback (ignoring speculative preconnects or `/favicon.ico`),
    /// then exchange the authorization code for tokens.
    pub async fn finish(self, cancel: CancellationToken) -> Result<StoredToken> {
        let code = loop {
            let (mut stream, _) = tokio::select! {
                _ = cancel.cancelled() => {
                    return Err(anyhow!("Login cancelled"));
                }
                accepted = self.listener.accept() => {
                    accepted.context("Failed to accept OAuth browser callback")?
                }
            };

            let mut reader = BufReader::new(&mut stream);
            let mut request_line = String::new();
            let bytes = match reader.read_line(&mut request_line).await {
                Ok(n) => n,
                Err(_) => continue,
            };
            // Browsers frequently open empty speculative preconnect sockets; ignore them.
            if bytes == 0 || request_line.trim().is_empty() {
                continue;
            }

            let Some(target) = request_line.split_whitespace().nth(1) else {
                continue;
            };

            let Ok(full_url) = Url::parse(&format!("http://127.0.0.1{target}")) else {
                continue;
            };

            // Ignore favicon or unrelated browser probes without aborting login.
            if full_url.path() != "/login" {
                let _ = stream
                    .write_all(b"HTTP/1.1 204 No Content\r\nConnection: close\r\n\r\n")
                    .await;
                continue;
            }

            let mut code: Option<String> = None;
            let mut state: Option<String> = None;
            let mut error_param: Option<String> = None;
            for (k, v) in full_url.query_pairs() {
                match k.as_ref() {
                    "code" => code = Some(v.into_owned()),
                    "state" => state = Some(v.into_owned()),
                    "error" => error_param = Some(v.into_owned()),
                    _ => {}
                }
            }

            if let Some(err) = error_param {
                let _ = write_callback_html(
                    &mut stream,
                    "400 Bad Request",
                    "Spotify Authorization Declined",
                    &format!(
                        "Spotify returned: {err}. You can close this tab and return to rustify."
                    ),
                )
                .await;
                return Err(anyhow!("Spotify authorization declined: {err}"));
            }

            if state.as_deref() != Some(self.expected_state.as_str()) {
                let _ = write_callback_html(
                    &mut stream,
                    "400 Bad Request",
                    "State Mismatch",
                    "OAuth state check failed. Please retry login from rustify.",
                )
                .await;
                return Err(anyhow!("OAuth state mismatch"));
            }

            let Some(auth_code) = code else {
                continue;
            };

            let _ = write_callback_html(
                &mut stream,
                "200 OK",
                "Rustify Authorized",
                "You're logged in to Spotify! You can close this browser tab and return to your terminal.",
            )
            .await;

            break auth_code;
        };

        let token = exchange_code(
            &self.client_id,
            &code,
            &self.redirect_uri,
            &self.pkce_verifier,
        )
        .await?;
        token.save()?;
        Ok(token)
    }
}

fn build_auth_http_client() -> Result<reqwest::Client> {
    reqwest::Client::builder()
        .user_agent(USER_AGENT)
        .timeout(Duration::from_secs(20))
        .build()
        .context("Failed to create OAuth HTTP client")
}

async fn exchange_code(
    client_id: &str,
    code: &str,
    redirect_uri: &str,
    code_verifier: &str,
) -> Result<StoredToken> {
    let http = build_auth_http_client()?;
    let params = [
        ("grant_type", "authorization_code"),
        ("code", code),
        ("redirect_uri", redirect_uri),
        ("client_id", client_id),
        ("code_verifier", code_verifier),
    ];

    let resp = post_token_with_retry(&http, &params, "token exchange").await?;
    let payload: SpotifyTokenResponse = resp.json().await?;
    let expires_in = payload.expires_in.unwrap_or(3600);
    Ok(StoredToken {
        access_token: payload.access_token,
        refresh_token: payload.refresh_token.unwrap_or_default(),
        expires_at_unix: unix_now() + expires_in,
        client_id: client_id.to_string(),
    })
}

pub async fn refresh_stored_token(existing: &StoredToken) -> Result<StoredToken> {
    if existing.refresh_token.is_empty() {
        return Err(anyhow!("No refresh token available; please log in again"));
    }

    let http = build_auth_http_client()?;
    let params = [
        ("grant_type", "refresh_token"),
        ("refresh_token", existing.refresh_token.as_str()),
        ("client_id", existing.client_id.as_str()),
    ];

    let resp = post_token_with_retry(&http, &params, "token refresh").await?;
    let payload: SpotifyTokenResponse = resp.json().await?;
    let expires_in = payload.expires_in.unwrap_or(3600);
    let updated = StoredToken {
        access_token: payload.access_token,
        refresh_token: payload
            .refresh_token
            .filter(|r| !r.is_empty())
            .unwrap_or_else(|| existing.refresh_token.clone()),
        expires_at_unix: unix_now() + expires_in,
        client_id: existing.client_id.clone(),
    };
    updated.save()?;
    Ok(updated)
}

/// Posts to `accounts.spotify.com/api/token`, respecting `Retry-After` once if short (<= 5s)
/// without spamming retries that would re-arm Spotify's 429 window.
async fn post_token_with_retry(
    http: &reqwest::Client,
    params: &[(&str, &str)],
    label: &str,
) -> Result<reqwest::Response> {
    for attempt in 0..=1 {
        let resp = http
            .post(SPOTIFY_TOKEN_URL)
            .form(params)
            .send()
            .await
            .context("Failed to contact Spotify token endpoint")?;

        if resp.status().is_success() {
            return Ok(resp);
        }

        let status = resp.status();
        let retry_after = resp
            .headers()
            .get(reqwest::header::RETRY_AFTER)
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.parse::<u64>().ok());

        if status == reqwest::StatusCode::TOO_MANY_REQUESTS {
            if attempt == 0
                && let Some(secs) = retry_after
                && secs <= 5
            {
                tokio::time::sleep(Duration::from_secs(secs.max(1))).await;
                continue;
            }
            let wait_hint = retry_after
                .map(|s| format!(" (Retry-After: {s}s)"))
                .unwrap_or_default();
            return Err(anyhow!(
                "Spotify {label} rate-limited with 429{wait_hint}. Wait briefly or set RUSTIFY_CLIENT_ID to your own Spotify app."
            ));
        }

        let body = resp.text().await.unwrap_or_default();
        return Err(anyhow!("Spotify {label} failed ({status}): {body}"));
    }

    unreachable!()
}

/// Returns a valid (refreshed if needed) token from local cache, if present.
pub async fn try_load_valid_token() -> Option<StoredToken> {
    let token = StoredToken::load()?;
    if !token.is_expired() {
        return Some(token);
    }
    refresh_stored_token(&token).await.ok()
}

async fn write_callback_html(
    stream: &mut tokio::net::TcpStream,
    status: &str,
    title: &str,
    body_text: &str,
) -> Result<()> {
    let html = format!(
        "<!doctype html><html><head><meta charset='utf-8'><title>{title}</title>\
        <style>body{{margin:0;min-height:100vh;display:grid;place-items:center;\
        background:#0e1116;color:#e6edf3;font-family:system-ui,sans-serif;}}\
        .card{{max-width:440px;padding:32px;border-radius:16px;background:#161b22;\
        border:1px solid #30363d;text-align:center;}}\
        h1{{color:#1db954;margin-top:0;font-size:1.5rem;}}p{{color:#9ba3b0;line-height:1.5;}}</style>\
        </head><body><div class='card'><h1>{title}</h1><p>{body_text}</p></div></body></html>"
    );
    let response = format!(
        "HTTP/1.1 {status}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        html.len(),
        html
    );
    stream.write_all(response.as_bytes()).await?;
    stream.flush().await?;
    Ok(())
}

fn random_urlsafe(num_bytes: usize) -> String {
    let mut buf = vec![0u8; num_bytes];
    rand::rng().fill_bytes(&mut buf);
    URL_SAFE_NO_PAD.encode(buf)
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}
