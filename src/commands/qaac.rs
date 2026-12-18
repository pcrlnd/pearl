use crate::markup::escape;
use crate::progress::{Bar, COLOR_ENCODE, End, Ui};
use crate::{cli, tools, ui, util};
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

pub static SPEC: cli::Spec = cli::Spec {
    name: "qaac",
    about: "encode audio to stereo AAC with qaac",
    args: &[cli::Arg::new("INPUT", &["input audio file(s)"]).multiple()],
    opts: &[
        cli::Opt::val("-o", "--output", "DIR", &["output folder"]).default_help("current directory"),
        cli::Opt::val("-q", "--quality", "N", &["qaac TVBR quality (0-127)"]).default("110"),
        cli::Opt::val("-t", "--threads", "N", &["files encoded in parallel"])
            .default_help("available parallelism minus [bold color(231)]1[/bold color(231)]"),
    ],
    notes: &[],
};

fn default_threads() -> usize {
    std::thread::available_parallelism().map_or(2, |n| n.get()).saturating_sub(1).max(1)
}

/// `<dir>/<stem>.m4a`, or `<stem>_qaac.m4a` if that is the input itself.
fn output_for(input: &Path, dir: &Path) -> PathBuf {
    let stem = util::stem(input);
    let out = dir.join(format!("{stem}.m4a"));
    match (std::fs::canonicalize(input), std::fs::canonicalize(&out)) {
        (Ok(a), Ok(b)) if a == b => dir.join(format!("{stem}_qaac.m4a")),
        _ => out,
    }
}

/// A line of ffmpeg's `-progress` output (`key=value`), not an error message.
fn is_progress_key(line: &str) -> bool {
    let Some((key, _)) = line.split_once('=') else {
        return false;
    };
    matches!(
        key,
        "frame"
            | "fps"
            | "bitrate"
            | "total_size"
            | "out_time_us"
            | "out_time_ms"
            | "out_time"
            | "dup_frames"
            | "drop_frames"
            | "speed"
            | "progress"
    ) || key.starts_with("stream_")
}

/// Reads ffmpeg's stderr: progress goes to `bar` (`duration` in seconds, if
/// known), everything else is returned as the error text.
pub(super) fn read_ffmpeg_stderr(stderr: impl std::io::Read, bar: &Bar, duration: Option<f64>) -> Vec<String> {
    let mut messages = Vec::new();
    for line in BufReader::new(stderr).lines().map_while(Result::ok) {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        if !is_progress_key(line) {
            messages.push(line.to_string());
        } else if let (Some(duration), Some(micros)) = (
            duration,
            line.strip_prefix("out_time_us=")
                .or_else(|| line.strip_prefix("out_time_ms="))
                .and_then(|v| v.parse::<f64>().ok()),
        ) {
            bar.percent(micros / 1e6 / duration * 100.0);
        }
    }
    messages
}

