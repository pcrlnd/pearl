//! Dolby Vision helpers shared by `dvmerge` and `dvcrop`: ffprobe lookup of the video, the
//! ffmpeg and dovi_tool steps and the final mkvmerge mux.

use crate::markup::escape;
use crate::mkv::{self, TempFiles};
use crate::progress::{Bar, COLOR_ENCODE, End, Ui};
use crate::{tools, ui};
use std::ffi::{OsStr, OsString};
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// The programs the Dolby Vision commands run.
pub struct Tools {
    pub ffmpeg: PathBuf,
    pub ffprobe: PathBuf,
    pub dovi_tool: PathBuf,
    pub mkvmerge: PathBuf,
}

/// Finds the tools, exits with an error if one is missing.
pub fn find_tools() -> Tools {
    Tools {
        ffmpeg: tools::find("ffmpeg"),
        ffprobe: tools::find("ffprobe"),
        dovi_tool: tools::find_any(&["dovi_tool"]),
        mkvmerge: tools::find("mkvmerge"),
    }
}

/// What the Dolby Vision commands need to know about the first video stream of a file.
#[derive(Debug, PartialEq)]
pub struct VideoInfo {
    pub codec: String,
    pub width: u64,
    pub height: u64,
    /// `r_frame_rate`, e.g. `24000/1001`.
    pub fps: String,
    /// Start time of the stream in seconds.
    pub start: f64,
    /// Duration in seconds, if known.
    pub duration: Option<f64>,
    /// `dv_profile` of the Dolby Vision configuration record, `None` if the stream has none.
    pub dv_profile: Option<u8>,
}

/// A number that ffprobe prints as a number or as a string.
fn number(v: &serde_json::Value) -> Option<f64> {
    v.as_f64().or_else(|| v.as_str().and_then(|t| t.parse().ok()))
}

/// The Dolby Vision profile in the side data of an ffprobe stream.
fn dv_profile(stream: &serde_json::Value) -> Option<u8> {
    stream["side_data_list"]
        .as_array()?
        .iter()
        .find(|d| d["side_data_type"].as_str().is_some_and(|t| t.eq_ignore_ascii_case("DOVI configuration record")))
        .and_then(|d| number(&d["dv_profile"]))
        .map(|p| p as u8)
}

/// Reads `ffprobe -show_streams -show_format` output of the first video stream.
fn parse_video_info(json: &serde_json::Value) -> Result<VideoInfo, String> {
    let s = json["streams"]
        .as_array()
        .and_then(|a| a.first())
        .ok_or("no video stream")?;
    let positive = |v: &serde_json::Value| number(v).filter(|d| d.is_finite() && *d > 0.0);
    Ok(VideoInfo {
        codec: s["codec_name"].as_str().unwrap_or("").to_string(),
        width: number(&s["width"]).unwrap_or(0.0) as u64,
        height: number(&s["height"]).unwrap_or(0.0) as u64,
        fps: s["r_frame_rate"].as_str().unwrap_or("").to_string(),
        start: number(&s["start_time"]).unwrap_or(0.0),
        duration: positive(&s["duration"]).or_else(|| positive(&json["format"]["duration"])),
        dv_profile: dv_profile(s),
    })
}

/// Probes the first video stream of the file.
pub fn probe(ffprobe: &Path, path: &Path) -> Result<VideoInfo, String> {
    let out = Command::new(ffprobe)
        .args(["-v", "quiet", "-print_format", "json", "-select_streams", "v:0", "-show_streams", "-show_format"])
        .arg(path)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("could not run ffprobe: {e}"))?;
    if !out.status.success() {
        return Err("ffprobe could not read the file".to_string());
    }
    let json = serde_json::from_slice(&out.stdout).map_err(|e| format!("could not read ffprobe's output: {e}"))?;
    parse_video_info(&json)
}

/// Checks that the video is HEVC with Dolby Vision; returns the profile.
pub fn require_dolby_vision(info: &VideoInfo) -> Result<u8, String> {
    if info.codec != "hevc" {
        return Err(format!("the video is not HEVC but {}", if info.codec.is_empty() { "unknown" } else { &info.codec }));
    }
    info.dv_profile.ok_or_else(|| "no Dolby Vision in the file".to_string())
}

