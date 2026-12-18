use crate::markup::escape;
use crate::{cli, cp437, reprint, reprintln, ui};
use std::path::Path;

pub static SPEC: cli::Spec = cli::Spec {
    name: "img2ansi",
    about: "convert images to block character art",
    args: &[cli::Arg::new("IMAGE", &["input image(s), output goes to the current directory as [bold color(231)]<name>.txt[/bold color(231)] (or [bold color(231)].nfo[/bold color(231)])"]).multiple()],
    opts: &[
        cli::Opt::val("-s", "--char-size", "WxH", &["size of the area one character represents"]).default("8x16"),
        cli::Opt::flag("-d", "--dither", &["use Floyd-Steinberg dithering"]),
        cli::Opt::val(
            "-t",
            "--threshold",
            "PERCENT",
            &["brightness difference in percent needed for half blocks"],
        )
        .default("20"),
        cli::Opt::val("-min", "--min-brightness", "N", &["brightness mapped to the darkest character"]).default("0"),
        cli::Opt::val("-max", "--max-brightness", "N", &["brightness mapped to the brightest character"]).default("170"),
        cli::Opt::flag("-n", "--nfo", &["write a CP437 .nfo instead of a UTF-8 .txt"]),
    ],
    notes: &[],
};

struct Params {
    cw: usize,
    ch: usize,
    dither: bool,
    min: f64,
    max: f64,
    d1: f64,
    d2: f64,
    keys: [f64; 5],
}

const CHARS: [char; 5] = [' ', '░', '▒', '▓', '█'];

fn parse_size(s: &str) -> Option<(usize, usize)> {
    let (w, h) = s.split_once('x')?;
    Some((w.trim().parse().ok()?, h.trim().parse().ok()?))
}

/// Integral image: (w+1)*(h+1) sums.
fn integral(luma: &[u8], w: usize, h: usize) -> Vec<u64> {
    let s = w + 1;
    let mut t = vec![0u64; s * (h + 1)];
    for y in 0..h {
        let mut row = 0u64;
        for x in 0..w {
            row += u64::from(luma[y * w + x]);
            t[(y + 1) * s + x + 1] = t[y * s + x + 1] + row;
        }
    }
    t
}

struct Sums<'a> {
    t: &'a [u64],
    stride: usize,
}

impl Sums<'_> {
    /// Mean of the pixels in [x0,x1) x [y0,y1).
    fn mean(&self, x0: usize, y0: usize, x1: usize, y1: usize) -> f64 {
        let s = self.stride;
        let sum = self.t[y1 * s + x1] + self.t[y0 * s + x0] - self.t[y0 * s + x1] - self.t[y1 * s + x0];
        sum as f64 / ((x1 - x0) * (y1 - y0)) as f64
    }
}

impl Params {
    fn clamp(&self, num: f64) -> f64 {
        let (min, max) = (self.min, self.max);
        let lo = min + ((max - min) / 5.0 * 1.0 - ((max - min) / 10.0));
        let hi = min + ((max - min) / 5.0 * 5.0 - ((max - min) / 10.0));
        num.min(hi).max(lo)
    }

    fn determine_char(&self, sums: &Sums, px: usize, py: usize, error: f64) -> (char, f64) {
        let (cw, ch) = (self.cw, self.ch);
        let (wf, wc) = (cw / 2, cw.div_ceil(2));
        let (hf, hc) = (ch / 2, ch.div_ceil(2));
        let tl = sums.mean(px, py, px + wf, py + hf);
        let tr = sums.mean(px + wc, py, px + cw, py + hf);
        let bl = sums.mean(px, py + hc, px + wf, py + ch);
        let br = sums.mean(px + wc, py + hc, px + cw, py + ch);
        let l = (tl + bl) / 2.0;
        let t = (tl + tr) / 2.0;
        let r = (tr + br) / 2.0;
        let b = (bl + br) / 2.0;
        let mut old = (tl + tr + bl + br) / 4.0;
        old = self.clamp(old) + error;
        let mut best = 0;
        for i in 1..5 {
            if (self.keys[i] - old).abs() < (self.keys[best] - old).abs() {
                best = i;
            }
        }
        let new = self.keys[best];
        let error = old - new;
        let c = if (tl - tr).abs() < self.d2 && (bl - br).abs() < self.d2 && (t - b).abs() > self.d1 {
            if t > b { '▀' } else { '▄' }
        } else if (tl - bl).abs() < self.d2 && (tr - br).abs() < self.d2 && (l - r).abs() > self.d1 {
            if l > r { '▌' } else { '▐' }
        } else {
            CHARS[best]
        };
        (c, error)
    }
}

