use crate::{cli, markup, rprintln, tools, ui, util};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

pub static SPEC: cli::Spec = cli::Spec {
    name: "audiostretch",
    about: "stretch audio between frame rates with sox",
    args: &[cli::Arg::new("INPUT", &["input file(s)"]).multiple()],
    opts: &[
        cli::Opt::val(
            "-f",
            "--from",
            "FPS",
            &["source frame rate: a number or a fraction like [bold color(231)]24000/1001[/bold color(231)]"],
        )
        .default("25"),
        cli::Opt::val("-t", "--to", "FPS", &["target frame rate"]).default("24000/1001"),
        cli::Opt::val(
            "-m",
            "--mode",
            "MODE",
            &[
                "[bold color(231)]tstretch[/bold color(231)] keeps the pitch (sox tempo),",
                "[bold color(231)]resample[/bold color(231)] changes it (sox speed)",
            ],
        )
        .choices(&["tstretch", "resample"])
        .default("tstretch"),
        cli::Opt::val(
            "-c",
            "--channels",
            "N",
            &["[bold color(231)]2[/bold color(231)]=2.0, [bold color(231)]6[/bold color(231)]=5.1, [bold color(231)]8[/bold color(231)]=7.1 (wav for 2, w64 for 6 and 8)"],
        )
        .choices(&["2", "6", "8"])
        .default("2"),
        cli::Opt::val("-s", "--sample-rate", "HZ", &["resample the output with sox"])
            .default_help("keep the source rate"),
        cli::Opt::val("-b", "--bit-depth", "N", &["output bit depth"])
            .choices(&["16", "24", "32"])
            .default("24"),
        cli::Opt::val("-j", "--threads", "N", &["files processed in parallel"]).default("4"),
    ],
    notes: &[],
};

/// `25`, `23.976`, `24000/1001`; the common ntsc names map to exact fractions.
fn parse_fps(s: &str) -> Option<f64> {
    let s = s.trim();
    let v = match s {
        "23.976" => 24000.0 / 1001.0,
        "29.97" => 30000.0 / 1001.0,
        "59.94" => 60000.0 / 1001.0,
        "47.952" => 48000.0 / 1001.0,
        _ => match s.split_once('/') {
            Some((a, b)) => a.trim().parse::<f64>().ok()? / b.trim().parse::<f64>().ok()?,
            None => s.parse::<f64>().ok()?,
        },
    };
    (v.is_finite() && v > 0.0).then_some(v)
}

fn fmt_fps(v: f64) -> String {
    let s = format!("{v:.3}");
    s.trim_end_matches('0').trim_end_matches('.').to_string()
}

struct Job {
    ffmpeg: PathBuf,
    sox: PathBuf,
    channels: String,
    bits: String,
    effect: &'static str,
    factor: String,
    rate: Option<String>,
    ext: &'static str,
    verbose: bool,
}

fn stretch(job: &Job, input: &Path) -> Result<PathBuf, String> {
    let out = util::out_in_cwd(input, &format!("_as.{}", job.ext));
    let mut ff = Command::new(&job.ffmpeg);
    ff.arg("-nostdin");
    ff.args(["-drc_scale", "0", "-i"])
        .arg(input)
        .args(["-v", "quiet", "-ac", &job.channels, "-f", "sox", "-"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped());
    let mut ff = ff.spawn().map_err(|e| format!("could not run ffmpeg: {e}"))?;
    let pipe = ff.stdout.take().ok_or("no ffmpeg output")?;
    let mut sox = Command::new(&job.sox);
    sox.arg("-p");
    if job.verbose {
        sox.arg("-S");
    }
    sox.args(["-b", &job.bits]).arg(&out).args([job.effect, &job.factor]);
    if let Some(r) = &job.rate {
        sox.args(["rate", r]);
    }
    sox.stdin(Stdio::from(pipe));
    let sox_status = match sox.status() {
        Ok(s) => s,
        Err(e) => {
            let _ = ff.kill();
            let _ = ff.wait();
            return Err(format!("could not run sox: {e}"));
        }
    };
    let ff_status = ff.wait().map_err(|e| e.to_string())?;
    if !sox_status.success() {
        return Err("sox failed".to_string());
    }
    if !ff_status.success() {
        return Err("ffmpeg failed".to_string());
    }
    Ok(out)
}

pub fn run(m: &cli::Matches) -> i32 {
    let fps = |long: &str| match m.value(long).and_then(parse_fps) {
        Some(v) => v,
        None => cli::usage_error(
            &SPEC,
            &format!(
                "argument {}: invalid frame rate: '{}'",
                if long == "--from" { "-f/--from" } else { "-t/--to" },
                markup::escape(m.value(long).unwrap_or(""))
            ),
        ),
    };
    let (from, to) = (fps("--from"), fps("--to"));
    let factor = to / from;
    let threads: usize = match m.parsed::<usize>("--threads") {
        Some(n) if n > 0 => n,
        _ => cli::usage_error(&SPEC, "argument -j/--threads: must be at least 1"),
    };
    let rate = m.parsed::<u32>("--sample-rate").map(|r| r.to_string());
    let channels = m.value("--channels").unwrap_or("2").to_string();
    let inputs = m.paths();
    let workers = threads.min(inputs.len());
    let mode = m.value("--mode").unwrap_or("tstretch");
    let job = Job {
        ffmpeg: tools::find("ffmpeg"),
        sox: tools::find("sox"),
        ext: if channels == "2" { "wav" } else { "w64" },
        channels,
        bits: m.value("--bit-depth").unwrap_or("24").to_string(),
        effect: if mode == "resample" { "speed" } else { "tempo" },
        factor: format!("{factor:.11}"),
        rate,
        verbose: workers <= 1,
    };
    rprintln!(
        "{} -> {} (factor {}, {})",
        fmt_fps(from),
        fmt_fps(to),
        job.factor,
        job.effect
    );
    let next = AtomicUsize::new(0);
    let failed = AtomicBool::new(false);
    std::thread::scope(|s| {
        for _ in 0..workers {
            s.spawn(|| {
                loop {
                    let i = next.fetch_add(1, Ordering::SeqCst);
                    let Some(input) = inputs.get(i) else { break };
                    let name = ui::name(input);
                    if !job.verbose {
                        rprintln!("{name}: started");
                    }
                    match stretch(&job, input) {
                        Ok(out) => rprintln!("{name} -> {}", markup::escape(&out.to_string_lossy())),
                        Err(e) => {
                            ui::error(&format!("{name}: {}", markup::escape(&e)));
                            failed.store(true, Ordering::SeqCst);
                        }
                    }
                }
            });
        }
    });
    i32::from(failed.load(Ordering::SeqCst))
}
