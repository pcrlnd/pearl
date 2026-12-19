use crate::dovi::{self, Mux, Tools, VideoInfo};
use crate::markup::escape;
use crate::mkv::{self, TempFiles};
use crate::progress::Bar;
use crate::{cli, ui};
use std::path::{Path, PathBuf};

pub static SPEC: cli::Spec = cli::Spec {
    name: "dvcrop",
    about: "remove the letterbox offsets from the Dolby Vision metadata",
    args: &[
        cli::Arg::new("INPUT", &["Dolby Vision file (DV or DV.HDR) whose video was cropped"]),
        cli::Arg::new(
            "OUTPUT",
            &["output file", "[underline magenta]default:[/underline magenta] [bold color(231)]<name>.cropped.mkv[/bold color(231)] in the current directory"],
        )
        .optional(),
    ],
    opts: &[cli::Opt::flag("-f", "--force", &["overwrite the output if it exists"]).no_config()],
    notes: &["needs dovi_tool, ffmpeg, ffprobe and mkvmerge"],
};

/// `<stem>.cropped.mkv` in the current directory.
fn default_output(input: &Path) -> PathBuf {
    PathBuf::from(format!("{}.cropped.mkv", crate::util::stem(input)))
}

/// Everything found out about the input before anything is written.
struct Plan {
    info: VideoInfo,
    options: Vec<String>,
    warnings: Vec<String>,
}

fn prepare(tools: &Tools, input: &Path) -> Result<Plan, String> {
    let info = dovi::probe(&tools.ffprobe, input)?;
    dovi::require_dolby_vision(&info)?;
    let json = mkv::identify(&tools.mkvmerge, input)?;
    let mut warnings = Vec::new();
    let options = dovi::video_options(&json, None, &info.fps, info.start, &mut warnings)?;
    Ok(Plan { info, options, warnings })
}

/// Rewrites the RPUs of the video with the letterbox offsets at 0 and muxes the result.
fn crop(tools: &Tools, plan: Plan, input: &Path, out: &Path, bar: &Bar) -> Result<Vec<String>, String> {
    let fixed = dovi::temp_path(out, "fixed.hevc");
    let fixed_arg = dovi::file_arg(&tools.dovi_tool, &fixed)?;
    let args = dovi::convert_args(&fixed_arg);
    dovi::ffmpeg_into_dovi_tool(tools, input, &plan.info, &args, bar, (0.0, 80.0))?;
    let title = crate::util::stem(out);
    let mux = Mux { out, title: &title, video: &fixed, video_options: plan.options, source: input };
    let mut warnings = plan.warnings;
    warnings.extend(dovi::mux(tools, &mux, bar, (80.0, 100.0))?);
    Ok(warnings)
}

pub fn run(m: &cli::Matches) -> i32 {
    let paths = m.paths();
    let input = &paths[0];
    let out = paths.get(1).cloned().map_or_else(|| default_output(input), dovi::with_mkv_extension);
    if !input.is_file() {
        ui::error(&format!("{}: no such file", escape(&input.to_string_lossy())));
        return 1;
    }
    if let Err(e) = dovi::check_output(&[input], &out, m.flag("--force")) {
        ui::error(&escape(&e));
        return 1;
    }
    let tools = dovi::find_tools();
    let plan = match prepare(&tools, input) {
        Ok(p) => p,
        Err(e) => {
            ui::error(&format!("{}: {}", escape(&input.to_string_lossy()), escape(&e)));
            return 1;
        }
    };
    if let Err(e) = dovi::create_output_dir(&out) {
        ui::error(&escape(&e));
        return 1;
    }
    let temp = TempFiles(vec![dovi::temp_path(&out, "fixed.hevc")]);
    dovi::run_job(&out, temp, |bar| crop(&tools, plan, input, &out, bar))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_name() {
        assert_eq!(default_output(Path::new("/a/Movie.DV.HDR.mkv")), PathBuf::from("Movie.DV.HDR.cropped.mkv"));
    }
}
