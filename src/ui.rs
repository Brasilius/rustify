use ratatui::Frame;
use ratatui::layout::{Alignment, Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders, Clear, List, ListItem, Paragraph, Wrap};

use crate::app::{App, AppScreen, FocusPane, InteractionModal, InteractionStep, LoginState};
use crate::config::AudioQuality;
use crate::cover::CoverProtocol;
use crate::model::format_ms;

const BG_BASE: Color = Color::Rgb(13, 16, 22);
const BG_CARD: Color = Color::Rgb(19, 23, 31);
const BG_ELEVATED: Color = Color::Rgb(28, 34, 46);
const BORDER_SUBTLE: Color = Color::Rgb(46, 54, 68);
const TEXT_PRIMARY: Color = Color::Rgb(236, 240, 248);
const TEXT_MUTED: Color = Color::Rgb(134, 146, 166);
const SPOTIFY_GREEN: Color = Color::Rgb(29, 185, 84);

const RUSTIFY_WORDMARK: [&str; 6] = [
    "██████╗ ██╗   ██╗███████╗████████╗██╗███████╗██╗   ██╗",
    "██╔══██╗██║   ██║██╔════╝╚══██╔══╝██║██╔════╝╚██╗ ██╔╝",
    "██████╔╝██║   ██║███████╗   ██║   ██║█████╗   ╚████╔╝ ",
    "██╔══██╗██║   ██║╚════██║   ██║   ██║██╔══╝    ╚██╔╝  ",
    "██║  ██║╚██████╔╝███████║   ██║   ██║██║        ██║   ",
    "╚═╝  ╚═╝ ╚═════╝ ╚══════╝   ╚═╝   ╚═╝╚═╝        ╚═╝   ",
];

pub fn render(f: &mut Frame, app: &mut App) {
    let area = f.area();
    // Clean dark backdrop across the entire terminal.
    f.render_widget(Block::default().style(Style::default().bg(BG_BASE)), area);

    match app.screen {
        AppScreen::Splash => {
            app.cover_inner_rect = Rect::default();
            render_splash(f, app, area);
        }
        AppScreen::Login => {
            app.cover_inner_rect = Rect::default();
            render_login(f, app, area);
        }
        AppScreen::Main => {
            render_main_bento(f, app, area);
            if let Some(modal) = app.interaction_modal.clone() {
                render_interaction_modal(f, app, &modal, area);
            }
        }
    }
}

/// Animated splash screen with dynamic equalizer waves, floating pulse bars, and the RUSTIFY wordmark.
/// Any key press skips immediately.
fn render_splash(f: &mut Frame, app: &App, area: Rect) {
    let t = app.splash_started.elapsed().as_secs_f64();
    let progress = (t / app.splash_duration.as_secs_f64()).clamp(0.0, 1.0);

    let vchunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Fill(1),
            Constraint::Length(3), // Top animated wave
            Constraint::Length(1),
            Constraint::Length(6), // Wordmark
            Constraint::Length(1),
            Constraint::Length(3), // Bottom equalizer bars
            Constraint::Length(2), // Tagline
            Constraint::Length(1), // Skip hint
            Constraint::Fill(1),
        ])
        .split(area);

    // 1. Dynamic upper particle wave
    let wave_w = area.width.min(64) as usize;
    let mut top_spans = Vec::with_capacity(wave_w);
    let glyphs = ['·', '∘', '○', '●', '◎', '◉'];
    for x in 0..wave_w {
        let phase = x as f64 * 0.24 - t * 6.0;
        let val = (phase.sin() * 0.5 + 0.5).powf(1.6);
        let idx = ((val * (glyphs.len() - 1) as f64).round() as usize).min(glyphs.len() - 1);
        let color = blend_color(Color::Rgb(35, 95, 75), Color::Rgb(55, 240, 145), val);
        top_spans.push(Span::styled(
            glyphs[idx].to_string(),
            Style::default().fg(color),
        ));
    }
    f.render_widget(
        Paragraph::new(Line::from(top_spans)).alignment(Alignment::Center),
        vchunks[1],
    );

    // 2. Animated color-sweeping "RUSTIFY" wordmark with progressive reveal
    let reveal_cols = ((progress * 1.85).min(1.0) * 56.0) as usize;
    let mut logo_lines = Vec::with_capacity(RUSTIFY_WORDMARK.len());
    for (row_idx, row_str) in RUSTIFY_WORDMARK.iter().enumerate() {
        let mut row_spans = Vec::new();
        for (col_idx, ch) in row_str.chars().enumerate() {
            if col_idx > reveal_cols {
                row_spans.push(Span::raw(" "));
                continue;
            }
            let shimmer =
                ((col_idx as f64 * 0.14 - t * 5.2 + row_idx as f64 * 0.35).sin() * 0.5 + 0.5)
                    .clamp(0.0, 1.0);
            let fg = blend_color(Color::Rgb(22, 163, 74), Color::Rgb(110, 255, 195), shimmer);
            row_spans.push(Span::styled(
                ch.to_string(),
                Style::default().fg(fg).add_modifier(Modifier::BOLD),
            ));
        }
        logo_lines.push(Line::from(row_spans));
    }
    f.render_widget(
        Paragraph::new(logo_lines).alignment(Alignment::Center),
        vchunks[3],
    );

    // 3. Dynamic animated spectrum visualizer bars
    let bar_count = (area.width as usize).clamp(16, 48);
    let bars = ['▁', '▂', '▃', '▄', '▅', '▆', '▇', '█'];
    let mut eq_spans = Vec::with_capacity(bar_count);
    for i in 0..bar_count {
        let norm = i as f64 / bar_count as f64;
        let envelope = 1.0 - (norm - 0.5).abs() * 1.4;
        let energy = ((i as f64 * 0.45 + t * 8.5).sin() * 0.5
            + (i as f64 * 0.19 - t * 5.1).cos() * 0.5)
            * 0.5
            + 0.5;
        let height = (energy * envelope.max(0.15)).clamp(0.0, 1.0);
        let idx = ((height * (bars.len() - 1) as f64).round() as usize).min(bars.len() - 1);
        let color = blend_color(Color::Rgb(30, 130, 190), SPOTIFY_GREEN, height);
        eq_spans.push(Span::styled(
            bars[idx].to_string(),
            Style::default().fg(color),
        ));
    }
    f.render_widget(
        Paragraph::new(Line::from(eq_spans)).alignment(Alignment::Center),
        vchunks[5],
    );

    // 4. Minimal subtitle + animated progress bar
    let subtitle = Paragraph::new(Line::from(vec![
        Span::styled("minimal terminal spotify player", Style::default().fg(TEXT_PRIMARY)),
        Span::styled("  ·  ", Style::default().fg(BORDER_SUBTLE)),
        Span::styled("music only", Style::default().fg(SPOTIFY_GREEN)),
    ]))
    .alignment(Alignment::Center);
    f.render_widget(subtitle, vchunks[6]);

    // 5. Skip prompt
    let blink = (app.tick_count / 10).is_multiple_of(2);
    let hint_color = if blink { TEXT_MUTED } else { BORDER_SUBTLE };
    f.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled("press any key to skip", Style::default().fg(hint_color)),
            Span::styled("   ·   ", Style::default().fg(BORDER_SUBTLE)),
            Span::styled("ctrl+c to quit", Style::default().fg(BORDER_SUBTLE)),
        ]))
        .alignment(Alignment::Center),
        vchunks[7],
    );
}

