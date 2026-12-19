use super::qaac::read_ffmpeg_stderr;
use crate::markup::escape;
use crate::progress::{COLOR_ENCODE, End, Bar, Ui};
use crate::{cli, mkv, tools, ui, util};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// Names and H.264 table E-5 codes.
const MATRICES: [(&str, u8); 9] = [
    ("bt709", 1),
    ("unspecified", 2),
    ("fcc", 4),
    ("bt470bg", 5),
    ("smpte170m", 6),
    ("smpte240m", 7),
    ("ycgco", 8),
    ("bt2020nc", 9),
    ("bt2020c", 10),
];
const PRIMARIES: [(&str, u8); 8] = [
    ("bt709", 1),
    ("unspecified", 2),
    ("bt470m", 4),
    ("bt470bg", 5),
    ("smpte170m", 6),
    ("smpte240m", 7),
    ("film", 8),
    ("bt2020", 9),
];
const TRANSFERS: [(&str, u8); 9] = [
    ("bt709", 1),
    ("unspecified", 2),
    ("bt470m", 4),
    ("bt470bg", 5),
    ("smpte170m", 6),
    ("smpte240m", 7),
    ("linear", 8),
    ("bt2020-10", 14),
    ("bt2020-12", 15),
];

pub static SPEC: cli::Spec = cli::Spec {
    name: "changematrix",
    about: "change the H.264 color matrix without re-encoding",
    args: &[cli::Arg::new("INPUT", &["raw H.264 stream(s) (.h264, .264, .avc) or .mkv file(s)"]).multiple()],
    opts: &[
        cli::Opt::val("-m", "--matrix", "NAME", &["color matrix to write, keep leaves it as it is"])
            .choices(&[
                "keep", "bt709", "unspecified", "fcc", "bt470bg", "smpte170m", "smpte240m", "ycgco", "bt2020nc",
                "bt2020c",
            ])
            .default("bt709"),
        cli::Opt::val("-p", "--primaries", "NAME", &["color primaries to write, keep leaves them as they are"])
            .choices(&[
                "keep", "bt709", "unspecified", "bt470m", "bt470bg", "smpte170m", "smpte240m", "film",
                "bt2020",
            ])
            .default("unspecified"),
        cli::Opt::val("-t", "--transfer", "NAME", &["transfer to write, keep leaves it as it is"])
            .choices(&[
                "keep", "bt709", "unspecified", "bt470m", "bt470bg", "smpte170m", "smpte240m", "linear",
                "bt2020-10", "bt2020-12",
            ])
            .default("unspecified"),
        cli::Opt::flag(
            "-mm",
            "--mkvmerge",
            &["remux MKVs with mkvmerge, keeps everything as is"],
        ),
        cli::Opt::val("-o", "--output", "FILE", &["output file, only with a single input"])
            .default_help("[bold color(231)]<input>_<matrix>.<ext>[/bold color(231)] in the current directory")
            .no_config(),
    ],
    notes: &[],
};

/// The code of a name, `None` for `keep`.
fn code(table: &[(&str, u8)], name: &str) -> Option<u8> {
    table.iter().find(|(n, _)| *n == name).map(|(_, c)| *c)
}

/// The colour values to write, `None` leaves the value as it is.
struct Colour {
    matrix: Option<u8>,
    primaries: Option<u8>,
    transfer: Option<u8>,
}

impl Colour {
    /// `h264_metadata` filter arguments, `None` when nothing changes.
    fn bsf(&self) -> Option<String> {
        let parts: Vec<String> = [
            ("matrix_coefficients", self.matrix),
            ("colour_primaries", self.primaries),
            ("transfer_characteristics", self.transfer),
        ]
        .iter()
        .filter_map(|(k, v)| v.map(|v| format!("{k}={v}")))
        .collect();
        if parts.is_empty() {
            None
        } else {
            Some(format!("h264_metadata={}", parts.join(":")))
        }
    }
}

/// Whether a container value is the wanted one; an absent value means unspecified (2).
fn container_matches(have: Option<u64>, want: u8) -> bool {
    have == Some(u64::from(want)) || (want == 2 && have.is_none())
}

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Raw,
    Mkv,
}

