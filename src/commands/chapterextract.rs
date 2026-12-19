use crate::markup::escape;
use crate::mkv::TempFiles;
use crate::{cli, rprintln, tools, ui, util};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

pub static SPEC: cli::Spec = cli::Spec {
    name: "chapterextract",
    about: "extract chapters from MPLS playlists and videos",
    args: &[cli::Arg::new("INPUT", &["MPLS playlist(s) or video file(s) with chapters (mkv, mp4...)"]).multiple()],
    opts: &[
        cli::Opt::val("-o", "--output", "DIR", &["output folder, created if missing"])
            .default_help("the current directory")
            .no_config(),
    ],
    notes: &["the chapters are written to [bold color(231)]<name>.txt[/bold color(231)] in the simple format (CHAPTER01=...)"],
};

/// `<dir>/<stem>.txt`
fn output_for(input: &Path, dir: &Path) -> PathBuf {
    dir.join(format!("{}.txt", util::stem(input)))
}

fn is_mpls(input: &Path) -> bool {
    input.extension().is_some_and(|e| e.eq_ignore_ascii_case("mpls"))
}

/// The mkvmerge arguments that write only the chapters of `input` to the Matroska file `temp`.
fn mkvmerge_args(input: &Path, temp: &Path) -> Vec<std::ffi::OsString> {
    let mut a: Vec<std::ffi::OsString> = vec!["-o".into(), temp.into()];
    if is_mpls(input) {
        // reads only the playlist, the stream files are not needed
        a.extend(["--chapters".into(), input.into()]);
    } else {
        a.extend(["-A", "-D", "-S", "-B", "-T", "-M", "--no-global-tags"].map(Into::into));
        a.push(input.into());
    }
    a
}

/// The number of chapters in the simple format: the `CHAPTERnn=` lines.
fn count_chapters(text: &str) -> usize {
    text.lines()
        .filter(|l| {
            l.strip_prefix("CHAPTER")
                .and_then(|r| r.split_once('='))
                .is_some_and(|(n, _)| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
        })
        .count()
}

/// The last non-empty line of the tool's output, `Error: ` removed.
fn last_error(out: &std::process::Output) -> String {
    let text = format!("{}\n{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    let line = text.lines().rev().map(str::trim).find(|l| !l.is_empty()).unwrap_or("");
    line.strip_prefix("Error: ").unwrap_or(line).to_string()
}

/// Runs a mkvtoolnix tool; exit code 1 (warnings) is a success.
fn run_tool(mut cmd: Command, name: &str) -> Result<(), String> {
    let out = cmd
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("could not run {name}: {e}"))?;
    match out.status.code() {
        Some(0 | 1) => Ok(()),
        _ => Err(format!("{name} failed: {}", last_error(&out)).trim_end_matches(": ").to_string()),
    }
}

/// Extracts the chapters of one input to `out`; returns their number.
fn extract(mkvmerge: &Path, mkvextract: &Path, input: &Path, out: &Path) -> Result<usize, String> {
    let dir = out.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
    let pid = std::process::id();
    let stem = util::stem(input);
    let mks = dir.join(format!(".{stem}.pearl-{pid}.mks"));
    let txt = dir.join(format!(".{stem}.pearl-{pid}.txt"));
    let _files = TempFiles(vec![mks.clone(), txt.clone()]);
    let mut cmd = Command::new(mkvmerge);
    cmd.args(mkvmerge_args(input, &mks));
    run_tool(cmd, "mkvmerge")?;
    let mut cmd = Command::new(mkvextract);
    cmd.arg(&mks).arg("chapters").arg("-s").arg(&txt);
    run_tool(cmd, "mkvextract")?;
    // without chapters mkvextract writes no file
    let text = std::fs::read_to_string(&txt).unwrap_or_default();
    let count = count_chapters(&text);
    if count == 0 {
        return Err("no chapters".to_string());
    }
    std::fs::rename(&txt, out)
        .or_else(|_| std::fs::copy(&txt, out).map(|_| ()))
        .map_err(|e| format!("could not write {}: {e}", out.display()))?;
    Ok(count)
}

pub fn run(m: &cli::Matches) -> i32 {
    let dir = m.value("--output").map_or_else(|| PathBuf::from("."), PathBuf::from);
    let inputs = m.paths();
    let outputs: Vec<PathBuf> = inputs.iter().map(|i| output_for(i, &dir)).collect();
    for (i, o) in outputs.iter().enumerate() {
        if let Some(j) = outputs[..i].iter().position(|p| p == o) {
            cli::usage_error(
                m.spec(),
                &format!(
                    "{} and {} would both be written to {}",
                    escape(&inputs[j].to_string_lossy()),
                    escape(&inputs[i].to_string_lossy()),
                    escape(&o.to_string_lossy())
                ),
            );
        }
    }
    if let Err(e) = std::fs::create_dir_all(&dir) {
        ui::error(&format!("could not create {}: {}", ui::name(&dir), escape(&e.to_string())));
        return 1;
    }
    let mkvmerge = tools::find("mkvmerge");
    let mkvextract = tools::find("mkvextract");
    let mut failed = false;
    for (input, out) in inputs.iter().zip(&outputs) {
        match extract(&mkvmerge, &mkvextract, input, out) {
            Ok(n) => rprintln!("{}: {n} chapter{}", ui::name(out), if n == 1 { "" } else { "s" }),
            Err(e) => {
                failed = true;
                ui::error(&format!("{}: {}", escape(&input.to_string_lossy()), escape(&e)));
            }
        }
    }
    i32::from(failed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_chapters() {
        let text = "CHAPTER01=00:00:00.000\nCHAPTER01NAME=Intro\nCHAPTER02=00:01:00.000\nCHAPTER02NAME=Two\n";
        assert_eq!(count_chapters(text), 2);
        assert_eq!(count_chapters(""), 0);
        assert_eq!(count_chapters("CHAPTER01NAME=x\n"), 0);
    }

    #[test]
    fn output_name() {
        assert_eq!(output_for(Path::new("/a/b/00001.mpls"), Path::new("out")), PathBuf::from("out/00001.txt"));
        assert_eq!(output_for(Path::new("x.mkv"), Path::new(".")), PathBuf::from("./x.txt"));
    }

    #[test]
    fn mkvmerge_arguments() {
        let a = mkvmerge_args(Path::new("a/00001.MPLS"), Path::new("t.mks"));
        assert_eq!(a, ["-o", "t.mks", "--chapters", "a/00001.MPLS"]);
        let a = mkvmerge_args(Path::new("m.mkv"), Path::new("t.mks"));
        assert_eq!(a, ["-o", "t.mks", "-A", "-D", "-S", "-B", "-T", "-M", "--no-global-tags", "m.mkv"]);
    }
}
