use crate::markup::escape;
use crate::progress::{Bar, COLOR_ENCODE, End, Ui};
use crate::{cli, reprintln, ui};
use std::io::Read;
use std::path::{Path, PathBuf};

pub static SPEC: cli::Spec = cli::Spec {
    name: "sfv",
    about: "make an SFV of the video files in a folder",
    args: &[cli::Arg::new("FOLDER", &["folder(s) with video files, one SFV is made per folder"]).multiple()],
    opts: &[
        cli::Opt::val("-o", "--output", "FILE", &["SFV file, only with a single folder"])
            .default_help("named after the video (or the folder) inside the folder")
            .no_config(),
    ],
    notes: &[],
};

const VIDEO_EXTENSIONS: &[&str] = &[
    "mkv", "mp4", "m4v", "avi", "mov", "wmv", "ts", "m2ts", "mts", "mpg", "mpeg", "vob", "webm", "flv", "ogv", "3gp",
];

const CHUNK: usize = 1 << 20;

fn is_video(path: &Path) -> bool {
    path.extension().is_some_and(|e| {
        let e = e.to_string_lossy().to_ascii_lowercase();
        VIDEO_EXTENSIONS.contains(&e.as_str())
    })
}

/// The video files directly in `dir`, sorted by name.
fn video_files(dir: &Path) -> Result<Vec<PathBuf>, String> {
    let mut files: Vec<PathBuf> = std::fs::read_dir(dir)
        .map_err(|e| format!("can't read {}: {}", escape(&dir.to_string_lossy()), escape(&e.to_string())))?
        .filter_map(Result::ok)
        .filter(|e| e.file_type().is_ok_and(|t| t.is_file()) || e.path().is_file())
        .map(|e| e.path())
        .filter(|p| is_video(p))
        .collect();
    files.sort_by(|a, b| a.file_name().cmp(&b.file_name()));
    Ok(files)
}

fn is_sep(c: char) -> bool {
    matches!(c, '.' | '_' | '-' | ' ')
}

/// `stem` without its first `E01` marker (case-insensitive), or `None` if it has none.
/// A marker counts after a digit, a separator or the start, and before a non-digit or the end.
/// A marker between separators is removed together with the separator after it.
fn strip_episode(stem: &str) -> Option<String> {
    let c: Vec<char> = stem.chars().collect();
    for i in 0..c.len().saturating_sub(2) {
        if !(c[i].eq_ignore_ascii_case(&'e') && c[i + 1] == '0' && c[i + 2] == '1') {
            continue;
        }
        let before = i == 0 || c[i - 1].is_ascii_digit() || is_sep(c[i - 1]);
        let after = c.get(i + 3).is_none_or(|n| !n.is_ascii_digit());
        if !(before && after) {
            continue;
        }
        let (mut from, mut to) = (i, i + 3);
        let sep_before = i == 0 || is_sep(c[i - 1]);
        match c.get(to) {
            Some(&n) if sep_before && is_sep(n) => to += 1,
            None if i > 0 && is_sep(c[i - 1]) => from -= 1,
            _ => {}
        }
        let out: String = c[..from].iter().chain(&c[to..]).collect();
        return Some(out);
    }
    None
}

/// The SFV file name: the video's name for one file, the first file without `E01` for several,
/// else the folder name.
fn default_sfv_name(files: &[PathBuf], folder_name: &str) -> String {
    let stem_of = |p: &Path| p.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let stem = match files {
        [one] => stem_of(one),
        [first, ..] => strip_episode(&stem_of(first)).unwrap_or_else(|| folder_name.to_string()),
        [] => String::new(),
    };
    let stem = if stem.is_empty() { folder_name.to_string() } else { stem };
    format!("{stem}.sfv")
}

/// `<name> <CRC as 8 uppercase hex digits>` with CRLF.
fn sfv_line(name: &str, crc: u32) -> String {
    format!("{name} {crc:08X}\r\n")
}

fn file_name(p: &Path) -> String {
    p.file_name().map_or_else(|| p.to_string_lossy().into_owned(), |n| n.to_string_lossy().into_owned())
}

fn crc_of(path: &Path, bar: &Bar) -> Result<u32, String> {
    let mut file = std::fs::File::open(path).map_err(|e| e.to_string())?;
    let size = file.metadata().map_or(0, |m| m.len());
    if size == 0 {
        bar.indeterminate();
    }
    let mut hasher = crc32fast::Hasher::new();
    let mut buf = vec![0u8; CHUNK];
    let mut done = 0u64;
    loop {
        let n = file.read(&mut buf).map_err(|e| e.to_string())?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        done += n as u64;
        if size > 0 {
            bar.percent(done as f64 / size as f64 * 100.0);
        }
    }
    Ok(hasher.finalize())
}