fn kind_of(path: &Path) -> Option<Kind> {
    let ext = path.extension()?.to_string_lossy().to_ascii_lowercase();
    match ext.as_str() {
        "h264" | "264" | "avc" => Some(Kind::Raw),
        "mkv" => Some(Kind::Mkv),
        _ => None,
    }
}

fn same_file(a: &Path, b: &Path) -> bool {
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(a), Ok(b)) => a == b,
        _ => a == b,
    }
}

/// The container's Colour values of the output's `index`th video track (mkvmerge's view).
fn container_colour(mkvmerge: &Path, out: &Path, index: usize) -> Option<(Option<u64>, Option<u64>, Option<u64>)> {
    let o = Command::new(mkvmerge).arg("-J").arg(out).output().ok()?;
    let json: serde_json::Value = serde_json::from_slice(&o.stdout).ok()?;
    let track = json["tracks"].as_array()?.iter().filter(|t| t["type"] == "video").nth(index)?;
    let p = &track["properties"];
    Some((
        p["color_matrix_coefficients"].as_u64(),
        p["color_primaries"].as_u64(),
        p["color_transfer_characteristics"].as_u64(),
    ))
}

fn last_message(messages: &[String]) -> String {
    messages.last().cloned().unwrap_or_default()
}

/// Runs ffmpeg with the progress shown on `bar`.
fn run_ffmpeg(
    ffmpeg: &Path,
    input: &Path,
    out_args: &[String],
    out: &Path,
    bar: &Bar,
) -> Result<(), String> {
    let duration = tools::probe_duration(input).ok().filter(|d| d.is_finite() && *d > 0.0);
    if duration.is_none() {
        bar.indeterminate();
    }
    let mut ff = Command::new(ffmpeg)
        .args(["-v", "error", "-nostats", "-progress", "pipe:2", "-y", "-i"])
        .arg(input)
        .args(out_args)
        .arg(out)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("could not run ffmpeg: {e}"))?;
    let err = ff.stderr.take().ok_or("no ffmpeg output")?;
    let messages = read_ffmpeg_stderr(err, bar, duration);
    let ok = ff.wait().map_err(|e| e.to_string())?.success();
    if ok {
        Ok(())
    } else {
        Err(format!("ffmpeg failed: {}", last_message(&messages)).trim_end_matches(": ").to_string())
    }
}

struct Tools {
    ffmpeg: PathBuf,
    mkvextract: Option<PathBuf>,
    use_mkvmerge: bool,
    mkvmerge: Option<PathBuf>,
    mkvpropedit: Option<PathBuf>,
}