/// Clean centered OAuth PKCE browser login card (ncspot-style zero-API-key login).
fn render_login(f: &mut Frame, app: &App, area: Rect) {
    let card_w = area.width.min(72).max(40.min(area.width));
    let card_h = area.height.min(18).max(12.min(area.height));
    let card_area = centered_rect(card_w, card_h, area);

    f.render_widget(Clear, card_area);
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(SPOTIFY_GREEN))
        .style(Style::default().bg(BG_CARD))
        .title(Span::styled(
            "  rustify · spotify oauth  ",
            Style::default()
                .fg(SPOTIFY_GREEN)
                .add_modifier(Modifier::BOLD),
        ));
    let inner = block.inner(card_area);
    f.render_widget(block, card_area);

    let spinner = ['⠋', '⠙', '⠹', '⠸', '⠼', '⠴', '⠦', '⠧', '⠇', '⠏'];
    let spin_ch = spinner[(app.tick_count as usize / 2) % spinner.len()];

    let mut lines = vec![
        Line::from(""),
        Line::from(vec![
            Span::styled(
                "Sign in with Spotify",
                Style::default()
                    .fg(TEXT_PRIMARY)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled("  (no API keys required)", Style::default().fg(TEXT_MUTED)),
        ]),
        Line::from(""),
    ];

    match &app.login_state {
        LoginState::CheckingCache => {
            lines.push(Line::from(vec![
                Span::styled(format!("{spin_ch} "), Style::default().fg(SPOTIFY_GREEN)),
                Span::styled(
                    "Checking cached Spotify credentials...",
                    Style::default().fg(TEXT_PRIMARY),
                ),
            ]));
        }
        LoginState::Ready => {
            lines.push(Line::from(Span::styled(
                "Opens Spotify in your browser to authorize rustify via PKCE OAuth.",
                Style::default().fg(TEXT_MUTED),
            )));
            lines.push(Line::from(""));
            lines.push(Line::from(vec![
                key_pill(" Enter "),
                Span::styled(" Authorize in browser   ", Style::default().fg(TEXT_PRIMARY)),
                key_pill(" D "),
                Span::styled(" Launch Demo Mode", Style::default().fg(TEXT_MUTED)),
            ]));
        }
        LoginState::WaitingForBrowser { auth_url } => {
            lines.push(Line::from(vec![
                Span::styled(format!("{spin_ch} "), Style::default().fg(SPOTIFY_GREEN)),
                Span::styled(
                    "Waiting for browser authorization...",
                    Style::default().fg(TEXT_PRIMARY),
                ),
            ]));
            lines.push(Line::from(""));
            lines.push(Line::from(Span::styled(
                "If your browser didn't open, visit:",
                Style::default().fg(TEXT_MUTED),
            )));
            lines.push(Line::from(Span::styled(
                auth_url.clone(),
                Style::default().fg(Color::Rgb(110, 195, 255)),
            )));
            lines.push(Line::from(""));
            lines.push(Line::from(vec![
                key_pill(" O "),
                Span::styled(" Open browser   ", Style::default().fg(TEXT_PRIMARY)),
                key_pill(" D "),
                Span::styled(" Demo Mode   ", Style::default().fg(TEXT_MUTED)),
                key_pill(" q "),
                Span::styled(" Quit", Style::default().fg(TEXT_MUTED)),
            ]));
        }
        LoginState::Connecting { detail } => {
            lines.push(Line::from(vec![
                Span::styled(format!("{spin_ch} "), Style::default().fg(SPOTIFY_GREEN)),
                Span::styled(detail.clone(), Style::default().fg(TEXT_PRIMARY)),
            ]));
        }
        LoginState::Error(err) => {
            lines.push(Line::from(Span::styled(
                format!("Login error: {err}"),
                Style::default().fg(Color::Rgb(255, 115, 115)),
            )));
            lines.push(Line::from(""));
            lines.push(Line::from(vec![
                key_pill(" Enter "),
                Span::styled(" Retry browser login   ", Style::default().fg(TEXT_PRIMARY)),
                key_pill(" D "),
                Span::styled(" Demo Mode   ", Style::default().fg(TEXT_MUTED)),
                key_pill(" q "),
                Span::styled(" Quit", Style::default().fg(TEXT_MUTED)),
            ]));
        }
    }

    lines.push(Line::from(""));
    lines.push(Line::from(Span::styled(
        "Tip: Spotify Premium is required for direct audio streaming. Press Ctrl+C or q anytime to quit.",
        Style::default().fg(BORDER_SUBTLE),
    )));

    let content = Paragraph::new(lines)
        .wrap(Wrap { trim: false })
        .alignment(Alignment::Left);
    let padded = Rect {
        x: inner.x + 2,
        y: inner.y,
        width: inner.width.saturating_sub(4),
        height: inner.height,
    };
    f.render_widget(content, padded);
}

