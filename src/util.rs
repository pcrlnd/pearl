//! Small shared helpers.

use std::path::{Path, PathBuf};

/// Whether we run under WSL.
#[cfg(target_os = "linux")]
pub fn is_wsl() -> bool {
    Path::new("/proc/sys/fs/binfmt_misc/WSLInterop").exists()
        || std::fs::read_to_string("/proc/version")
            .is_ok_and(|v| v.to_ascii_lowercase().contains("microsoft"))
}

/// Windows form of a path (absolute, via `wslpath -w`), for Windows programs run from WSL.
#[cfg(target_os = "linux")]
pub fn wsl_win_path(p: &Path) -> Result<String, String> {
    let abs = std::path::absolute(p).map_err(|e| e.to_string())?;
    let o = std::process::Command::new("wslpath")
        .arg("-w")
        .arg(&abs)
        .output()
        .map_err(|e| format!("could not run wslpath: {e}"))?;
    if !o.status.success() {
        return Err(format!("wslpath failed: {}", String::from_utf8_lossy(&o.stderr).trim()));
    }
    Ok(String::from_utf8_lossy(&o.stdout).trim().to_string())
}

/// Parses `SS(.fff)`, `MM:SS(.fff)` or `HH:MM:SS(.fff)` into seconds.
#[allow(dead_code)]
pub fn parse_time(s: &str) -> Option<f64> {
    let parts: Vec<&str> = s.trim().split(':').collect();
    if parts.is_empty() || parts.len() > 3 {
        return None;
    }
    let mut total = 0.0;
    for (i, p) in parts.iter().enumerate() {
        let last = i == parts.len() - 1;
        if p.is_empty() || !p.bytes().all(|b| b.is_ascii_digit() || (last && b == b'.')) {
            return None;
        }
        if p.bytes().filter(|&b| b == b'.').count() > 1 || *p == "." {
            return None;
        }
        total = total * 60.0 + p.parse::<f64>().ok()?;
    }
    Some(total)
}

/// `H:MM:SS`
#[allow(dead_code)]
pub fn format_hms(secs: f64) -> String {
    let t = secs.max(0.0).round() as u64;
    format!("{}:{:02}:{:02}", t / 3600, t / 60 % 60, t % 60)
}

/// `HH:MM:SS.mmm`
#[allow(dead_code)]
pub fn format_hms_ms(secs: f64) -> String {
    let t = (secs.max(0.0) * 1000.0).round() as u64;
    format!(
        "{:02}:{:02}:{:02}.{:03}",
        t / 3_600_000,
        t / 60_000 % 60,
        t / 1000 % 60,
        t % 1000
    )
}

/// File name without the extension, lossy.
#[allow(dead_code)]
pub fn stem(p: &Path) -> String {
    p.file_stem().map_or_else(String::new, |s| s.to_string_lossy().into_owned())
}

/// `<stem of input><suffix_with_ext>` in the current directory, e.g. `movie_dm.wav`.
#[allow(dead_code)]
pub fn out_in_cwd(input: &Path, suffix_with_ext: &str) -> PathBuf {
    PathBuf::from(format!("{}{suffix_with_ext}", stem(input)))
}
