//! The programs `pearl fastgrab` hands the downloads to: aria2c (many connections per file) or
//! curl (one connection per file, files in parallel).
//!
//! Everything about the files (URL, name, login) goes in through the standard input of the
//! program, never through the command line, where other users could read it in the process
//! list. Both programs show their own progress on the terminal.

use sha2::{Digest, Sha256};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Once;
use std::sync::atomic::{AtomicBool, Ordering};

/// An unmodified aria2c allows at most this many connections per server.
pub const ARIA2_MAX_CONNECTIONS: usize = 16;
/// aria2c's exit code for a bad option.
const ARIA2_BAD_OPTION: i32 = 28;
/// `%{exitcode}` and `%{errormsg}` of `--write-out` came with curl 7.75.
const CURL_MIN: (u32, u32) = (7, 75);
const RESULT_TAG: &str = "pearl-result";

/// A file to download.
pub struct Task {
    /// The safe file name in the output folder.
    pub name: String,
    /// The URL to get it from (where the probe ended up).
    pub url: String,
    /// User name and password, only if they belong to the origin of the URL.
    pub login: Option<(String, String)>,
    pub size: Option<u64>,
    pub ranged: bool,
    pub etag: Option<String>,
    pub last_modified: Option<String>,
}

fn no_controls(what: &str, s: &str) -> Result<(), String> {
    if s.chars().any(char::is_control) {
        Err(format!("the {what} must not contain control characters"))
    } else {
        Ok(())
    }
}

fn check_task(t: &Task) -> Result<(), String> {
    no_controls("file name", &t.name)?;
    no_controls("URL", &t.url)?;
    if t.url.contains(char::is_whitespace) {
        return Err("the URL must not contain spaces".to_owned());
    }
    if let Some((user, pass)) = &t.login {
        no_controls("login", user)?;
        no_controls("login", pass)?;
    }
    Ok(())
}

// --- aria2c ---

/// The lines of the input file for one task: the URL, then its options indented.
fn aria2_entry(t: &Task) -> Result<String, String> {
    check_task(t)?;
    let mut s = format!("{}\n out={}\n", t.url, t.name);
    if let Some((user, pass)) = &t.login {
        s.push_str(&format!(" http-user={user}\n http-passwd={pass}\n"));
    }
    Ok(s)
}

/// How many connections aria2c takes: more than 16 only in a modified build (an unmodified one
/// exits with 28 for `-x 17`). The second value is whether it had to be lowered.
pub fn aria2_connections(aria2c: &Path, wanted: usize) -> (usize, bool) {
    if wanted <= ARIA2_MAX_CONNECTIONS {
        return (wanted, false);
    }
    let code = Command::new(aria2c)
        .args(["-x", &wanted.to_string()])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .ok()
        .and_then(|s| s.code());
    if code == Some(ARIA2_BAD_OPTION) { (ARIA2_MAX_CONNECTIONS, true) } else { (wanted, false) }
}

static RUNNING: AtomicBool = AtomicBool::new(false);
static INTERRUPTED: AtomicBool = AtomicBool::new(false);
static HANDLER: Once = Once::new();

/// Whether Ctrl-C arrived while a downloader was running.
pub fn interrupted() -> bool {
    INTERRUPTED.load(Ordering::SeqCst)
}

/// While alive, Ctrl-C only sets a flag (the downloader, in the same process group, gets the
/// signal itself and pearl waits for it to save its state); without one it ends pearl at once.
/// The handler is installed on first use. It is no SIG_IGN: that would be inherited by the child.
struct RunGuard;

impl RunGuard {
    fn new() -> RunGuard {
        HANDLER.call_once(|| {
            let _ = ctrlc::set_handler(|| {
                if RUNNING.load(Ordering::SeqCst) {
                    INTERRUPTED.store(true, Ordering::SeqCst);
                } else {
                    std::process::exit(130);
                }
            });
        });
        RUNNING.store(true, Ordering::SeqCst);
        RunGuard
    }
}

impl Drop for RunGuard {
    fn drop(&mut self) {
        RUNNING.store(false, Ordering::SeqCst);
    }
}