/// Main minimal Bento Box UI:
/// - Left (~64%): Top row [Library Bento | Now Playing & Audio Bento], Bottom [Tracks Bento]
/// - Right (~36%): Dedicated Album Cover Art Window (Kitty/Ghostty GFX or Half-Block RGB) + Caption
fn render_main_bento(f: &mut Frame, app: &mut App, area: Rect) {
    let root = Layout::default()
        .direction(Direction::Vertical)
        .margin(1)
        .constraints([
            Constraint::Length(1), // Minimal header bar
            Constraint::Fill(1),   // Main Bento Grid + Cover Window
            Constraint::Length(1), // Keybind / Toast footer
        ])
        .split(area);

    render_header(f, app, root[0]);

    // Split workspace horizontally: Left Bento Box (~64%) | Right Cover Art Window (~36%)
    let body = Layout::default()
        .direction(Direction::Horizontal)
        .spacing(1)
        .constraints([Constraint::Percentage(64), Constraint::Percentage(36)])
        .split(root[1]);

    // Left Bento Box: Top row (Library + Now Playing) | Bottom (Tracks)
    let left_bento = Layout::default()
        .direction(Direction::Vertical)
        .spacing(1)
        .constraints([Constraint::Length(11), Constraint::Fill(1)])
        .split(body[0]);

    let top_row = Layout::default()
        .direction(Direction::Horizontal)
        .spacing(1)
        .constraints([Constraint::Percentage(42), Constraint::Percentage(58)])
        .split(left_bento[0]);

    render_library_card(f, app, top_row[0]);
    render_now_playing_card(f, app, top_row[1]);
    render_tracks_card(f, app, left_bento[1]);
    render_cover_window(f, app, body[1]);
    render_footer(f, app, root[2]);
}

fn render_header(f: &mut Frame, app: &App, area: Rect) {
    let accent = app.cover.accent;
    let mode_tag = if app.demo_mode { "DEMO" } else { "LIVE" };
    let mode_color = if app.demo_mode {
        Color::Rgb(245, 190, 80)
    } else {
        SPOTIFY_GREEN
    };

    let left = Line::from(vec![
        Span::styled(
            "● rustify",
            Style::default().fg(accent).add_modifier(Modifier::BOLD),
        ),
        Span::styled("  ", Style::default()),
        Span::styled(
            format!(" {mode_tag} "),
            Style::default()
                .fg(BG_BASE)
                .bg(mode_color)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            format!("  {} · {}", app.user_name, app.backend_name),
            Style::default().fg(TEXT_MUTED),
        ),
    ]);

    let quality_color = quality_color(app.quality);
    let right = Line::from(vec![
        Span::styled("QUALITY ", Style::default().fg(TEXT_MUTED)),
        Span::styled(
            format!(" {} ", app.quality.label()),
            Style::default()
                .fg(BG_BASE)
                .bg(quality_color)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(" [Shift+Q]  ", Style::default().fg(TEXT_MUTED)),
        Span::styled(app.cover.protocol.label(), Style::default().fg(BORDER_SUBTLE)),
    ]);

    let cols = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Percentage(55), Constraint::Percentage(45)])
        .split(area);
    f.render_widget(Paragraph::new(left), cols[0]);
    f.render_widget(Paragraph::new(right).alignment(Alignment::Right), cols[1]);
}

