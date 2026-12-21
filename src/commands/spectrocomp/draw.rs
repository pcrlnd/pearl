//! The picture: header with the legend, the three panes of the plot (hdsync's pixel loops), the axes and the footer.

use super::spectrum::{self, DARK_BG, HT_IMPROVED_BOTH, Rgb};
use super::stream::TrackCols;
use crate::font::Font;
use image::imageops::{self, FilterType};
use image::{RgbImage, Rgb as ImgRgb};

const INTER: &[u8] = include_bytes!("../../../assets/fonts/Inter-Regular.ttf");
const ICON: &[u8] = include_bytes!("../../../assets/icon-256.png");

pub const REPO_URL: &str = "https://github.com/pcrlnd/pearl";

pub const PAGE_BG: Rgb = [12, 12, 15];
const WHITE: Rgb = [255, 255, 255];
const GREY: Rgb = [140, 140, 152];
const DIM_GREY: Rgb = [96, 96, 108];
/// Label colours of hdsync's tracks.
const TRACK1: Rgb = [0xFF, 0x3B, 0x3B];
const TRACK2: Rgb = [0x2E, 0xE6, 0x2E];

pub const MARGIN: u32 = 20;
const HEADER_TOP: u32 = 28;
/// Gap between the header and the plot.
const HEADER_GAP: u32 = 28;
/// Font sizes of the header.
const TITLE_FONT: f32 = 30.0;
const VERSION_FONT: f32 = 24.0;
const LEGEND_FONT: f32 = 24.0;
const SETTINGS_FONT: f32 = 24.0;
/// Space between the icon and the title, and between the title and the version.
const ICON_GAP: i32 = 16;
const TITLE_GAP: i32 = 18;
/// Space between the title and the settings line.
const LINE_GAP: i32 = 4;
/// The legend: swatch size, swatch to name, and the space between rows.
const SWATCH: i32 = 20;
const SWATCH_GAP: i32 = 12;
const ROW_GAP: i32 = 6;
/// Smallest space between the left header block and the legend.
const BLOCK_GAP: i32 = 40;
/// Font size of the axis labels and the footer.
const AXIS_FONT: f32 = 18.0;
/// Gap between an axis label and its tick.
const LABEL_GAP: u32 = 8;
/// Every label of the left axis.
const AXIS_LABELS: [&str; 8] = ["8 kHz", "0", "2", "4", "6", "0 dB", "-60", "-6"];
const GAP: u32 = 12;
const TICK: u32 = 8;
/// Space under the plot for the time axis, and under that for the footer.
const TIME_AXIS_H: u32 = 40;
const FOOTER_H: u32 = 42;
pub const MIN_LABEL_PX: f64 = 220.0;

/// Where everything goes, in pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Layout {
    pub w: u32,
    pub h: u32,
    pub plot_x: u32,
    /// Columns of the plot.
    pub cols: u32,
    pub spec_y: u32,
    pub spec_h: u32,
    pub meter_y: u32,
    pub meter_h: u32,
    pub wave_y: u32,
    pub wave_h: u32,
}

impl Layout {
    pub fn plot_bottom(&self) -> u32 {
        self.wave_y + self.wave_h
    }
}

/// Width of the column left of the plot: the widest axis label, the gap and the tick.
pub fn axis_w() -> u32 {
    let f = Font::from_bytes(INTER, AXIS_FONT).expect("embedded font");
    let widest = AXIS_LABELS.iter().map(|s| f.text_width(s)).max().unwrap_or(0).max(0) as u32;
    widest + LABEL_GAP + TICK
}

fn font_of(size: f32) -> Font {
    Font::from_bytes(INTER, size).expect("embedded font")
}

/// Height of the block left of the legend: the title line and the settings line under it (also the icon size).
fn left_block_h() -> i32 {
    font_of(TITLE_FONT).line_height() + LINE_GAP + font_of(SETTINGS_FONT).line_height()
}

/// Height of the legend: three rows.
fn legend_h() -> i32 {
    3 * legend_row_h() + 2 * ROW_GAP
}

fn legend_row_h() -> i32 {
    font_of(LEGEND_FONT).line_height().max(SWATCH)
}