/// The `dovi_tool -m` mode of `extract-rpu`: 3 for profile 5 (the only one that needs it), else 2.
pub fn rpu_mode(profile: u8) -> u8 {
    if profile == 5 { 3 } else { 2 }
}

/// `mkvmerge --default-duration` value of ffprobe's `r_frame_rate` (`24000/1001` -> `24000/1001p`).
pub fn default_duration(fps: &str) -> Option<String> {
    let (n, d) = fps.split_once('/').unwrap_or((fps, "1"));
    let (n, d) = (n.parse::<u64>().ok()?, d.parse::<u64>().ok()?);
    (n > 0 && d > 0).then(|| format!("{fps}p"))
}

/// `mkvmerge --sync` value (`0:<ms>`) for a video that starts at `start` seconds, `None` for 0.
pub fn sync_arg(start: f64) -> Option<String> {
    let ms = (start * 1000.0).round() as i64;
    (ms != 0).then(|| format!("0:{ms}"))
}

/// `dovi_tool [--crop] -m MODE extract-rpu - -o RPU` (the video comes from stdin).
pub fn extract_rpu_args(crop: bool, mode: u8, rpu: &OsStr) -> Vec<OsString> {
    let mut a: Vec<OsString> = Vec::new();
    if crop {
        a.push("--crop".into());
    }
    a.extend(["-m".into(), mode.to_string().into(), "extract-rpu".into(), "-".into(), "-o".into(), rpu.into()]);
    a
}

/// `dovi_tool --crop -m 0 convert - -o OUT`: rewrites the RPUs of the stream from stdin with the
/// letterbox offsets set to 0, everything else stays.
pub fn convert_args(out: &OsStr) -> Vec<OsString> {
    ["--crop", "-m", "0", "convert", "-", "-o"].iter().map(OsString::from).chain([out.to_os_string()]).collect()
}

/// `dovi_tool inject-rpu -i VIDEO --rpu-in RPU -o OUT`
pub fn inject_args(video: &OsStr, rpu: &OsStr, out: &OsStr) -> Vec<OsString> {
    vec!["inject-rpu".into(), "-i".into(), video.into(), "--rpu-in".into(), rpu.into(), "-o".into(), out.into()]
}

/// The ffmpeg arguments that copy the first video stream as an Annex B HEVC stream to `out`
/// (`-` is stdout).
pub fn hevc_copy_args(input: &Path, out: &OsStr) -> Vec<OsString> {
    let mut a: Vec<OsString> = ["-v", "error", "-nostats", "-progress", "pipe:2", "-y", "-i"].map(OsString::from).to_vec();
    a.push(input.into());
    a.extend(["-map", "0:v:0", "-c:v", "copy", "-bsf:v", "hevc_mp4toannexb", "-f", "hevc"].map(OsString::from));
    a.push(out.into());
    a
}

/// A file argument for dovi_tool: a Windows path when a Windows dovi_tool runs under WSL.
pub fn file_arg(dovi_tool: &Path, path: &Path) -> Result<OsString, String> {
    #[cfg(target_os = "linux")]
    if dovi_tool.extension().is_some_and(|e| e.eq_ignore_ascii_case("exe")) && crate::util::is_wsl() {
        return crate::util::wsl_win_path(path).map(Into::into);
    }
    let _ = dovi_tool;
    Ok(path.as_os_str().to_owned())
}

/// A path as a mkvmerge argument: a relative path starting with `@` (option file) or `-`
/// gets a `./` in front.
fn path_arg(path: &Path) -> OsString {
    let s = path.as_os_str().to_string_lossy();
    if path.is_relative() && (s.starts_with('@') || s.starts_with('-')) {
        let mut p = OsString::from("./");
        p.push(path.as_os_str());
        p
    } else {
        path.as_os_str().to_os_string()
    }
}

