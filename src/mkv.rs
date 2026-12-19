//! Helpers for running mkvmerge and mkvextract.

use crate::progress::Bar;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// Deletes the files when dropped.
pub struct TempFiles(pub Vec<PathBuf>);

impl Drop for TempFiles {
    fn drop(&mut self) {
        for f in &self.0 {
            let _ = std::fs::remove_file(f);
        }
    }
}

/// Runs mkvextract / mkvmerge with `--gui-mode`, mapping its progress to `lo..hi` percent of the
/// bar. Exit code 1 (warnings) is a success; returns the warnings.
pub fn run_mkv_tool(mut cmd: Command, name: &str, bar: &Bar, lo: f64, hi: f64) -> Result<Vec<String>, String> {
    let mut child = cmd
        .arg("--gui-mode")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("could not run {name}: {e}"))?;
    let stdout = child.stdout.take().ok_or("no output")?;
    let stderr = child.stderr.take().ok_or("no output")?;
    let err_thread = std::thread::spawn(move || {
        let mut s = String::new();
        let _ = std::io::Read::read_to_string(&mut { stderr }, &mut s);
        s
    });
    let mut warnings: Vec<String> = Vec::new();
    let mut errors: Vec<String> = Vec::new();
    for line in std::io::BufRead::lines(std::io::BufReader::new(stdout)).map_while(Result::ok) {
        let line = line.trim();
        if let Some(p) = line.strip_prefix("#GUI#progress ") {
            if let Ok(v) = p.trim_end_matches('%').trim().parse::<f64>() {
                bar.percent(lo + (hi - lo) * v / 100.0);
            }
        } else if let Some(w) = line.strip_prefix("#GUI#warning ") {
            warnings.push(w.trim().to_string());
        } else if let Some(e) = line.strip_prefix("#GUI#error ") {
            errors.push(e.trim().to_string());
        } else if let Some(e) = line.strip_prefix("Error: ") {
            errors.push(e.trim().to_string());
        }
    }
    let status = child.wait().map_err(|e| e.to_string())?;
    let stderr_text = err_thread.join().unwrap_or_default();
    match status.code() {
        Some(0 | 1) => Ok(warnings),
        _ => {
            let msg = errors
                .last()
                .cloned()
                .or_else(|| stderr_text.lines().rev().find(|l| !l.trim().is_empty()).map(|l| l.trim().to_string()))
                .unwrap_or_default();
            Err(format!("{name} failed: {msg}").trim_end_matches(": ").to_string())
        }
    }
}

/// `mkvmerge -J` of a file; exit code 1 (warnings) is fine.
pub fn identify(mkvmerge: &Path, input: &Path) -> Result<serde_json::Value, String> {
    let o = Command::new(mkvmerge)
        .arg("-J")
        .arg(input)
        .output()
        .map_err(|e| format!("could not run mkvmerge: {e}"))?;
    if o.status.code().is_none_or(|c| c > 1) {
        return Err("mkvmerge could not read the file".to_string());
    }
    serde_json::from_slice(&o.stdout).map_err(|e| format!("could not read mkvmerge's output: {e}"))
}

/// The mkvmerge options that copy the properties of an original video track to track 0 of the next file.
/// `matrix`, `primaries` and `transfer` override the colour values of the track when set.
pub fn track_options(
    p: &serde_json::Value,
    matrix: Option<u8>,
    primaries: Option<u8>,
    transfer: Option<u8>,
    warnings: &mut Vec<String>,
) -> Vec<String> {
    let mut a: Vec<String> = Vec::new();
    let mut add = |opt: &str, value: String| {
        a.push(opt.to_string());
        a.push(format!("0:{value}"));
    };
    let text = |k: &str| p[k].as_str().map(String::from);
    let num = |k: &str| p[k].as_u64().map(|n| n.to_string());
    let float = |k: &str| p[k].as_f64().map(|n| n.to_string());
    let flag = |k: &str| p[k].as_bool().map(|b| u8::from(b).to_string());
    if let Some(l) = text("language_ietf").or_else(|| text("language")) {
        add("--language", l);
    }
    if let Some(n) = text("track_name") {
        add("--track-name", n);
    }
    for (key, opt) in [
        ("default_track", "--default-track-flag"),
        ("forced_track", "--forced-display-flag"),
        ("enabled_track", "--track-enabled-flag"),
        ("flag_hearing_impaired", "--hearing-impaired-flag"),
        ("flag_visual_impaired", "--visual-impaired-flag"),
        ("flag_text_descriptions", "--text-descriptions-flag"),
        ("flag_original", "--original-flag"),
        ("flag_commentary", "--commentary-flag"),
    ] {
        if let Some(v) = flag(key) {
            add(opt, v);
        }
    }
    if let Some(d) = num("default_duration") {
        add("--default-duration", format!("{d}ns"));
    }
    if let Some(d) = text("display_dimensions") {
        match p["display_unit"].as_u64().unwrap_or(0) {
            3 => add("--aspect-ratio", d.replace('x', "/")),
            0 => add("--display-dimensions", d),
            u => {
                warnings.push(format!("display unit {u} can't be set with mkvmerge, using pixels"));
                add("--display-dimensions", d);
            }
        }
    }
    for (key, opt) in [
        ("cropping", "--cropping"),
        ("chroma_subsample", "--chroma-subsample"),
        ("cb_subsample", "--cb-subsample"),
        ("chroma_siting", "--chroma-siting"),
        ("chromaticity_coordinates", "--chromaticity-coordinates"),
        ("white_color_coordinates", "--white-color-coordinates"),
        ("projection_private", "--projection-private"),
    ] {
        if let Some(v) = text(key) {
            add(opt, v);
        }
    }
    for (key, opt) in [
        ("stereo_mode", "--stereo-mode"),
        ("field_order", "--field-order"),
        ("color_range", "--color-range"),
        ("color_bits_per_channel", "--color-bits-per-channel"),
        ("max_content_light", "--max-content-light"),
        ("max_frame_light", "--max-frame-light"),
        ("projection_type", "--projection-type"),
    ] {
        if let Some(v) = num(key) {
            add(opt, v);
        }
    }
    for (key, opt) in [
        ("max_luminance", "--max-luminance"),
        ("min_luminance", "--min-luminance"),
        ("projection_pose_yaw", "--projection-pose-yaw"),
        ("projection_pose_pitch", "--projection-pose-pitch"),
        ("projection_pose_roll", "--projection-pose-roll"),
    ] {
        if let Some(v) = float(key) {
            add(opt, v);
        }
    }
    if let Some(v) = matrix.map(|v| v.to_string()).or_else(|| num("color_matrix_coefficients")) {
        add("--color-matrix-coefficients", v);
    }
    if let Some(v) = primaries.map(|v| v.to_string()).or_else(|| num("color_primaries")) {
        add("--color-primaries", v);
    }
    if let Some(v) = transfer.map(|v| v.to_string()).or_else(|| num("color_transfer_characteristics")) {
        add("--color-transfer-characteristics", v);
    }
    a
}
