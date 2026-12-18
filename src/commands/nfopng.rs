use crate::font::{self, Font};
use crate::markup::escape;
use crate::{cli, cp437, reprintln, ui};
use image::{Rgb, RgbImage};
use std::collections::HashMap;
use std::io::{IsTerminal, Read, Write};
use std::path::PathBuf;

pub static SPEC: cli::Spec = cli::Spec {
    name: "nfopng",
    about: "render an NFO file to PNG",
    args: &[cli::Arg::new("INPUT", &["NFO file, [bold color(231)]-[/bold color(231)] reads stdin"])],
    opts: &[
        cli::Opt::val("-o", "--output", "FILE", &["output PNG, [bold color(231)]-[/bold color(231)] writes to stdout"])
            .default_help("[bold color(231)]<name>.png[/bold color(231)] in the current directory, stdout for stdin")
            .no_config(),
        cli::Opt::val("-min", "--min-brightness", "N", &["brightness of the background and the dimmest shade (0-255)"])
            .default("30"),
        cli::Opt::val("-max", "--max-brightness", "N", &["brightness of the text and the brightest shade (0-255)"])
            .default("200"),
        cli::Opt::val("-b", "--border", "PX", &["border width around the text"]).default("8"),
        cli::Opt::flag("-dcb", "--disable-custom-blocks", &["draw block characters with the font"]),
        cli::Opt::flag("-dcl", "--disable-custom-lines", &["draw line characters with the font"]),
        cli::Opt::val("-f", "--font", "NAME", &["font to use"]).default("FiraCode").choices(font::NAMES),
    ],
    notes: &[],
};

/// Box-drawing characters as arms (left, right, up, down): 0 none, 1 single, 2 double.
const BOXES: &[(char, [u8; 4])] = &[
    ('─', [1, 1, 0, 0]), ('│', [0, 0, 1, 1]), ('┌', [0, 1, 0, 1]), ('┐', [1, 0, 0, 1]),
    ('└', [0, 1, 1, 0]), ('┘', [1, 0, 1, 0]), ('├', [0, 1, 1, 1]), ('┤', [1, 0, 1, 1]),
    ('┬', [1, 1, 0, 1]), ('┴', [1, 1, 1, 0]), ('┼', [1, 1, 1, 1]),
    ('═', [2, 2, 0, 0]), ('║', [0, 0, 2, 2]), ('╒', [0, 2, 0, 1]), ('╓', [0, 1, 0, 2]),
    ('╔', [0, 2, 0, 2]), ('╕', [2, 0, 0, 1]), ('╖', [1, 0, 0, 2]), ('╗', [2, 0, 0, 2]),
    ('╘', [0, 2, 1, 0]), ('╙', [0, 1, 2, 0]), ('╚', [0, 2, 2, 0]), ('╛', [2, 0, 1, 0]),
    ('╜', [1, 0, 2, 0]), ('╝', [2, 0, 2, 0]), ('╞', [0, 2, 1, 1]), ('╟', [0, 1, 2, 2]),
    ('╠', [0, 2, 2, 2]), ('╡', [2, 0, 1, 1]), ('╢', [1, 0, 2, 2]), ('╣', [2, 0, 2, 2]),
    ('╤', [2, 2, 0, 1]), ('╥', [1, 1, 0, 2]), ('╦', [2, 2, 0, 2]), ('╧', [2, 2, 1, 0]),
    ('╨', [1, 1, 2, 0]), ('╩', [2, 2, 2, 0]), ('╪', [2, 2, 1, 1]), ('╫', [1, 1, 2, 2]),
    ('╬', [2, 2, 2, 2]),
];

/// Stroke geometry of an axis in the 16x32 cell: cell length along the axis, and the single stroke and
/// the double stroke span across it (a double line is two 2 px strokes with a 2 px gap).
struct Axis {
    len: i32,
    single: (i32, i32),
    double: (i32, i32),
}

const HORIZONTAL: Axis = Axis { len: 16, single: (14, 18), double: (13, 19) };
const VERTICAL: Axis = Axis { len: 32, single: (6, 10), double: (5, 11) };