/// A line of ffmpeg's `-progress` output (`key=value`).
fn is_progress_line(line: &str) -> bool {
    line.split_once('=').is_some_and(|(k, _)| !k.is_empty() && k.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'))
}

/// Reads ffmpeg's stderr: the progress goes to `lo..hi` percent of the bar (`duration` in seconds,
/// if known), everything else is returned as the error text.
fn read_ffmpeg(stderr: impl std::io::Read, bar: &Bar, duration: Option<f64>, lo: f64, hi: f64) -> Vec<String> {
    let mut messages = Vec::new();
    for line in BufReader::new(stderr).lines().map_while(Result::ok) {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        if !is_progress_line(line) {
            messages.push(line.to_string());
        } else if let (Some(duration), Some(micros)) = (
            duration,
            line.strip_prefix("out_time_us=")
                .or_else(|| line.strip_prefix("out_time_ms="))
                .and_then(|v| v.parse::<f64>().ok()),
        ) {
            bar.percent(lo + (hi - lo) * (micros / 1e6 / duration).clamp(0.0, 1.0));
        }
    }
    messages
}

/// The last meaningful line of a tool's output (progress bars end their lines with `\r`),
/// `Error: ` removed.
pub fn last_line(text: &str) -> String {
    let line = text.split(['\n', '\r']).rev().map(str::trim).find(|l| !l.is_empty()).unwrap_or("");
    line.strip_prefix("Error: ").unwrap_or(line).to_string()
}

/// The last error line of dovi_tool, from stderr first.
fn dovi_error(out: &std::process::Output) -> String {
    let err = last_line(&String::from_utf8_lossy(&out.stderr));
    if err.is_empty() { last_line(&String::from_utf8_lossy(&out.stdout)) } else { err }
}

fn failed(what: &str, detail: &str) -> String {
    format!("{what} failed: {detail}").trim_end_matches(": ").to_string()
}

/// The lines of dovi_tool's output that report a frame count mismatch.
pub fn mismatch_lines(text: &str) -> Vec<String> {
    text.split(['\n', '\r'])
        .map(str::trim)
        .filter(|l| l.to_ascii_lowercase().contains("mismatch"))
        .map(str::to_string)
        .collect()
}

/// Runs ffmpeg on the first video stream of `input` and pipes the HEVC stream into dovi_tool,
/// the progress is `lo..hi` percent of the bar. Returns the output of dovi_tool.
pub fn ffmpeg_into_dovi_tool(
    tools: &Tools,
    input: &Path,
    info: &VideoInfo,
    dovi_args: &[OsString],
    bar: &Bar,
    (lo, hi): (f64, f64),
) -> Result<String, String> {
    let mut ff = Command::new(&tools.ffmpeg)
        .args(hevc_copy_args(input, OsStr::new("-")))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("could not run ffmpeg: {e}"))?;
    let pipe = ff.stdout.take().ok_or("no ffmpeg output")?;
    let ff_err = ff.stderr.take().ok_or("no ffmpeg output")?;
    std::thread::scope(|s| {
        let reader = s.spawn(|| read_ffmpeg(ff_err, bar, info.duration, lo, hi));
        let d = Command::new(&tools.dovi_tool)
            .args(dovi_args)
            .stdin(Stdio::from(pipe))
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output();
        let d = match d {
            Ok(d) => d,
            Err(e) => {
                let _ = ff.kill();
                let _ = ff.wait();
                let _ = reader.join();
                return Err(format!("could not run dovi_tool: {e}"));
            }
        };
        let ff_ok = ff.wait().map_err(|e| e.to_string())?.success();
        let messages = reader.join().unwrap_or_default();
        // dovi_tool first: when it fails, ffmpeg only fails because the pipe broke
        if !d.status.success() {
            return Err(failed("dovi_tool", &dovi_error(&d)));
        }
        if !ff_ok {
            return Err(failed("ffmpeg", messages.last().map_or("", String::as_str)));
        }
        Ok(format!("{}\n{}", String::from_utf8_lossy(&d.stdout), String::from_utf8_lossy(&d.stderr)))
    })
}