fn make_sfv(folder: &Path, output: Option<&str>) -> Result<PathBuf, String> {
    if !folder.is_dir() {
        return Err(format!("{} is not a folder", escape(&folder.to_string_lossy())));
    }
    let files = video_files(folder)?;
    if files.is_empty() {
        return Err(format!("no video files in {}", escape(&folder.to_string_lossy())));
    }
    let out = match output {
        Some(o) => PathBuf::from(o),
        None => {
            let name = std::fs::canonicalize(folder)
                .ok()
                .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
                .unwrap_or_else(|| "pearl".to_string());
            folder.join(default_sfv_name(&files, &name))
        }
    };
    let mut content = format!("; pearl {}\r\n", cli::VERSION);
    let screen = Ui::new(files.len());
    let mut error = None;
    for (i, path) in files.iter().enumerate() {
        let name = file_name(path);
        let bar = screen.add_bar(i, "", "", COLOR_ENCODE, &name);
        match crc_of(path, &bar) {
            Ok(crc) => {
                content.push_str(&sfv_line(&name, crc));
                screen.finish(bar, End::Done);
            }
            Err(e) => {
                let msg = format!("can't read {}: {}", escape(&name), escape(&e));
                screen.finish(bar, End::Failed(&e));
                error = Some(msg);
                break;
            }
        }
    }
    screen.flush();
    if let Some(e) = error {
        return Err(e);
    }
    let dir = match out.parent() {
        Some(p) if !p.as_os_str().is_empty() => p.to_path_buf(),
        _ => PathBuf::from("."),
    };
    let tmp = dir.join(format!(".{}.tmp", file_name(&out)));
    let write_err = |e: std::io::Error| {
        format!("can't write {}: {}", escape(&out.to_string_lossy()), escape(&e.to_string()))
    };
    std::fs::write(&tmp, content).map_err(write_err)?;
    if let Err(e) = std::fs::rename(&tmp, &out) {
        let _ = std::fs::remove_file(&tmp);
        return Err(write_err(e));
    }
    Ok(out)
}

pub fn run(m: &cli::Matches) -> i32 {
    let folders = m.paths();
    let output = m.value("--output");
    if output.is_some() && folders.len() > 1 {
        cli::usage_error(m.spec(), "argument -o/--output: only allowed with a single folder");
    }
    let mut code = 0;
    for folder in &folders {
        match make_sfv(folder, output) {
            Ok(out) => reprintln!("written to [bold cyan]{}[/bold cyan]", escape(&out.to_string_lossy())),
            Err(e) => {
                ui::error(&e);
                code = 1;
            }
        }
    }
    code
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn line_is_uppercase_padded_crlf() {
        assert_eq!(sfv_line("a.mkv", 0xAB), "a.mkv 000000AB\r\n");
        assert_eq!(sfv_line("b c.mp4", 0xdeadbeef), "b c.mp4 DEADBEEF\r\n");
        assert_eq!(sfv_line("z.avi", 0), "z.avi 00000000\r\n");
    }

    #[test]
    fn video_extensions_case_insensitive() {
        assert!(is_video(Path::new("a.MKV")));
        assert!(is_video(Path::new("x/b.M2ts")));
        assert!(!is_video(Path::new("c.txt")));
        assert!(!is_video(Path::new("mkv")));
        assert!(!is_video(Path::new("d.sfv")));
    }

    #[test]
    fn filters_and_sorts_files() {
        let dir = std::env::temp_dir().join(format!("pearl_sfv_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("sub.mkv")).unwrap();
        for n in ["b.mkv", "a.MP4", "c.txt", "a.sfv"] {
            std::fs::write(dir.join(n), b"x").unwrap();
        }
        let names: Vec<String> = video_files(&dir).unwrap().iter().map(|p| file_name(p)).collect();
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(names, ["a.MP4", "b.mkv"]);
    }

    fn paths(names: &[&str]) -> Vec<PathBuf> {
        names.iter().map(PathBuf::from).collect()
    }

    #[test]
    fn single_file_uses_video_name() {
        let f = paths(&["Movie.2024.1080p.WEB-DL-GRP.mkv"]);
        assert_eq!(default_sfv_name(&f, "Folder"), "Movie.2024.1080p.WEB-DL-GRP.sfv");
    }

    #[test]
    fn episode_marker_removed() {
        let f = paths(&["Show.S01E01.1080p.WEB-DL-GRP.mkv", "Show.S01E02.1080p.WEB-DL-GRP.mkv"]);
        assert_eq!(default_sfv_name(&f, "Folder"), "Show.S01.1080p.WEB-DL-GRP.sfv");
        let f = paths(&["show.s01e01.720p.mkv", "show.s01e02.720p.mkv"]);
        assert_eq!(default_sfv_name(&f, "Folder"), "show.s01.720p.sfv");
    }

    #[test]
    fn standalone_marker_takes_a_separator() {
        assert_eq!(strip_episode("Show.E01.Title").as_deref(), Some("Show.Title"));
        assert_eq!(strip_episode("Show_E01_Title").as_deref(), Some("Show_Title"));
        assert_eq!(strip_episode("Show E01 Title").as_deref(), Some("Show Title"));
        assert_eq!(strip_episode("Show-e01-Title").as_deref(), Some("Show-Title"));
        assert_eq!(strip_episode("E01.Title").as_deref(), Some("Title"));
        assert_eq!(strip_episode("Show.E01").as_deref(), Some("Show"));
    }

    #[test]
    fn non_markers_ignored() {
        for s in ["Show.S01E010.mkv", "Show.E011", "Some01", "Theme01.720p"] {
            assert_eq!(strip_episode(s), None, "{s}");
        }
        assert_eq!(strip_episode("Show.E010.E01.x").as_deref(), Some("Show.E010.x"));
    }

    #[test]
    fn no_marker_uses_folder_name() {
        let f = paths(&["a.mkv", "b.mkv"]);
        assert_eq!(default_sfv_name(&f, "Release.Name.1080p.WEB-DL-GRP"), "Release.Name.1080p.WEB-DL-GRP.sfv");
    }
}
