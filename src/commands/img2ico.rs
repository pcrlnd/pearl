use crate::{cli, markup, rprintln, tools, ui, util};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

pub static SPEC: cli::Spec = cli::Spec {
    name: "img2ico",
    about: "make an icon (.ico) from an image",
    args: &[cli::Arg::new("INPUT", &["input image file(s)"]).multiple()],
    opts: &[],
    notes: &[
        "the icon has the sizes 16, 20, 24, 32, 40, 48, 60, 72, 80, 96 and 128, the image is fitted into the square and the rest is transparent",
        "SVG images are rendered again for each size",
        "needs ImageMagick 7 ([bold color(231)]magick[/bold color(231)])",
        "the output is written to the current directory as [bold color(231)]<input name>.ico[/bold color(231)]",
    ],
};

const SIZES: [u32; 11] = [16, 20, 24, 32, 40, 48, 60, 72, 80, 96, 128];

/// Deletes the file when dropped.
struct TempFile(PathBuf);

impl Drop for TempFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

pub fn run(m: &cli::Matches) -> i32 {
    let magick = tools::find("magick");
    let inputs = m.paths();
    let mut failed = false;
    let mut outputs: Vec<PathBuf> = Vec::new();
    for input in &inputs {
        let name = ui::name(input);
        let out = util::out_in_cwd(input, ".ico");
        if outputs.contains(&out) {
            ui::error(&format!("{name}: {} would be written more than once", markup::escape(&out.to_string_lossy())));
            failed = true;
            continue;
        }
        if let Some(other) = inputs.iter().find(|i| same_file(i, &out)) {
            let other = other.file_name().map_or_else(String::new, |n| n.to_string_lossy().into_owned());
            ui::error(&format!(
                "{name}: the output would overwrite the input {}, rename or move it",
                markup::escape(&other)
            ));
            failed = true;
            continue;
        }
        match make(&magick, input, &out) {
            Ok(label) => {
                outputs.push(out.clone());
                rprintln!(
                    "{name} ({}) -> {}: 16-128, {} sizes",
                    markup::escape(&label),
                    markup::escape(&out.to_string_lossy()),
                    SIZES.len()
                );
            }
            Err(e) => {
                ui::error(&format!("{name}: {}", markup::escape(&e)));
                failed = true;
            }
        }
    }
    i32::from(failed)
}

