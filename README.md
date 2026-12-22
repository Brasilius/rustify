# rustify

Minimal terminal Spotify **music** player built in Rust with `ratatui` and `librespot`, designed for **Kitty** and **Ghostty** with native terminal album art, zero-API-key OAuth browser login, and a clean Bento Box layout.

## Features (Beta)
- **Zero-API-key Spotify OAuth2 PKCE Login** (same browser-link flow as `ncspot`—opens Spotify in your browser, catches the loopback callback on `127.0.0.1`, caches & auto-refreshes tokens locally).
- **Animated Splash Screen** on launch with dynamic equalizer waves and `RUSTIFY` wordmark (any key skips immediately).
- **Minimal Bento Box UI + Right-Side Album Cover Art**:
  - **Left Bento Grid**: Library & Playlists (`Liked Songs`, `Recently Played`, `Top Tracks`, `Search Music`, and your playlists), Now Playing card (progress, volume, shuffle/repeat, audio quality pill), and Track list.
  - **Right Cover Window**: Native **Kitty Graphics Protocol** rendering (supported by both Kitty and Ghostty) with an automatic **TrueColor half-block** fallback for other terminals.
- **Music-Only**: Intentionally omits podcasts, audiobooks, episodes, and video.
- **Audio Quality Hotkey**: Press `Shift+Q` (or `F2`) to cycle `Lossless` → `High (320k)` → `Medium (160k)` → `Low (96k)` live. *(Note: `librespot` currently caps Connect streams at 320 kbps Ogg Vorbis because Spotify restricts FLAC streams with proprietary DRM; `Lossless` requests the highest available stream.)*
- **Clean Shutdown**: `q` or `Ctrl+C` restores the terminal, clears Kitty graphics, cancels all async tasks, and kills/reaps the audio subprocess (`pw-cat` / `paplay` / `aplay`).

## Quick Start

```bash
# Build & run
cargo run

# Preview the UI immediately without logging in
cargo run -- --demo

# Clear cached Spotify credentials and log in fresh
cargo run -- --logout
```

## Keybindings

| Key | Action |
|---|---|
| *Any key* (on Splash) | Skip splash screen |
| `Tab` | Switch focus between Library and Tracks |
| `↑` / `↓` or `k` / `j` | Navigate items |
| `Enter` | Open playlist / Play selected track |
| `Space` | Play / Pause |
| `n` / `p` | Next / Previous track |
| `←` / `→` | Seek -10s / +10s |
| `+` / `-` | Volume up / down |
| `Shift+Q` or `F2` | Cycle audio quality (`Lossless` / `High` / `Medium` / `Low`) |
| `/` | Search music tracks |
| `l` | Like / Unlike track |
| `s` / `r` | Toggle Shuffle / Cycle Repeat |
| `g` | Toggle Kitty/Ghostty graphics vs. Half-Block fallback |
| `q` or `Ctrl+C` | Quit and terminate all background processes |
