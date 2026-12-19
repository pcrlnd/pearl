use crate::{cli, markup, reprint, rprintln, tools, ui, util};
use std::io::{BufRead, BufReader, Read};
use std::path::Path;
use std::process::{Command, Stdio};

pub static SPEC: cli::Spec = cli::Spec {
    name: "downmix",
    about: "downmix to stereo with ffmpeg or Dolby coefficients",
    args: &[cli::Arg::new("INPUT", &["input file(s)"]).multiple()],
    opts: &[
        cli::Opt::val(
            "-m",
            "--mode",
            "MODE",
            &[
                "[bold color(231)]ffmpeg[/bold color(231)]: ffmpeg's own matrix,",
                "[bold color(231)]dolby[/bold color(231)]: Dolby's Lo/Ro coefficients",
            ],
        )
        .choices(&["ffmpeg", "dolby"])
        .default("ffmpeg"),
        cli::Opt::val(
            "-n",
            "--normalize",
            "DB",
            &[
                "peak normalize to this level in dBFS (0 or lower),",
                "[bold color(231)]off[/bold color(231)] disables it",
            ],
        )
        .default("-3"),
        cli::Opt::val("-ti", "--track", "N", &["audio track to use (counted from 0)"]).default("0"),
        cli::Opt::val("-b", "--bit-depth", "N", &["output bit depth"])
            .choices(&["16", "24", "32"])
            .default("24"),
    ],
    notes: &[],
};

/// Channel names of ffmpeg's layout names.
pub(super) fn layout_channels(name: &str) -> Option<&'static [&'static str]> {
    Some(match name {
        "mono" => &["FC"],
        "stereo" => &["FL", "FR"],
        "2.1" => &["FL", "FR", "LFE"],
        "3.0" => &["FL", "FR", "FC"],
        "3.0(back)" => &["FL", "FR", "BC"],
        "4.0" => &["FL", "FR", "FC", "BC"],
        "quad" => &["FL", "FR", "BL", "BR"],
        "quad(side)" => &["FL", "FR", "SL", "SR"],
        "3.1" => &["FL", "FR", "FC", "LFE"],
        "4.1" => &["FL", "FR", "FC", "LFE", "BC"],
        "5.0" => &["FL", "FR", "FC", "BL", "BR"],
        "5.0(side)" => &["FL", "FR", "FC", "SL", "SR"],
        "5.1" => &["FL", "FR", "FC", "LFE", "BL", "BR"],
        "5.1(side)" => &["FL", "FR", "FC", "LFE", "SL", "SR"],
        "6.0" => &["FL", "FR", "FC", "BC", "SL", "SR"],
        "6.0(front)" => &["FL", "FR", "FLC", "FRC", "SL", "SR"],
        "hexagonal" => &["FL", "FR", "FC", "BL", "BR", "BC"],
        "6.1" => &["FL", "FR", "FC", "LFE", "BC", "SL", "SR"],
        "6.1(back)" => &["FL", "FR", "FC", "LFE", "BL", "BR", "BC"],
        "6.1(front)" => &["FL", "FR", "LFE", "FLC", "FRC", "SL", "SR"],
        "7.0" => &["FL", "FR", "FC", "BL", "BR", "SL", "SR"],
        "7.0(front)" => &["FL", "FR", "FC", "FLC", "FRC", "SL", "SR"],
        "7.1" => &["FL", "FR", "FC", "LFE", "BL", "BR", "SL", "SR"],
        "7.1(wide)" => &["FL", "FR", "FC", "LFE", "BL", "BR", "FLC", "FRC"],
        "7.1(wide-side)" => &["FL", "FR", "FC", "LFE", "FLC", "FRC", "SL", "SR"],
        _ => return None,
    })
}

/// `pan=stereo|FL=...|FR=...` with dolby's lo/ro coefficients, LFE dropped.
fn dolby_pan(channels: &[&str]) -> String {
    let has = |c: &str| channels.contains(&c);
    let (mut l, mut r): (Vec<String>, Vec<String>) = (Vec::new(), Vec::new());
    if !has("FL") && !has("FR") && has("FC") && channels.len() == 1 {
        return "pan=stereo|FL=FC|FR=FC".to_string();
    }
    for (c, ch) in [("FL", &mut l), ("FR", &mut r)] {
        if has(c) {
            ch.push(c.to_string());
        }
    }
    if has("FC") {
        l.push("0.7071*FC".to_string());
        r.push("0.7071*FC".to_string());
    }
    if has("FLC") {
        l.push("0.7071*FLC".to_string());
    }
    if has("FRC") {
        r.push("0.7071*FRC".to_string());
    }
    let sides = has("SL") && has("SR");
    let backs = has("BL") && has("BR");
    let k = if sides && backs { "0.3536" } else { "0.7071" };
    for c in ["SL", "BL"] {
        if has(c) {
            l.push(format!("{k}*{c}"));
        }
    }
    for c in ["SR", "BR"] {
        if has(c) {
            r.push(format!("{k}*{c}"));
        }
    }
    if has("BC") {
        l.push("0.5*BC".to_string());
        r.push("0.5*BC".to_string());
    }
    format!("pan=stereo|FL={}|FR={}", l.join("+"), r.join("+"))
}

fn pct(out_time_us: f64, duration: f64) -> u32 {
    if duration <= 0.0 {
        return 0;
    }
    ((out_time_us / 1e6 / duration * 100.0) as u32).min(100)
}

