use crate::progress::{End, Ui, COLOR_ENCODE};
use super::keksh;
use crate::{cli, markup, net, rprintln, tools, ui, util};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};

mod draw;
mod spectrum;
mod stream;
mod timemap;

use stream::{TrackCols, TrackParams};
use timemap::{Mapping, Mode};

pub static SPEC: cli::Spec = cli::Spec {
    name: "spectrocomp",
    about: "compare two audio tracks on a spectrogram image",
    args: &[
        cli::Arg::new("ORIGINAL", &["the original track, red"]),
        cli::Arg::new("SECOND", &["the track compared to it, green"]),
    ],
    opts: &[
        cli::Opt::val("-t1", "--track1", "N", &["audio track of ORIGINAL, from 0"]).default("0").no_config(),
        cli::Opt::val("-t2", "--track2", "N", &["audio track of SECOND, from 0"]).default("0").no_config(),
        cli::Opt::val(
            "-f",
            "--from-fps",
            "FPS",
            &["frame rate of SECOND: pal, ntsc, 25,", "23.976 or 24000/1001, needs --to-fps"],
        )
        .default_help("compared untouched")
        .no_config(),
        cli::Opt::val(
            "-t",
            "--to-fps",
            "FPS",
            &["frame rate SECOND is converted to, like", "--from-fps, needs --from-fps"],
        )
        .default_help("compared untouched")
        .no_config(),
        cli::Opt::val("-m", "--mode", "MODE", &["how SECOND is converted, only used with", "--from-fps and --to-fps"])
            .choices(&["resample", "timestretch"])
            .default("resample"),
        cli::Opt::val("-d", "--delay", "MS", &["delay of SECOND in ms, can be negative", "or fractional"])
            .default("0")
            .no_config(),
        cli::Opt::val("-s", "--start", "TIME", &["start of the timeline drawn, like 5:00 or", "1:02:03.5"])
            .default_help("0")
            .no_config(),
        cli::Opt::val("-e", "--end", "TIME", &["end of the timeline drawn"])
            .default_help("the end of the longer track")
            .no_config(),
        cli::Opt::val("-r", "--resolution", "WxH", &["size of the image, at least 1280x720"]).default("1920x1080"),
        cli::Opt::flag("-u", "--upload", &["also upload the PNG to kek.sh and print the URL"]),
        cli::Opt::val("-o", "--output", "FILE", &["output PNG"])
            .default_help("[bold color(231)]<ORIGINAL name>_spectrocomp.png[/bold color(231)]")
            .no_config(),
        cli::Opt::long_flag("--force", &["overwrite the output"]).no_config(),
    ],
    notes: &["needs [bold yellow]ffmpeg[/bold yellow] and [bold yellow]ffprobe[/bold yellow]"],
};

/// ffmpeg decoding one audio stream to mono s16le on a pipe; killed when dropped.
struct Decoder {
    child: Child,
    stdout: ChildStdout,
    err: Option<std::thread::JoinHandle<String>>,
}

impl Decoder {
    fn spawn(ffmpeg: &Path, input: &Path, track: usize, rate: u32, seek: Option<f64>) -> Result<Decoder, String> {
        let mut cmd = Command::new(ffmpeg);
        cmd.args(["-hide_banner", "-nostdin", "-v", "error"]);
        if let Some(s) = seek {
            cmd.arg("-ss").arg(format!("{s:.6}"));
        }
        cmd.args(["-drc_scale", "0", "-i"]).arg(input);
        cmd.args(["-map", &format!("0:a:{track}"), "-vn", "-sn", "-dn", "-ar", &rate.to_string()]);
        cmd.args(["-ac", "1", "-c:a", "pcm_s16le", "-f", "s16le", "pipe:1"]);
        let mut child = cmd
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| format!("could not run ffmpeg: {e}"))?;
        let stdout = child.stdout.take().ok_or("no ffmpeg output")?;
        let mut stderr = child.stderr.take().ok_or("no ffmpeg output")?;
        let err = std::thread::spawn(move || {
            let mut bytes = Vec::new();
            let _ = stderr.read_to_end(&mut bytes);
            String::from_utf8_lossy(&bytes).into_owned()
        });
        Ok(Decoder { child, stdout, err: Some(err) })
    }
}

