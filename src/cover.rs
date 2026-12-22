use std::io::{Cursor, Write};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use crossterm::cursor::MoveTo;
use crossterm::queue;
use image::imageops::FilterType;
use image::{DynamicImage, ImageFormat, Rgb, RgbImage};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Color;

/// Rendering protocol for the right-side album cover window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CoverProtocol {
    /// Kitty Graphics Protocol (natively supported by Kitty & Ghostty).
    Kitty,
    /// TrueColor Unicode half-block (`▀`) fallback for any terminal.
    HalfBlock,
}

impl CoverProtocol {
    /// Auto-detects Kitty / Ghostty graphics capability from environment variables.
    pub fn detect(override_kitty: Option<bool>) -> Self {
        if let Some(force) = override_kitty {
            return if force { Self::Kitty } else { Self::HalfBlock };
        }
        let term = std::env::var("TERM").unwrap_or_default().to_lowercase();
        let term_program = std::env::var("TERM_PROGRAM")
            .unwrap_or_default()
            .to_lowercase();
        let is_kitty = std::env::var("KITTY_WINDOW_ID").is_ok()
            || term.contains("kitty")
            || term_program.contains("kitty");
        let is_ghostty = std::env::var("GHOSTTY_RESOURCES_DIR").is_ok()
            || term.contains("ghostty")
            || term_program.contains("ghostty");
        let is_wezterm = term_program.contains("wezterm");

        if is_kitty || is_ghostty || is_wezterm {
            Self::Kitty
        } else {
            Self::HalfBlock
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Kitty => "KITTY/GHOSTTY GFX",
            Self::HalfBlock => "HALF-BLOCK RGB",
        }
    }

    pub fn toggle(self) -> Self {
        match self {
            Self::Kitty => Self::HalfBlock,
            Self::HalfBlock => Self::Kitty,
        }
    }
}

/// Holds decoded cover art, its extracted UI accent color, and Kitty placement state.
pub struct CoverArtState {
    pub protocol: CoverProtocol,
    pub track_key: Option<String>,
    pub image: Option<DynamicImage>,
    pub accent: Color,
    last_kitty_rect: Option<Rect>,
    last_kitty_key: Option<String>,
    kitty_visible: bool,
    kitty_image_id: u32,
}

impl CoverArtState {
    pub fn new(protocol: CoverProtocol) -> Self {
        Self {
            protocol,
            track_key: None,
            image: None,
            accent: Color::Rgb(29, 185, 84), // Spotify green default
            last_kitty_rect: None,
            last_kitty_key: None,
            kitty_visible: false,
            kitty_image_id: 1,
        }
    }

    pub fn set_image(&mut self, track_key: String, img: DynamicImage) {
        self.accent = extract_accent_color(&img);
        self.image = Some(img);
        self.track_key = Some(track_key);
        self.last_kitty_key = None; // Force re-transmit on next Kitty paint
    }

    pub fn set_procedural_demo(&mut self, track_key: String, seed: u32) {
        let img = generate_demo_cover(seed);
        self.set_image(track_key, img);
    }

    pub fn toggle_protocol(&mut self, out: &mut impl Write) {
        if self.protocol == CoverProtocol::Kitty {
            self.clear_kitty(out);
        }
        self.protocol = self.protocol.toggle();
        self.last_kitty_key = None;
        self.last_kitty_rect = None;
    }

    /// Computes a centered square-ish cell rectangle inside `area` (terminal cells are ~1:2 aspect).
    pub fn compute_image_rect(area: Rect) -> Rect {
        if area.width < 4 || area.height < 2 {
            return Rect::default();
        }
        // Terminal cells are roughly twice as tall as they are wide.
        let max_w_for_h = area.height.saturating_mul(2);
        let draw_w = area.width.min(max_w_for_h);
        let draw_h = (draw_w / 2).max(1).min(area.height);
        let x = area.x + (area.width.saturating_sub(draw_w)) / 2;
        let y = area.y + (area.height.saturating_sub(draw_h)) / 2;
        Rect::new(x, y, draw_w, draw_h)
    }