/// Height of the header: the taller of the left block and the legend.
pub fn header_h() -> u32 {
    left_block_h().max(legend_h()) as u32
}

/// The panes are 65 %, 15 % and 20 % of the plot height, with small gaps.
pub fn layout(w: u32, h: u32) -> Layout {
    let plot_x = MARGIN + axis_w();
    let cols = w.saturating_sub(plot_x + MARGIN).max(1);
    let plot_y = HEADER_TOP + header_h() + HEADER_GAP;
    let plot_h = h.saturating_sub(plot_y + TIME_AXIS_H + FOOTER_H).max(3 * 8 + 2 * GAP);
    let avail = plot_h - 2 * GAP;
    let spec_h = (avail as f64 * 0.65).round() as u32;
    let meter_h = (avail as f64 * 0.15).round() as u32;
    let wave_h = avail - spec_h - meter_h;
    Layout {
        w,
        h,
        plot_x,
        cols,
        spec_y: plot_y,
        spec_h,
        meter_y: plot_y + spec_h + GAP,
        meter_h,
        wave_y: plot_y + spec_h + GAP + meter_h + GAP,
        wave_h,
    }
}

/// What the header says.
pub struct Header {
    pub names: [String; 2],
    pub tracks: [usize; 2],
    pub settings: String,
}

// ---------------------------------------------------------------- pixels

fn put(img: &mut RgbImage, x: i64, y: i64, c: Rgb, alpha: f32) {
    if x < 0 || y < 0 || x >= img.width() as i64 || y >= img.height() as i64 || alpha <= 0.0 {
        return;
    }
    let p = img.get_pixel_mut(x as u32, y as u32);
    let a = alpha.min(1.0);
    for k in 0..3 {
        p.0[k] = (f32::from(p.0[k]) * (1.0 - a) + f32::from(c[k]) * a).round() as u8;
    }
}

/// A filled rounded rectangle with anti-aliased edges.
fn rounded_rect(img: &mut RgbImage, x: i32, y: i32, w: i32, h: i32, r: f32, c: Rgb) {
    let (cx, cy) = (x as f32 + w as f32 / 2.0, y as f32 + h as f32 / 2.0);
    let (hx, hy) = (w as f32 / 2.0 - r, h as f32 / 2.0 - r);
    for py in y - 1..y + h + 1 {
        for px in x - 1..x + w + 1 {
            let (dx, dy) = ((px as f32 + 0.5 - cx).abs() - hx, (py as f32 + 0.5 - cy).abs() - hy);
            let outside = (dx.max(0.0).powi(2) + dy.max(0.0).powi(2)).sqrt() + dx.max(dy).min(0.0) - r;
            put(img, px as i64, py as i64, c, (0.5 - outside).clamp(0.0, 1.0));
        }
    }
}

fn hline(img: &mut RgbImage, x0: u32, x1: u32, y: u32, c: Rgb, alpha: f32) {
    for x in x0..x1 {
        put(img, x as i64, y as i64, c, alpha);
    }
}

fn vline(img: &mut RgbImage, x: u32, y0: u32, y1: u32, c: Rgb, alpha: f32) {
    for y in y0..y1 {
        put(img, x as i64, y as i64, c, alpha);
    }
}

fn draw_icon(img: &mut RgbImage, x: i64, y: i64, size: u32) {
    let Ok(icon) = image::load_from_memory(ICON) else { return };
    let mut icon = icon.to_rgba8();
    // Premultiplied, so the transparent edge does not bleed into the resize.
    for p in icon.pixels_mut() {
        let a = f32::from(p.0[3]) / 255.0;
        for k in 0..3 {
            p.0[k] = (f32::from(p.0[k]) * a).round() as u8;
        }
    }
    let small = imageops::resize(&icon, size, size, FilterType::Lanczos3);
    for (sx, sy, p) in small.enumerate_pixels() {
        let a = (f32::from(p.0[3]) / 255.0).clamp(0.0, 1.0);
        let (px, py) = (x + i64::from(sx), y + i64::from(sy));
        if px < 0 || py < 0 || px >= img.width() as i64 || py >= img.height() as i64 {
            continue;
        }
        let d = img.get_pixel_mut(px as u32, py as u32);
        for k in 0..3 {
            d.0[k] = (f32::from(p.0[k]) + f32::from(d.0[k]) * (1.0 - a)).round().clamp(0.0, 255.0) as u8;
        }
    }
}

