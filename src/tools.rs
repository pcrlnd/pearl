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
const DOWNLOADABLE: [&str; 4] = ["ffmpeg", "ffprobe", "sox", "qaac64"];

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
    let how = if DOWNLOADABLE.contains(&name) {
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
