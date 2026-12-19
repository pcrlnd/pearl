use super::{downmix, keksh};
use crate::{cli, markup, net, reprint, rprintln, tools, ui, util};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

pub static SPEC: cli::Spec = cli::Spec {
    name: "spectrogram",
    about: "draw the spectrogram of audio files with sox",
    args: &[cli::Arg::new("INPUT", &["input audio file(s)"]).multiple()],
    opts: &[
        cli::Opt::val(
            "-c",
            "--channels",
            "N",
            &["convert to this many channels before drawing"],
        )
        .choices(&["1", "2", "6", "8"])
        .default_help("the input's channels"),
        cli::Opt::flag("-u", "--upload", &["also upload the PNG to kek.sh and print the URL"]),
    ],
    notes: &["the PNG is written to the current directory as [bold color(231)]<input name>.png[/bold color(231)]"],
};

/// Deletes the file when dropped.
struct TempFile(PathBuf);

impl Drop for TempFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

pub fn run(m: &cli::Matches) -> i32 {
    let channels = m.value("--channels").map(str::to_owned);
    let upload = m.flag("--upload");
    let ffmpeg = tools::find("ffmpeg");
    tools::find("ffprobe");
    let sox = tools::find("sox");
    if !tools::sox_has_spectrogram(&sox) {
        ui::fail(&format!(
            "the [bold yellow]sox[/bold yellow] at {} has no spectrogram effect, run [bold cyan]pearl tooldownloader sox[/bold cyan]",
            markup::escape(&sox.to_string_lossy())
        ));
    }
    let agent = net::agent_long();
    let mut failed = false;
    let mut outputs: Vec<PathBuf> = Vec::new();
    for input in m.paths() {
        let name = ui::name(&input);
        let out = util::out_in_cwd(&input, ".png");
        if outputs.contains(&out) {
            ui::error(&format!("{name}: {} would be written more than once", markup::escape(&out.to_string_lossy())));
            failed = true;
            continue;
        }
        outputs.push(out.clone());
        let plain = input.file_name().map_or_else(String::new, |n| n.to_string_lossy().into_owned());
        let plain = markup::escape(&plain);
        match draw(&ffmpeg, &sox, &input, &out, &plain, channels.as_deref()) {
            Ok(()) => rprintln!("{name} -> {}", markup::escape(&out.to_string_lossy())),
            Err(e) => {
                ui::error(&format!("{name}: {}", markup::escape(&e)));
                failed = true;
                continue;
            }
        }
        if upload {
            match keksh::upload(&agent, &out) {
                Ok(url) => {
                    let file = out.file_name().map_or_else(String::new, |n| n.to_string_lossy().into_owned());
                    rprintln!("[bold cyan]{}[/bold cyan]: {}", markup::escape(&file), markup::escape(&url));
                }
                Err(e) => {
                    ui::error(&format!("{name}: upload failed: {}", markup::escape(&e)));
                    failed = true;
                }
            }
        }
    }
    i32::from(failed)
}

/// Decodes the input to a temporary sox file with ffmpeg, then draws it into `out`.
fn draw(ffmpeg: &Path, sox: &Path, input: &Path, out: &Path, name: &str, channels: Option<&str>) -> Result<(), String> {
    let duration = tools::probe_duration(input).unwrap_or(0.0);
    let temp = TempFile(PathBuf::from(format!(".{}.pearl-{}.sox", util::stem(input), std::process::id())));
    let mut args: Vec<String> = ["-y", "-v", "error", "-drc_scale", "0", "-i"].iter().map(|s| s.to_string()).collect();
    args.push(input.to_string_lossy().into_owned());
    args.push("-vn".to_string());
    if let Some(n) = channels {
        args.extend(["-ac".to_string(), n.to_string()]);
    }
    args.extend(["-f".to_string(), "sox".to_string(), temp.0.to_string_lossy().into_owned()]);
    downmix::run_ffmpeg(ffmpeg, &args, name, "decoding", duration)?;

    reprint!("\r{name}: drawing");
    let result = Command::new(sox)
        .arg(&temp.0)
        .args(["-n", "spectrogram", "-x", "1776", "-Y", "1080", "-o"])
        .arg(out)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .output();
    reprint!("\r{}\r", " ".repeat(name.len() + 10));
    let output = result.map_err(|e| format!("could not run sox: {e}"))?;
    if output.status.success() {
        return Ok(());
    }
    let _ = std::fs::remove_file(out);
    let text = String::from_utf8_lossy(&output.stderr);
    let msg = text.trim();
    Err(if msg.is_empty() { "sox failed".to_string() } else { format!("sox failed: {msg}") })
}