fn render_library_card(f: &mut Frame, app: &mut App, area: Rect) {
    let focused = app.focus == FocusPane::Library && !app.search_mode;
    let border_col = if focused {
        app.cover.accent
    } else {
        BORDER_SUBTLE
    };

    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(border_col))
        .style(Style::default().bg(BG_CARD))
        .title(Span::styled(
            " Library ",
            Style::default()
                .fg(if focused { app.cover.accent } else { TEXT_MUTED })
                .add_modifier(Modifier::BOLD),
        ));

    let items: Vec<ListItem> = app
        .library
        .iter()
        .enumerate()
        .map(|(i, entry)| {
            let is_active = i == app.active_library_idx;
            let style = if is_active {
                Style::default()
                    .fg(app.cover.accent)
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(TEXT_PRIMARY)
            };
            ListItem::new(Line::from(Span::styled(entry.label(), style)))
        })
        .collect();

    let list = List::new(items)
        .block(block)
        .highlight_style(
            Style::default()
                .bg(BG_ELEVATED)
                .fg(TEXT_PRIMARY)
                .add_modifier(Modifier::BOLD),
        )
        .highlight_symbol("▎ ");

    f.render_stateful_widget(list, area, &mut app.library_state);
}

fn render_now_playing_card(f: &mut Frame, app: &App, area: Rect) {
    let accent = app.cover.accent;
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(BORDER_SUBTLE))
        .style(Style::default().bg(BG_CARD))
        .title(Span::styled(
            " Now Playing ",
            Style::default()
                .fg(TEXT_MUTED)
                .add_modifier(Modifier::BOLD),
        ));
    let inner = block.inner(area);
    f.render_widget(block, area);

    let padded = Rect {
        x: inner.x + 1,
        y: inner.y,
        width: inner.width.saturating_sub(2),
        height: inner.height,
    };
    if padded.width < 8 || padded.height < 4 {
        return;
    }

    let (title, artist, duration_ms, liked) = match &app.current_track {
        Some(t) => (t.title.as_str(), t.artist.as_str(), t.duration_ms, t.liked),
        None => ("Nothing playing", "Select a track and press Enter", 0, false),
    };

    let status_icon = if app.playback_buffering {
        let spinner = ['⠋', '⠙', '⠹', '⠸', '⠼', '⠴', '⠦', '⠧', '⠇', '⠏'];
        let _ = spinner;
        "◌"
    } else if app.is_playing {
        "▶"
    } else {
        "⏸"
    };
    let eq_mini = if app.playback_buffering {
        "BUFFERING"
    } else if app.is_playing {
        let frames = ["▁▄▂▆", "▃▆▄▂", "▆▂▅▃", "▂▅▆▄", "▄▃▂▅"];
        frames[(app.tick_count as usize / 2) % frames.len()]
    } else {
        "▁▁▁▁"
    };

    let like_span = if liked {
        Span::styled(" ♥", Style::default().fg(SPOTIFY_GREEN))
    } else {
        Span::raw("")
    };

    // Custom sleek thin progress bar
    let bar_w = padded.width.saturating_sub(14) as usize;
    let ratio = if duration_ms > 0 {
        (app.position_ms as f64 / duration_ms as f64).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let filled = ((bar_w as f64) * ratio).round() as usize;
    let empty = bar_w.saturating_sub(filled);
    let progress_line = Line::from(vec![
        Span::styled(format_ms(app.position_ms), Style::default().fg(TEXT_MUTED)),
        Span::raw(" "),
        Span::styled("━".repeat(filled), Style::default().fg(accent)),
        Span::styled("●", Style::default().fg(TEXT_PRIMARY)),
        Span::styled(
            "─".repeat(empty.saturating_sub(1)),
            Style::default().fg(BORDER_SUBTLE),
        ),
        Span::raw(" "),
        Span::styled(format_ms(duration_ms), Style::default().fg(TEXT_MUTED)),
    ]);

    // Volume + playback badges
    let vol_bars = (app.volume as usize * 8) / 100;
    let vol_gauge = format!("{}{}", "▪".repeat(vol_bars), "·".repeat(8 - vol_bars));
    let shuf_style = if app.shuffle {
        Style::default().fg(accent).add_modifier(Modifier::BOLD)
    } else {
        Style::default().fg(BORDER_SUBTLE)
    };
    let rpt_style = if app.repeat != crate::model::RepeatMode::Off {
        Style::default().fg(accent).add_modifier(Modifier::BOLD)
    } else {
        Style::default().fg(BORDER_SUBTLE)
    };

    let q_color = quality_color(app.quality);
    let lines = vec![
        Line::from(vec![
            Span::styled(
                format!("{status_icon} "),
                Style::default().fg(accent).add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                truncate_str(title, padded.width.saturating_sub(10) as usize),
                Style::default()
                    .fg(TEXT_PRIMARY)
                    .add_modifier(Modifier::BOLD),
            ),
            like_span,
            Span::raw("  "),
            Span::styled(eq_mini, Style::default().fg(accent)),
        ]),
        Line::from(Span::styled(
            truncate_str(artist, padded.width as usize),
            Style::default().fg(TEXT_MUTED),
        )),
        Line::from(""),
        progress_line,
        Line::from(""),
        Line::from(vec![
            Span::styled("VOL ", Style::default().fg(TEXT_MUTED)),
            Span::styled(vol_gauge, Style::default().fg(TEXT_PRIMARY)),
            Span::styled(format!(" {:>3}%   ", app.volume), Style::default().fg(TEXT_MUTED)),
            Span::styled("SHUF", shuf_style),
            Span::raw("  "),
            Span::styled(app.repeat.badge(), rpt_style),
        ]),
        Line::from(vec![
            Span::styled("AUDIO ", Style::default().fg(TEXT_MUTED)),
            Span::styled(
                format!(" {} ", app.quality.label()),
                Style::default()
                    .fg(BG_BASE)
                    .bg(q_color)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                format!("  {}", app.quality.detail()),
                Style::default().fg(TEXT_MUTED),
            ),
        ]),
    ];

    f.render_widget(Paragraph::new(lines), padded);
}

