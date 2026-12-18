use super::keksh;
use crate::{cli, markup, net, tools, ui};
use std::io::Write;
use std::path::{Path, PathBuf};

pub static SPEC: cli::Spec = cli::Spec {
    name: "compup",
    about: "upload comparison screenshots and print the BBCode",
    args: &[cli::Arg::new(
        "INPUT",
        &["images to upload (default: *.png in the current directory)"],
    )
    .multiple()
    .optional()],
    opts: &[
        cli::Opt::val("-s", "--site", "NAME", &["site to make the BBCode for"])
            .choices(&["ncore", "bithumen", "ptp"])
            .default("ncore"),
        cli::Opt::val("-c", "--compares", "NAMES", &["compare names, comma separated"])
            .default("source, encode"),
        cli::Opt::val(
            "-n",
            "--number",
            "N",
            &["images per row (ncore and bithumen)"],
        )
        .default_help("number of compare names"),
        cli::Opt::val("-w", "--width", "PX", &["width of an image row (ncore and bithumen)"])
            .default("500"),
        cli::Opt::flag("-o", "--oxipng", &["run oxipng on the images before uploading"]),
        cli::Opt::val("-k", "--api-key", "KEY", &["ptpimg API key (ptp)"]).secret(),
    ],
    notes: &[],
};

#[derive(Clone, Copy, PartialEq, Debug)]
enum Site {
    Ncore,
    Bithumen,
    Ptp,
}

/// Compare names split on commas, trimmed, without the empty ones.
fn parse_names(s: &str) -> Vec<String> {
    s.split(',')
        .map(str::trim)
        .filter(|n| !n.is_empty())
        .map(str::to_string)
        .collect()
}

/// Thumbnail width: floor(width / number - 5).
fn thumb_width(width: u32, number: usize) -> i64 {
    (f64::from(width) / number as f64 - 5.0).floor() as i64
}

/// The BBCode; `items` are (full url, thumbnail url), the thumbnail is unused for ptp.
fn bbcode(site: Site, names: &[String], number: usize, items: &[(String, String)]) -> String {
    if site == Site::Ptp {
        let urls: Vec<&str> = items.iter().map(|(u, _)| u.as_str()).collect();
        return format!("[comparison={}]{}[/comparison]\n", names.join(", "), urls.join(" "));
    }
    let joined = names.join(" vs. ");
    let mut out = if site == Site::Bithumen {
        format!("[center]{joined}\n\n")
    } else {
        format!("[center][size=12pt][highlight]{joined}[/highlight][/size]\n\n")
    };
    for (i, (url, thumb)) in items.iter().enumerate() {
        let n = i + 1;
        out.push_str(&format!("[url={url}][img]{thumb}[/img][/url]"));
        if n == items.len() {
            out.push_str("[/center]\n");
        } else if n % number == 0 {
            out.push('\n');
        } else {
            out.push(' ');
        }
    }
    out
}

fn inputs(m: &cli::Matches) -> Vec<PathBuf> {
    let given = m.paths();
    if !given.is_empty() {
        return given;
    }
    let mut found: Vec<PathBuf> = std::fs::read_dir(".")
        .map(|d| {
            d.filter_map(Result::ok)
                .map(|e| e.path())
                .filter(|p| {
                    p.is_file()
                        && p.extension().is_some_and(|e| e.eq_ignore_ascii_case("png"))
                })
                .collect()
        })
        .unwrap_or_default();
    found.sort();
    found
}

fn file_name(path: &Path) -> String {
    path.file_name()
        .map_or_else(|| "file".into(), |n| n.to_string_lossy().into_owned())
}

/// Resizes to `width` (keeping the aspect ratio) and encodes to a JPEG in memory.
fn thumbnail(path: &Path, width: u32) -> Result<Vec<u8>, String> {
    let img = image::open(path).map_err(|e| format!("cannot read image: {e}"))?;
    let (w, h) = (img.width().max(1), img.height());
    let height = ((u64::from(h) * u64::from(width) + u64::from(w) / 2) / u64::from(w)).max(1) as u32;
    let small = img
        .resize_exact(width, height, image::imageops::FilterType::Lanczos3)
        .to_rgb8();
    let mut out = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 90)
        .encode_image(&small)
        .map_err(|e| format!("cannot encode thumbnail: {e}"))?;
    Ok(out)
}