fn encode(
    ffmpeg: &Path,
    qaac: &Path,
    quality: &str,
    input: &Path,
    out: &Path,
    bar: &Bar,
) -> Result<(), String> {
    let out_arg = out_arg(qaac, out)?;
    let duration = tools::probe_duration(input).ok().filter(|d| d.is_finite() && *d > 0.0);
    if duration.is_none() {
        bar.indeterminate();
    }
    let mut ff = Command::new(ffmpeg)
        .args(["-v", "error", "-nostats", "-progress", "pipe:2", "-i"])
        .arg(input)
        .args(["-ac", "2", "-c:a", "pcm_f32le", "-f", "wav", "-"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("could not run ffmpeg: {e}"))?;
    let pipe = ff.stdout.take().ok_or("no ffmpeg output")?;
    let ff_err = ff.stderr.take().ok_or("no ffmpeg output")?;
    std::thread::scope(|s| {
        let reader = s.spawn(|| read_ffmpeg_stderr(ff_err, bar, duration));
        let q = Command::new(qaac)
            .args(["-V", quality, "--no-delay", "--ignorelength", "-o"])
            .arg(&out_arg)
            .arg("-")
            .stdin(Stdio::from(pipe))
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .output();
        let q = match q {
            Ok(q) => q,
            Err(e) => {
                let _ = ff.kill();
                let _ = ff.wait();
                let _ = reader.join();
                return Err(format!("could not run qaac: {e}"));
            }
        };
        let ff_ok = ff.wait().map_err(|e| e.to_string())?.success();
        let messages = reader.join().unwrap_or_default();
        if !q.status.success() || !ff_ok {
            let _ = std::fs::remove_file(out);
            if !q.status.success() {
                let err = String::from_utf8_lossy(&q.stderr);
                let last = err.lines().rev().map(str::trim).find(|l| !l.is_empty()).unwrap_or("");
                return Err(format!("qaac failed: {last}").trim_end_matches(": ").to_string());
            }
            let last = messages.last().map_or("", String::as_str);
            return Err(format!("ffmpeg failed to decode the audio: {last}")
                .trim_end_matches(": ")
                .to_string());
        }
        Ok(())
    })
}

/// The `-o` argument: a Windows path when a Windows qaac runs under WSL.
fn out_arg(qaac: &Path, out: &Path) -> Result<std::ffi::OsString, String> {
    #[cfg(target_os = "linux")]
    if qaac.extension().is_some_and(|e| e.eq_ignore_ascii_case("exe")) && util::is_wsl() {
        return util::wsl_win_path(out).map(Into::into);
    }
    let _ = qaac;
    Ok(out.as_os_str().to_owned())
}

pub fn run(m: &cli::Matches) -> i32 {
    let quality: u32 = m.parsed("--quality").unwrap_or(110);
    if quality > 127 {
        cli::usage_error(m.spec(), "argument -q/--quality: must be between 0 and 127");
    }
    let threads = m.parsed::<usize>("--threads").unwrap_or_else(default_threads);
    if threads == 0 {
        cli::usage_error(m.spec(), "argument -t/--threads: must be at least 1");
    }
    let dir = m.value("--output").map_or_else(|| PathBuf::from("."), PathBuf::from);
    let inputs = m.paths();
    let outputs: Vec<PathBuf> = inputs.iter().map(|i| output_for(i, &dir)).collect();
    for (i, o) in outputs.iter().enumerate() {
        if let Some(j) = outputs[..i].iter().position(|p| p == o) {
            cli::usage_error(
                m.spec(),
                &format!(
                    "{} and {} would both be written to {}",
                    escape(&inputs[j].to_string_lossy()),
                    escape(&inputs[i].to_string_lossy()),
                    escape(&o.to_string_lossy())
                ),
            );
        }
    }
    if let Err(e) = std::fs::create_dir_all(&dir) {
        ui::error(&format!("could not create {}: {}", ui::name(&dir), escape(&e.to_string())));
        return 1;
    }
    let ffmpeg = tools::find("ffmpeg");
    let qaac = tools::find_any(&["qaac64", "qaac"]);
    let quality = quality.to_string();
    let total = inputs.len();
    let screen = Ui::new(total);
    let next = AtomicUsize::new(0);
    let failed = AtomicBool::new(false);
    std::thread::scope(|scope| {
        for _ in 0..threads.min(total) {
            scope.spawn(|| {
                loop {
                    let i = next.fetch_add(1, Ordering::SeqCst);
                    if i >= total {
                        break;
                    }
                    let name = outputs[i].file_name().map_or_else(
                        || outputs[i].to_string_lossy().into_owned(),
                        |n| n.to_string_lossy().into_owned(),
                    );
                    let bar = screen.add_bar(i, "", "", COLOR_ENCODE, &name);
                    match encode(&ffmpeg, &qaac, &quality, &inputs[i], &outputs[i], &bar) {
                        Ok(()) => {
                            screen.finish(bar, End::Done);
                        }
                        Err(e) => {
                            failed.store(true, Ordering::SeqCst);
                            screen.finish(bar, End::Failed(&e));
                        }
                    }
                }
            });
        }
    });
    screen.flush();
    i32::from(failed.load(Ordering::SeqCst))
}