fn same_file(a: &Path, b: &Path) -> bool {
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

/// Whether the file is an SVG: by extension, or by `<svg` near the start.
fn is_svg(path: &Path, data: &[u8]) -> bool {
    let ext = path.extension().map(|e| e.to_string_lossy().to_ascii_lowercase());
    if matches!(ext.as_deref(), Some("svg" | "svgz")) {
        return true;
    }
    let head = &data[..data.len().min(4096)];
    let text = String::from_utf8_lossy(head);
    let t = text.trim_start_matches('\u{feff}').trim_start();
    t.starts_with("<svg") || (t.starts_with("<?xml") && t.contains("<svg"))
}

/// Index of the biggest image of an ICO file, `None` if the data is not an ICO directory.
fn biggest_ico_frame(data: &[u8]) -> Option<usize> {
    if data.len() < 6 || data[0..4] != [0, 0, 1, 0] {
        return None;
    }
    let count = u16::from_le_bytes([data[4], data[5]]) as usize;
    let side = |b: u8| if b == 0 { 256u32 } else { u32::from(b) };
    let mut best: Option<(usize, u32)> = None;
    for i in 0..count {
        let e = data.get(6 + i * 16..6 + i * 16 + 16)?;
        let area = side(e[0]) * side(e[1]);
        if best.is_none_or(|(_, a)| area > a) {
            best = Some((i, area));
        }
    }
    best.map(|(i, _)| i)
}

/// Runs magick, feeding `stdin` to it; `cwd` is where it runs.
fn run_magick(magick: &Path, args: &[String], stdin: &[u8], cwd: Option<&Path>) -> Result<Vec<u8>, String> {
    let mut cmd = Command::new(magick);
    cmd.args(args).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
    if let Some(dir) = cwd.filter(|d| !d.as_os_str().is_empty()) {
        cmd.current_dir(dir);
    }
    let mut child = cmd.spawn().map_err(|e| format!("could not run magick: {e}"))?;
    let mut pipe = child.stdin.take();
    let output = std::thread::scope(|s| {
        s.spawn(move || {
            if let Some(p) = pipe.as_mut() {
                let _ = p.write_all(stdin);
            }
        });
        child.wait_with_output()
    })
    .map_err(|e| format!("could not run magick: {e}"))?;
    if output.status.success() {
        return Ok(output.stdout);
    }
    let text = String::from_utf8_lossy(&output.stderr);
    let msg = text.trim();
    if msg.contains("no decode delegate") {
        return Err("magick failed: not an image magick can read".to_string());
    }
    Err(if msg.is_empty() { "magick failed".to_string() } else { format!("magick failed: {msg}") })
}

/// Arguments that make each size from the frame(s) read before: fitted, centred, transparent.
fn frame(size: u32, clone: bool) -> Vec<String> {
    let s = format!("{size}x{size}");
    let mut a: Vec<String> = vec!["(".into()];
    if clone {
        a.extend(["-clone", "0"].map(String::from));
    }
    a.into_iter()
        .chain(["-resize", &s, "-gravity", "center", "-extent", &s, ")"].map(String::from))
        .collect()
}

const FINISH: [&str; 7] = ["-colorspace", "sRGB", "-type", "TrueColorAlpha", "-depth", "8", "ico:-"];

/// Makes the icon, returns the format of the source for the result line.
fn make(magick: &Path, input: &Path, out: &Path) -> Result<String, String> {
    let data = std::fs::read(input).map_err(|e| format!("could not read the file: {e}"))?;
    let (label, ico) = if is_svg(input, &data) {
        ("SVG".to_string(), svg_icon(magick, input, &data)?)
    } else {
        raster_icon(magick, &data)?
    };
    let temp = TempFile(PathBuf::from(format!(".{}.pearl-{}.ico", util::stem(input), std::process::id())));
    std::fs::write(&temp.0, &ico).map_err(|e| format!("could not write the icon: {e}"))?;
    std::fs::rename(&temp.0, out).map_err(|e| format!("could not write {}: {e}", out.display()))?;
    Ok(label)
}

fn raster_icon(magick: &Path, data: &[u8]) -> Result<(String, Vec<u8>), String> {
    // the first image, for an ICO the biggest one
    // an ICO has no magic number magick would recognise on stdin
    let pick = match biggest_ico_frame(data) {
        Some(i) => format!("ico:-[{i}]"),
        None => "-[0]".to_string(),
    };
    let info = run_magick(
        magick,
        &[pick.clone(), "-auto-orient".into(), "-format".into(), "%m %w %h\n".into(), "info:".into()],
        data,
        None,
    )?;
    let text = String::from_utf8_lossy(&info);
    let mut parts = text.lines().next().unwrap_or("").split_whitespace();
    let label = parts.next().unwrap_or("image").to_string();
    let w: u32 = parts.next().and_then(|v| v.parse().ok()).unwrap_or(0);
    let h: u32 = parts.next().and_then(|v| v.parse().ok()).unwrap_or(0);
    if w.max(h) > 0 && w.max(h) < 128 {
        ui::warn(&format!("the image is only {w}x{h}, it is enlarged for the bigger sizes"));
    }
    let mut args: Vec<String> = [pick.as_str(), "-auto-orient", "-colorspace", "sRGB", "-alpha", "set", "-background", "none"]
        .map(String::from)
        .into();
    for size in SIZES {
        args.extend(frame(size, true));
    }
    args.extend(["-delete", "0"].map(String::from));
    args.extend(FINISH.map(String::from));
    Ok((label, run_magick(magick, &args, data, None)?))
}

fn svg_icon(magick: &Path, input: &Path, data: &[u8]) -> Result<Vec<u8>, String> {
    // magick reads the SVG once per size, so it needs a file, with a plain name: a copy next to the
    // original (so files it refers to are found), or in the current directory
    let dir = input.parent().filter(|p| !p.as_os_str().is_empty()).map(Path::to_path_buf);
    let plain = format!(".pearl-{}-in.svg", std::process::id());
    let (_temp, cwd) = match dir.as_ref().map(|d| (d.join(&plain), d.clone())) {
        Some((p, d)) if std::fs::write(&p, data).is_ok() => (TempFile(p), Some(d)),
        _ => {
            let p = PathBuf::from(&plain);
            std::fs::write(&p, data).map_err(|e| format!("could not write a temporary file: {e}"))?;
            (TempFile(p), None)
        }
    };
    let file = format!("svg:{plain}");
    let mut args: Vec<String> = ["-background", "none"].map(String::from).into();
    for size in SIZES {
        let s = format!("{size}x{size}");
        args.push("(".into());
        args.extend(["-size", &s, &file, "-resize", &s, "-gravity", "center", "-extent", &s, ")"].map(String::from));
    }
    args.extend(FINISH.map(String::from));
    run_magick(magick, &args, &[], cwd.as_deref())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn svg_detection() {
        assert!(is_svg(Path::new("a.SVG"), b""));
        assert!(is_svg(Path::new("a.svgz"), b""));
        assert!(is_svg(Path::new("a"), b"  <svg width=\"1\"/>"));
        assert!(is_svg(Path::new("a.xml"), b"<?xml version=\"1.0\"?>\n<!-- x --><svg/>"));
        assert!(!is_svg(Path::new("a.png"), b"\x89PNG"));
        assert!(!is_svg(Path::new("a.html"), b"<html><svg/></html>"));
    }

    #[test]
    fn biggest_frame() {
        let mut d = vec![0, 0, 1, 0, 3, 0];
        for (w, h) in [(16u8, 16u8), (0, 0), (48, 48)] {
            let mut e = [0u8; 16];
            e[0] = w;
            e[1] = h;
            d.extend(e);
        }
        assert_eq!(biggest_ico_frame(&d), Some(1));
        assert_eq!(biggest_ico_frame(b"\x89PNG\r\n\x1a\n"), None);
    }
}
