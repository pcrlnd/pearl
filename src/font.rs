//! Embedded fonts and Pillow-like text drawing (`ImageDraw.text` with `ImageFont.truetype`).

use ab_glyph::{point, Font as _, FontRef, PxScale, ScaleFont};
use image::{Rgb, RgbImage};

/// All embedded fonts: (name = file stem, ttf bytes), default first.
pub const FONTS: &[(&str, &[u8])] = &[
    ("FiraCode", include_bytes!("../assets/nfopng/FiraCode.ttf")),
    ("JetBrainsMono", include_bytes!("../assets/nfopng/JetBrainsMono.ttf")),
    ("GeistMono", include_bytes!("../assets/nfopng/GeistMono.ttf")),
    ("IBMPlexMono", include_bytes!("../assets/nfopng/IBMPlexMono.ttf")),
];

/// Names of `FONTS`, in the same order (for option choices).
pub const NAMES: &[&str] = &["FiraCode", "JetBrainsMono", "GeistMono", "IBMPlexMono"];

/// The bytes of a font by name (case-insensitive) and its canonical name.
pub fn find(name: &str) -> Option<(&'static str, &'static [u8])> {
    FONTS.iter().find(|(n, _)| n.eq_ignore_ascii_case(name)).copied()
}

/// A font at a pixel (em) size.
pub struct Font {
    font: FontRef<'static>,
    scale: PxScale,
    /// Vertical shift of the baseline in pixels (to fit tall fonts into the cell).
    dy: i32,
}

impl Font {
    /// `name` is case-insensitive; `size` is the em size in pixels.
    pub fn new(name: &str, size: f32) -> Option<Font> {
        let (_, data) = find(name)?;
        let font = FontRef::try_from_slice(data).ok()?;
        let upem = font.units_per_em().unwrap_or(font.height_unscaled());
        let scale = PxScale::from(size * font.height_unscaled() / upem);
        Some(Font { font, scale, dy: 0 })
    }

    /// A font from ttf bytes that are not one of `FONTS`; `size` is the em size in pixels.
    pub fn from_bytes(data: &'static [u8], size: f32) -> Option<Font> {
        let font = FontRef::try_from_slice(data).ok()?;
        let upem = font.units_per_em().unwrap_or(font.height_unscaled());
        let scale = PxScale::from(size * font.height_unscaled() / upem);
        Some(Font { font, scale, dy: 0 })
    }

    /// A font for a 16x32 cell: FiraCode at 26 px, other modern fonts sized
    /// so that one advance is 16 px and shifted up when ascent + descent exceed the cell.
    pub fn for_cell(name: &str) -> Option<Font> {
        let (canon, data) = find(name)?;
        if canon == "FiraCode" {
            return Font::new(canon, 26.0);
        }
        let probe = FontRef::try_from_slice(data).ok()?;
        let upem = probe.units_per_em().unwrap_or(probe.height_unscaled());
        let adv = probe.h_advance_unscaled(probe.glyph_id('0'));
        let mut f = Font::new(canon, 16.0 * upem / adv)?;
        let total = f.line_height();
        f.dy = if total > 32 { -((total - 32 + 1) / 2) } else { (32 - total) / 2 };
        Some(f)
    }

    /// Whether the font has a glyph for the character.
    pub fn has(&self, c: char) -> bool {
        self.font.glyph_id(c).0 != 0
    }

    /// Pixel bounds (x0, y0, x1, y1) of the glyph drawn at the top-left of a cell.
    pub fn glyph_bounds(&self, c: char) -> Option<(i32, i32, i32, i32)> {
        let baseline = (self.ascent() + self.dy) as f32;
        let glyph = self.font.glyph_id(c).with_scale_and_position(self.scale, point(0.0, baseline));
        let b = self.font.outline_glyph(glyph)?.px_bounds();
        Some((b.min.x.round() as i32, b.min.y.round() as i32, b.max.x.round() as i32, b.max.y.round() as i32))
    }

    /// Ascent in whole pixels (rounded up like FreeType's size metrics).
    pub fn ascent(&self) -> i32 {
        self.font.as_scaled(self.scale).ascent().ceil() as i32
    }

    /// Descent in whole pixels (positive).
    pub fn descent(&self) -> i32 {
        (-self.font.as_scaled(self.scale).descent()).ceil() as i32
    }

    /// Height of a text line (ascent + descent).
    pub fn line_height(&self) -> i32 {
        self.ascent() + self.descent()
    }

    fn advance(&self, c: char) -> i32 {
        let s = self.font.as_scaled(self.scale);
        s.h_advance(s.glyph_id(c)).round() as i32
    }

    /// Width of the string in pixels (sum of the rounded advances).
    pub fn text_width(&self, text: &str) -> i32 {
        text.chars().map(|c| self.advance(c)).sum()
    }

    /// Draws the text with its top-left (ascender) corner at (x, y).
    pub fn draw_text(&self, img: &mut RgbImage, x: i32, y: i32, text: &str, fill: Rgb<u8>) {
        let baseline = (y + self.ascent() + self.dy) as f32;
        let mut pen = x;
        for c in text.chars() {
            let glyph = self.font.glyph_id(c).with_scale_and_position(self.scale, point(pen as f32, baseline));
            if let Some(og) = self.font.outline_glyph(glyph) {
                let b = og.px_bounds();
                let (bx, by) = (b.min.x as i32, b.min.y as i32);
                og.draw(|gx, gy, cov| {
                    let (px, py) = (bx + gx as i32, by + gy as i32);
                    if px < 0 || py < 0 || px >= img.width() as i32 || py >= img.height() as i32 {
                        return;
                    }
                    let cov = cov.clamp(0.0, 1.0);
                    let p = img.get_pixel_mut(px as u32, py as u32);
                    for k in 0..3 {
                        p.0[k] = (f32::from(p.0[k]) * (1.0 - cov) + f32::from(fill.0[k]) * cov).round() as u8;
                    }
                });
            }
            pen += self.advance(c);
        }
    }
}