// ---------------------------------------------------------------- text

fn text(img: &mut RgbImage, font: &Font, x: i32, y: i32, s: &str, c: Rgb) {
    font.draw_text(img, x, y, s, ImgRgb(c));
}

/// Draws the text with its baseline at `baseline`.
fn text_at_baseline(img: &mut RgbImage, font: &Font, x: i32, baseline: i32, s: &str, c: Rgb) {
    text(img, font, x, baseline - font.ascent(), s, c);
}

/// Draws a short label (digits and a few letters) with its vertical centre at `cy`, right-aligned to `right`;
/// kept inside `lo..hi` vertically.
fn label_right(img: &mut RgbImage, font: &Font, right: i32, cy: i32, lo: i32, hi: i32, s: &str, c: Rgb) {
    let (_, y0, _, y1) = font.glyph_bounds('0').unwrap_or((0, 0, 0, font.line_height()));
    let (top, bottom) = (y0, y1);
    let mut y = cy - (top + bottom) / 2;
    if y + top < lo {
        y = lo - top;
    }
    if y + bottom > hi {
        y = hi - bottom;
    }
    text(img, font, right - font.text_width(s), y, s, c);
}

/// The text cut to `max` pixels with an ellipsis.
pub fn fit(font: &Font, s: &str, max: i32) -> String {
    if font.text_width(s) <= max {
        return s.to_string();
    }
    let ell = if font.has('\u{2026}') { "\u{2026}" } else { "..." };
    let mut chars: Vec<char> = s.chars().collect();
    while !chars.is_empty() {
        chars.pop();
        let cand: String = chars.iter().collect::<String>().trim_end().to_string() + ell;
        if font.text_width(&cand) <= max {
            return cand;
        }
    }
    String::new()
}

/// The text shortened to `max` pixels with an ellipsis in the middle, keeping the start and the end
/// (the whole extension when it is short).
pub fn fit_middle(font: &Font, s: &str, max: i32) -> String {
    if font.text_width(s) <= max {
        return s.to_string();
    }
    let ell = if font.has('\u{2026}') { "\u{2026}" } else { "..." };
    let chars: Vec<char> = s.chars().collect();
    let ext_len = match chars.iter().rposition(|&c| c == '.') {
        Some(p) if p > 0 && chars.len() - p <= 6 => chars.len() - p,
        _ => 0,
    };
    let body = &chars[..chars.len() - ext_len];
    let ext: String = chars[chars.len() - ext_len..].iter().collect();
    let sep = |c: char| matches!(c, '.' | '-' | '_') || c.is_whitespace();
    for keep in (0..body.len()).rev() {
        let (head_n, tail_n) = (keep.div_ceil(2), keep / 2);
        let head: String = body[..head_n].iter().collect();
        let tail: String = body[body.len() - tail_n..].iter().collect();
        let cand = format!("{}{}{}{}", head.trim_end_matches(sep), ell, tail.trim_start_matches(sep), ext);
        if font.text_width(&cand) <= max {
            return cand;
        }
    }
    fit(font, s, max)
}

// ---------------------------------------------------------------- time axis

/// The distance between two labels of the time axis: the smallest nice interval that leaves at least
/// `min_px` between them.
pub fn tick_interval(secs_per_px: f64, min_px: f64) -> f64 {
    const NICE: [f64; 27] = [
        0.001, 0.002, 0.005, 0.01, 0.02, 0.05, 0.1, 0.2, 0.5, 1.0, 2.0, 5.0, 10.0, 15.0, 30.0, 60.0, 120.0, 300.0,
        600.0, 900.0, 1800.0, 3600.0, 7200.0, 10800.0, 21600.0, 43200.0, 86400.0,
    ];
    for c in NICE {
        if c / secs_per_px >= min_px {
            return c;
        }
    }
    let mut c = 86400.0;
    while c / secs_per_px < min_px {
        c *= 2.0;
    }
    c
}