impl Read for Decoder {
    fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
        let n = self.stdout.read(out)?;
        if n == 0 {
            let status = self.child.wait()?;
            if !status.success() {
                let text = self.err.take().and_then(|h| h.join().ok()).unwrap_or_default();
                let tail: Vec<&str> = text.lines().rev().take(3).collect();
                let tail = tail.into_iter().rev().collect::<Vec<_>>().join(" ");
                return Err(std::io::Error::other(format!("ffmpeg failed: {tail}")));
            }
        }
        Ok(n)
    }
}

impl Drop for Decoder {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        if let Some(h) = self.err.take() {
            let _ = h.join();
        }
    }
}

struct Source {
    path: PathBuf,
    track: usize,
    rate: u32,
    /// Length in seconds.
    duration: f64,
}

fn probe(path: &Path, track: usize) -> Result<Source, String> {
    let d = tools::probe_audio_detail(path, track)?;
    if d.sample_rate == 0 {
        return Err(format!("no sample rate found in {}", path.display()));
    }
    let duration = match d.duration.filter(|d| *d > 0.0) {
        Some(d) => d,
        None => tools::probe_duration(path).map_err(|_| "can't tell the length of the file, give --end".to_string())?,
    };
    Ok(Source { path: path.to_path_buf(), track, rate: d.sample_rate, duration })
}

/// Decodes one track and computes its columns.
fn run_track(
    ffmpeg: &Path,
    src: &Source,
    p: &TrackParams,
    bar: &crate::progress::Bar,
    abort: &AtomicBool,
) -> Result<TrackCols, String> {
    let needs = stream::needs(p);
    let (s0, last) = (stream::first_sample(&needs), stream::last_sample(&needs));
    let row_map = spectrum::row_map(p.rows, p.n, p.rate);
    let total = (last - s0).max(1) as f64;
    let mut shown = -1i64;
    let mut progress = |end: i64| {
        let pct = (((end - s0) as f64 / total) * 100.0).clamp(0.0, 100.0);
        if pct as i64 != shown {
            shown = pct as i64;
            bar.percent(pct);
        }
    };
    let result = if last <= s0 {
        stream::extract(std::io::empty(), s0, p, &needs, &row_map, abort, &mut progress)
    } else {
        let seek = (s0 > 0).then(|| s0 as f64 / f64::from(p.rate));
        let dec = Decoder::spawn(ffmpeg, &src.path, src.track, p.rate, seek)?;
        stream::extract(dec, s0, p, &needs, &row_map, abort, &mut progress)
    };
    if result.is_err() {
        abort.store(true, Ordering::Relaxed);
    }
    result
}

fn number(m: &cli::Matches, long: &str) -> Option<f64> {
    let v = m.value(long)?;
    match v.trim().parse::<f64>() {
        Ok(x) if x.is_finite() => Some(x),
        _ => bad(m, long, v),
    }
}

fn bad(m: &cli::Matches, long: &str, v: &str) -> ! {
    let label = m.spec().opts.iter().find(|o| o.long == long).map_or_else(|| long.to_string(), |o| o.label());
    cli::usage_error(m.spec(), &format!("argument {label}: invalid value: '{}'", markup::escape(v)))
}

/// `WIDTHxHEIGHT` (also `X` or `\u{d7}`), width 1280 to 16384, height 720 to 16384.
fn parse_resolution(text: &str) -> Option<(u32, u32)> {
    let (w, h) = text.split_once(['x', 'X', '\u{d7}'])?;
    let (w, h) = (w.trim().parse::<u32>().ok()?, h.trim().parse::<u32>().ok()?);
    ((1280..=16384).contains(&w) && (720..=16384).contains(&h)).then_some((w, h))
}

fn resolution(m: &cli::Matches) -> (u32, u32) {
    let v = m.value("--resolution").unwrap_or("1920x1080");
    parse_resolution(v).unwrap_or_else(|| {
        let why = if v.contains(['x', 'X', '\u{d7}']) { "expected WIDTHxHEIGHT like 1920x1080, at least 1280x720, at most 16384" } else { "expected WIDTHxHEIGHT like 1920x1080" };
        cli::usage_error(m.spec(), &format!("argument -r/--resolution: {why}"))
    })
}