/// Runs `command` with `input` on its standard input (written from a thread, so a big input
/// can't block) and stdout as given; returns its output and exit code.
fn run_with_input(mut command: Command, input: &str) -> Result<(Vec<u8>, Option<i32>), String> {
    let _guard = RunGuard::new();
    let mut child = command.stdin(Stdio::piped()).stderr(Stdio::inherit()).spawn().map_err(|e| e.to_string())?;
    let mut stdin = child.stdin.take().ok_or("no standard input")?;
    let data = input.as_bytes().to_vec();
    let writer = std::thread::spawn(move || {
        let _ = stdin.write_all(&data);
    });
    let out = child.wait_with_output().map_err(|e| e.to_string())?;
    let _ = writer.join();
    Ok((out.stdout, out.status.code()))
}

/// The `.aria2` control file of `path`.
fn control_of(path: &Path) -> PathBuf {
    let mut s = path.as_os_str().to_owned();
    s.push(".aria2");
    PathBuf::from(s)
}

/// What to do with a task before a downloader runs.
enum Prep {
    /// Settled already (a complete part was moved into place).
    Done(Result<(), String>),
    /// Download it; `resume`: a part is there to continue.
    Run { resume: bool },
}

/// Looks at the part file of a task. A complete part (no control file) is moved into place. A
/// part with a `.aria2` control file is aria2's to continue; curl can't (it can have holes), so
/// both go. A part without one is for curl to continue when the server supports ranges; aria2
/// can't know which bytes are there, so it starts over.
fn prepare(t: &Task, dir: &Path, part: &Path, aria2: bool) -> Prep {
    let control = control_of(part);
    let have = std::fs::metadata(part).ok().filter(|m| m.is_file()).map(|m| m.len());
    let Some(len) = have else {
        let _ = std::fs::remove_file(&control);
        return Prep::Run { resume: false };
    };
    if control.exists() {
        if aria2 {
            return Prep::Run { resume: true };
        }
        let _ = std::fs::remove_file(part);
        let _ = std::fs::remove_file(&control);
        return Prep::Run { resume: false };
    }
    if t.size == Some(len) {
        return Prep::Done(finish_part(t, dir, part));
    }
    if !aria2 && t.ranged && len > 0 && t.size.is_none_or(|s| len < s) {
        return Prep::Run { resume: true };
    }
    let _ = std::fs::remove_file(part);
    Prep::Run { resume: false }
}

/// Downloads the tasks into `dir` with aria2c; the result of every task, in order. aria2c
/// downloads to the part file (`out=`), which has its `.aria2` control file next to it until it
/// is complete. aria2c does not say which file failed, so a file counts as done when the part is
/// there with the right size (any size: when the exit code is 0 or this run created it) and the
/// control file is gone; then it is moved into place.
pub fn run_aria2(aria2c: &Path, dir: &Path, tasks: &[Task], threads: usize, connections: usize) -> Vec<Result<(), String>> {
    let mut results: Vec<Option<Result<(), String>>> = tasks.iter().map(|_| None).collect();
    let mut input = String::new();
    // (task, part, whether the part was there before)
    let mut sent: Vec<(usize, PathBuf, bool)> = Vec::new();
    for (i, t) in tasks.iter().enumerate() {
        let part = dir.join(part_name(t));
        match prepare(t, dir, &part, true) {
            Prep::Done(r) => {
                results[i] = Some(r);
                continue;
            }
            Prep::Run { resume } => {
                let named = Task { name: part_name(t), url: t.url.clone(), login: t.login.clone(), size: t.size, ranged: t.ranged, etag: None, last_modified: None };
                match aria2_entry(&named) {
                    Ok(entry) => {
                        input.push_str(&entry);
                        sent.push((i, part, resume));
                    }
                    Err(e) => results[i] = Some(Err(e)),
                }
            }
        }
    }
    let mut code = None;
    let mut launch_error = None;
    if !sent.is_empty() {
        let mut command = Command::new(aria2c);
        command
            .arg("--auto-file-renaming=false")
            .arg("--allow-overwrite=true")
            .arg("--file-allocation=none")
            .arg(format!("-j{threads}"))
            .arg(format!("-x{connections}"))
            .arg(format!("-s{connections}"))
            .arg("-k1M")
            .arg(format!("--dir={}", dir.display()))
            .args(["-i", "-"])
            .stdout(Stdio::inherit());
        match run_with_input(command, &input) {
            Ok((_, c)) => code = c,
            Err(e) => launch_error = Some(format!("could not run aria2c: {e}")),
        }
    }
    for (i, part, existed) in &sent {
        let t = &tasks[*i];
        let len = std::fs::metadata(part).ok().filter(|m| m.is_file()).map(|m| m.len());
        let unfinished = control_of(part).exists();
        let trusted = t.size.is_some() || code == Some(0) || !existed;
        results[*i] = Some(match (&launch_error, len) {
            (Some(e), _) => Err(e.clone()),
            (None, Some(l)) if !unfinished && t.size.is_none_or(|s| s == l) && trusted => finish_part(t, dir, part),
            (None, have) => Err(format!(
                "aria2c did not finish it (exit code {}){}",
                code.map_or_else(|| "none".to_owned(), |c| c.to_string()),
                if have.is_some() { ", the partial download is kept, running it again continues" } else { "" }
            )),
        });
    }
    results.into_iter().map(|r| r.expect("a result")).collect()
}

