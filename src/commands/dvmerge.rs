use crate::dovi::{self, Mux, Tools, VideoInfo};
use crate::markup::escape;
use crate::mkv::{self, TempFiles};
use crate::{cli, ui};
use std::path::{Path, PathBuf};

pub static SPEC: cli::Spec = cli::Spec {
    name: "dvmerge",
    about: "merge Dolby Vision and HDR10 video into one stream",
    args: &[
        cli::Arg::new("DV", &["Dolby Vision file, the audio, subtitles, chapters and attachments come from it"]),
        cli::Arg::new("HDR", &["HDR10 file, its video gets the Dolby Vision metadata"]),
        cli::Arg::new(
            "OUTPUT",
            &[
                "output file",
                "[underline magenta]default:[/underline magenta] [bold color(231)]<DV name>.mkv[/bold color(231)] with DV changed to DV.HDR",
            ],
        )
        .optional(),
    ],
    opts: &[
        cli::Opt::flag(
            "-c",
            "--crop",
            &[
                "the HDR video is the cropped version of the DV one:",
                "sets the letterbox offsets of the metadata to 0,",
                "the resolutions may differ.",
            ],
        ),
        cli::Opt::flag("-f", "--force", &["overwrite the output if it exists"]).no_config(),
    ],
    notes: &["needs dovi_tool, ffmpeg, ffprobe and mkvmerge"],
};

/// The start of `name` (without extension) up to the first whole word `DV` or `DoVi`
/// (case insensitive, delimited by non-alphanumerics), as `(end of the word, already .HDR)`.
fn find_word(name: &str) -> Option<(usize, bool)> {
    let b = name.as_bytes();
    let word_at = |i: usize, w: &str| {
        b.len() >= i + w.len()
            && b[i..i + w.len()].eq_ignore_ascii_case(w.as_bytes())
            && (i == 0 || !b[i - 1].is_ascii_alphanumeric())
            && b.get(i + w.len()).is_none_or(|c| !c.is_ascii_alphanumeric())
    };
    (0..b.len()).find_map(|i| {
        ["DV", "DoVi"].iter().find(|w| word_at(i, w)).map(|w| {
            let end = i + w.len();
            let rest = &b[end..];
            let hdr = rest.len() >= 4
                && rest[..4].eq_ignore_ascii_case(b".HDR")
                && rest.get(4).is_none_or(|c| !c.is_ascii_alphanumeric());
            (end, hdr)
        })
    })
}

/// `Movie.DV.2160p` -> `Movie.DV.HDR.2160p`, a name with neither `DV` nor `DoVi` gets `.DV.HDR`.
fn merged_name(stem: &str) -> String {
    match find_word(stem) {
        Some((_, true)) => stem.to_string(),
        Some((end, false)) => format!("{}.HDR{}", &stem[..end], &stem[end..]),
        None => format!("{stem}.DV.HDR"),
    }
}

/// The default output: the DV file's name changed, `.mkv`, in the current directory.
fn default_output(dv: &Path) -> PathBuf {
    let stem = crate::util::stem(dv);
    PathBuf::from(format!("{}.mkv", merged_name(&stem)))
}

/// The error of two different resolutions, `None` if they match or `crop` allows them.
fn resolution_error(dv: &VideoInfo, hdr: &VideoInfo, crop: bool) -> Option<String> {
    if crop || (dv.width, dv.height) == (hdr.width, hdr.height) {
        return None;
    }
    Some(format!(
        "the resolutions differ (DV: {}x{}, HDR: {}x{}), use -c if the HDR is the cropped version of the same video",
        dv.width, dv.height, hdr.width, hdr.height
    ))
}

/// Everything found out about the inputs before anything is written.
struct Plan {
    dv: VideoInfo,
    hdr: VideoInfo,
    mode: u8,
    options: Vec<String>,
    warnings: Vec<String>,
}

fn prepare(tools: &Tools, dv: &Path, hdr: &Path, crop: bool) -> Result<Plan, String> {
    let dv_info = dovi::probe(&tools.ffprobe, dv).map_err(|e| format!("{}: {e}", dv.display()))?;
    let hdr_info = dovi::probe(&tools.ffprobe, hdr).map_err(|e| format!("{}: {e}", hdr.display()))?;
    let profile = dovi::require_dolby_vision(&dv_info).map_err(|e| format!("{}: {e}", dv.display()))?;
    if hdr_info.codec != "hevc" {
        return Err(format!("{}: the video is not HEVC", hdr.display()));
    }
    if let Some(e) = resolution_error(&dv_info, &hdr_info, crop) {
        return Err(e);
    }
    let dv_json = mkv::identify(&tools.mkvmerge, dv).map_err(|e| format!("{}: {e}", dv.display()))?;
    let hdr_json = mkv::identify(&tools.mkvmerge, hdr).map_err(|e| format!("{}: {e}", hdr.display()))?;
    let mut warnings = Vec::new();
    let language = dovi::language(&dv_json);
    let options = dovi::video_options(&hdr_json, language.as_deref(), &dv_info.fps, dv_info.start, &mut warnings)
        .map_err(|e| format!("{}: {e}", hdr.display()))?;
    Ok(Plan { mode: dovi::rpu_mode(profile), dv: dv_info, hdr: hdr_info, options, warnings })
}