/// `H:MM:SS` or `M:SS`, with `.mmm` under a second.
pub fn format_tick(t: f64, interval: f64, hours: bool) -> String {
    let ms = (t.max(0.0) * 1000.0).round() as u64;
    let (h, m, s, milli) = (ms / 3_600_000, ms / 60_000 % 60, ms / 1000 % 60, ms % 1000);
    let base = if hours { format!("{h}:{m:02}:{s:02}") } else { format!("{}:{s:02}", ms / 60_000) };
    if interval < 1.0 { format!("{base}.{milli:03}") } else { base }
}

/// `H:MM:SS`, with `.mmm` when it is not a whole second.
pub fn format_range_time(t: f64) -> String {
    let ms = (t.max(0.0) * 1000.0).round() as u64;
    let base = format!("{}:{:02}:{:02}", ms / 3_600_000, ms / 60_000 % 60, ms / 1000 % 60);
    if ms % 1000 == 0 { base } else { format!("{base}.{:03}", ms % 1000) }
}

// ---------------------------------------------------------------- the picture

/// Draws the whole picture. `tracks` hold `layout.cols` columns each.
pub fn render(lay: &Layout, header: &Header, tracks: &[TrackCols; 2], start: f64, end: f64) -> RgbImage {
    let mut img = RgbImage::from_pixel(lay.w, lay.h, ImgRgb(PAGE_BG));
    let font = font_of;

    draw_header(&mut img, lay, header);
    draw_panes(&mut img, lay, tracks);
    draw_axes(&mut img, lay, &font(AXIS_FONT), start, end);

    // Footer: the repository, at the bottom right.
    let f = font(AXIS_FONT);
    let y = lay.h as i32 - MARGIN as i32 - f.line_height();
    text(&mut img, &f, lay.w as i32 - MARGIN as i32 - f.text_width(REPO_URL), y, REPO_URL, DIM_GREY);
    img
}

/// Where the header's parts go: the right edge of the left block, the left edge of the legend (the swatch column)
/// and the legend names, shortened to fit.
struct HeaderPlan {
    text_x: i32,
    left_right: i32,
    legend_x: i32,
    labels: [String; 2],
    settings: String,
}

fn version_text() -> String {
    format!("pearl {}", env!("CARGO_PKG_VERSION"))
}

fn plan_header(w: u32, header: &Header) -> HeaderPlan {
    let (title, version, settings_font, legend) =
        (font_of(TITLE_FONT), font_of(VERSION_FONT), font_of(SETTINGS_FONT), font_of(LEGEND_FONT));
    let right = w as i32 - MARGIN as i32;
    let text_x = MARGIN as i32 + left_block_h() + ICON_GAP;
    let title_end = text_x + title.text_width("spectrocomp") + TITLE_GAP + version.text_width(&version_text());
    let settings = fit(&settings_font, &header.settings, (right - text_x - BLOCK_GAP - SWATCH - SWATCH_GAP - 200).max(160));
    let left_right = title_end.max(text_x + settings_font.text_width(&settings));
    let suffix = |t: usize| if t == 0 { String::new() } else { format!(" (track {t})") };
    let suffixes = [suffix(header.tracks[0]), suffix(header.tracks[1])];
    let both = legend.text_width("both");
    // The names get the space between the left block and the right margin; the widest row sets the block's edge.
    let room = (right - left_right - BLOCK_GAP - SWATCH - SWATCH_GAP).max(120);
    let labels: [String; 2] = [0, 1].map(|i| {
        let max = (room - legend.text_width(&suffixes[i])).max(60);
        fit_middle(&legend, &header.names[i], max) + &suffixes[i]
    });
    let widest = labels.iter().map(|l| legend.text_width(l)).max().unwrap_or(0).max(both);
    HeaderPlan { text_x, left_right, legend_x: right - (SWATCH + SWATCH_GAP + widest), labels, settings }
}

