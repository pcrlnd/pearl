use crate::{cli, markup, rprintln, tools, ui, util};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;

pub static SPEC: cli::Spec = cli::Spec {
    name: "createsample",
    about: "cut a sample from a video",
    args: &[cli::Arg::new("INPUT", &["input file(s)"]).multiple()],
    opts: &[
        cli::Opt::val(
            "-s",
            "--start",
            "TIME",
            &["start of the sample: [bold color(231)]SS[/bold color(231)], [bold color(231)]MM:SS[/bold color(231)] or [bold color(231)]HH:MM:SS[/bold color(231)]"],
        )
        .default("5:00"),
        cli::Opt::val("-l", "--length", "SECONDS", &["length of the sample"]).default("90"),
        cli::Opt::val(
            "-o",
            "--output",
            "FILE",
            &["output file (one input only)"],
        )
        .default_help("[bold color(231)]<input dir>/sample/sample.mkv[/bold color(231)]")
        .no_config(),
    ],
    notes: &[],
};

fn dir_of(p: &Path) -> PathBuf {
    match p.parent() {
        Some(d) if !d.as_os_str().is_empty() => d.to_path_buf(),
        _ => PathBuf::from("."),
    }
}

fn on_path(name: &str) -> bool {
    let file = if cfg!(windows) { format!("{name}.exe") } else { name.to_string() };
    std::env::var_os("PATH").is_some_and(|p| std::env::split_paths(&p).any(|d| d.join(&file).is_file()))
}

pub fn run(m: &cli::Matches) -> i32 {
    let start = match util::parse_time(m.value("--start").unwrap_or("5:00")) {
        Some(s) => s,
        None => cli::usage_error(&SPEC, "argument -s/--start: invalid time"),
    };
    let length: f64 = match m.parsed::<f64>("--length") {
        Some(l) if l > 0.0 && l.is_finite() => l,
        _ => cli::usage_error(&SPEC, "argument -l/--length: must be greater than 0"),
    };
    let inputs = m.paths();
    let output = m.value("--output");
    if output.is_some() && inputs.len() > 1 {
        cli::usage_error(&SPEC, "argument -o/--output: only one input is allowed");
    }
    let mkvmerge = tools::find("mkvmerge");
    let mut per_dir: HashMap<PathBuf, usize> = HashMap::new();
    for p in &inputs {
        *per_dir.entry(dir_of(p)).or_default() += 1;
    }
    let part = format!(
        "parts:{}-{}",
        util::format_hms_ms(start),
        util::format_hms_ms(start + length)
    );
    let can_probe = on_path("ffprobe");
    let mut failed = false;
    for input in &inputs {
        let name = ui::name(input);
        if can_probe {
            if let Ok(d) = tools::probe_duration(input) {
                if start + length > d {
                    ui::error(&format!(
                        "{name}: the sample ends at {} but the file is only {} long",
                        util::format_hms(start + length),
                        util::format_hms(d)
                    ));
                    failed = true;
                    continue;
                }
            }
        }
        let dir = dir_of(input);
        let out = match output {
            Some(o) => PathBuf::from(o),
            None if per_dir[&dir] > 1 => dir.join("sample").join(format!("{}_sample.mkv", util::stem(input))),
            None => dir.join("sample").join("sample.mkv"),
        };
        if let Some(parent) = out.parent().filter(|p| !p.as_os_str().is_empty()) {
            if let Err(e) = std::fs::create_dir_all(parent) {
                ui::error(&format!("{name}: could not create the folder: {}", markup::escape(&e.to_string())));
                failed = true;
                continue;
            }
        }
        // mkvmerge numbers split files: sample.mkv becomes sample-001.mkv
        let stem = util::stem(&out);
        let numbered = out.with_file_name(format!("{stem}-001.mkv"));
        let _ = std::fs::remove_file(&numbered);
        let status = Command::new(&mkvmerge)
            .arg("-q")
            .arg("-o")
            .arg(&out)
            .args(["--title", "sample", "--split", &part])
            .arg(input)
            .status();
        match status {
            Ok(s) if s.code() == Some(0) || s.code() == Some(1) => {
                if s.code() == Some(1) {
                    ui::warn(&format!("{name}: mkvmerge finished with warnings"));
                }
                let mut result = out.clone();
                if numbered.is_file() {
                    let _ = std::fs::remove_file(&out);
                    if let Err(e) = std::fs::rename(&numbered, &out) {
                        ui::warn(&format!("{name}: could not rename the output: {}", markup::escape(&e.to_string())));
                        result = numbered;
                    }
                }
                rprintln!("{name} -> {}", markup::escape(&result.to_string_lossy()));
            }
            Ok(_) => {
                ui::error(&format!("{name}: mkvmerge failed"));
                failed = true;
            }
            Err(e) => {
                ui::error(&format!("{name}: could not run mkvmerge: {}", markup::escape(&e.to_string())));
                failed = true;
            }
        }
    }
    i32::from(failed)
}