fn render_tracks_card(f: &mut Frame, app: &mut App, area: Rect) {
    let focused = app.focus == FocusPane::Tracks || app.search_mode;
    let border_col = if focused {
        app.cover.accent
    } else {
        BORDER_SUBTLE
    };

    let heading = app
        .active_library_entry()
        .map(|e| e.heading())
        .unwrap_or_else(|| "Tracks".to_string());
    let track_count = app.current_tracks().len();

    let title = if app.search_mode {
        format!(" Search Music: {}_ ", app.search_input)
    } else if !app.last_search_query.is_empty()
        && matches!(
            app.active_library_entry(),
            Some(crate::model::LibraryEntry::SearchResults)
        )
    {
        format!(" Search \"{}\" · {} tracks ", app.last_search_query, track_count)
    } else {
        format!(" {heading} · {track_count} tracks ")
    };

    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(border_col))
        .style(Style::default().bg(BG_CARD))
        .title(Span::styled(
            title,
            Style::default()
                .fg(if focused { app.cover.accent } else { TEXT_PRIMARY })
                .add_modifier(Modifier::BOLD),
        ));

    let inner = block.inner(area);
    f.render_widget(block, area);

    if app.loading_tracks {
        let spinner = ['⠋', '⠙', '⠹', '⠸', '⠼', '⠴', '⠦', '⠧', '⠇', '⠏'];
        let ch = spinner[(app.tick_count as usize / 2) % spinner.len()];
        f.render_widget(
            Paragraph::new(format!("\n  {ch} Loading tracks from Spotify..."))
                .style(Style::default().fg(TEXT_MUTED)),
            inner,
        );
        return;
    }

    let tracks = app.current_tracks();
    if tracks.is_empty() {
        let empty_msg = if app.search_mode {
            "\n  Type a song, artist, or album and press Enter (Esc to cancel)..."
        } else {
            "\n  No tracks here yet. Press / to search music or choose a playlist."
        };
        f.render_widget(
            Paragraph::new(empty_msg).style(Style::default().fg(TEXT_MUTED)),
            inner,
        );
        return;
    }

    let usable_w = inner.width.saturating_sub(14) as usize;
    let title_w = (usable_w * 46) / 100;
    let artist_w = (usable_w * 30) / 100;
    let album_w = usable_w.saturating_sub(title_w + artist_w);

    let current_id = app.current_track.as_ref().map(|t| t.id.as_str());
    let items: Vec<ListItem> = tracks
        .iter()
        .enumerate()
        .map(|(idx, track)| {
            let is_current = current_id == Some(track.id.as_str());
            let prefix = if is_current {
                if app.is_playing { "▶ " } else { "⏸ " }
            } else {
                "  "
            };
            let title_style = if is_current {
                Style::default()
                    .fg(app.cover.accent)
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(TEXT_PRIMARY)
            };
            let heart = if track.liked { "♥" } else { " " };
            let heart_style = if track.liked {
                Style::default().fg(SPOTIFY_GREEN)
            } else {
                Style::default().fg(BORDER_SUBTLE)
            };

            let line = Line::from(vec![
                Span::styled(
                    format!("{prefix}{:>2} ", idx + 1),
                    Style::default().fg(if is_current {
                        app.cover.accent
                    } else {
                        TEXT_MUTED
                    }),
                ),
                Span::styled(
                    pad_truncate(&track.title, title_w.max(10)),
                    title_style,
                ),
                Span::raw(" "),
                Span::styled(
                    pad_truncate(&track.artist, artist_w.max(8)),
                    Style::default().fg(TEXT_MUTED),
                ),
                Span::raw(" "),
                Span::styled(
                    pad_truncate(&track.album, album_w.max(6)),
                    Style::default().fg(Color::Rgb(96, 108, 128)),
                ),
                Span::raw(" "),
                Span::styled(heart, heart_style),
                Span::styled(
                    format!(" {:>5}", track.duration_formatted()),
                    Style::default().fg(TEXT_MUTED),
                ),
            ]);
            ListItem::new(line)
        })
        .collect();

    let list = List::new(items)
        .highlight_style(
            Style::default()
                .bg(BG_ELEVATED)
                .add_modifier(Modifier::BOLD),
        )
        .highlight_symbol("▎");

    f.render_stateful_widget(list, inner, &mut app.track_state);
}