/// Rectangles (along start, along end, across start, across end) of the two arms of one axis.
/// `main` = kinds of its (negative, positive) arms, `perp` = kinds of the perpendicular axis' arms;
/// `perp_axis` gives the span of the perpendicular strokes along `main`.
fn axis_strokes(ax: &Axis, main: [u8; 2], perp: [u8; 2], perp_axis: &Axis) -> Vec<(i32, i32, i32, i32)> {
    let (p0, p1) = if perp.contains(&2) { perp_axis.double } else { perp_axis.single };
    let mut v = Vec::new();
    for (arm, &kind) in main.iter().enumerate() {
        let pos = arm == 1;
        let strokes: Vec<(i32, i32, usize)> = match kind {
            0 => continue,
            1 => vec![(ax.single.0, ax.single.1, 0)],
            _ => vec![(ax.double.0, ax.double.0 + 2, 0), (ax.double.1 - 2, ax.double.1, 1)],
        };
        for (c0, c1, side) in strokes {
            // where the stroke ends at the junction
            let inner = kind == 2 && perp[side] == 2;
            let e = match (pos, inner) {
                (false, true) => p0 + 2,
                (true, true) => p1 - 2,
                (false, false) => p1,
                (true, false) => p0,
            };
            let (a0, a1) = if pos { (e, ax.len) } else { (0, e) };
            v.push((a0, a1, c0, c1));
        }
    }
    v
}

fn box_cell(arms: [u8; 4], bg: Rgb<u8>, fg: Rgb<u8>) -> RgbImage {
    let mut img = cell(16, bg);
    for (x0, x1, y0, y1) in axis_strokes(&HORIZONTAL, [arms[0], arms[1]], [arms[2], arms[3]], &VERTICAL) {
        rect(&mut img, x0 as u32, y0 as u32, (x1 - x0) as u32, (y1 - y0) as u32, fg);
    }
    for (y0, y1, x0, x1) in axis_strokes(&VERTICAL, [arms[2], arms[3]], [arms[0], arms[1]], &HORIZONTAL) {
        rect(&mut img, x0 as u32, y0 as u32, (x1 - x0) as u32, (y1 - y0) as u32, fg);
    }
    img
}

/// Blends `fg` over a pixel with the coverage.
fn blend(img: &mut RgbImage, x: i32, y: i32, cov: f32, fg: Rgb<u8>) {
    if x < 0 || y < 0 || x >= img.width() as i32 || y >= img.height() as i32 {
        return;
    }
    let p = img.get_pixel_mut(x as u32, y as u32);
    let cov = cov.clamp(0.0, 1.0);
    for k in 0..3 {
        p.0[k] = (f32::from(p.0[k]) * (1.0 - cov) + f32::from(fg.0[k]) * cov).round() as u8;
    }
}

/// Characters of CP437 that none of the fonts have, drawn by hand: `◘ ∟ ↨`. `band` is the (top, bottom)
/// pixel rows of a capital letter in the base font.
fn custom_glyph(ch: char, band: (i32, i32), bg: Rgb<u8>, fg: Rgb<u8>) -> Option<RgbImage> {
    let (top, bot) = band;
    let mut img = cell(16, bg);
    match ch {
        '◘' => {
            // inverse bullet: a filled cell with a round hole
            let (cx, cy, r) = (8.0f32, 16.0f32, 4.5f32);
            for y in 0..32 {
                for x in 0..16 {
                    let d = ((x as f32 + 0.5 - cx).powi(2) + (y as f32 + 0.5 - cy).powi(2)).sqrt();
                    blend(&mut img, x, y, (d - r + 0.5).clamp(0.0, 1.0), fg);
                }
            }
        }
        '∟' => {
            rect(&mut img, 3, top as u32, 2, (bot - top) as u32, fg);
            rect(&mut img, 3, (bot - 2) as u32, 10, 2, fg);
        }
        '↨' => {
            // up-down arrow on a base line
            let (head_h, line_y) = (5, bot - 2);
            let (a0, a1) = (top, line_y - 2);
            rect(&mut img, 7, a0 as u32, 2, (a1 - a0) as u32, fg);
            for i in 0..head_h {
                let hw = (i + 1) as u32;
                rect(&mut img, 8 - hw, (a0 + i) as u32, hw * 2, 1, fg);
                rect(&mut img, 8 - hw, (a1 - 1 - i) as u32, hw * 2, 1, fg);
            }
            rect(&mut img, 3, line_y as u32, 10, 2, fg);
        }
        _ => return None,
    }
    Some(img)
}

