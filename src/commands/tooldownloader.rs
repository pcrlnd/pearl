use crate::markup::escape;
use crate::{cli, tooldl};

pub static SPEC: cli::Spec = cli::Spec {
    name: "tooldownloader",
    about: "download ffmpeg, sox and qaac next to pearl",
    args: &[cli::Arg::new(
        "TOOL",
        &[
            "tool(s) to download, [bold color(231)]ffmpeg[/bold color(231)] includes ffprobe",
            "[underline magenta]options:[/underline magenta] [bold color(231)]ffmpeg[/bold color(231)] / [bold color(231)]sox[/bold color(231)] / [bold color(231)]qaac[/bold color(231)] / [bold color(231)]all[/bold color(231)]",
            "[bold color(231)]all[/bold color(231)] downloads every tool available for this platform",
        ],
    )
    .multiple()],
    opts: &[cli::Opt::flag("-f", "--force", &["download again even if up to date"]).no_config()],
    notes: &[
        "[yellow]SOURCES[/yellow]:",
        "  [bold color(231)]ffmpeg[/bold color(231)]  ffmpeg and ffprobe: FFmpeg-Builds/FFmpeg-Builds on GitHub",
        "          (Windows, Linux), ffmpeg.martin-riedl.de (macOS)",
        "  [bold color(231)]sox[/bold color(231)]     sox_ng (the maintained SoX fork): pcrlnd/sox-builds on GitHub",
        "  [bold color(231)]qaac[/bold color(231)]    nu774/qaac on GitHub; its QTfiles64 (Apple's CoreAudioToolbox)",
        "          is extracted from the iTunes installer downloaded from apple.com",
        "          (about 200 MB, only the needed DLLs are kept, nothing is installed)",
        "          Windows and WSL only",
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
    tooldl::run_cli(&choices, m.flag("--force"))
}