/// Changes the colour of one file; returns warnings.
fn change(
    tools: &Tools,
    colour: &Colour,
    kind: Kind,
    input: &Path,
    out: &Path,
    bar: &Bar,
) -> Result<Vec<String>, String> {
    if kind == Kind::Mkv && tools.use_mkvmerge {
        return change_mkvmerge(tools, colour, input, out, bar);
    }
    let bsf = colour.bsf().ok_or("nothing to change")?;
    let mut args: Vec<String> = ["-map", "0", "-c", "copy"].map(String::from).to_vec();
    let mut h264_streams: Vec<usize> = Vec::new();
    match kind {
        Kind::Raw => {
            args.extend(["-bsf:v".into(), bsf.clone(), "-f".into(), "h264".into()]);
        }
        Kind::Mkv => {
            let codecs = tools::probe_video_codecs(input)?;
            h264_streams = codecs
                .iter()
                .enumerate()
                .filter(|(_, c)| c.as_str() == "h264")
                .map(|(i, _)| i)
                .collect();
            if h264_streams.is_empty() {
                return Err("no H.264 video stream".to_string());
            }
            args.extend(
                ["-map_metadata", "0", "-map_chapters", "0", "-default_mode", "passthrough",
                 "-max_interleave_delta", "0", "-copy_unknown"]
                    .map(String::from),
            );
            for &k in &h264_streams {
                args.extend([format!("-bsf:v:{k}"), bsf.clone()]);
                // ffmpeg writes the container's Colour element from these
                if let Some(m) = colour.matrix {
                    args.extend([format!("-colorspace:v:{k}"), m.to_string()]);
                }
                if let Some(p) = colour.primaries {
                    args.extend([format!("-color_primaries:v:{k}"), p.to_string()]);
                }
                if let Some(t) = colour.transfer {
                    args.extend([format!("-color_trc:v:{k}"), t.to_string()]);
                }
            }
        }
    }
    if let Err(e) = run_ffmpeg(&tools.ffmpeg, input, &args, out, bar) {
        let _ = std::fs::remove_file(out);
        return Err(e);
    }
    let mut warnings = Vec::new();
    if kind == Kind::Mkv {
        let Some(mkvmerge) = tools.mkvmerge.as_deref() else {
            return Ok(warnings);
        };
        let name = ui::name(out);
        for &k in &h264_streams {
            let Some((m, p, t)) = container_colour(mkvmerge, out, k) else { continue };
            let mut fixes: Vec<String> = Vec::new();
            for (prop, want, have) in [
                ("color-matrix-coefficients", colour.matrix, m),
                ("color-primaries", colour.primaries, p),
                ("color-transfer-characteristics", colour.transfer, t),
            ] {
                if let Some(want) = want.filter(|w| !container_matches(have, *w)) {
                    fixes.push(format!("{prop}={want}"));
                }
            }
            if fixes.is_empty() {
                continue;
            }
            let Some(edit) = tools.mkvpropedit.as_deref() else {
                warnings.push(format!(
                    "{name}: the container's color values don't match the stream, install mkvpropedit (mkvtoolnix) to fix them"
                ));
                break;
            };
            let mut cmd = Command::new(edit);
            cmd.arg(out).arg("--edit").arg(format!("track:v{}", k + 1));
            for f in &fixes {
                cmd.arg("--set").arg(f);
            }
            let ok = cmd
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .is_ok_and(|s| s.success());
            if !ok {
                warnings.push(format!("{name}: mkvpropedit could not fix the container's color values"));
            }
        }
    }
    Ok(warnings)
}

/// Runs the ffmpeg bitstream filter on a raw stream, progress by output size.
fn fix_stream(ffmpeg: &Path, bsf: &str, from: &Path, to: &Path, bar: &Bar, lo: f64, hi: f64) -> Result<(), String> {
    let size = std::fs::metadata(from).map(|m| m.len()).unwrap_or(0) as f64;
    let mut ff = Command::new(ffmpeg)
        .args(["-v", "error", "-nostats", "-progress", "pipe:2", "-y", "-i"])
        .arg(from)
        .args(["-c", "copy", "-bsf:v", bsf, "-f", "h264"])
        .arg(to)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("could not run ffmpeg: {e}"))?;
    let err = ff.stderr.take().ok_or("no ffmpeg output")?;
    let mut messages: Vec<String> = Vec::new();
    for line in std::io::BufRead::lines(std::io::BufReader::new(err)).map_while(Result::ok) {
        let line = line.trim();
        if let Some(v) = line.strip_prefix("total_size=") {
            if let (Ok(v), true) = (v.parse::<f64>(), size > 0.0) {
                bar.percent(lo + (hi - lo) * (v / size).min(1.0));
            }
        } else if !line.is_empty()
            && !line.split_once('=').is_some_and(|(k, _)| k.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'))
        {
            messages.push(line.to_string());
        }
    }
    if ff.wait().map_err(|e| e.to_string())?.success() {
        Ok(())
    } else {
        Err(format!("ffmpeg failed: {}", last_message(&messages)).trim_end_matches(": ").to_string())
    }
}