/// Right-hand dedicated Cover Art window (Kitty/Ghostty protocol + Half-Block fallback).
fn render_cover_window(f: &mut Frame, app: &mut App, area: Rect) {
    let accent = app.cover.accent;
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(BORDER_SUBTLE))
        .style(Style::default().bg(BG_CARD))
        .title(Span::styled(
            " Cover Art ",
            Style::default()
                .fg(accent)
                .add_modifier(Modifier::BOLD),
        ));
    let inner = block.inner(area);
    f.render_widget(block, area);

    let sections = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Fill(1), Constraint::Length(4)])
        .split(inner);

    let art_area = Rect {
        x: sections[0].x + 1,
        y: sections[0].y + 1,
        width: sections[0].width.saturating_sub(2),
        height: sections[0].height.saturating_sub(1),
    };
    app.cover_inner_rect = art_area;

    if app.cover.image.is_some() {
        match app.cover.protocol {
            CoverProtocol::HalfBlock => {
                app.cover.render_halfblock(art_area, f.buffer_mut());
            }
            CoverProtocol::Kitty => {
                // Leave clean card background cells; Kitty/Ghostty graphics overlay paints right after draw().
            }
        }
    } else {
        let placeholder = Paragraph::new(vec![
            Line::from(""),
            Line::from(Span::styled("♪", Style::default().fg(accent))),
            Line::from(Span::styled("No Cover Loaded", Style::default().fg(TEXT_MUTED))),
        ])
        .alignment(Alignment::Center);
        f.render_widget(placeholder, art_area);
    }

    // Minimal caption under the artwork
    let caption_lines = if let Some(track) = &app.current_track {
        let max_w = sections[1].width.saturating_sub(2) as usize;
        vec![
            Line::from(Span::styled(
                truncate_str(&track.title, max_w),
                Style::default()
                    .fg(TEXT_PRIMARY)
                    .add_modifier(Modifier::BOLD),
            )),
            Line::from(Span::styled(
                truncate_str(&track.artist, max_w),
                Style::default().fg(accent),
            )),
            Line::from(Span::styled(
                truncate_str(&track.album, max_w),
                Style::default().fg(TEXT_MUTED),
            )),
        ]
    } else {
        vec![
            Line::from(Span::styled("Ready to play", Style::default().fg(TEXT_MUTED))),
            Line::from(Span::styled("Kitty & Ghostty art ready", Style::default().fg(BORDER_SUBTLE))),
        ]
    };

    f.render_widget(
        Paragraph::new(caption_lines).alignment(Alignment::Center),
        sections[1],
    );
}

fn render_footer(f: &mut Frame, app: &App, area: Rect) {
    if let Some((toast_msg, _)) = &app.toast {
        let line = Line::from(vec![
            Span::styled(" ✦ ", Style::default().fg(app.cover.accent)),
            Span::styled(toast_msg.as_str(), Style::default().fg(TEXT_PRIMARY)),
        ]);
        f.render_widget(Paragraph::new(line), area);
        return;
    }

    let line = if let Some(modal) = &app.interaction_modal {
        match &modal.step {
            InteractionStep::CreatePlaylist { .. } => Line::from(vec![
                key_pill(" Enter "),
                Span::styled(" Create playlist  ", Style::default().fg(TEXT_MUTED)),
                key_pill(" Esc "),
                Span::styled(" Back  ", Style::default().fg(TEXT_MUTED)),
                key_pill(" Ctrl+C "),
                Span::styled(" Quit", Style::default().fg(TEXT_MUTED)),
            ]),
            _ => Line::from(vec![
                key_pill(" j/k "),
                Span::styled(" Select  ", Style::default().fg(TEXT_MUTED)),
                key_pill(" Enter "),
                Span::styled(" Confirm  ", Style::default().fg(TEXT_MUTED)),
                key_pill(" Esc "),
                Span::styled(" Close  ", Style::default().fg(TEXT_MUTED)),
                key_pill(" Ctrl+C "),
                Span::styled(" Quit", Style::default().fg(TEXT_MUTED)),
            ]),
        }
    } else if app.search_mode {
        Line::from(vec![
            key_pill(" Enter "),
            Span::styled(" Search music  ", Style::default().fg(TEXT_MUTED)),
            key_pill(" Esc "),
            Span::styled(" Cancel  ", Style::default().fg(TEXT_MUTED)),
            key_pill(" Ctrl+C "),
            Span::styled(" Quit", Style::default().fg(TEXT_MUTED)),
        ])
    } else {
        Line::from(vec![
            key_pill(" Space "),
            Span::styled(" Play ", Style::default().fg(TEXT_MUTED)),
            key_pill(" n/p "),
            Span::styled(" Skip ", Style::default().fg(TEXT_MUTED)),
            key_pill(" ←/→ "),
            Span::styled(" Seek ", Style::default().fg(TEXT_MUTED)),
            key_pill(" ; "),
            Span::styled(" Actions ", Style::default().fg(TEXT_MUTED)),
            key_pill(" +/- "),
            Span::styled(" Vol ", Style::default().fg(TEXT_MUTED)),
            key_pill(" Shift+Q "),
            Span::styled(" Quality ", Style::default().fg(TEXT_MUTED)),
            key_pill(" / "),
            Span::styled(" Search ", Style::default().fg(TEXT_MUTED)),
            key_pill(" l "),
            Span::styled(" Like ", Style::default().fg(TEXT_MUTED)),
            key_pill(" Tab "),
            Span::styled(" Pane ", Style::default().fg(TEXT_MUTED)),
            key_pill(" q "),
            Span::styled(" Quit", Style::default().fg(TEXT_MUTED)),
        ])
    };
    f.render_widget(Paragraph::new(line), area);
}