// --- curl ---

/// `(7, 75)` of the first line of `curl --version` (`curl 7.75.0 (x86_64...`).
fn parse_curl_version(text: &str) -> Option<(u32, u32)> {
    let word = text.lines().next()?.strip_prefix("curl ")?.split_whitespace().next()?;
    let mut parts = word.split('.');
    Some((parts.next()?.parse().ok()?, parts.next()?.parse().ok()?))
}

/// Fails if curl is older than 7.75.
pub fn check_curl(curl: &Path) -> Result<(), String> {
    let out = Command::new(curl).arg("--version").stdin(Stdio::null()).output().map_err(|e| format!("could not run curl: {e}"))?;
    match parse_curl_version(&String::from_utf8_lossy(&out.stdout)) {
        Some(v) if v >= CURL_MIN => Ok(()),
        Some((major, minor)) => Err(format!("curl {major}.{minor} is too old, fastgrab needs curl 7.75 or newer")),
        None => Err("could not read the version of curl, fastgrab needs curl 7.75 or newer".to_owned()),
    }
}

/// `"text"` for a curl config file.
fn curl_quote(s: &str) -> String {
    let mut out = String::from("\"");
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// The name of the part file: the file name, 8 hex digits of a hash of what identifies this
/// version of the file on the server (size, ETag, Last-Modified), and `.pearl-part`. A file that
/// changed on the server gets another part file, so an old part is never continued.
fn part_name(t: &Task) -> String {
    let id = format!("{:?}\n{:?}\n{:?}", t.size, t.etag, t.last_modified);
    let hash = Sha256::digest(id.as_bytes());
    let hex: String = hash[..4].iter().map(|b| format!("{b:02x}")).collect();
    format!("{}.{hex}.pearl-part", t.name)
}

/// The config of one transfer (options are per transfer in curl, so all of them are repeated).
fn curl_entry(t: &Task, part: &Path, resume: bool) -> Result<String, String> {
    check_task(t)?;
    let part = part.to_string_lossy();
    no_controls("path", &part)?;
    let mut s = format!("url = {}\noutput = {}\ngloboff\nfail\nlocation\nretry = 5\nspeed-limit = 1\nspeed-time = 30\n", curl_quote(&t.url), curl_quote(&part));
    s.push_str("proto = \"=http,https\"\nproto-redir = \"=http,https\"\n");
    if let Some((user, pass)) = &t.login {
        if user.contains(':') {
            return Err("curl can't take a login whose user name contains a colon".to_owned());
        }
        s.push_str(&format!("user = {}\n", curl_quote(&format!("{user}:{pass}"))));
    }
    if resume {
        s.push_str("continue-at = \"-\"\n");
    }
    s.push_str(&format!("write-out = \"{RESULT_TAG}\\t%{{exitcode}}\\t%{{response_code}}\\t%{{filename_effective}}\\t%{{errormsg}}\\n\"\n"));
    Ok(s)
}

/// `(exit code, file, message)` of a result line of `--write-out`.
fn parse_result(line: &str) -> Option<(i32, String, String)> {
    let mut parts = line.strip_prefix(RESULT_TAG)?.strip_prefix('\t')?.splitn(4, '\t');
    let code = parts.next()?.parse().ok()?;
    parts.next()?;
    let file = parts.next()?.to_owned();
    Some((code, file, parts.next().unwrap_or("").trim().to_owned()))
}

/// Whether `file` is `<name>.` + 8 lower-case hex digits + `.pearl-part` (also with `.aria2`
/// after it): a part file of an older version of the file.
fn is_part_of(file: &str, name: &str) -> bool {
    let Some(rest) = file.strip_prefix(name).and_then(|r| r.strip_prefix('.')) else { return false };
    let rest = rest.strip_suffix(".aria2").unwrap_or(rest);
    rest.strip_suffix(".pearl-part").is_some_and(|hex| hex.len() == 8 && hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')))
}

/// Moves a complete part into place (the destination is only touched by this rename), then
/// removes what is left of the file: older parts and the `.aria2` file next to the destination.
fn finish_part(t: &Task, dir: &Path, part: &Path) -> Result<(), String> {
    let dest = dir.join(&t.name);
    let len = std::fs::metadata(part).map_err(|e| format!("cannot read {}: {e}", part.display()))?.len();
    if let Some(size) = t.size
        && len != size
    {
        return Err(format!("incomplete: {len} of {size} bytes (running it again continues)"));
    }
    std::fs::rename(part, &dest).map_err(|e| format!("cannot move {} to {}: {e}", part.display(), dest.display()))?;
    let _ = std::fs::remove_file(control_of(part));
    let _ = std::fs::remove_file(control_of(&dest));
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        if is_part_of(&entry.file_name().to_string_lossy(), &t.name) {
            let _ = std::fs::remove_file(entry.path());
        }
    }
    Ok(())
}

/// Downloads the tasks into `dir` with one curl process, `threads` files at once; the result of
/// every task, in order. Each file goes to a part file that is renamed when it is complete.
pub fn run_curl(curl: &Path, dir: &Path, tasks: &[Task], threads: usize) -> Vec<Result<(), String>> {
    let dir = std::path::absolute(dir).unwrap_or_else(|_| dir.to_path_buf());
    let mut results: Vec<Option<Result<(), String>>> = tasks.iter().map(|_| None).collect();
    let mut input = String::new();
    let mut sent: Vec<(usize, PathBuf)> = Vec::new();
    for (i, t) in tasks.iter().enumerate() {
        let part = dir.join(part_name(t));
        let resume = match prepare(t, &dir, &part, false) {
            Prep::Done(r) => {
                results[i] = Some(r);
                continue;
            }
            Prep::Run { resume } => resume,
        };
        match curl_entry(t, &part, resume) {
            Ok(entry) => {
                // `next` starts the config of the next transfer
                if !input.is_empty() {
                    input.push_str("next\n");
                }
                input.push_str(&entry);
                sent.push((i, part));
            }
            Err(e) => results[i] = Some(Err(e)),
        }
    }
    if !sent.is_empty() {
        let mut command = Command::new(curl);
        command
            .args(["--parallel", "--parallel-max", &threads.to_string(), "-K", "-"])
            .stdout(Stdio::piped());
        let (stdout, code) = match run_with_input(command, &input) {
            Ok(r) => r,
            Err(e) => {
                for (i, _) in &sent {
                    results[*i] = Some(Err(format!("could not run curl: {e}")));
                }
                (Vec::new(), None)
            }
        };
        let stdout = String::from_utf8_lossy(&stdout);
        let lines: Vec<(i32, String, String)> = stdout.lines().filter_map(parse_result).collect();
        for (i, part) in &sent {
            if results[*i].is_some() {
                continue;
            }
            let t = &tasks[*i];
            let part_text = part.to_string_lossy();
            results[*i] = Some(match lines.iter().find(|(_, f, _)| *f == *part_text) {
                Some((0, _, _)) => finish_part(t, &dir, part),
                Some((c, _, msg)) => {
                    let keep = if t.ranged && part.exists() { ", the partial download is kept, running it again continues" } else { "" };
                    Err(if msg.is_empty() { format!("curl failed (exit code {c}){keep}") } else { format!("{msg} (curl exit code {c}){keep}") })
                }
                // curl was killed (Ctrl-C) before it printed the result of a finished file
                None if t.size.is_some() && std::fs::metadata(part).is_ok_and(|m| m.is_file() && Some(m.len()) == t.size) => finish_part(t, &dir, part),
                None => Err(format!("curl gave no result for it (exit code {})", code.map_or_else(|| "none".to_owned(), |c| c.to_string()))),
            });
        }
    }
    results.into_iter().map(|r| r.expect("a result")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn task(name: &str, url: &str) -> Task {
        Task { name: name.to_owned(), url: url.to_owned(), login: None, size: Some(10), ranged: true, etag: Some("\"a\"".into()), last_modified: None }
    }

    #[test]
    fn aria2_input_lines() {
        let mut t = task("a b.txt", "http://h/a%20b.txt");
        assert_eq!(aria2_entry(&t).unwrap(), "http://h/a%20b.txt\n out=a b.txt\n");
        t.login = Some(("user".into(), "p@ss word".into()));
        assert_eq!(aria2_entry(&t).unwrap(), "http://h/a%20b.txt\n out=a b.txt\n http-user=user\n http-passwd=p@ss word\n");
    }

    #[test]
    fn nothing_can_inject_lines_or_tabs() {
        let mut t = task("a.txt", "http://h/a.txt");
        t.login = Some(("user".into(), "pw\nout=/etc/x".into()));
        assert!(aria2_entry(&t).is_err() && curl_entry(&t, Path::new("/o/p"), false).is_err());
        t.login = Some(("us\ter".into(), "pw".into()));
        assert!(aria2_entry(&t).is_err());
        t.login = Some(("user".into(), "pw\r".into()));
        assert!(aria2_entry(&t).is_err());
        for (name, url) in [("a\nb", "http://h/a"), ("a\tb", "http://h/a"), ("a", "http://h/a\nhttp://x/"), ("a", "http://h/a\thttp://x/"), ("a", "http://h/a b")] {
            let t = task(name, url);
            assert!(aria2_entry(&t).is_err() && curl_entry(&t, Path::new("/o/p"), false).is_err(), "{name:?} {url:?}");
        }
        let mut t = task("a", "http://h/a");
        t.login = Some(("a:b".into(), "pw".into()));
        assert!(curl_entry(&t, Path::new("/o/p"), false).is_err());
        assert!(aria2_entry(&t).is_ok());
    }

    #[test]
    fn aria2_connection_limit_is_only_checked_above_16() {
        // no program is run for 16 or less
        assert_eq!(aria2_connections(Path::new("/nonexistent/aria2c"), 16), (16, false));
        assert_eq!(aria2_connections(Path::new("/nonexistent/aria2c"), 1), (1, false));
        // a program that can't be run says nothing: the wish stands
        assert_eq!(aria2_connections(Path::new("/nonexistent/aria2c"), 64), (64, false));
    }

    #[test]
    fn curl_config() {
        let mut t = task("a \"q\".txt", "http://h/a.txt?x=\\1");
        t.login = Some(("user".into(), "p\"w\\".into()));
        let e = curl_entry(&t, Path::new("/out/a.pearl-part"), true).unwrap();
        assert!(e.starts_with("url = \"http://h/a.txt?x=\\\\1\"\noutput = \"/out/a.pearl-part\"\ngloboff\nfail\nlocation\nretry = 5\n"), "{e}");
        assert!(e.contains("speed-limit = 1\nspeed-time = 30\n"));
        assert!(e.contains("user = \"user:p\\\"w\\\\\"\n"), "{e}");
        assert!(e.contains("continue-at = \"-\"\n") && e.ends_with("\\n\"\n"), "{e}");
        let e = curl_entry(&task("a", "http://h/a"), Path::new("/out/a.pearl-part"), false).unwrap();
        assert!(!e.contains("continue-at") && !e.contains("user ="));
    }

    #[test]
    fn part_names_follow_the_version_of_the_file() {
        let a = task("f.bin", "http://h/f.bin");
        let name = part_name(&a);
        assert!(name.starts_with("f.bin.") && name.ends_with(".pearl-part") && name.len() == "f.bin.".len() + 8 + ".pearl-part".len(), "{name}");
        assert_eq!(name, part_name(&task("f.bin", "http://other/f.bin")));
        let mut b = task("f.bin", "x");
        b.size = Some(11);
        assert_ne!(name, part_name(&b));
        let mut c = task("f.bin", "x");
        c.etag = Some("\"b\"".into());
        assert_ne!(name, part_name(&c));
        let mut d = task("f.bin", "x");
        d.last_modified = Some("Wed".into());
        assert_ne!(name, part_name(&d));
    }

    #[test]
    fn curl_output_and_version() {
        assert_eq!(parse_curl_version("curl 8.15.0 (x86_64-redhat-linux-gnu) libcurl/8.15.0\nRelease-Date"), Some((8, 15)));
        assert_eq!(parse_curl_version("curl 7.74.0 (x)"), Some((7, 74)));
        assert_eq!(parse_curl_version("nonsense"), None);
        assert!((7, 74) < CURL_MIN && (7, 75) >= CURL_MIN && (8, 0) >= CURL_MIN);
        assert_eq!(
            parse_result("pearl-result\t22\t404\t/out/a.pearl-part\tThe requested URL returned error: 404"),
            Some((22, "/out/a.pearl-part".to_owned(), "The requested URL returned error: 404".to_owned()))
        );
        assert_eq!(parse_result("pearl-result\t0\t200\t/out/a b.pearl-part\t"), Some((0, "/out/a b.pearl-part".to_owned(), String::new())));
        assert_eq!(parse_result("something else"), None);
    }

    #[test]
    fn older_parts_are_recognised_by_name() {
        assert!(is_part_of("f.bin.0123abcd.pearl-part", "f.bin"));
        assert!(is_part_of("f.bin.0123abcd.pearl-part.aria2", "f.bin"));
        assert!(is_part_of("a.b.c.ffffffff.pearl-part", "a.b.c"));
        for no in [
            "f.bin", "f.bin.aria2", "f.bin.0123ABCD.pearl-part", "f.bin.0123abc.pearl-part", "f.bin.0123abcde.pearl-part",
            "f.bin.0123abcg.pearl-part", "g.bin.0123abcd.pearl-part", "f.bin.0123abcd.pearl-part.old", "xf.bin.0123abcd.pearl-part",
            "f.bin.0123abcd.pearl-part.aria2.aria2", "f.bin..pearl-part", "f.bin.0123abcd",
        ] {
            assert!(!is_part_of(no, "f.bin"), "{no}");
        }
    }

    #[test]
    fn parts_are_prepared_for_the_downloader() {
        let dir = std::env::temp_dir().join(format!("pearl-runners-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let t = task("f.bin", "http://h/f.bin");
        let part = dir.join(part_name(&t));
        let ctl = control_of(&part);
        let old = dir.join("f.bin.00000000.pearl-part");
        let stale = dir.join("f.bin.aria2");
        let other = dir.join("g.bin.00000000.pearl-part");
        for f in [&old, &stale, &other] {
            std::fs::write(f, "x").unwrap();
        }
        std::fs::write(&part, "0123456789").unwrap();
        assert!(matches!(prepare(&t, &dir, &part, true), Prep::Done(Ok(()))));
        assert_eq!(std::fs::read(dir.join("f.bin")).unwrap(), b"0123456789");
        assert!(!part.exists() && !old.exists() && !stale.exists() && other.exists());
        std::fs::write(&part, "012").unwrap();
        std::fs::write(&ctl, "c").unwrap();
        assert!(matches!(prepare(&t, &dir, &part, true), Prep::Run { resume: true }) && part.exists() && ctl.exists());
        assert!(matches!(prepare(&t, &dir, &part, false), Prep::Run { resume: false }) && !part.exists() && !ctl.exists());
        std::fs::write(&part, "012").unwrap();
        assert!(matches!(prepare(&t, &dir, &part, false), Prep::Run { resume: true }) && part.exists());
        assert!(matches!(prepare(&t, &dir, &part, true), Prep::Run { resume: false }) && !part.exists());
        std::fs::write(&part, "0123456789").unwrap();
        std::fs::write(&ctl, "c").unwrap();
        assert!(matches!(prepare(&t, &dir, &part, false), Prep::Run { resume: false }) && !part.exists());
        std::fs::write(&ctl, "c").unwrap();
        assert!(matches!(prepare(&t, &dir, &part, true), Prep::Run { resume: false }) && !ctl.exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