/// Changes the colour of an MKV: extracts the H.264 tracks, fixes them and muxes the MKV again
/// with mkvmerge, the fixed tracks in the original track slots.
fn change_mkvmerge(tools: &Tools, colour: &Colour, input: &Path, out: &Path, bar: &Bar) -> Result<Vec<String>, String> {
    let (Some(mkvmerge), Some(mkvextract)) = (tools.mkvmerge.as_deref(), tools.mkvextract.as_deref()) else {
        return Err("mkvmerge and mkvextract are needed".to_string());
    };
    let json = mkv::identify(mkvmerge, input)?;
    let tracks = json["tracks"].as_array().cloned().unwrap_or_default();
    let h264: Vec<&serde_json::Value> = tracks
        .iter()
        .filter(|t| t["type"] == "video" && t["properties"]["codec_id"] == "V_MPEG4/ISO/AVC")
        .collect();
    if h264.is_empty() {
        return Err("no H.264 video stream".to_string());
    }
    let ids: Vec<u64> = h264.iter().filter_map(|t| t["id"].as_u64()).collect();
    let out_dir = out.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
    let out_name = out.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let temp = |id: u64, ext: &str| out_dir.join(format!(".{out_name}.pearl-{id}.{ext}"));
    let mut files = mkv::TempFiles(Vec::new());
    for &id in &ids {
        for ext in ["h264", "txt", "fixed.h264"] {
            files.0.push(temp(id, ext));
        }
    }
    let mut warnings: Vec<String> = Vec::new();
    let name = ui::name(out);
    let mut notes = |w: Vec<String>| warnings.extend(w.into_iter().map(|w| format!("{name}: {}", escape(&w))));

    // 1. extract the streams and their timestamps
    let mut cmd = Command::new(mkvextract);
    cmd.arg(input).arg("tracks");
    for &id in &ids {
        cmd.arg(format!("{id}:{}", temp(id, "h264").display()));
    }
    cmd.arg("timestamps_v2");
    for &id in &ids {
        cmd.arg(format!("{id}:{}", temp(id, "txt").display()));
    }
    notes(mkv::run_mkv_tool(cmd, "mkvextract", bar, 0.0, 40.0)?);

    // 2. fix the streams
    let bsf = colour.bsf().ok_or("nothing to change")?;
    let n = ids.len() as f64;
    for (i, &id) in ids.iter().enumerate() {
        let (lo, hi) = (40.0 + 15.0 * i as f64 / n, 40.0 + 15.0 * (i as f64 + 1.0) / n);
        fix_stream(&tools.ffmpeg, &bsf, &temp(id, "h264"), &temp(id, "fixed.h264"), bar, lo, hi)?;
    }

    // 3. mux
    let mut cmd = Command::new(mkvmerge);
    cmd.arg("-o").arg(out);
    if let Some(title) = json["container"]["properties"]["title"].as_str() {
        cmd.arg("--title").arg(title);
    }
    let excluded: Vec<String> = ids.iter().map(u64::to_string).collect();
    cmd.arg("--video-tracks").arg(format!("!{}", excluded.join(","))).arg(input);
    let mut order: Vec<String> = Vec::new();
    for t in &tracks {
        let id = t["id"].as_u64().unwrap_or(0);
        match ids.iter().position(|&i| i == id) {
            Some(k) => order.push(format!("{}:0", k + 1)),
            None => order.push(format!("0:{id}")),
        }
    }
    for (k, t) in h264.iter().enumerate() {
        let id = ids[k];
        let mut w = Vec::new();
        cmd.args(mkv::track_options(&t["properties"], colour.matrix, colour.primaries, colour.transfer, &mut w));
        notes(w);
        cmd.arg("--timestamps").arg(format!("0:{}", temp(id, "txt").display()));
        cmd.arg(temp(id, "fixed.h264"));
    }
    if json["track_tags"].as_array().is_some_and(|a| {
        a.iter().any(|t| t["track_id"].as_u64().is_some_and(|i| ids.contains(&i)))
    }) {
        notes(vec!["the tags of the video track(s) are not kept".to_string()]);
    }
    cmd.arg("--track-order").arg(order.join(","));
    notes(mkv::run_mkv_tool(cmd, "mkvmerge", bar, 55.0, 100.0)?);
    drop(files);
    Ok(warnings)
}

