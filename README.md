# rustify

Minimal terminal Spotify **music** player built in Rust with `ratatui` and `librespot`, designed for **Kitty** and **Ghostty** with native terminal album art, zero-API-key OAuth browser login, and a clean Bento Box layout.

## Features (Beta)
- **Zero-API-key Spotify OAuth2 PKCE Login** (same browser-link flow as `ncspot`—opens Spotify in your browser, catches the loopback callback on `127.0.0.1`, caches & auto-refreshes tokens locally).
- **Animated Splash Screen** on launch with dynamic equalizer waves and `RUSTIFY` wordmark (any key skips immediately).
- **Minimal Bento Box UI + Right-Side Album Cover Art**:
  - **Left Bento Grid**: Library & Playlists (`Liked Songs`, `Recently Played`, `Top Tracks`, `Search Music`, and your playlists), Now Playing card (progress, volume, shuffle/repeat, audio quality pill), and Track list.
  - **Right Cover Window**: Native **Kitty Graphics Protocol** rendering (supported by both Kitty and Ghostty) with an automatic **TrueColor half-block** fallback for other terminals.
- **Music-Only**: Intentionally omits podcasts, audiobooks, episodes, and video.
- **Audio Quality Hotkey**: Press `Shift+Q` (or `F2`) to cycle `High (320k)` → `Medium (160k)` → `Low (96k)` live.
- **Clean Shutdown**: `q` or `Ctrl+C` restores the terminal, clears Kitty graphics, cancels all async tasks, and kills/reaps the audio subprocess (`pw-cat` / `paplay` / `aplay`).

## Installation (Run from `PATH`)

Install `rustify` globally from this repository using Cargo:

```bash
cargo install --path . --locked
```

This builds an optimized release binary and installs it to `~/.cargo/bin/rustify`. Make sure `~/.cargo/bin` is on your `PATH` (most Rustup installs configure this automatically; otherwise add `export PATH="$HOME/.cargo/bin:$PATH"` to your shell profile such as `~/.bashrc`, `~/.zshrc`, or `~/.config/fish/config.fish`).

Once installed, launch it from any directory by simply running:

```bash
rustify
```

To rebuild after pulling new changes, re-run `cargo install --path . --locked`. To uninstall:

```bash
cargo uninstall rustify
```

## Usage

```bash
# Launch rustify (or use `cargo run` during development)
rustify

# Preview the UI immediately without logging in
rustify --demo

# Clear cached Spotify credentials and log in fresh
rustify --logout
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
| `Shift+Q` or `F2` | Cycle audio quality (`High` / `Medium` / `Low`) |
| `/` | Search music tracks |
| `;` | Open Track & Playlist Actions popup (add/remove/create playlist, queue, search artist) |
| `l` | Like / Unlike track |
| `s` / `r` | Toggle Shuffle / Cycle Repeat |
| `g` | Toggle Kitty/Ghostty graphics vs. Half-Block fallback |
| Media Keys | Play/Pause, Next, Previous, Stop, Seek, Volume/Mute (terminal + Linux MPRIS2 D-Bus) |
| `q` or `Ctrl+C` | Quit and terminate all background processes |

## Diagnostics & Logging

Rustify writes rotating diagnostic logs (including `librespot` stream/session events and panic backtraces) to `~/.cache/rustify/rustify.log` (override with `--log-file <path>` or `RUSTIFY_LOG=debug`).
