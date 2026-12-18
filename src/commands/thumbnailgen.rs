use super::imagegen::{default_threads, progress_line, run_parallel};
use crate::font::Font;
use crate::markup::escape;
use crate::{cli, reprintln, tools, ui, util};
use image::{Rgb, RgbImage};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

pub static SPEC: cli::Spec = cli::Spec {
    name: "thumbnailgen",
    about: "make a thumbnail sheet of a video",
    args: &[cli::Arg::new("INPUT", &["input video(s)"]).multiple()],
    opts: &[
        cli::Opt::val("-c", "--columns", "N", &["tiles per row"]).default("4"),
        cli::Opt::val("-r", "--rows", "N", &["number of rows"]).default("15"),
        cli::Opt::val("-w", "--width", "PX", &["sheet width before the borders, a tile is width / columns wide"])
            .default("1600"),
        cli::Opt::val("-b", "--border", "PX", &["border around every tile"]).default("0"),
        cli::Opt::flag("-nt", "--no-timestamp", &["don't draw timestamps on the tiles"]),
        cli::Opt::val("-j", "--threads", "N", &["parallel extractions"])
            .default_help("available parallelism, at most [bold color(231)]8[/bold color(231)]"),
        cli::Opt::val("-o", "--output", "FILE", &["output PNG, only with one input"])
            .default_help("[bold color(231)]<name>_thumbnail.png[/bold color(231)] in the current directory")
            .no_config(),
    ],
    notes: &[],
};

fn frame(ffmpeg: &Path, input: &Path, secs: f64, tile_w: u32) -> Result<RgbImage, String> {
    let mut child = Command::new(ffmpeg)
        .args(["-v", "error", "-ss", &format!("{secs:.3}"), "-i"])
        .arg(input)
        .args(["-map", "0:v:0", "-frames:v", "1", "-vf"])
        .arg(format!("scale=trunc(iw*sar/2)*2:ih,scale={tile_w}:-2"))
        .args(["-f", "image2pipe", "-c:v", "png", "-"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("could not run ffmpeg: {e}"))?;
    let mut err = child.stderr.take().unwrap();
    let err_thread = std::thread::spawn(move || {
        let mut s = String::new();
        let _ = err.read_to_string(&mut s);
        s
    });
    let mut data = Vec::new();
    let _ = child.stdout.take().unwrap().read_to_end(&mut data);
    let status = child.wait().map_err(|e| e.to_string())?;
    let msg = err_thread.join().unwrap_or_default();
    if !status.success() || data.is_empty() {
        return Err(format!("ffmpeg failed to extract a frame: {}", msg.trim()));
    }
    image::load_from_memory(&data)
        .map(|i| i.to_rgb8())
        .map_err(|e| format!("could not decode a frame: {e}"))
}

fn stamp(img: &mut RgbImage, font: &Font, secs: f64) {
    let t = secs.floor() as u64;
    let text = format!("{:02}:{:02}:{:02}", t / 3600, t / 60 % 60, t % 60);
    let th = font.line_height();
    let (x, y) = (8, img.height() as i32 - th - 8);
    let (bx0, by0) = (x - 3, y - 3);
    let (bx1, by1) = (x + font.text_width(&text) + 3, y + th + 3);
    for py in by0.max(0)..by1.min(img.height() as i32) {
        for px in bx0.max(0)..bx1.min(img.width() as i32) {
            img.put_pixel(px as u32, py as u32, Rgb([0, 0, 0]));
        }
    }
    font.draw_text(img, x, y, &text, Rgb([255, 255, 255]));
}

struct Opts {
    cols: usize,
    rows: usize,
    tile_w: u32,
    border: u32,
    timestamp: bool,
    threads: usize,
}

fn process(input: &Path, output: &Path, o: &Opts, ffmpeg: &Path) -> Result<(), String> {
    let total = o.cols * o.rows;
    let duration = tools::probe_duration(input)?;
    let interval = duration / (total + 1) as f64;
    let font = Font::new("FiraCode", 14.0).ok_or("could not load the font")?;
    let name = ui::name(input);
    let tiles = run_parallel(
        total,
        o.threads,
        |i| {
            let pos = interval * (i + 1) as f64;
            let mut img = frame(ffmpeg, input, pos, o.tile_w)?;
            if o.timestamp {
                stamp(&mut img, &font, pos);
            }
            Ok(img)
        },
        |d, t| progress_line(&name, "Images", d, t),
    )?;
    reprintln!("");
    let (tw, th) = (tiles[0].width(), tiles[0].height());
    let b = o.border;
    let mut sheet = RgbImage::new(o.cols as u32 * (tw + 2 * b), o.rows as u32 * (th + 2 * b));
    for (i, tile) in tiles.iter().enumerate() {
        let x = (i % o.cols) as u32 * (tw + 2 * b) + b;
        let y = (i / o.cols) as u32 * (th + 2 * b) + b;
        image::imageops::replace(&mut sheet, tile, i64::from(x), i64::from(y));
    }
    sheet.save_with_format(output, image::ImageFormat::Png).map_err(|e| format!("could not write the PNG: {e}"))?;
    reprintln!("-> {}", ui::name(output));
    Ok(())
}

pub fn run(m: &cli::Matches) -> i32 {
    let spec = m.spec();
    let cols = m.parsed::<usize>("--columns").unwrap_or(4);
    let rows = m.parsed::<usize>("--rows").unwrap_or(15);
    let width = m.parsed::<u32>("--width").unwrap_or(1600);
    let border = m.parsed::<u32>("--border").unwrap_or(0);
    let threads = m.parsed::<usize>("--threads").unwrap_or_else(default_threads);
    if cols == 0 || rows == 0 {
        cli::usage_error(spec, "argument -c/--columns, -r/--rows: must be at least 1");
    }
    if threads == 0 {
        cli::usage_error(spec, "argument -j/--threads: must be at least 1");
    }
    let tile_w = width / cols as u32;
    if tile_w < 2 {
        cli::usage_error(spec, "argument -w/--width: too small for the number of columns");
    }
    let inputs = m.paths();
    let output = m.value("--output").map(PathBuf::from);
    if output.is_some() && inputs.len() > 1 {
        cli::usage_error(spec, "argument -o/--output: only allowed with one input");
    }
    let ffmpeg = tools::find("ffmpeg");
    tools::find("ffprobe");
    let o = Opts { cols, rows, tile_w, border, timestamp: !m.flag("--no-timestamp"), threads };
    let mut failed = false;
    for input in inputs {
        let out = output.clone().unwrap_or_else(|| util::out_in_cwd(&input, "_thumbnail.png"));
        if let Err(e) = process(&input, &out, &o, &ffmpeg) {
            reprintln!("");
            ui::error(&format!("{}: {}", ui::name(&input), escape(&e)));
            failed = true;
        }
    }
    i32::from(failed)
}