fn draw_header(img: &mut RgbImage, lay: &Layout, header: &Header) {
    let top = HEADER_TOP as i32;
    let x0 = MARGIN as i32;
    let plan = plan_header(lay.w, header);
    let (title, version, settings_font, legend) =
        (font_of(TITLE_FONT), font_of(VERSION_FONT), font_of(SETTINGS_FONT), font_of(LEGEND_FONT));
    draw_icon(img, i64::from(x0), i64::from(top), left_block_h() as u32);

    debug_assert!(plan.left_right <= plan.legend_x);
    let tx = plan.text_x;
    text(img, &title, tx, top, "spectrocomp", WHITE);
    let vx = tx + title.text_width("spectrocomp") + TITLE_GAP;
    text_at_baseline(img, &version, vx, top + title.ascent(), &version_text(), GREY);
    text(img, &settings_font, tx, top + title.line_height() + LINE_GAP, &plan.settings, GREY);

    // The legend: three rows, swatches in one column, names after them.
    let items: [(Rgb, &str); 3] = [(TRACK1, &plan.labels[0]), (TRACK2, &plan.labels[1]), (HT_IMPROVED_BOTH, "both")];
    let row_h = legend_row_h();
    for (i, (color, label)) in items.into_iter().enumerate() {
        let y = top + i as i32 * (row_h + ROW_GAP);
        rounded_rect(img, plan.legend_x, y + (row_h - SWATCH) / 2, SWATCH, SWATCH, 5.0, color);
        text(img, &legend, plan.legend_x + SWATCH + SWATCH_GAP, y + (row_h - legend.line_height()) / 2, label, WHITE);
    }
}

/// The pixel loops of hdsync: spectrogram, level meter and waveform of the two tracks overlaid.
fn draw_panes(img: &mut RgbImage, lay: &Layout, tracks: &[TrackCols; 2]) {
    let cols = lay.cols as usize;
    let x0 = lay.plot_x;
    let set = |img: &mut RgbImage, x: usize, y: u32, c: Rgb| img.put_pixel(x0 + x as u32, y, ImgRgb(c));

    // Spectrogram.
    let rows = lay.spec_h as usize;
    for y in 0..rows {
        for c in 0..cols {
            let v1 = tracks[0].vals[c * rows + y];
            let v2 = tracks[1].vals[c * rows + y];
            set(img, c, lay.spec_y + y as u32, spectrum::dark_pixel(v1, v2, HT_IMPROVED_BOTH));
        }
    }

    // Level meter: bars grow up from the bottom.
    let [m1, m2, mboth] = spectrum::meter_colors();
    let env_rows = lay.meter_h as usize;
    let levels: [Vec<f32>; 2] = [0, 1].map(|t| tracks[t].level_db.iter().map(|&db| spectrum::meter_level(db, env_rows)).collect());
    for ey in 0..env_rows {
        let dist = (env_rows - ey) as f32;
        for c in 0..cols {
            let px = match (levels[0][c] >= dist, levels[1][c] >= dist) {
                (false, false) => DARK_BG,
                (true, false) => m1,
                (false, true) => m2,
                (true, true) => mboth,
            };
            set(img, c, lay.meter_y + ey as u32, px);
        }
    }

    // Waveform: a bar from the lowest to the highest sample around the centre line.
    let wave_rows = lay.wave_h as usize;
    let half = wave_rows as f32 / 2.0;
    for wy in 0..wave_rows {
        let centre = wy as f32 + 0.5;
        let lit = |w: Option<(f32, f32)>| match w {
            Some((lo, hi)) => {
                let (mut top, mut bottom) = (half - hi * half, half - lo * half);
                if bottom - top < 1.0 {
                    let mid = (top + bottom) / 2.0;
                    (top, bottom) = (mid - 0.5, mid + 0.5);
                }
                centre >= top && centre < bottom
            }
            None => false,
        };
        for c in 0..cols {
            let px = match (lit(tracks[0].wave[c]), lit(tracks[1].wave[c])) {
                (false, false) => DARK_BG,
                (true, false) => m1,
                (false, true) => m2,
                (true, true) => mboth,
            };
            set(img, c, lay.wave_y + wy as u32, px);
        }
    }
}

