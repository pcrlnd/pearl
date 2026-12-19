use crate::markup::escape;
use crate::{cli, rprintln, tools, ui, util};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Command;

pub static SPEC: cli::Spec = cli::Spec {
    name: "settitle",
    about: "set the title of MKV files",
    args: &[cli::Arg::new("INPUT", &["Matroska file(s): mkv, mka, mks, mk3d, webm"]).multiple()],
    opts: &[
        cli::Opt::val("-t", "--title", "TITLE", &["the title to set,", "empty removes the title"])
            .default_help("the file name without the extension")
            .no_config(),
    ],
    notes: &[],
};

/// The path as an argument for mkvtoolnix: a relative path starting with `@` (option file)
/// or `-` (option) gets a `./` in front.
fn path_arg(path: &Path) -> OsString {
    let s = path.as_os_str().to_string_lossy();
    if path.is_relative() && (s.starts_with('@') || s.starts_with('-')) {
        let mut p = OsString::from("./");
        p.push(path.as_os_str());
        p
    } else {
        path.as_os_str().to_os_string()
    }
}

/// The arguments of mkvpropedit; an empty title removes the property.
fn build_args(path: &Path, title: &str) -> Vec<OsString> {
    let mut a = vec![path_arg(path), "-e".into(), "info".into()];
    if title.is_empty() {
        a.extend(["-d".into(), "title".into()]);
    } else {
        a.extend(["-s".into(), format!("title={title}").into()]);
    }
    a
}

fn file_name(p: &Path) -> String {
    p.file_name().map_or_else(|| p.to_string_lossy().into_owned(), |n| n.to_string_lossy().into_owned())
}

/// Sets the title of one file; returns the problem if there is one.
fn set_title(tool: &Path, path: &Path, title: Option<&str>) -> Result<(), String> {
    if path.is_dir() {
        return Err("is a folder".to_string());
    }
    if !path.exists() {
        return Err("no such file".to_string());
    }
    let title = title.map_or_else(|| util::stem(path), str::to_string);
    let out = Command::new(tool)
        .args(build_args(path, &title))
        .output()
        .map_err(|e| format!("could not run mkvpropedit: {e}"))?;
    // mkvpropedit prints its messages, errors too, to stdout.
    let text = String::from_utf8_lossy(&out.stdout).into_owned() + &String::from_utf8_lossy(&out.stderr);
    let lines = || text.lines().map(str::trim).filter(|l| !l.is_empty());
    match out.status.code() {
        Some(0) => {}
        Some(1) => {
            for l in lines().filter(|l| !matches!(*l, "The file is being analyzed." | "The changes are written to the file." | "Done.")) {
                ui::warn(&escape(l));
            }
        }
        _ => {
            let msg = lines().filter(|l| *l != "The file is being analyzed.").collect::<Vec<_>>().join(" ");
            return Err(if msg.is_empty() { "mkvpropedit failed".to_string() } else { msg });
        }
    }
    if title.is_empty() {
        rprintln!("[bold cyan]{}[/bold cyan]: title removed", escape(&file_name(path)));
    } else {
        rprintln!("[bold cyan]{}[/bold cyan]: title set to \"{}\"", escape(&file_name(path)), escape(&title));
    }
    Ok(())
}

pub fn run(m: &cli::Matches) -> i32 {
    let title = m.value("--title");
    if title.is_some_and(|t| t.contains(['\n', '\r'])) {
        cli::usage_error(m.spec(), "argument -t/--title: a title can't have a line break");
    }
    let tool = tools::find("mkvpropedit");
    let mut code = 0;
    for path in m.paths().iter().map(PathBuf::as_path) {
        if let Err(e) = set_title(&tool, path, title) {
            ui::error(&format!("{}: {}", escape(&path.to_string_lossy()), escape(&e)));
            code = 1;
        }
    }
    code
}

#[cfg(test)]
mod tests {
    use super::*;

    fn strs(a: Vec<OsString>) -> Vec<String> {
        a.into_iter().map(|s| s.to_string_lossy().into_owned()).collect()
    }

    #[test]
    fn arguments() {
        assert_eq!(strs(build_args(Path::new("a b.mkv"), "My \"Title\" = é 😀")), ["a b.mkv", "-e", "info", "-s", "title=My \"Title\" = é 😀"]);
        assert_eq!(strs(build_args(Path::new("a.mkv"), "")), ["a.mkv", "-e", "info", "-d", "title"]);
    }

    #[test]
    fn option_like_paths_get_a_prefix() {
        assert_eq!(path_arg(Path::new("@x.mkv")), OsString::from("./@x.mkv"));
        assert_eq!(path_arg(Path::new("-x.mkv")), OsString::from("./-x.mkv"));
        assert_eq!(path_arg(Path::new("d/@x.mkv")), OsString::from("d/@x.mkv"));
        assert_eq!(path_arg(Path::new("/tmp/@x.mkv")), OsString::from("/tmp/@x.mkv"));
    }

    #[test]
    fn default_title_drops_only_the_last_extension() {
        assert_eq!(util::stem(Path::new("dir/My.Movie.2020.1080p.mkv")), "My.Movie.2020.1080p");
        assert_eq!(util::stem(Path::new("a.webm")), "a");
    }
}