fn index(m: &cli::Matches, long: &str) -> usize {
    let v = m.value(long).unwrap_or("0");
    v.trim().parse::<usize>().unwrap_or_else(|_| bad(m, long, v))
}

fn time(m: &cli::Matches, long: &str) -> Option<f64> {
    let v = m.value(long)?;
    Some(util::parse_time(v).unwrap_or_else(|| bad(m, long, v)))
}

fn delay_label(ms: f64) -> String {
    let s = format!("{ms:+.3}");
    let s = s.trim_end_matches('0').trim_end_matches('.');
    if s == "+0" || s == "-0" { "0".to_string() } else { s.to_string() }
}

pub fn run(m: &cli::Matches) -> i32 {
    let paths = m.paths();
    let (original, second) = (&paths[0], &paths[1]);
    let tracks = [index(m, "--track1"), index(m, "--track2")];
    let delay = number(m, "--delay").unwrap_or(0.0);
    let from = m.value("--from-fps").map(|v| timemap::parse_fps(v).unwrap_or_else(|| bad(m, "--from-fps", v)));
    let to = m.value("--to-fps").map(|v| timemap::parse_fps(v).unwrap_or_else(|| bad(m, "--to-fps", v)));
    if from.is_some() != to.is_some() {
        cli::usage_error(m.spec(), "--from-fps and --to-fps must be given together");
    }
    let mode = match (from, m.value("--mode")) {
        (None, _) => Mode::Untouched,
        (_, Some("timestretch")) => Mode::TimeStretch,
        _ => Mode::Resample,
    };
    let ratio = from.zip(to).map_or(1.0, |(f, t)| t / f);
    let (start_opt, end_opt) = (time(m, "--start"), time(m, "--end"));
    let (width, height) = resolution(m);
    let upload = m.flag("--upload");
    let out = m.value("--output").map_or_else(|| util::out_in_cwd(original, "_spectrocomp.png"), PathBuf::from);
    if out.exists() && !m.flag("--force") {
        ui::error(&format!(
            "{} already exists, use [green]--force[/green] to overwrite it",
            markup::escape(&out.to_string_lossy())
        ));
        return 1;
    }

    let ffmpeg = tools::find("ffmpeg");
    tools::find("ffprobe");
    let (a, b) = match (probe(original, tracks[0]), probe(second, tracks[1])) {
        (Ok(a), Ok(b)) => (a, b),
        (Err(e), _) | (_, Err(e)) => {
            ui::error(&markup::escape(&e));
            return 1;
        }
    };

    let map2 = Mapping { mode, ratio, offset: -delay / 1000.0 };
    let start = start_opt.unwrap_or(0.0);
    let end = end_opt.unwrap_or_else(|| a.duration.max(map2.timeline_time(b.duration)));
    if end <= start {
        ui::error(&format!(
            "the end ({}) must be after the start ({})",
            draw::format_range_time(end),
            draw::format_range_time(start)
        ));
        return 1;
    }

    let lay = draw::layout(width, height);
    let step = (end - start) / f64::from(lay.cols);
    let window_ms = spectrum::effective_window_ms(spectrum::WINDOW_SETTING_MS, step);
    let params = |s: &Source, map: Mapping| TrackParams {
        rate: s.rate,
        cols: lay.cols as usize,
        start,
        step,
        map,
        n: spectrum::fft_size(s.rate, window_ms),
        rows: lay.spec_h as usize,
    };
    let p = [params(&a, Mapping::IDENTITY), params(&b, map2)];
    let srcs = [&a, &b];

    let screen = Ui::new(2);
    let bars = [0, 1].map(|i| screen.add_bar(i, "ffmpeg", "decode", COLOR_ENCODE, &ui_name(srcs[i])));
    let abort = AtomicBool::new(false);
    let results: Vec<Result<TrackCols, String>> = std::thread::scope(|s| {
        let handles: Vec<_> = (0..2)
            .map(|i| {
                let (ffmpeg, src, p, bar, abort) = (&ffmpeg, srcs[i], &p[i], &bars[i], &abort);
                s.spawn(move || run_track(ffmpeg, src, p, bar, abort))
            })
            .collect();
        handles.into_iter().map(|h| h.join().unwrap_or_else(|_| Err("decoder thread failed".to_string()))).collect()
    });
    let mut failed = None;
    let mut cols: Vec<TrackCols> = Vec::new();
    for (bar, r) in bars.into_iter().zip(results) {
        match r {
            Ok(c) => {
                screen.finish(bar, End::Done);
                cols.push(c);
            }
            Err(e) => {
                screen.finish(bar, End::Failed(&e));
                // The other track's "cancelled" is a result of this error.
                if failed.is_none() || failed.as_deref() == Some("cancelled") {
                    failed = Some(e);
                }
            }
        }
    }
    screen.flush();
    if let Some(e) = failed {
        ui::error(&markup::escape(&e));
        return 1;
    }

    let name = |p: &Path| p.file_name().map_or_else(String::new, |n| n.to_string_lossy().into_owned());
    let convert = match mode {
        Mode::Untouched => "untouched".to_string(),
        _ => format!(
            "{} {} \u{2192} {} fps",
            if mode == Mode::Resample { "resample" } else { "time-stretch" },
            timemap::fps_label(from.unwrap_or(1.0)),
            timemap::fps_label(to.unwrap_or(1.0))
        ),
    };
    let header = draw::Header {
        names: [name(original), name(second)],
        tracks,
        settings: format!(
            "{convert}  \u{b7}  delay {} ms  \u{b7}  {} \u{2013} {}",
            delay_label(delay),
            draw::format_range_time(start),
            draw::format_range_time(end)
        ),
    };
    let cols: [TrackCols; 2] = cols.try_into().ok().expect("two tracks");
    let img = draw::render(&lay, &header, &cols, start, end);
    if let Err(e) = img.save(&out) {
        ui::error(&format!("could not write {}: {}", markup::escape(&out.to_string_lossy()), markup::escape(&e.to_string())));
        return 1;
    }
    rprintln!("{} -> {}", ui::name(original), markup::escape(&out.to_string_lossy()));
    if upload {
        let agent = net::agent_long();
        match keksh::upload(&agent, &out) {
            Ok(url) => {
                let file = out.file_name().map_or_else(String::new, |n| n.to_string_lossy().into_owned());
                rprintln!("[bold cyan]{}[/bold cyan]: {}", markup::escape(&file), markup::escape(&url));
            }
            Err(e) => {
                ui::error(&format!("{}: upload failed: {}", ui::name(original), markup::escape(&e)));
                return 1;
            }
        }
    }
    0
}