pub fn run(m: &cli::Matches) -> i32 {
    let matrix_name = m.value("--matrix").unwrap_or("bt709");
    let colour = Colour {
        matrix: code(&MATRICES, matrix_name),
        primaries: m.value("--primaries").and_then(|n| code(&PRIMARIES, n)),
        transfer: m.value("--transfer").and_then(|n| code(&TRANSFERS, n)),
    };
    if colour.bsf().is_none() {
        cli::usage_error(m.spec(), "nothing to change, -m, -p and -t are all keep");
    }
    let suffix = if colour.matrix.is_some() { matrix_name } else { "color" };
    let use_mkvmerge = m.flag("--mkvmerge");
    let inputs = m.paths();
    let output = m.value("--output").map(PathBuf::from);
    if output.is_some() && inputs.len() > 1 {
        cli::usage_error(m.spec(), "argument -o/--output: only allowed with a single input");
    }
    let mut failed = false;
    // (input, kind, output)
    let mut jobs: Vec<(PathBuf, Kind, PathBuf)> = Vec::new();
    for input in &inputs {
        let Some(kind) = kind_of(input) else {
            ui::error(&format!(
                "{}: not a .h264, .264, .avc or .mkv file",
                escape(&input.to_string_lossy())
            ));
            failed = true;
            continue;
        };
        let out = output.clone().unwrap_or_else(|| {
            let ext = input.extension().map(|e| e.to_string_lossy().into_owned()).unwrap_or_default();
            util::out_in_cwd(input, &format!("_{suffix}.{ext}"))
        });
        if same_file(input, &out) {
            ui::error(&format!(
                "{}: the output would overwrite the input",
                escape(&input.to_string_lossy())
            ));
            failed = true;
            continue;
        }
        if jobs.iter().any(|(_, _, o)| o == &out) {
            ui::error(&format!("{} would be written more than once", escape(&out.to_string_lossy())));
            failed = true;
            continue;
        }
        jobs.push((input.clone(), kind, out));
    }
    if jobs.is_empty() {
        return 1;
    }
    let ffmpeg = tools::find("ffmpeg");
    tools::find("ffprobe");
    let tools = Tools {
        ffmpeg,
        mkvmerge: if use_mkvmerge && jobs.iter().any(|(_, k, _)| *k == Kind::Mkv) {
            Some(tools::find("mkvmerge"))
        } else {
            tools::find_optional("mkvmerge")
        },
        mkvextract: if use_mkvmerge && jobs.iter().any(|(_, k, _)| *k == Kind::Mkv) {
            Some(tools::find("mkvextract"))
        } else {
            None
        },
        use_mkvmerge,
        mkvpropedit: tools::find_optional("mkvpropedit"),
    };
    let screen = Ui::new(jobs.len());
    let mut warnings: Vec<String> = Vec::new();
    for (i, (input, kind, out)) in jobs.iter().enumerate() {
        let name = out.file_name().map_or_else(
            || out.to_string_lossy().into_owned(),
            |n| n.to_string_lossy().into_owned(),
        );
        let bar = screen.add_bar(i, "", "", COLOR_ENCODE, &name);
        match change(&tools, &colour, *kind, input, out, &bar) {
            Ok(w) => {
                warnings.extend(w);
                screen.finish(bar, End::Done);
            }
            Err(e) => {
                failed = true;
                screen.finish(bar, End::Failed(&e));
            }
        }
    }
    screen.flush();
    for w in warnings {
        ui::warn(&w);
    }
    i32::from(failed)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn c(m: Option<u8>, p: Option<u8>, t: Option<u8>) -> Colour {
        Colour { matrix: m, primaries: p, transfer: t }
    }

    #[test]
    fn bsf_defaults() {
        assert_eq!(
            c(Some(1), Some(2), Some(2)).bsf().unwrap(),
            "h264_metadata=matrix_coefficients=1:colour_primaries=2:transfer_characteristics=2"
        );
    }

    #[test]
    fn bsf_keep() {
        assert_eq!(c(None, Some(1), None).bsf().unwrap(), "h264_metadata=colour_primaries=1");
        assert_eq!(
            c(None, Some(2), Some(2)).bsf().unwrap(),
            "h264_metadata=colour_primaries=2:transfer_characteristics=2"
        );
        assert_eq!(c(Some(9), None, None).bsf().unwrap(), "h264_metadata=matrix_coefficients=9");
    }

    #[test]
    fn bsf_all_keep() {
        assert!(c(None, None, None).bsf().is_none());
        assert_eq!(code(&MATRICES, "keep"), None);
    }

    #[test]
    fn absent_is_unspecified() {
        assert!(container_matches(None, 2));
        assert!(!container_matches(None, 1));
        assert!(container_matches(Some(1), 1));
    }
}
