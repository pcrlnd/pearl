//! External tools: lookup (the tools folder next to pearl, then PATH) and ffprobe helpers.

use crate::{markup, ui};
use serde::Deserialize;
use std::path::{Path, PathBuf};
use std::process::Command;

/// The `tools` folder next to the pearl binary, where `pearl tooldownloader` puts the tools.
pub fn tools_dir() -> Option<PathBuf> {
    Some(crate::config::exe_dir()?.join("tools"))
}

/// The tools `pearl tooldownloader` can download.
const DOWNLOADABLE: [&str; 4] = ["ffmpeg", "ffprobe", "sox", "qaac"];

/// Looks for the first of `files` in the tools folder, then on PATH.
fn search(files: &[String]) -> Option<PathBuf> {
    let in_dirs = |dirs: &[PathBuf]| {
        files
            .iter()
            .flat_map(|file| dirs.iter().map(move |dir| dir.join(file)))
            .find(|candidate| candidate.is_file())
    };
    if let Some(found) = tools_dir().and_then(|dir| in_dirs(&[dir])) {
        return Some(found);
    }
    let path = std::env::var_os("PATH")?;
    in_dirs(&std::env::split_paths(&path).collect::<Vec<_>>())
}

fn not_found(name: &str) -> ! {
    // the file is qaac64, the tool is called qaac
    let name = if name == "qaac64" { "qaac" } else { name };
    let how = if name == "magick" {
        "install ImageMagick 7 or add it to PATH".to_string()
    } else if DOWNLOADABLE.contains(&name) {
        let tool = if name == "ffprobe" { "ffmpeg" } else { name };
        format!("install it, add it to PATH or run [bold cyan]pearl tooldownloader {tool}[/bold cyan]")
    } else {
        "install it or add it to PATH".to_string()
    };
    ui::fail(&format!("[bold yellow]{}[/bold yellow] was not found, {how}", markup::escape(name)))
}

/// Finds `name` in the tools folder next to pearl, then on PATH (`name.exe` on Windows);
/// exits with an error if missing.
#[allow(dead_code)]
pub fn find(name: &str) -> PathBuf {
    let file = if cfg!(windows) { format!("{name}.exe") } else { name.to_string() };
    search(&[file]).unwrap_or_else(|| not_found(name))
}

/// Finds the first of `names` in the tools folder next to pearl, then on PATH (also as `.exe`
/// on Linux/WSL, where Windows programs run through interop); exits with an error naming the
/// first one if none is found.
#[allow(dead_code)]
pub fn find_any(names: &[&str]) -> PathBuf {
    let mut files: Vec<String> = Vec::new();
    for n in names {
        files.push(if cfg!(windows) { format!("{n}.exe") } else { n.to_string() });
        if cfg!(target_os = "linux") {
            files.push(format!("{n}.exe"));
        }
    }
    // order: every name plain first, then the .exe variants
    if cfg!(target_os = "linux") {
        let (plain, exe): (Vec<_>, Vec<_>) = files.into_iter().partition(|f| !f.ends_with(".exe"));
        files = plain.into_iter().chain(exe).collect();
    }
    search(&files).unwrap_or_else(|| not_found(names.first().copied().unwrap_or("")))
}

fn ffprobe(args: &[&str], path: &Path) -> Result<serde_json::Value, String> {
    let out = Command::new(find("ffprobe"))
        .args(["-v", "quiet", "-print_format", "json"])
        .args(args)
        .arg(path)
        .output()
        .map_err(|e| format!("could not run ffprobe: {e}"))?;
    if !out.status.success() {
        return Err(format!("ffprobe failed on {}", path.display()));
    }
    serde_json::from_slice(&out.stdout).map_err(|e| format!("could not read ffprobe's output: {e}"))
}

/// Duration of the file in seconds.
#[allow(dead_code)]
pub fn probe_duration(path: &Path) -> Result<f64, String> {
    let json = ffprobe(&["-show_format"], path)?;
    json["format"]["duration"]
        .as_str()
        .and_then(|d| d.parse::<f64>().ok())
        .or_else(|| json["format"]["duration"].as_f64())
        .ok_or_else(|| format!("no duration found in {}", path.display()))
}

#[allow(dead_code)]
#[derive(Debug, Clone, Deserialize)]
pub struct AudioStream {
    pub codec_name: String,
    pub channels: u32,
    pub channel_layout: Option<String>,
    #[serde(default, deserialize_with = "sample_rate")]
    pub sample_rate: Option<u32>,
}