/// Centered TUI interaction popup (`;` right-side homerow hotkey) for track & playlist actions.
fn render_interaction_modal(f: &mut Frame, app: &App, modal: &InteractionModal, area: Rect) {
    let accent = app.cover.accent;
    let card_w = area.width.min(62).max(38.min(area.width));
    let card_h = match &modal.step {
        InteractionStep::Menu { actions, .. } => (actions.len() as u16 + 7).min(area.height),
        InteractionStep::PickPlaylist { playlists, .. } => {
            (playlists.len() as u16 + 8).clamp(9, 18).min(area.height)
        }
        InteractionStep::CreatePlaylist { .. } => 11u16.min(area.height),
    };
    let popup = centered_rect(card_w, card_h, area);

    f.render_widget(Clear, popup);

    let title = match &modal.step {
        InteractionStep::Menu { .. } => " Track & Playlist Actions ",
        InteractionStep::PickPlaylist { .. } => " Add to Playlist ",
        InteractionStep::CreatePlaylist { .. } => " Create New Playlist ",
    };

    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(accent))
        .style(Style::default().bg(BG_CARD))
        .title(Span::styled(
            title,
            Style::default().fg(accent).add_modifier(Modifier::BOLD),
        ));
    let inner = block.inner(popup);
    f.render_widget(block, popup);

    if inner.width < 10 || inner.height < 4 {
        return;
    }

    let padded = Rect {
        x: inner.x + 1,
        y: inner.y,
        width: inner.width.saturating_sub(2),
        height: inner.height,
    };

    let sections = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(2), // Track context header
            Constraint::Fill(1),   // Menu / playlist list / input
            Constraint::Length(1), // Modal hint line
        ])
        .split(padded);

    let max_w = sections[0].width as usize;
    let header_lines = if let Some(track) = &modal.target_track {
        vec![
            Line::from(vec![
                Span::styled("♪ ", Style::default().fg(accent)),
                Span::styled(
                    truncate_str(&track.title, max_w.saturating_sub(2)),
                    Style::default()
                        .fg(TEXT_PRIMARY)
                        .add_modifier(Modifier::BOLD),
                ),
            ]),
            Line::from(Span::styled(
                truncate_str(&format!("  {} · {}", track.artist, track.album), max_w),
                Style::default().fg(TEXT_MUTED),
            )),
        ]
    } else {
        vec![
            Line::from(Span::styled(
                "Library Actions",
                Style::default()
                    .fg(TEXT_PRIMARY)
                    .add_modifier(Modifier::BOLD),
            )),
            Line::from(Span::styled(
                "No track selected",
                Style::default().fg(TEXT_MUTED),
            )),
        ]
    };
    f.render_widget(Paragraph::new(header_lines), sections[0]);

    let target_liked = modal.target_track.as_ref().is_some_and(|t| t.liked);

    match &modal.step {
        InteractionStep::Menu { actions, selected } => {
            let items: Vec<ListItem> = actions
                .iter()
                .enumerate()
                .map(|(i, act)| {
                    let is_sel = i == *selected;
                    let style = if is_sel {
                        Style::default()
                            .fg(TEXT_PRIMARY)
                            .bg(BG_ELEVATED)
                            .add_modifier(Modifier::BOLD)
                    } else {
                        Style::default().fg(TEXT_PRIMARY)
                    };
                    let prefix = if is_sel { "▎ " } else { "  " };
                    ListItem::new(Line::from(Span::styled(
                        format!("{prefix}{}", act.label(target_liked)),
                        style,
                    )))
                })
                .collect();
            f.render_widget(List::new(items), sections[1]);
        }
        InteractionStep::PickPlaylist {
            playlists,
            selected,
        } => {
            let mut items: Vec<ListItem> = playlists
                .iter()
                .enumerate()
                .map(|(i, pl)| {
                    let is_sel = i == *selected;
                    let style = if is_sel {
                        Style::default()
                            .fg(TEXT_PRIMARY)
                            .bg(BG_ELEVATED)
                            .add_modifier(Modifier::BOLD)
                    } else {
                        Style::default().fg(TEXT_PRIMARY)
                    };
                    let prefix = if is_sel { "▎ " } else { "  " };
                    ListItem::new(Line::from(Span::styled(
                        format!(
                            "{prefix}♪  {} ({} tracks)",
                            truncate_str(&pl.name, max_w.saturating_sub(18)),
                            pl.total_tracks
                        ),
                        style,
                    )))
                })
                .collect();

            let create_idx = playlists.len();
            let create_sel = *selected == create_idx;
            let create_style = if create_sel {
                Style::default()
                    .fg(accent)
                    .bg(BG_ELEVATED)
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(accent)
            };
            let prefix = if create_sel { "▎ " } else { "  " };
            items.push(ListItem::new(Line::from(Span::styled(
                format!("{prefix}＋  Create New Playlist & Add Track..."),
                create_style,
            ))));

            f.render_widget(List::new(items), sections[1]);
        }
        InteractionStep::CreatePlaylist {
            name_input,
            add_target_track,
        } => {
            let sub = if *add_target_track && modal.target_track.is_some() {
                "New playlist name (selected track will be added):"
            } else {
                "New playlist name:"
            };
            let lines = vec![
                Line::from(""),
                Line::from(Span::styled(sub, Style::default().fg(TEXT_MUTED))),
                Line::from(""),
                Line::from(vec![
                    Span::styled(" > ", Style::default().fg(accent).add_modifier(Modifier::BOLD)),
                    Span::styled(
                        format!("{name_input}_"),
                        Style::default()
                            .fg(TEXT_PRIMARY)
                            .bg(BG_ELEVATED)
                            .add_modifier(Modifier::BOLD),
                    ),
                ]),
            ];
            f.render_widget(Paragraph::new(lines), sections[1]);
        }
    }

    let hint = match &modal.step {
        InteractionStep::CreatePlaylist { .. } => Line::from(vec![
            key_pill(" Enter "),
            Span::styled(" Create  ", Style::default().fg(TEXT_MUTED)),
            key_pill(" Esc "),
            Span::styled(" Back", Style::default().fg(TEXT_MUTED)),
        ]),
        _ => Line::from(vec![
            key_pill(" j/k "),
            Span::styled(" Move  ", Style::default().fg(TEXT_MUTED)),
            key_pill(" Enter "),
            Span::styled(" Select  ", Style::default().fg(TEXT_MUTED)),
            key_pill(" Esc "),
            Span::styled(" Back", Style::default().fg(TEXT_MUTED)),
        ]),
    };
    f.render_widget(Paragraph::new(hint), sections[2]);
}

