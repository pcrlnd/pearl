use crate::markup::escape;
use crate::{cli, reprint, reprintln, tools, ui, util};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Mutex;

pub static SPEC: cli::Spec = cli::Spec {
    name: "imagegen",
    about: "save evenly spaced screenshots of a video",
    args: &[cli::Arg::new("INPUT", &["input video(s)"]).multiple()],
    opts: &[
        cli::Opt::val("-n", "--count", "N", &["number of screenshots"]).default("6"),
        cli::Opt::val("-j", "--threads", "N", &["parallel extractions"])
            .default_help("available parallelism, at most [bold color(231)]8[/bold color(231)]"),
        cli::Opt::val("-o", "--output", "DIR", &["output directory"]).default_help("current directory"),
    ],
    notes: &[],
};

/// Available parallelism, at most 8.
pub fn default_threads() -> usize {
    std::thread::available_parallelism().map_or(4, |n| n.get()).min(8)
}

/// Runs `job(0..n)` on `threads` threads; results come back in order. After each
/// finished job `progress(done, n)` is called. The first error aborts the rest.
pub fn run_parallel<T: Send>(
    n: usize,
    threads: usize,
    job: impl Fn(usize) -> Result<T, String> + Sync,
    progress: impl Fn(usize, usize) + Sync,
) -> Result<Vec<T>, String> {
    let next = AtomicUsize::new(0);
    let done = AtomicUsize::new(0);
    let abort = AtomicBool::new(false);
    let slots: Mutex<Vec<Option<T>>> = Mutex::new((0..n).map(|_| None).collect());
    let error: Mutex<Option<String>> = Mutex::new(None);
    progress(0, n);
    std::thread::scope(|s| {
        for _ in 0..threads.clamp(1, n.max(1)) {
            s.spawn(|| {
                loop {
                    let i = next.fetch_add(1, Ordering::SeqCst);
                    if i >= n || abort.load(Ordering::SeqCst) {
                        break;
                    }
                    match job(i) {
                        Ok(v) => {
                            slots.lock().unwrap()[i] = Some(v);
                            let d = done.fetch_add(1, Ordering::SeqCst) + 1;
                            progress(d, n);
                        }
                        Err(e) => {
                            abort.store(true, Ordering::SeqCst);
                            error.lock().unwrap().get_or_insert(e);
                        }
                    }
                }
            });
        }
    });
    if let Some(e) = error.into_inner().unwrap() {
        return Err(e);
    }
    Ok(slots.into_inner().unwrap().into_iter().map(Option::unwrap).collect())
}

pub fn progress_line(name: &str, label: &str, done: usize, total: usize) {
    let pct = if total == 0 { 100 } else { done * 100 / total };
    reprint!("\r{name}: {label}: {pct:02}% [{done}/{total}]");
}

fn extract(ffmpeg: &Path, input: &Path, secs: f64, out: &Path) -> Result<(), String> {
    let o = Command::new(ffmpeg)
        .args(["-v", "error", "-y", "-ss", &format!("{secs:.3}"), "-i"])
        .arg(input)
        .args(["-map", "0:v:0", "-frames:v", "1", "-update", "1"])
        .arg(out)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("could not run ffmpeg: {e}"))?;
    if !o.status.success() || !out.is_file() {
        let msg = String::from_utf8_lossy(&o.stderr);
        return Err(format!("ffmpeg failed: {}", msg.trim()));
    }
    Ok(())
}

fn process(input: &Path, count: usize, threads: usize, dir: &Path, ffmpeg: &Path) -> Result<(), String> {
    let duration = tools::probe_duration(input)?;
    let interval = duration / (count + 1) as f64;
    let stem = util::stem(input);
    let width = count.to_string().len().max(3);
    let name = ui::name(input);
    run_parallel(
        count,
        threads,
        |i| {
            let out = dir.join(format!("{stem}_{:0width$}.png", i + 1));
            extract(ffmpeg, input, interval * (i + 1) as f64, &out)
        },
        |d, t| progress_line(&name, "Saving images", d, t),
    )?;
    reprintln!("");
    Ok(())
}

pub fn run(m: &cli::Matches) -> i32 {
    let count = m.parsed::<usize>("--count").unwrap_or(6);
    let threads = m.parsed::<usize>("--threads").unwrap_or_else(default_threads);
    if count == 0 {
        cli::usage_error(m.spec(), "argument -n/--count: must be at least 1");
    }
    if threads == 0 {
        cli::usage_error(m.spec(), "argument -j/--threads: must be at least 1");
    }
    let dir = m.value("--output").map_or_else(|| PathBuf::from("."), PathBuf::from);
    if let Err(e) = std::fs::create_dir_all(&dir) {
        ui::error(&format!("could not create {}: {}", ui::name(&dir), escape(&e.to_string())));
        return 1;
    }
    let ffmpeg = tools::find("ffmpeg");
    tools::find("ffprobe");
    let mut failed = false;
    for input in m.paths() {
        if let Err(e) = process(&input, count, threads, &dir, &ffmpeg) {
            reprintln!("");
            ui::error(&format!("{}: {}", ui::name(&input), escape(&e)));
            failed = true;
        }
    }
    i32::from(failed)
}