/// Copies the video of `input` to the raw HEVC file `out` with ffmpeg.
pub fn ffmpeg_to_file(tools: &Tools, input: &Path, info: &VideoInfo, out: &Path, bar: &Bar, (lo, hi): (f64, f64)) -> Result<(), String> {
    let mut ff = Command::new(&tools.ffmpeg)
        .args(hevc_copy_args(input, out.as_os_str()))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("could not run ffmpeg: {e}"))?;
    let err = ff.stderr.take().ok_or("no ffmpeg output")?;
    let messages = read_ffmpeg(err, bar, info.duration, lo, hi);
    if ff.wait().map_err(|e| e.to_string())?.success() {
        Ok(())
    } else {
        Err(failed("ffmpeg", messages.last().map_or("", String::as_str)))
    }
}

/// Runs `dovi_tool inject-rpu`; returns the warnings (frame count mismatch).
pub fn inject_rpu(tools: &Tools, video: &Path, rpu: &Path, out: &Path, bar: &Bar) -> Result<Vec<String>, String> {
    bar.indeterminate();
    let arg = |p: &Path| file_arg(&tools.dovi_tool, p);
    let o = Command::new(&tools.dovi_tool)
        .args(inject_args(&arg(video)?, &arg(rpu)?, &arg(out)?))
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("could not run dovi_tool: {e}"))?;
    if !o.status.success() {
        return Err(failed("dovi_tool", &dovi_error(&o)));
    }
    let text = format!("{}\n{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr));
    Ok(mismatch_lines(&text).into_iter().map(|l| format!("dovi_tool: {l}")).collect())
}

/// What the final mkvmerge run needs.
pub struct Mux<'a> {
    pub out: &'a Path,
    pub title: &'a str,
    /// The raw HEVC stream, becomes the video track.
    pub video: &'a Path,
    /// The mkvmerge options of the video track, see [`video_options`].
    pub video_options: Vec<String>,
    /// Everything but the video comes from this file.
    pub source: &'a Path,
}

/// The mkvmerge arguments of the final mux.
pub fn mux_args(m: &Mux) -> Vec<OsString> {
    let mut a: Vec<OsString> = vec!["-o".into(), m.out.into(), "--title".into(), m.title.into()];
    a.extend(m.video_options.iter().map(OsString::from));
    a.push(path_arg(m.video));
    a.extend(["-D".into(), path_arg(m.source)]);
    a
}

/// Removes `names` (options with a `0:value` argument) from a mkvmerge option list.
fn without(options: Vec<String>, names: &[&str]) -> Vec<String> {
    let mut out = Vec::new();
    let mut it = options.into_iter();
    while let Some(o) = it.next() {
        if names.contains(&o.as_str()) {
            it.next();
        } else {
            out.push(o);
        }
    }
    out
}

/// The first video track of `mkvmerge -J` output.
fn first_video_track(json: &serde_json::Value) -> Option<&serde_json::Value> {
    json["tracks"].as_array()?.iter().find(|t| t["type"] == "video")
}

/// The language of the first video track.
pub fn language(json: &serde_json::Value) -> Option<String> {
    let p = &first_video_track(json)?["properties"];
    p["language_ietf"].as_str().or_else(|| p["language"].as_str()).map(String::from)
}

/// The mkvmerge options of the new video track: the properties of the first video track in
/// `props_of` (mastering metadata, colour...), the timing (`fps`, from ffprobe, raw HEVC has none)
/// and `start`. With `language` the language is the one given and the track has no name.
pub fn video_options(
    props_of: &serde_json::Value,
    language: Option<&str>,
    fps: &str,
    start: f64,
    warnings: &mut Vec<String>,
) -> Result<Vec<String>, String> {
    let track = first_video_track(props_of).ok_or("no video track")?;
    let mut o = mkv::track_options(&track["properties"], None, None, None, warnings);
    o = without(o, &["--default-duration"]);
    if let Some(l) = language {
        o = without(o, &["--language", "--track-name"]);
        o.extend(["--language".to_string(), format!("0:{l}")]);
    }
    let d = default_duration(fps).ok_or_else(|| format!("unusable frame rate: {fps}"))?;
    o.extend(["--default-duration".to_string(), format!("0:{d}")]);
    if let Some(s) = sync_arg(start) {
        o.extend(["--sync".to_string(), s]);
    }
    Ok(o)
}