    /// Renders half-block truecolor pixels directly into a Ratatui `Buffer`.
    pub fn render_halfblock(&self, area: Rect, buf: &mut Buffer) {
        let Some(img) = &self.image else {
            return;
        };
        let target = Self::compute_image_rect(area);
        if target.width == 0 || target.height == 0 {
            return;
        }
        let px_w = target.width as u32;
        let px_h = (target.height as u32).saturating_mul(2);
        let resized = img.resize_exact(px_w, px_h, FilterType::Triangle).to_rgb8();

        for row in 0..target.height {
            for col in 0..target.width {
                let top = resized.get_pixel(col as u32, (row as u32) * 2);
                let bot = resized.get_pixel(col as u32, (row as u32) * 2 + 1);
                let cell = &mut buf[(target.x + col, target.y + row)];
                cell.set_symbol("▀")
                    .set_fg(Color::Rgb(top[0], top[1], top[2]))
                    .set_bg(Color::Rgb(bot[0], bot[1], bot[2]));
            }
        }
    }

    /// Emits Kitty Graphics Protocol PNG transmission (`f=100`, `q=2`, `C=1`) when dirty.
    /// Works natively in both Kitty and Ghostty.
    pub fn sync_kitty<W: Write>(&mut self, out: &mut W, inner_area: Rect, should_show: bool) {
        if self.protocol != CoverProtocol::Kitty || !should_show || self.image.is_none() {
            if self.kitty_visible {
                self.clear_kitty(out);
            }
            return;
        }

        let target = Self::compute_image_rect(inner_area);
        if target.width < 4 || target.height < 2 {
            if self.kitty_visible {
                self.clear_kitty(out);
            }
            return;
        }

        let needs_redraw = self.last_kitty_rect != Some(target)
            || self.last_kitty_key != self.track_key
            || !self.kitty_visible;
        if !needs_redraw {
            return;
        }

        if self.kitty_visible {
            let _ = write!(out, "\x1b_Ga=d,d=i,i={},q=2\x1b\\", self.kitty_image_id);
        }

        self.kitty_image_id = self.kitty_image_id.wrapping_add(1).max(1);
        let Some(img) = &self.image else {
            return;
        };

        // Resize to a crisp square <= 480x480 before PNG encoding so transmission is near-instant.
        let square = img.resize_exact(420, 420, FilterType::Lanczos3);
        let mut png_bytes = Vec::new();
        if square
            .write_to(&mut Cursor::new(&mut png_bytes), ImageFormat::Png)
            .is_err()
        {
            return;
        }

        let encoded = BASE64.encode(&png_bytes);
        let chunks: Vec<&[u8]> = encoded.as_bytes().chunks(4096).collect();
        if chunks.is_empty() {
            return;
        }

        let _ = queue!(out, MoveTo(target.x, target.y));
        for (idx, chunk) in chunks.iter().enumerate() {
            let more = usize::from(idx + 1 < chunks.len());
            let payload = std::str::from_utf8(chunk).unwrap_or("");
            if idx == 0 {
                let _ = write!(
                    out,
                    "\x1b_Ga=T,f=100,i={},c={},r={},C=1,q=2,m={};{}\x1b\\",
                    self.kitty_image_id, target.width, target.height, more, payload
                );
            } else {
                let _ = write!(out, "\x1b_Gm={},q=2;{}\x1b\\", more, payload);
            }
        }
        let _ = out.flush();

        self.last_kitty_rect = Some(target);
        self.last_kitty_key = self.track_key.clone();
        self.kitty_visible = true;
    }

    /// Removes all Kitty graphics placements (called on view switch and on `q`/`Ctrl-C` exit).
    pub fn clear_kitty<W: Write>(&mut self, out: &mut W) {
        if self.kitty_visible || self.protocol == CoverProtocol::Kitty {
            let _ = write!(out, "\x1b_Ga=d,d=a,q=2\x1b\\");
            let _ = out.flush();
        }
        self.kitty_visible = false;
        self.last_kitty_rect = None;
    }
}