fn draw_axes(img: &mut RgbImage, lay: &Layout, font: &Font, start: f64, end: f64) {
    let (x0, x1) = (lay.plot_x, lay.plot_x + lay.cols);
    let label_right_x = x0 as i32 - TICK as i32 - LABEL_GAP as i32;
    let tick = |img: &mut RgbImage, y: u32| hline(img, x0 - TICK - 1, x0 - 1, y, DIM_GREY, 1.0);

    // Labels that would touch an already drawn one of the same pane are left out (small images).
    let (_, gy0, _, gy1) = font.glyph_bounds('0').unwrap_or((0, 0, 0, font.line_height()));
    let min_dist = (gy1 - gy0 + 6).max(1);
    let mut drawn: Vec<(u8, i32)> = Vec::new();
    let mut label = |img: &mut RgbImage, pane: u8, y: u32, lo: u32, hi: u32, s: &str| {
        if drawn.iter().any(|&(p, d)| p == pane && (d - y as i32).abs() < min_dist) {
            return;
        }
        drawn.push((pane, y as i32));
        tick(img, y);
        label_right(img, font, label_right_x, y as i32, lo as i32 - 2, hi as i32 + 2, s, GREY);
    };

    // Spectrogram: 0 to 8 kHz, low frequencies at the bottom; the ends first.
    let (sy, sh) = (lay.spec_y, lay.spec_h);
    for k in [4u32, 0, 2, 1, 3] {
        let f = f64::from(k) * 2000.0;
        let y = (f64::from(sy) + (1.0 - f / spectrum::FMAX) * f64::from(sh)).round() as u32;
        let y = y.clamp(sy, sy + sh - 1);
        let s = if k == 4 { "8 kHz".to_string() } else { (k * 2).to_string() };
        label(img, 0, y, sy, sy + sh, &s);
    }

    // Level meter: 0 dB at the top, -60 at the bottom, faint lines between.
    let (my, mh) = (lay.meter_y, lay.meter_h);
    for db in [-12.0f32, -24.0, -36.0, -48.0] {
        let y = my + mh - 1 - (((db + spectrum::ENV_RANGE_DB) / spectrum::ENV_RANGE_DB) * (mh - 1) as f32).round() as u32;
        hline(img, x0, x1, y, WHITE, 0.07);
    }
    for (db, y) in [("0 dB", my), ("-60", my + mh - 1)] {
        label(img, 1, y, my, my + mh, db);
    }

    // Waveform: the centre line and the dashed lines at +-0.5 (-6 dBFS).
    let (wy, wh) = (lay.wave_y, lay.wave_h);
    let half = wh as f32 / 2.0;
    let centre_row = wy + (half - 1.0).ceil().max(0.0) as u32;
    hline(img, x0, x1, centre_row, WHITE, 0.16);
    for a in [-0.5f32, 0.5] {
        let y = (wy as f32 + half - a * half).floor() as u32;
        let y = y.clamp(wy, wy + wh - 1);
        let mut x = x0;
        while x < x1 {
            hline(img, x, (x + 8).min(x1), y, WHITE, 0.10);
            x += 16;
        }
        label(img, 2, y, wy, wy + wh, "-6");
    }

    // Time axis under the plot.
    let bottom = lay.plot_bottom();
    let span = end - start;
    let interval = tick_interval(span / f64::from(lay.cols), MIN_LABEL_PX);
    let hours = start.abs().max(end.abs()) >= 3600.0;
    let first = (start / interval - 1e-9).ceil() as i64;
    let last = (end / interval + 1e-9).floor() as i64;
    for k in first..=last {
        let t = k as f64 * interval;
        let x = f64::from(x0) + (t - start) / span * f64::from(lay.cols);
        let xi = (x.floor() as i64).clamp(i64::from(x0), i64::from(x1) - 1) as u32;
        vline(img, xi, bottom + 1, bottom + 1 + TICK + 1, DIM_GREY, 1.0);
        let s = format_tick(t, interval, hours);
        let w = font.text_width(&s);
        let lx = (xi as i32 - w / 2).clamp(MARGIN as i32, (lay.w as i32 - w - MARGIN as i32).max(MARGIN as i32));
        text(img, font, lx, (bottom + TICK + 6) as i32, &s, GREY);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nice_intervals() {
        const MIN: f64 = 110.0;
        // 1800 px for 10 minutes: 0.333 s/px, labels need 36.7 s: one minute.
        assert_eq!(tick_interval(600.0 / 1800.0, MIN), 60.0);
        // 5 seconds over 1800 px: 0.0028 s/px, 0.3 s: 0.5 s.
        assert_eq!(tick_interval(5.0 / 1800.0, MIN), 0.5);
        // 2 hours: 4 s/px, 440 s: 10 minutes.
        assert_eq!(tick_interval(7200.0 / 1800.0, MIN), 600.0);
        // 60 s: 0.033 s/px, 3.7 s: 5 s.
        assert_eq!(tick_interval(60.0 / 1800.0, MIN), 5.0);
        // A week: beyond the list.
        assert!(tick_interval(7.0 * 86400.0 / 1000.0, MIN) >= 86400.0);
        for span in [0.01, 0.7, 3.0, 45.0, 600.0, 4000.0, 9000.0, 50000.0] {
            let spp = span / 1800.0;
            let iv = tick_interval(spp, MIN);
            assert!(iv / spp >= MIN);
        }
    }

    #[test]
    fn tick_labels() {
        assert_eq!(format_tick(0.0, 60.0, false), "0:00");
        assert_eq!(format_tick(125.0, 5.0, false), "2:05");
        assert_eq!(format_tick(3725.0, 5.0, true), "1:02:05");
        assert_eq!(format_tick(0.5, 0.5, false), "0:00.500");
        assert_eq!(format_tick(3600.25, 0.25, true), "1:00:00.250");
        assert_eq!(format_range_time(600.0), "0:10:00");
        assert_eq!(format_range_time(5.25), "0:00:05.250");
    }

    #[test]
    fn layout_fits() {
        for (w, h) in [(1920, 1080), (1280, 720), (1700, 800), (3840, 2160)] {
            let l = layout(w, h);
            assert_eq!(l.plot_x + l.cols + MARGIN, w);
            assert!(l.plot_bottom() + TIME_AXIS_H + FOOTER_H <= h, "{w}x{h}");
            assert!(l.spec_y + l.spec_h + GAP == l.meter_y);
            assert!(l.meter_y + l.meter_h + GAP == l.wave_y);
            assert!(l.meter_h >= 20 && l.wave_h >= 20);
        }
        let l = layout(1920, 1080);
        assert_eq!(l.cols, 1920 - 2 * MARGIN - axis_w());
        // The smallest picture still has a usable plot.
        let s = layout(1280, 720);
        assert_eq!(s.plot_x, MARGIN + axis_w());
        // The header fits above the plot.
        for (w, h) in [(1280, 720), (3840, 2160)] {
            let l = layout(w, h);
            assert_eq!(l.spec_y, HEADER_TOP + header_h() + HEADER_GAP);
            let head = Header { names: ["a.flac".into(), "b.flac".into()], tracks: [0, 0], settings: "untouched".into() };
            let p = plan_header(w, &head);
            assert!(p.left_right + BLOCK_GAP <= p.legend_x, "{w}");
        }
        assert!(s.spec_h >= 200 && s.cols >= 1000, "{s:?}");
        let total = (l.spec_h + l.meter_h + l.wave_h) as f64;
        assert!((l.spec_h as f64 / total - 0.65).abs() < 0.01);
        assert!((l.wave_h as f64 / total - 0.20).abs() < 0.01);
    }

    #[test]
    fn text_is_cut_with_an_ellipsis() {
        let f = Font::from_bytes(INTER, 24.0).unwrap();
        let s = "Breaking.Bad.S02E01.1080p.BluRay.DTS.x264.HUN.ENG-prldm.mkv";
        let cut = fit(&f, s, 400);
        assert!(f.text_width(&cut) <= 400);
        assert!(cut.ends_with('\u{2026}'), "{cut}");
        assert_eq!(fit(&f, "a.mkv", 400), "a.mkv");
        for c in ['\u{2026}', '\u{2192}', '\u{2013}', '\u{b7}'] {
            assert!(f.has(c), "{c}");
        }
    }

    #[test]
    fn long_names_are_shortened_beside_the_left_block() {
        let long = "Breaking.Bad.S02E01.1080p.BluRay.DTS.x264.HUN.ENG-prldm.flac";
        let head = Header {
            names: ["a.flac".into(), long.into()],
            tracks: [0, 2],
            settings: "resampled 25 fps \u{2192} 23.976 fps \u{b7} delay 120 ms \u{b7} 0:00:00 \u{2013} 0:01:00".into(),
        };
        let legend = font_of(LEGEND_FONT);
        for w in [1280u32, 1920, 3840] {
            let p = plan_header(w, &head);
            assert!(p.labels[1].ends_with(" (track 2)"));
            assert!(p.left_right + BLOCK_GAP <= p.legend_x, "{w}: {} {}", p.left_right, p.legend_x);
            let right = w as i32 - MARGIN as i32;
            assert!(p.legend_x + SWATCH + SWATCH_GAP + legend.text_width(&p.labels[1]) <= right, "{w}");
        }
        let l = &plan_header(1280, &head).labels[1];
        assert!(l.contains('\u{2026}'));
        assert!(l.starts_with("Brea"), "{l}");
        assert!(l.ends_with(".flac (track 2)"), "{l}");
    }

    #[test]
    fn fit_middle_keeps_start_and_extension() {
        let font = font_of(LEGEND_FONT);
        let long = "Breaking.Bad.S02E01.1080p.BluRay.DTS.x264.HUN.ENG-prldm.flac";
        let full = font.text_width(long);
        let r = fit_middle(&font, long, full * 2 / 3);
        assert!(r.starts_with("Breaking") && r.ends_with(".flac") && r.contains('\u{2026}'), "{r}");
        assert!(font.text_width(&r) <= full * 2 / 3);
        assert_eq!(fit_middle(&font, "a.mkv", 1000), "a.mkv");
        for max in (full / 3..full).step_by(7) {
            let r = fit_middle(&font, long, max);
            assert!(font.text_width(&r) <= max, "{r}");
            let cs: Vec<char> = r.chars().collect();
            let i = cs.iter().position(|&c| c == '\u{2026}').unwrap();
            assert!(!matches!(cs[i - 1], '.' | '-' | '_' | ' '), "{r}");
            assert!(!matches!(cs[i + 1], '.' | '-' | '_' | ' '), "{r}");
        }
        let ext_only = font.text_width("\u{2026}.flac");
        let r = fit_middle(&font, long, ext_only);
        assert!(font.text_width(&r) <= ext_only, "{r}");
        for max in [-5, 0, 1, 5, 20] {
            assert!(font.text_width(&fit_middle(&font, long, max)) <= max.max(0));
        }
    }

    #[test]
    fn rounded_rect_is_solid_inside() {
        let mut img = RgbImage::from_pixel(20, 20, ImgRgb([0, 0, 0]));
        rounded_rect(&mut img, 4, 4, 12, 12, 3.0, [200, 100, 50]);
        assert_eq!(img.get_pixel(10, 10).0, [200, 100, 50]);
        assert_eq!(img.get_pixel(4, 4).0, [0, 0, 0]);
        assert_eq!(img.get_pixel(1, 1).0, [0, 0, 0]);
    }

    #[test]
    fn renders_a_picture() {
        let lay = layout(1280, 720);
        let cols = lay.cols as usize;
        let mk = |v: u8, db: f32, wave: Option<(f32, f32)>| TrackCols {
            vals: vec![v; cols * lay.spec_h as usize],
            level_db: vec![db; cols],
            wave: vec![wave; cols],
        };
        let tracks = [mk(255, 0.0, Some((-1.0, 1.0))), mk(255, -30.0, Some((-0.2, 0.2)))];
        let header = Header { names: ["a.mkv".into(), "b.mkv".into()], tracks: [0, 1], settings: "untouched".into() };
        let img = render(&lay, &header, &tracks, 0.0, 60.0);
        assert_eq!((img.width(), img.height()), (1280, 720));
        // The spectrogram overlap, the meter's overlap at the bottom and the first track alone at the top.
        let at = |x: u32, y: u32| img.get_pixel(x, y).0;
        assert_eq!(at(lay.plot_x + 5, lay.spec_y + 5), HT_IMPROVED_BOTH);
        assert_eq!(at(lay.plot_x + 5, lay.meter_y + lay.meter_h - 1), HT_IMPROVED_BOTH);
        assert_eq!(at(lay.plot_x + 5, lay.meter_y + 1), [215, 0, 0]);
        assert_eq!(at(lay.plot_x + 5, lay.wave_y + 1), [215, 0, 0]);
        assert_eq!(at(0, 0), PAGE_BG);
    }
}