fn key_pill(label: &'static str) -> Span<'static> {
    Span::styled(
        label,
        Style::default()
            .fg(TEXT_PRIMARY)
            .bg(BG_ELEVATED)
            .add_modifier(Modifier::BOLD),
    )
}

fn quality_color(quality: AudioQuality) -> Color {
    match quality {
        AudioQuality::High => Color::Rgb(110, 231, 255),
        AudioQuality::Medium => Color::Rgb(245, 190, 80),
        AudioQuality::Low => Color::Rgb(165, 175, 190),
    }
}

fn blend_color(a: Color, b: Color, t: f64) -> Color {
    let t = t.clamp(0.0, 1.0);
    if let (Color::Rgb(r1, g1, b1), Color::Rgb(r2, g2, b2)) = (a, b) {
        let r = (r1 as f64 + (r2 as f64 - r1 as f64) * t).round() as u8;
        let g = (g1 as f64 + (g2 as f64 - g1 as f64) * t).round() as u8;
        let bl = (b1 as f64 + (b2 as f64 - b1 as f64) * t).round() as u8;
        Color::Rgb(r, g, bl)
    } else {
        b
    }
}

fn centered_rect(width: u16, height: u16, area: Rect) -> Rect {
    let x = area.x + area.width.saturating_sub(width) / 2;
    let y = area.y + area.height.saturating_sub(height) / 2;
    Rect::new(x, y, width.min(area.width), height.min(area.height))
}

fn truncate_str(s: &str, max_chars: usize) -> String {
    if max_chars == 0 {
        return String::new();
    }
    let count = s.chars().count();
    if count <= max_chars {
        return s.to_string();
    }
    if max_chars == 1 {
        return "…".to_string();
    }
    let mut out: String = s.chars().take(max_chars - 1).collect();
    out.push('…');
    out
}

fn pad_truncate(s: &str, width: usize) -> String {
    let truncated = truncate_str(s, width);
    let len = truncated.chars().count();
    if len < width {
        format!("{truncated}{}", " ".repeat(width - len))
    } else {
        truncated
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::AppConfig;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    #[test]
    fn renders_all_three_screens_without_panicking() {
        let backend = TestBackend::new(120, 36);
        let mut terminal = Terminal::new(backend).unwrap();
        let mut app = App::new(AppConfig::default(), true);

        // 1. Splash screen
        terminal.draw(|f| render(f, &mut app)).unwrap();

        // 2. Login screen
        app.screen = AppScreen::Login;
        terminal.draw(|f| render(f, &mut app)).unwrap();

        // 3. Main Bento Box screen
        app.screen = AppScreen::Main;
        terminal.draw(|f| render(f, &mut app)).unwrap();

        // 4. Buffering state + Interaction modal (Menu, PickPlaylist, CreatePlaylist)
        app.playback_buffering = true;
        app.open_interaction_modal();
        terminal.draw(|f| render(f, &mut app)).unwrap();

        app.interaction_confirm(); // PickPlaylist
        terminal.draw(|f| render(f, &mut app)).unwrap();

        app.interaction_back();
        app.interaction_move_down(); // CreatePlaylist
        app.interaction_confirm();
        app.interaction_push_char('X');
        terminal.draw(|f| render(f, &mut app)).unwrap();
    }
}