fn ui_name(s: &Source) -> String {
    s.path.file_name().map_or_else(String::new, |n| n.to_string_lossy().into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsString;

    #[test]
    fn resolutions() {
        assert_eq!(parse_resolution("1920x1080"), Some((1920, 1080)));
        assert_eq!(parse_resolution(" 1280 X 720 "), Some((1280, 720)));
        assert_eq!(parse_resolution("3840\u{d7}2160"), Some((3840, 2160)));
        assert_eq!(parse_resolution("16384x16384"), Some((16384, 16384)));
        for bad in ["1279x720", "1280x719", "800x450", "16385x1080", "1920", "1920x", "x1080", "axb", "1920x1080x3", "-1920x1080", ""] {
            assert_eq!(parse_resolution(bad), None, "{bad}");
        }
    }

    #[test]
    fn short_options_are_not_confused() {
        let parse = |v: &[&str]| {
            let args: Vec<OsString> = v.iter().map(OsString::from).collect();
            cli::parse_with(&SPEC, args, Default::default()).expect("parses")
        };
        let (_, values, _, _) = parse(&["-t", "ntsc", "-t1", "1", "-t2", "2", "-f", "pal", "a", "b"]);
        assert_eq!(values["--to-fps"], ["ntsc"]);
        assert_eq!(values["--track1"], ["1"]);
        assert_eq!(values["--track2"], ["2"]);
        assert_eq!(values["--from-fps"], ["pal"]);
        let (flags, _, _, pos) = parse(&["--force", "-u", "a", "b"]);
        assert!(flags.contains("--force") && flags.contains("--upload"));
        assert_eq!(pos.len(), 2);
        assert!(cli::parse_with(&SPEC, vec![OsString::from("-ff"), OsString::from("1")], Default::default()).is_err());
    }
}