fn ptpimg(agent: &ureq::Agent, path: &Path, api_key: &str) -> Result<String, String> {
    let data = std::fs::read(path).map_err(|e| format!("cannot read file: {e}"))?;
    let safe: String = file_name(path)
        .chars()
        .map(|c| if matches!(c, '"' | '\r' | '\n') { '_' } else { c })
        .collect();
    let boundary = keksh::boundary();
    let mut body = Vec::with_capacity(data.len() + 512);
    body.extend_from_slice(
        format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"file-upload\"; filename=\"{safe}\"\r\nContent-Type: {}\r\n\r\n",
            keksh::content_type(path)
        )
        .as_bytes(),
    );
    body.extend_from_slice(&data);
    drop(data);
    body.extend_from_slice(
        format!(
            "\r\n--{boundary}\r\nContent-Disposition: form-data; name=\"api_key\"\r\n\r\n{api_key}\r\n--{boundary}--\r\n"
        )
        .as_bytes(),
    );
    let mut resp = agent
        .post("https://ptpimg.me/upload.php")
        .header("Content-Type", format!("multipart/form-data; boundary={boundary}"))
        .send(&body[..])
        .map_err(|e| format!("request failed: {e}"))?;
    let status = resp.status().as_u16();
    let text = resp
        .body_mut()
        .read_to_string()
        .map_err(|e| format!("cannot read response: {e}"))?;
    if !(200..300).contains(&status) {
        return Err(format!("HTTP {status}: {}", net::excerpt(&text, 200)));
    }
    let json: serde_json::Value = serde_json::from_str(&text)
        .map_err(|_| format!("HTTP {status}: invalid response: {}", net::excerpt(&text, 200)))?;
    let first = json.get(0);
    let code = first.and_then(|f| f.get("code")).and_then(|c| c.as_str());
    let ext = first.and_then(|f| f.get("ext")).and_then(|c| c.as_str());
    match (code, ext) {
        (Some(c), Some(e)) if !c.is_empty() => Ok(format!("https://ptpimg.me/{c}.{e}")),
        _ => Err(format!("HTTP {status}: no code in response: {}", net::excerpt(&text, 200))),
    }
}

fn status(text: &str) {
    let mut err = std::io::stderr().lock();
    let _ = write!(err, "\r\x1b[2K{text}");
    let _ = err.flush();
}

fn clear_status() {
    let mut err = std::io::stderr().lock();
    let _ = err.write_all(b"\r\x1b[2K");
    let _ = err.flush();
}