fn gray(v: u8) -> Rgb<u8> {
    Rgb([v, v, v])
}

/// Fills a rectangle, clipped to the image.
fn rect(img: &mut RgbImage, x: u32, y: u32, w: u32, h: u32, c: Rgb<u8>) {
    for yy in y..(y + h).min(img.height()) {
        for xx in x..(x + w).min(img.width()) {
            img.put_pixel(xx, yy, c);
        }
    }
}

fn cell(w: u32, bg: Rgb<u8>) -> RgbImage {
    RgbImage::from_pixel(w, 32, bg)
}

/// Draws `ch` with the first font in `chain` that has it; false if none does.
fn draw_first(chain: &[&Font], ch: char, bg: Rgb<u8>, fg: Rgb<u8>) -> Option<RgbImage> {
    let f = chain.iter().find(|f| f.has(ch))?;
    let mut img = cell(16, bg);
    f.draw_text(&mut img, 0, 0, &ch.to_string(), fg);
    Some(img)
}

/// Draws every character of `chars` into a cell. `chain` is the font fallback order.
fn build_cells(
    chars: &std::collections::BTreeSet<char>,
    chain: &[&Font],
    c: [Rgb<u8>; 5],
    blocks: bool,
    lines: bool,
) -> HashMap<char, RgbImage> {
    let mut cells = HashMap::new();
    let mut missing = 0;
    let band = chain[0].glyph_bounds('H').map_or((6, 24), |(_, y0, _, y1)| (y0, y1));
    for &ch in chars {
        if blocks {
            let shade = match ch {
                '░' => Some(c[1]),
                '▒' => Some(c[2]),
                '▓' => Some(c[3]),
                '█' => Some(c[4]),
                _ => None,
            };
            let part = match ch {
                '▌' => Some((0, 0, 8, 32)),
                '▐' => Some((8, 0, 8, 32)),
                '▀' => Some((0, 0, 16, 16)),
                '▄' => Some((0, 16, 16, 16)),
                _ => None,
            };
            if let Some(col) = shade {
                cells.insert(ch, cell(16, col));
                continue;
            }
            if let Some((x, y, w, h)) = part {
                let mut img = cell(16, c[0]);
                rect(&mut img, x, y, w, h, c[4]);
                cells.insert(ch, img);
                continue;
            }
        }
        if lines {
            if ch == '■' {
                let mut img = cell(16, c[0]);
                rect(&mut img, 2, 10, 12, 12, c[4]);
                cells.insert(ch, img);
                continue;
            }
            if let Some((_, arms)) = BOXES.iter().find(|(b, _)| *b == ch) {
                cells.insert(ch, box_cell(*arms, c[0], c[4]));
                continue;
            }
        }
        match custom_glyph(ch, band, c[0], c[4]).or_else(|| draw_first(chain, ch, c[0], c[4])) {
            Some(img) => {
                cells.insert(ch, img);
            }
            None => missing += 1,
        }
    }
    if missing > 0 {
        ui::warn(&format!("{missing} characters are missing from all fonts and were skipped"));
    }
    cells
}

fn render(nfo: &str, border: u32, c: [Rgb<u8>; 5], cells: &HashMap<char, RgbImage>) -> Option<RgbImage> {
    // re.sub(r"^\s*\n", "", nfo)
    let lead = nfo.len() - nfo.trim_start().len();
    let nfo = match nfo[..lead].rfind('\n') {
        Some(i) => &nfo[i + 1..],
        None => nfo,
    };
    let nfo = nfo.trim_end();
    let normalized = nfo.replace("\r\n", "\n").replace('\r', "\n");
    let lines: Vec<&str> = normalized.split('\n').map(str::trim_end).collect();
    let cols = lines.iter().map(|l| l.chars().count()).max().unwrap_or(0) as u32;
    if nfo.is_empty() || cols == 0 {
        return None;
    }
    let mut inner = RgbImage::from_pixel(cols * 16, lines.len() as u32 * 32, c[0]);
    for (row, line) in lines.iter().enumerate() {
        let y = row as u32 * 32;
        for (col, ch) in line.chars().enumerate() {
            let x = col as u32 * 16;
            if ch == ' ' {
                continue;
            }
            if let Some(cell) = cells.get(&ch) {
                image::imageops::replace(&mut inner, cell, i64::from(x), i64::from(y));
            }
        }
    }
    let mut out = RgbImage::from_pixel(inner.width() + 2 * border, inner.height() + 2 * border, c[0]);
    image::imageops::replace(&mut out, &inner, i64::from(border), i64::from(border));
    Some(out)
}