fn sample_rate<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<u32>, D::Error> {
    let v: Option<String> = Option::deserialize(d)?;
    Ok(v.and_then(|s| s.parse().ok()))
}

#[derive(Deserialize)]
struct Streams {
    #[serde(default)]
    streams: Vec<AudioStream>,
}

/// The `index`th audio stream (0 based) of the file.
#[allow(dead_code)]
pub fn probe_audio(path: &Path, index: usize) -> Result<AudioStream, String> {
    let select = format!("a:{index}");
    let json = ffprobe(&["-select_streams", &select, "-show_streams"], path)?;
    let parsed: Streams =
        serde_json::from_value(json).map_err(|e| format!("could not read ffprobe's output: {e}"))?;
    parsed
        .streams
        .into_iter()
        .next()
        .ok_or_else(|| format!("no audio stream {index} in {}", path.display()))
}

/// Everything about an audio stream that deciding the output of `towav` needs.
#[derive(Debug, Clone, Default)]
pub struct AudioDetail {
    pub codec_name: String,
    pub sample_fmt: Option<String>,
    pub bits_per_sample: u32,
    pub bits_per_raw_sample: u32,
    pub channels: u32,
    pub channel_layout: Option<String>,
    pub sample_rate: u32,
    /// Duration of the stream or, if it has none, of the file; `None` if unknown.
    pub duration: Option<f64>,
}

/// The `index`th audio stream (0 based) of the file with sample format and bit depths.
pub fn probe_audio_detail(path: &Path, index: usize) -> Result<AudioDetail, String> {
    let select = format!("a:{index}");
    let json = ffprobe(&["-select_streams", &select, "-show_streams", "-show_format"], path)?;
    let s = json["streams"]
        .as_array()
        .and_then(|a| a.first())
        .ok_or_else(|| format!("no audio stream {index} in {}", path.display()))?;
    // ffprobe prints some numbers as strings
    let num = |v: &serde_json::Value| -> Option<f64> {
        v.as_f64().or_else(|| v.as_str().and_then(|t| t.parse().ok()))
    };
    let text = |v: &serde_json::Value| v.as_str().filter(|t| !t.is_empty()).map(str::to_string);
    let duration = num(&s["duration"])
        .filter(|d| *d > 0.0)
        .or_else(|| num(&json["format"]["duration"]).filter(|d| *d > 0.0));
    Ok(AudioDetail {
        codec_name: text(&s["codec_name"]).unwrap_or_default(),
        sample_fmt: text(&s["sample_fmt"]),
        bits_per_sample: num(&s["bits_per_sample"]).unwrap_or(0.0) as u32,
        bits_per_raw_sample: num(&s["bits_per_raw_sample"]).unwrap_or(0.0) as u32,
        channels: num(&s["channels"]).unwrap_or(0.0) as u32,
        channel_layout: text(&s["channel_layout"]),
        sample_rate: num(&s["sample_rate"]).unwrap_or(0.0) as u32,
        duration,
    })
}

/// Like [`find`], but `None` instead of an error when the tool is missing.
pub fn find_optional(name: &str) -> Option<PathBuf> {
    let file = if cfg!(windows) { format!("{name}.exe") } else { name.to_string() };
    search(&[file])
}

/// The codec names of the video streams of the file, in stream order (attached pictures included).
pub fn probe_video_codecs(path: &Path) -> Result<Vec<String>, String> {
    let json = ffprobe(&["-select_streams", "v", "-show_entries", "stream=codec_name"], path)?;
    Ok(json["streams"]
        .as_array()
        .map(|a| a.iter().map(|s| s["codec_name"].as_str().unwrap_or("").to_string()).collect())
        .unwrap_or_default())
}

/// Whether this sox has the `spectrogram` effect (the minimal builds don't). `true` when sox
/// can't be run, so the real error shows up later.
pub fn sox_has_spectrogram(sox: &Path) -> bool {
    match Command::new(sox).args(["--help-effect", "spectrogram"]).stdin(std::process::Stdio::null()).output() {
        Ok(out) => {
            let mut text = String::from_utf8_lossy(&out.stdout).into_owned();
            text.push_str(&String::from_utf8_lossy(&out.stderr));
            !text.contains("Cannot find an effect")
        }
        Err(_) => true,
    }
}