pub fn run(m: &cli::Matches) -> i32 {
    let site = match m.value("--site") {
        Some("bithumen") => Site::Bithumen,
        Some("ptp") => Site::Ptp,
        _ => Site::Ncore,
    };
    let names = parse_names(m.value("--compares").unwrap_or_default());
    if names.is_empty() {
        ui::fail("no compare names given");
    }
    let number = m.parsed::<usize>("--number").unwrap_or(names.len());
    if number == 0 {
        ui::fail("the number of images in a row must be at least 1");
    }
    let width = m.parsed::<u32>("--width").unwrap_or(500);
    let thumb = thumb_width(width, number);
    if site != Site::Ptp && thumb < 1 {
        ui::fail("the width is too small for that many images in a row");
    }
    let api_key = m.value("--api-key").unwrap_or_default().to_string();
    if site == Site::Ptp && api_key.is_empty() {
        ui::fail("ptp needs a ptpimg API key, set [bold cyan]api-key[/bold cyan] under [bold cyan]\\[compup][/bold cyan] in config.toml or pass [green]-k[/green]");
    }
    let images = inputs(m);
    if images.is_empty() {
        ui::fail("no images given and no .png files found in the current directory");
    }
    let oxipng = m.flag("--oxipng").then(|| tools::find("oxipng"));
    if images.len() % names.len() != 0 {
        ui::warn(&format!(
            "{} images is not a multiple of the {} compare names",
            images.len(),
            names.len()
        ));
    }

    let agent = net::agent_long();
    let total = images.len();
    let mut items: Vec<(String, String)> = Vec::with_capacity(total);
    for (i, path) in images.iter().enumerate() {
        status(&format!("compup: uploading: {}/{total} {}", i + 1, file_name(path)));
        if let Some(exe) = &oxipng {
            let _ = std::process::Command::new(exe)
                .args(["-q", "-i", "0", "--strip", "safe"])
                .arg(path)
                .status();
        }
        let result = match site {
            Site::Ptp => ptpimg(&agent, path, &api_key).map(|u| (u, String::new())),
            _ => std::fs::read(path)
                .map_err(|e| format!("cannot read file: {e}"))
                .and_then(|data| {
                    keksh::upload_bytes(&agent, &data, &file_name(path), keksh::content_type(path))
                })
                .and_then(|url| {
                    let jpg = thumbnail(path, thumb as u32)?;
                    let stem = Path::new(&file_name(path)).with_extension("jpg");
                    let t = keksh::upload_bytes(&agent, &jpg, &stem.to_string_lossy(), "image/jpeg")?;
                    Ok((url, t))
                }),
        };
        match result {
            Ok(pair) => items.push(pair),
            Err(e) => {
                clear_status();
                ui::error(&format!("{}: {}", ui::name(path), markup::escape(&e)));
                return 1;
            }
        }
    }
    clear_status();
    print!("{}", bbcode(site, &names, number, &items));
    let _ = std::io::stdout().flush();
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn items(n: usize) -> Vec<(String, String)> {
        (1..=n).map(|i| (format!("F{i}"), format!("T{i}"))).collect()
    }
    fn names() -> Vec<String> {
        parse_names("source, encode")
    }

    #[test]
    fn names_parsing() {
        assert_eq!(parse_names(" a ,b,, c ,"), vec!["a", "b", "c"]);
        assert!(parse_names(" , ").is_empty());
    }

    #[test]
    fn thumb_widths() {
        assert_eq!(thumb_width(500, 2), 245);
        assert_eq!(thumb_width(500, 3), 161);
        assert_eq!(thumb_width(500, 7), 66);
    }

    #[test]
    fn ncore() {
        let s = bbcode(Site::Ncore, &names(), 2, &items(4));
        assert_eq!(
            s,
            "[center][size=12pt][highlight]source vs. encode[/highlight][/size]\n\n\
             [url=F1][img]T1[/img][/url] [url=F2][img]T2[/img][/url]\n\
             [url=F3][img]T3[/img][/url] [url=F4][img]T4[/img][/url][/center]\n"
        );
    }

    #[test]
    fn bithumen() {
        let s = bbcode(Site::Bithumen, &names(), 2, &items(2));
        assert_eq!(
            s,
            "[center]source vs. encode\n\n[url=F1][img]T1[/img][/url] [url=F2][img]T2[/img][/url][/center]\n"
        );
    }

    #[test]
    fn number_three_seven_images() {
        let s = bbcode(Site::Ncore, &names(), 3, &items(7));
        let body = s.split_once("\n\n").unwrap().1;
        let lines: Vec<&str> = body.split('\n').collect();
        assert_eq!(lines.len(), 4);
        assert_eq!(lines[0], "[url=F1][img]T1[/img][/url] [url=F2][img]T2[/img][/url] [url=F3][img]T3[/img][/url]");
        assert_eq!(lines[1].matches("[url=").count(), 3);
        assert_eq!(lines[2], "[url=F7][img]T7[/img][/url][/center]");
        assert_eq!(lines[3], "");
    }

    #[test]
    fn ptp() {
        let s = bbcode(Site::Ptp, &names(), 2, &items(3));
        assert_eq!(s, "[comparison=source, encode]F1 F2 F3[/comparison]\n");
    }
}