/// Extracts the RPU of the DV video, injects it into the HDR video and muxes the result.
fn merge(tools: &Tools, plan: Plan, paths: (&Path, &Path, &Path), crop: bool, bar: &crate::progress::Bar) -> Result<Vec<String>, String> {
    let (dv, hdr, out) = paths;
    let rpu = dovi::temp_path(out, "rpu.bin");
    let hdr_hevc = dovi::temp_path(out, "hdr.hevc");
    let merged = dovi::temp_path(out, "merged.hevc");
    let rpu_arg = dovi::file_arg(&tools.dovi_tool, &rpu)?;
    let args = dovi::extract_rpu_args(crop, plan.mode, &rpu_arg);
    dovi::ffmpeg_into_dovi_tool(tools, dv, &plan.dv, &args, bar, (0.0, 40.0))?;
    dovi::ffmpeg_to_file(tools, hdr, &plan.hdr, &hdr_hevc, bar, (40.0, 60.0))?;
    let mut warnings = plan.warnings;
    warnings.extend(dovi::inject_rpu(tools, &hdr_hevc, &rpu, &merged, bar)?);
    let title = crate::util::stem(out);
    let mux = Mux { out, title: &title, video: &merged, video_options: plan.options, source: dv };
    warnings.extend(dovi::mux(tools, &mux, bar, (80.0, 100.0))?);
    Ok(warnings)
}

pub fn run(m: &cli::Matches) -> i32 {
    let paths = m.paths();
    let (dv, hdr) = (&paths[0], &paths[1]);
    let crop = m.flag("--crop");
    let out = paths.get(2).cloned().map_or_else(|| default_output(dv), dovi::with_mkv_extension);
    for input in [dv, hdr] {
        if !input.is_file() {
            ui::error(&format!("{}: no such file", escape(&input.to_string_lossy())));
            return 1;
        }
    }
    if let Err(e) = dovi::check_output(&[dv, hdr], &out, m.flag("--force")) {
        ui::error(&escape(&e));
        return 1;
    }
    let tools = dovi::find_tools();
    let plan = match prepare(&tools, dv, hdr, crop) {
        Ok(p) => p,
        Err(e) => {
            ui::error(&escape(&e));
            return 1;
        }
    };
    if let Err(e) = dovi::create_output_dir(&out) {
        ui::error(&escape(&e));
        return 1;
    }
    let temp = TempFiles(["rpu.bin", "hdr.hevc", "merged.hevc"].iter().map(|w| dovi::temp_path(&out, w)).collect());
    dovi::run_job(&out, temp, |bar| merge(&tools, plan, (dv, hdr, &out), crop, bar))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn info(w: u64, h: u64) -> VideoInfo {
        VideoInfo { codec: "hevc".into(), width: w, height: h, fps: "24/1".into(), start: 0.0, duration: None, dv_profile: Some(8) }
    }

    #[test]
    fn names() {
        assert_eq!(merged_name("Movie.2160p.DV.x265-GRP"), "Movie.2160p.DV.HDR.x265-GRP");
        assert_eq!(merged_name("Movie.DoVi.x265"), "Movie.DoVi.HDR.x265");
        assert_eq!(merged_name("Movie.DV"), "Movie.DV.HDR");
        assert_eq!(merged_name("Movie.DV.HDR.x265"), "Movie.DV.HDR.x265");
        assert_eq!(merged_name("Movie.DoVi.HDR"), "Movie.DoVi.HDR");
        assert_eq!(merged_name("Movie.2160p"), "Movie.2160p.DV.HDR");
        assert_eq!(merged_name("DVD.Rip"), "DVD.Rip.DV.HDR");
        assert_eq!(merged_name("ADV.Movie.DV"), "ADV.Movie.DV.HDR");
        assert_eq!(merged_name("Movie DoVi 2160p"), "Movie DoVi.HDR 2160p");
        assert_eq!(merged_name("DV-Movie"), "DV.HDR-Movie");
    }

    #[test]
    fn default_output_name() {
        assert_eq!(default_output(Path::new("/x/y/Movie.DV.mkv")), PathBuf::from("Movie.DV.HDR.mkv"));
        assert_eq!(default_output(Path::new("Movie.mp4")), PathBuf::from("Movie.DV.HDR.mkv"));
    }

    #[test]
    fn resolutions() {
        let (dv, hdr) = (info(3840, 2160), info(3840, 1608));
        let e = resolution_error(&dv, &hdr, false).unwrap();
        assert_eq!(
            e,
            "the resolutions differ (DV: 3840x2160, HDR: 3840x1608), use -c if the HDR is the cropped version of the same video"
        );
        assert!(resolution_error(&dv, &hdr, true).is_none());
        assert!(resolution_error(&dv, &dv, false).is_none());
    }
}
