use crate::markup::escape;
use crate::{cli, tooldl};

pub static SPEC: cli::Spec = cli::Spec {
    name: "tooldownloader",
    about: "download external tools next to pearl",
    args: &[cli::Arg::new(
        "TOOL",
        &[
            "tool(s) to download, [bold color(231)]ffmpeg[/bold color(231)] includes ffprobe",
            "[underline magenta]options:[/underline magenta] [bold color(231)]ffmpeg[/bold color(231)] / [bold color(231)]sox[/bold color(231)] / [bold color(231)]qaac[/bold color(231)] / [bold color(231)]dovi_tool[/bold color(231)] /",
            "[bold color(231)]hdr10plus_tool[/bold color(231)] / [bold color(231)]all[/bold color(231)]",
            "[bold color(231)]all[/bold color(231)] downloads every tool available for this platform",
        ],
    )
    .multiple()],
    opts: &[
        cli::Opt::flag("-f", "--force", &["download again even if up to date"]).no_config(),
        cli::Opt::flag("-p", "--path", &["also add the folders of the tools to PATH"]).no_config(),
        cli::Opt::val(
            "-b",
            "--ffmpeg-build",
            "BUILD",
            &[
                "ffmpeg build: [bold color(231)]stable[/bold color(231)] is the latest release,",
                "[bold color(231)]nightly[/bold color(231)] the newest git build (replaces the other)",
            ],
        )
        .choices(&["stable", "nightly"])
        .default("stable"),
    ],
    notes: &[
        "[yellow]SOURCES[/yellow]: every tool goes to its own folder in [bold color(231)]tools/<tool>/[/bold color(231)] next to pearl",
        "  [bold color(231)]ffmpeg[/bold color(231)]          ffmpeg and ffprobe: FFmpeg-Builds/FFmpeg-Builds on GitHub",
        "                  (Windows, Linux), ffmpeg.martin-riedl.de (macOS),",
        "                  GPL static builds, stable: the latest release,",
        "                  nightly: the newest autobuild (macOS: the release",
        "                  and the snapshot channel)",
        "  [bold color(231)]sox[/bold color(231)]             sox_ng (the maintained SoX fork): pcrlnd/sox-builds on GitHub",
        "  [bold color(231)]qaac[/bold color(231)]            nu774/qaac on GitHub; its QTfiles64 (Apple's",
        "                  CoreAudioToolbox) is extracted from the iTunes",
        "                  installer downloaded from apple.com (about 200 MB,",
        "                  only the needed DLLs are kept, nothing is installed)",
        "                  Windows and WSL only",
        "  [bold color(231)]dovi_tool[/bold color(231)]       quietvoid/dovi_tool on GitHub (Dolby Vision metadata)",
        "  [bold color(231)]hdr10plus_tool[/bold color(231)]  quietvoid/hdr10plus_tool on GitHub (HDR10+ metadata)",
    ],
};

pub fn run(m: &cli::Matches) -> i32 {
    let mut choices: Vec<String> = Vec::new();
    for p in m.positionals() {
        let p = p.to_string_lossy().into_owned();
        if p != "all" && !tooldl::CHOICES.contains(&p.as_str()) {
            cli::usage_error(
                m.spec(),
                &format!(
                    "argument TOOL: invalid choice: '{}' (choose from {})",
                    escape(&p),
                    tooldl::CHOICES.iter().copied().chain(["all"]).collect::<Vec<_>>().join(", ")
                ),
            );
        }
        if !choices.contains(&p) {
            choices.push(p);
        }
    }
    // `all`: every tool available for this platform (empty selection)
    if choices.iter().any(|c| c == "all") {
        choices.clear();
    }
    tooldl::run_cli(&choices, m.flag("--force"), m.flag("--path"), m.value("--ffmpeg-build").unwrap_or("stable"))
}