/// Runs the final mkvmerge; a partial output is removed on failure.
pub fn mux(tools: &Tools, m: &Mux, bar: &Bar, (lo, hi): (f64, f64)) -> Result<Vec<String>, String> {
    let mut cmd = Command::new(&tools.mkvmerge);
    cmd.args(mux_args(m));
    let r = mkv::run_mkv_tool(cmd, "mkvmerge", bar, lo, hi);
    if r.is_err() {
        let _ = std::fs::remove_file(m.out);
    }
    r
}

fn same_file(a: &Path, b: &Path) -> bool {
    let canon = |p: &Path| {
        std::fs::canonicalize(p).ok().or_else(|| {
            let dir = p.parent().filter(|d| !d.as_os_str().is_empty()).unwrap_or(Path::new("."));
            Some(std::fs::canonicalize(dir).ok()?.join(p.file_name()?))
        })
    };
    match (canon(a), canon(b)) {
        (Some(a), Some(b)) => a == b,
        _ => a == b,
    }
}

/// The output may not be one of the inputs and may not exist unless `force`.
pub fn check_output(inputs: &[&Path], out: &Path, force: bool) -> Result<(), String> {
    if inputs.iter().any(|i| same_file(i, out)) {
        return Err(format!("the output {} would overwrite an input", out.display()));
    }
    if out.exists() && !force {
        return Err(format!("{} already exists, use -f to overwrite it", out.display()));
    }
    Ok(())
}

/// `.mkv` added if the name has no such extension.
pub fn with_mkv_extension(p: PathBuf) -> PathBuf {
    if p.extension().is_some_and(|e| e.eq_ignore_ascii_case("mkv")) {
        p
    } else {
        let mut s = p.into_os_string();
        s.push(".mkv");
        PathBuf::from(s)
    }
}

/// The temp file `.<output name>.pearl-<pid>.<what>` next to the output.
pub fn temp_path(out: &Path, what: &str) -> PathBuf {
    let dir = out.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
    let name = out.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    dir.join(format!(".{name}.pearl-{}.{what}", std::process::id()))
}

/// Creates the folder of the output.
pub fn create_output_dir(out: &Path) -> Result<(), String> {
    match out.parent().filter(|p| !p.as_os_str().is_empty()) {
        Some(dir) => std::fs::create_dir_all(dir).map_err(|e| format!("could not create {}: {e}", dir.display())),
        None => Ok(()),
    }
}