fn convert(path: &Path, p: &Params, nfo: bool) -> Result<(), String> {
    let img = image::open(path)
        .map_err(|e| format!("can't open {}: {}", ui::name(path), escape(&e.to_string())))?
        .to_rgb8();
    let (w, h) = (img.width() as usize, img.height() as usize);
    let luma: Vec<u8> = img
        .pixels()
        .map(|px| {
            let [r, g, b] = px.0;
            ((u32::from(r) * 19595 + u32::from(g) * 38470 + u32::from(b) * 7471 + 0x8000) >> 16) as u8
        })
        .collect();
    let table = integral(&luma, w, h);
    drop(luma);
    let sums = Sums { t: &table, stride: w + 1 };

    let lines = h / p.ch;
    let columns = w / p.cw;
    let name = ui::name(path);
    let mut row1 = vec![0.0f64; columns + 2];
    let mut row2 = vec![0.0f64; columns + 2];
    let mut qe = 0.0f64;
    let mut content = String::new();
    let mut py = 0;
    for l in 0..lines {
        let mut px = 0;
        for c in 0..columns {
            if p.dither {
                row1[c + 2] += qe * 7.0 / 16.0;
                row2[c] += qe * 3.0 / 16.0;
                row2[c + 1] += qe * 5.0 / 16.0;
                row2[c + 2] += qe * 1.0 / 16.0;
            }
            let (ch, e) = p.determine_char(&sums, px, py, row1[c + 2]);
            qe = e;
            content.push(ch);
            px += p.cw;
        }
        row1 = std::mem::replace(&mut row2, vec![0.0; columns + 2]);
        py += p.ch;
        let keep = content.trim_end_matches([' ', '\n']).len();
        content.truncate(keep);
        content.push('\n');
        reprint!("\r{name}: {:.2}%", (l + 1) as f64 / lines as f64 * 100.0);
    }

    let out = format!("{}{}", crate::util::stem(path), if nfo { ".nfo" } else { ".txt" });
    let data = if nfo { cp437::encode(&content).0 } else { content.into_bytes() };
    std::fs::write(&out, data)
        .map_err(|e| format!("can't write [bold cyan]{}[/bold cyan]: {}", escape(&out), escape(&e.to_string())))?;
    reprintln!("\r{name}: written to [bold cyan]{}[/bold cyan]", escape(&out));
    Ok(())
}

pub fn run(m: &cli::Matches) -> i32 {
    let size = m.value("--char-size").unwrap_or("8x16");
    let (cw, ch) = match parse_size(size) {
        Some((w, h)) if w >= 2 && h >= 2 => (w, h),
        _ => cli::usage_error(
            m.spec(),
            &format!("argument -s/--char-size: invalid value: '{}' (expected WxH, both at least 2)", escape(size)),
        ),
    };
    let threshold: f64 = m.parsed("--threshold").unwrap_or(20.0);
    if !(threshold > 0.0) || !threshold.is_finite() {
        cli::usage_error(m.spec(), "argument -t/--threshold: must be greater than 0");
    }
    let min: f64 = m.parsed("--min-brightness").unwrap_or(0.0);
    let max: f64 = m.parsed("--max-brightness").unwrap_or(170.0);
    if !(max > min) || !min.is_finite() || !max.is_finite() {
        cli::usage_error(m.spec(), "max brightness has to be greater than min brightness");
    }
    let d1 = (max - min) / (100.0 / threshold);
    let mut keys = [0.0; 5];
    for (i, k) in keys.iter_mut().enumerate() {
        *k = min + ((max - min) / 5.0 * (i + 1) as f64 - ((max - min) / 10.0));
    }
    let p = Params { cw, ch, dither: m.flag("--dither"), min, max, d1, d2: d1 / 2.0, keys };
    let nfo = m.flag("--nfo");
    let mut code = 0;
    for path in m.paths() {
        if let Err(e) = convert(&path, &p, nfo) {
            reprintln!("");
            ui::error(&e);
            code = 1;
        }
    }
    code
}