pub fn run(m: &cli::Matches) -> i32 {
    let min = m.parsed::<i64>("--min-brightness").unwrap_or(30).clamp(0, 255);
    let max = m.parsed::<i64>("--max-brightness").unwrap_or(200).clamp(0, 255);
    let border = m.parsed::<u32>("--border").unwrap_or(8);
    let step = (max - min) as f64 / 4.0;
    let shade = |k: f64| gray((min as f64 + k * step) as i64 as u8);
    let c = [gray(min as u8), shade(1.0), shade(2.0), shade(3.0), gray(max as u8)];

    let font_arg = m.value("--font").unwrap_or("FiraCode");
    let Some((font_name, _)) = font::find(font_arg) else {
        ui::error(&format!("unknown font {}", escape(font_arg)));
        return 1;
    };
    // chosen font first, then the others in a fixed order
    let mut names = vec![font_name];
    for &n in font::NAMES {
        if !names.contains(&n) {
            names.push(n);
        }
    }
    let loaded: Option<Vec<Font>> = names.iter().map(|n| Font::for_cell(n)).collect();
    let Some(fonts) = loaded else {
        ui::error("could not load the fonts");
        return 1;
    };
    let chain: Vec<&Font> = fonts.iter().collect();

    let input = m.paths().remove(0);
    let from_stdin = input.as_os_str() == "-";
    let bytes = if from_stdin {
        let mut b = Vec::new();
        std::io::stdin().read_to_end(&mut b).map(|_| b)
    } else {
        std::fs::read(&input)
    };
    let bytes = match bytes {
        Ok(b) => b,
        Err(e) => {
            ui::error(&format!("could not read {}: {}", ui::name(&input), escape(&e.to_string())));
            return 1;
        }
    };
    let nfo = cp437::decode_nfo(&bytes);
    let chars: std::collections::BTreeSet<char> = nfo.chars().filter(|ch| !ch.is_whitespace()).collect();
    let cells = build_cells(
        &chars,
        &chain,
        c,
        !m.flag("--disable-custom-blocks"),
        !m.flag("--disable-custom-lines"),
    );
    let Some(img) = render(&nfo, border, c, &cells) else {
        ui::error(&format!("{} is empty", ui::name(&input)));
        return 1;
    };
    let mut png = Vec::new();
    if let Err(e) = img.write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png) {
        ui::error(&format!("could not encode the PNG: {}", escape(&e.to_string())));
        return 1;
    }

    let output: Option<PathBuf> = match m.value("--output") {
        Some("-") => None,
        Some(o) => Some(PathBuf::from(o)),
        None if from_stdin => None,
        None => Some(crate::util::out_in_cwd(&input, ".png")),
    };
    match output {
        None => {
            if std::io::stdout().is_terminal() {
                ui::error("not writing a PNG to a terminal, redirect the output to a file");
                return 1;
            }
            let mut out = std::io::stdout().lock();
            if let Err(e) = out.write_all(&png).and_then(|_| out.flush()) {
                ui::error(&format!("could not write to stdout: {}", escape(&e.to_string())));
                return 1;
            }
        }
        Some(path) => {
            if let Err(e) = std::fs::write(&path, &png) {
                ui::error(&format!("could not write {}: {}", ui::name(&path), escape(&e.to_string())));
                return 1;
            }
            reprintln!("{} -> {}", ui::name(&input), ui::name(&path));
        }
    }
    0
}