/// Runs ffmpeg with `-progress pipe:1`, showing `label` and the percentage;
/// returns the captured stderr.
pub(super) fn run_ffmpeg(ffmpeg: &Path, args: &[String], name: &str, label: &str, duration: f64) -> Result<String, String> {
    let mut child = Command::new(ffmpeg)
        .args(["-nostdin", "-hide_banner", "-nostats", "-progress", "pipe:1"])
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("could not run ffmpeg: {e}"))?;
    let mut stderr = child.stderr.take().ok_or("no ffmpeg output")?;
    let reader = std::thread::spawn(move || {
        let mut s = String::new();
        let mut bytes = Vec::new();
        let _ = stderr.read_to_end(&mut bytes);
        s.push_str(&String::from_utf8_lossy(&bytes));
        s
    });
    let stdout = child.stdout.take().ok_or("no ffmpeg output")?;
    let mut last = u32::MAX;
    for line in BufReader::new(stdout).lines().map_while(Result::ok) {
        if let Some(v) = line.strip_prefix("out_time_us=") {
            if let Ok(us) = v.trim().parse::<f64>() {
                let p = pct(us, duration);
                if p != last {
                    last = p;
                    reprint!("\r{name}: {label} {p}%");
                }
            }
        }
    }
    let status = child.wait().map_err(|e| e.to_string())?;
    let err = reader.join().unwrap_or_default();
    reprint!("\r{}\r", " ".repeat(name.len() + label.len() + 8));
    if status.success() {
        Ok(err)
    } else {
        let tail: Vec<&str> = err.lines().rev().take(3).collect();
        Err(format!(
            "ffmpeg failed: {}",
            tail.into_iter().rev().collect::<Vec<_>>().join(" ")
        ))
    }
}

fn peak_from(stderr: &str) -> Option<f64> {
    stderr
        .lines()
        .rev()
        .find_map(|l| l.split_once("Peak level dB:").map(|(_, v)| v.trim()))
        .and_then(|v| if v.contains("inf") { Some(f64::NEG_INFINITY) } else { v.parse().ok() })
}

pub fn run(m: &cli::Matches) -> i32 {
    let dolby = m.value("--mode") != Some("ffmpeg");
    let target = match m.value("--normalize").unwrap_or("-3") {
        "off" => None,
        s => match s.parse::<f64>() {
            Ok(v) if v <= 0.0 && v.is_finite() => Some(v),
            _ => cli::usage_error(
                &SPEC,
                &format!(
                    "argument -n/--normalize: expected a level of 0 dB or lower, or off, not '{}'",
                    markup::escape(s)
                ),
            ),
        },
    };
    let track: usize = m.parsed("--track").unwrap_or(0);
    let bits = m.value("--bit-depth").unwrap_or("24");
    let ffmpeg = tools::find("ffmpeg");
    let mut failed = false;
    for input in m.paths() {
        let name = ui::name(&input);
        let plain = input.file_name().map_or_else(String::new, |n| n.to_string_lossy().into_owned());
        let plain = markup::escape(&plain);
        match process(&ffmpeg, &input, &plain, dolby, target, track, bits) {
            Ok(line) => rprintln!("{name} {line}"),
            Err(e) => {
                ui::error(&format!("{name}: {}", markup::escape(&e)));
                failed = true;
            }
        }
    }
    i32::from(failed)
}

fn process(
    ffmpeg: &Path,
    input: &Path,
    name: &str,
    dolby: bool,
    target: Option<f64>,
    track: usize,
    bits: &str,
) -> Result<String, String> {
    let stream = tools::probe_audio(input, track)?;
    let duration = tools::probe_duration(input).unwrap_or(0.0);
    let layout = stream.channel_layout.clone().unwrap_or_default();
    let chain = if dolby {
        let ch = layout_channels(&layout).ok_or_else(|| {
            format!(
                "unknown channel layout '{layout}' ({} channels), try -m ffmpeg",
                stream.channels
            )
        })?;
        dolby_pan(ch)
    } else {
        "aformat=channel_layouts=stereo".to_string()
    };
    let shown = if layout.is_empty() { format!("{} ch", stream.channels) } else { layout };
    let src = input.to_string_lossy().into_owned();
    let map = format!("0:a:{track}");
    let mut gain = None;
    let mut peak = None;
    if let Some(t) = target {
        let args: Vec<String> = [
            "-drc_scale", "0", "-i", &src, "-map", &map, "-af",
            &format!("{chain},astats=measure_perchannel=none:measure_overall=Peak_level"),
            "-f", "null", "-",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        let err = run_ffmpeg(ffmpeg, &args, name, "analyzing", duration)?;
        let p = peak_from(&err).ok_or("could not read the peak level from ffmpeg")?;
        if p.is_finite() {
            peak = Some(p);
            gain = Some(t - p);
        } else {
            ui::warn(&format!("{name}: the audio is silent, not normalizing"));
        }
    }
    let filter = match gain {
        Some(g) => format!("{chain},volume={g:.4}dB"),
        None => chain,
    };
    let out = util::out_in_cwd(input, "_dm.wav");
    let codec = format!("pcm_s{bits}le");
    let args: Vec<String> = [
        "-y", "-v", "error", "-drc_scale", "0", "-i", &src, "-map", &map, "-vn", "-af", &filter,
        "-c:a", &codec, "-rf64", "auto",
    ]
    .iter()
    .map(|s| s.to_string())
    .chain([out.to_string_lossy().into_owned()])
    .collect();
    run_ffmpeg(ffmpeg, &args, name, "writing", duration)?;
    let mut line = format!(
        "({}, {}) -> {}",
        markup::escape(&shown),
        if dolby { "dolby" } else { "ffmpeg" },
        markup::escape(&out.to_string_lossy())
    );
    if let (Some(p), Some(g)) = (peak, gain) {
        line.push_str(&format!(", peak {p:.2} dBFS, gain {g:+.2} dB"));
    }
    Ok(line)
}