/// Extracts a pleasant, saturated accent color from the cover art for minimal UI highlights.
pub fn extract_accent_color(img: &DynamicImage) -> Color {
    let small = img.resize_exact(24, 24, FilterType::Nearest).to_rgb8();
    let mut best = (29u8, 185u8, 84u8);
    let mut best_score = 0.0f32;

    for pixel in small.pixels() {
        let r = pixel[0] as f32 / 255.0;
        let g = pixel[1] as f32 / 255.0;
        let b = pixel[2] as f32 / 255.0;
        let max = r.max(g).max(b);
        let min = r.min(g).min(b);
        let sat = if max > 0.01 { (max - min) / max } else { 0.0 };
        let lum = 0.2126 * r + 0.7152 * g + 0.0722 * b;
        // Favor vibrant, legible mid-bright colors on dark terminals.
        if (0.22..=0.88).contains(&lum) {
            let score = sat * 2.0 + (0.6 - (lum - 0.55).abs());
            if score > best_score {
                best_score = score;
                best = (pixel[0], pixel[1], pixel[2]);
            }
        }
    }

    Color::Rgb(best.0, best.1, best.2)
}

/// Generates a stylish procedural vinyl/synthwave album cover for offline Demo Mode.
pub fn generate_demo_cover(seed: u32) -> DynamicImage {
    let size = 256u32;
    let mut img = RgbImage::new(size, size);

    let r1 = ((seed >> 16) & 0xFF) as f32;
    let g1 = ((seed >> 8) & 0xFF) as f32;
    let b1 = (seed & 0xFF) as f32;

    let r2 = (255.0 - r1 * 0.65).clamp(24.0, 235.0);
    let g2 = (220.0 - g1 * 0.55).clamp(24.0, 235.0);
    let b2 = (255.0 - b1 * 0.45).clamp(40.0, 245.0);

    let cx = size as f32 * 0.5;
    let cy = size as f32 * 0.5;

    for y in 0..size {
        for x in 0..size {
            let u = x as f32 / size as f32;
            let v = y as f32 / size as f32;
            let dx = x as f32 - cx;
            let dy = y as f32 - cy;
            let dist = (dx * dx + dy * dy).sqrt() / (size as f32 * 0.5);

            // Smooth diagonal ambient gradient
            let mix = (u * 0.55 + v * 0.45).clamp(0.0, 1.0);
            let mut r = r1 * (1.0 - mix) + r2 * mix;
            let mut g = g1 * (1.0 - mix) + g2 * mix;
            let mut b = b1 * (1.0 - mix) + b2 * mix;

            // Minimal concentric vinyl disc silhouette in center
            if dist < 0.72 {
                let groove = ((dist * 58.0).sin() * 0.5 + 0.5) * 14.0;
                r = r * 0.22 + groove;
                g = g * 0.22 + groove;
                b = b * 0.26 + groove;
                if dist < 0.24 {
                    // Center label
                    r = r1 * 0.9 + 20.0;
                    g = g1 * 0.9 + 20.0;
                    b = b1 * 0.9 + 20.0;
                }
                if dist < 0.055 {
                    // Spindle hole
                    r = 16.0;
                    g = 18.0;
                    b = 22.0;
                }
            } else if dist < 0.75 {
                // Crisp ring highlight
                r = (r + 55.0).min(255.0);
                g = (g + 55.0).min(255.0);
                b = (b + 55.0).min(255.0);
            }

            img.put_pixel(
                x,
                y,
                Rgb([
                    r.clamp(0.0, 255.0) as u8,
                    g.clamp(0.0, 255.0) as u8,
                    b.clamp(0.0, 255.0) as u8,
                ]),
            );
        }
    }

    DynamicImage::ImageRgb8(img)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn procedural_demo_cover_and_halfblock_render() {
        let mut cover = CoverArtState::new(CoverProtocol::HalfBlock);
        cover.set_procedural_demo("demo-1".into(), 0x10A8F0);
        assert!(cover.image.is_some());

        let area = Rect::new(0, 0, 20, 10);
        let mut buf = Buffer::empty(area);
        cover.render_halfblock(area, &mut buf);
        assert_eq!(buf[(10, 5)].symbol(), "▀");
    }
}