/// Runs `job` with one progress bar named after the output, prints its result and the warnings;
/// the temp files are deleted afterwards. Returns the exit code.
pub fn run_job(out: &Path, temp: TempFiles, job: impl FnOnce(&Bar) -> Result<Vec<String>, String>) -> i32 {
    let screen = Ui::new(1);
    let name = out.file_name().map_or_else(|| out.to_string_lossy().into_owned(), |n| n.to_string_lossy().into_owned());
    let bar = screen.add_bar(0, "", "", COLOR_ENCODE, &name);
    let result = job(&bar);
    drop(temp);
    let (warnings, code) = match result {
        Ok(w) => {
            screen.finish(bar, End::Done);
            (w, 0)
        }
        Err(e) => {
            screen.finish(bar, End::Failed(&e));
            (Vec::new(), 1)
        }
    };
    screen.flush();
    let name = ui::name(out);
    for w in warnings {
        ui::warn(&format!("{name}: {}", escape(&w)));
    }
    code
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn os(v: Vec<OsString>) -> Vec<String> {
        v.into_iter().map(|s| s.to_string_lossy().into_owned()).collect()
    }

    fn sample(profile: serde_json::Value) -> serde_json::Value {
        json!({
            "streams": [{
                "codec_name": "hevc", "width": 3840, "height": 2160, "r_frame_rate": "24000/1001",
                "start_time": "0.000000", "duration": "5400.5",
                "side_data_list": [
                    {"side_data_type": "Mastering display metadata"},
                    {"side_data_type": "DOVI configuration record", "dv_version_major": 1,
                     "dv_profile": profile, "dv_level": 6, "rpu_present_flag": 1}
                ]
            }],
            "format": {"duration": "5401.0"}
        })
    }

    #[test]
    fn reads_dolby_vision_profile() {
        let info = parse_video_info(&sample(json!(8))).unwrap();
        assert_eq!(info.dv_profile, Some(8));
        assert_eq!((info.width, info.height), (3840, 2160));
        assert_eq!(info.fps, "24000/1001");
        assert_eq!(info.duration, Some(5400.5));
        assert_eq!(require_dolby_vision(&info), Ok(8));
        assert_eq!(parse_video_info(&sample(json!("5"))).unwrap().dv_profile, Some(5));
    }

    #[test]
    fn no_dolby_vision() {
        let info = parse_video_info(&json!({"streams": [{"codec_name": "hevc", "side_data_list": [
            {"side_data_type": "Mastering display metadata"}]}], "format": {"duration": "10"}}))
        .unwrap();
        assert_eq!(info.dv_profile, None);
        assert_eq!(info.duration, Some(10.0));
        assert_eq!(require_dolby_vision(&info), Err("no Dolby Vision in the file".to_string()));
        assert!(parse_video_info(&json!({"streams": []})).is_err());
    }

    #[test]
    fn not_hevc() {
        let mut info = parse_video_info(&sample(json!(8))).unwrap();
        info.codec = "h264".into();
        assert!(require_dolby_vision(&info).unwrap_err().contains("not HEVC"));
    }

    #[test]
    fn modes() {
        assert_eq!(rpu_mode(5), 3);
        assert_eq!(rpu_mode(8), 2);
        assert_eq!(rpu_mode(7), 2);
    }

    #[test]
    fn timing() {
        assert_eq!(default_duration("24000/1001").as_deref(), Some("24000/1001p"));
        assert_eq!(default_duration("25/1").as_deref(), Some("25/1p"));
        assert_eq!(default_duration("0/0"), None);
        assert_eq!(default_duration(""), None);
        assert_eq!(sync_arg(0.0), None);
        assert_eq!(sync_arg(0.0001), None);
        assert_eq!(sync_arg(0.042).as_deref(), Some("0:42"));
        assert_eq!(sync_arg(-1.5).as_deref(), Some("0:-1500"));
    }

    #[test]
    fn dovi_tool_command_lines() {
        assert_eq!(
            os(extract_rpu_args(true, 3, OsStr::new("rpu.bin"))),
            ["--crop", "-m", "3", "extract-rpu", "-", "-o", "rpu.bin"]
        );
        assert_eq!(os(extract_rpu_args(false, 2, OsStr::new("r"))), ["-m", "2", "extract-rpu", "-", "-o", "r"]);
        assert_eq!(os(convert_args(OsStr::new("f.hevc"))), ["--crop", "-m", "0", "convert", "-", "-o", "f.hevc"]);
        assert_eq!(
            os(inject_args(OsStr::new("h.hevc"), OsStr::new("r.bin"), OsStr::new("m.hevc"))),
            ["inject-rpu", "-i", "h.hevc", "--rpu-in", "r.bin", "-o", "m.hevc"]
        );
    }

    #[test]
    fn ffmpeg_command_line() {
        assert_eq!(
            os(hevc_copy_args(Path::new("a.mkv"), OsStr::new("-"))),
            ["-v", "error", "-nostats", "-progress", "pipe:2", "-y", "-i", "a.mkv", "-map", "0:v:0", "-c:v", "copy",
             "-bsf:v", "hevc_mp4toannexb", "-f", "hevc", "-"]
        );
    }

    #[test]
    fn error_lines() {
        assert_eq!(last_line("Parsing\r[00:00] 50%\rError: bad RPU\n\n"), "bad RPU");
        assert_eq!(last_line("  \n"), "");
        assert_eq!(
            mismatch_lines("Rewriting\nMismatched lengths. video frames: 10, RPU frames: 9\nDone"),
            ["Mismatched lengths. video frames: 10, RPU frames: 9"]
        );
        assert!(mismatch_lines("all fine").is_empty());
    }

    #[test]
    fn progress_lines() {
        assert!(is_progress_line("out_time_us=123"));
        assert!(is_progress_line("progress=end"));
        assert!(!is_progress_line("Error opening input: x=y"));
        assert!(!is_progress_line("something broke"));
    }

    fn identify() -> serde_json::Value {
        json!({"tracks": [
            {"id": 0, "type": "video", "properties": {
                "language": "und", "language_ietf": "hu", "track_name": "Main", "default_duration": 41708333,
                "color_primaries": 9, "max_luminance": 1000.0, "default_track": true}},
            {"id": 1, "type": "audio", "properties": {"language": "eng"}}]})
    }

    #[test]
    fn video_options_with_language() {
        let mut w = Vec::new();
        let o = video_options(&identify(), Some("eng"), "24000/1001", 0.0, &mut w).unwrap();
        assert!(o.windows(2).any(|p| p == ["--language", "0:eng"]));
        assert!(!o.contains(&"--track-name".to_string()));
        assert!(o.windows(2).any(|p| p == ["--default-duration", "0:24000/1001p"]));
        assert!(!o.iter().any(|a| a.contains("41708333")));
        assert!(o.windows(2).any(|p| p == ["--color-primaries", "0:9"]));
        assert!(!o.contains(&"--sync".to_string()));
        assert_eq!(language(&identify()).as_deref(), Some("hu"));
    }

    #[test]
    fn video_options_own_properties() {
        let mut w = Vec::new();
        let o = video_options(&identify(), None, "25/1", 0.5, &mut w).unwrap();
        assert!(o.windows(2).any(|p| p == ["--language", "0:hu"]));
        assert!(o.windows(2).any(|p| p == ["--track-name", "0:Main"]));
        assert!(o.windows(2).any(|p| p == ["--sync", "0:500"]));
        assert!(video_options(&identify(), None, "0/0", 0.0, &mut w).is_err());
        assert!(video_options(&json!({"tracks": []}), None, "25/1", 0.0, &mut w).is_err());
    }

    #[test]
    fn mux_command_line() {
        let m = Mux {
            out: Path::new("out.mkv"),
            title: "out",
            video: Path::new(".out.mkv.pearl-1.merged.hevc"),
            video_options: vec!["--language".into(), "0:eng".into()],
            source: Path::new("-dv.mkv"),
        };
        assert_eq!(
            os(mux_args(&m)),
            ["-o", "out.mkv", "--title", "out", "--language", "0:eng", ".out.mkv.pearl-1.merged.hevc", "-D", "./-dv.mkv"]
        );
    }

    #[test]
    fn output_names() {
        assert_eq!(with_mkv_extension("a".into()), PathBuf::from("a.mkv"));
        assert_eq!(with_mkv_extension("a.MKV".into()), PathBuf::from("a.MKV"));
        assert_eq!(with_mkv_extension("a.v2".into()), PathBuf::from("a.v2.mkv"));
        assert_eq!(
            temp_path(Path::new("d/o.mkv"), "rpu.bin"),
            PathBuf::from(format!("d/.o.mkv.pearl-{}.rpu.bin", std::process::id()))
        );
    }

    #[test]
    fn output_checks() {
        let a = Path::new("/nonexistent/a.mkv");
        assert!(check_output(&[a], a, true).is_err());
        assert!(check_output(&[a], Path::new("/nonexistent/b.mkv"), false).is_ok());
        assert!(check_output(&[a], Path::new("/etc/hostname"), false).is_err());
        assert!(check_output(&[a], Path::new("/etc/hostname"), true).is_ok());
    }
}
