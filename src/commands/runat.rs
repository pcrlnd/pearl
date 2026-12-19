use crate::cli::{self, Arg};
use crate::{markup, reprintln, term, ui};
use chrono::{Days, LocalResult, NaiveDate, NaiveDateTime, NaiveTime, TimeDelta, TimeZone};
use std::ffi::{OsStr, OsString};
use std::io::IsTerminal;
use std::path::PathBuf;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub static SPEC: cli::Spec = cli::Spec {
    name: "runat",
    about: "run a command at a given time",
    args: &[
        Arg::new(
            "TIME",
            &[
                "[bold color(231)]HH:MM\\[:SS][/bold color(231)]: the next time it is that time, today or tomorrow.",
                "[bold color(231)]\"YYYY-MM-DD HH:MM\\[:SS]\"[/bold color(231)]: that moment. Local time.",
            ],
        ),
        Arg::new("COMMAND", &["the command and its arguments, passed on as they are."]).rest(),
    ],
    opts: &[],
    notes: &[
        "[yellow]EXAMPLES[/yellow]:",
        "  [bold cyan]pearl runat 12:00 echo hello[/bold cyan]",
        "  [bold cyan]pearl runat \"2026-12-24 18:30\" sh -c 'make | tee log'[/bold cyan]",
        "",
        "Aliases, shell functions and pipes are not commands: run them with [bold cyan]sh -c '...'[/bold cyan] ([bold cyan]cmd /c \"...\"[/bold cyan] on Windows).",
    ],
};

// ---------------------------------------------------------------- time

/// What the user typed as TIME.
#[derive(Debug, PartialEq, Clone, Copy)]
enum When {
    /// Every day at this time: the next one.
    Clock(NaiveTime),
    /// Exactly this local moment.
    At(NaiveDateTime),
}

#[derive(Debug, PartialEq)]
enum TimeError {
    Past,
    /// The local time does not exist (cannot be resolved at all).
    Missing,
}

/// The time zone: conversion between unix seconds and local calendar time.
trait Zone {
    fn local(&self, unix: i64) -> NaiveDateTime;
    fn resolve(&self, local: NaiveDateTime) -> LocalResult<i64>;
}

/// The system's local time zone.
struct Here;

impl Zone for Here {
    fn local(&self, unix: i64) -> NaiveDateTime {
        match chrono::Local.timestamp_opt(unix, 0) {
            LocalResult::Single(d) | LocalResult::Ambiguous(d, _) => d.naive_local(),
            LocalResult::None => chrono::DateTime::from_timestamp(unix, 0)
                .map_or(NaiveDateTime::MIN, |d| d.naive_utc()),
        }
    }
    fn resolve(&self, local: NaiveDateTime) -> LocalResult<i64> {
        chrono::Local.from_local_datetime(&local).map(|d| d.timestamp())
    }
}

fn digits(s: &str, len: std::ops::RangeInclusive<usize>) -> Option<u32> {
    if len.contains(&s.len()) && s.bytes().all(|b| b.is_ascii_digit()) {
        s.parse().ok()
    } else {
        None
    }
}

fn parse_clock(s: &str) -> Option<NaiveTime> {
    let parts: Vec<&str> = s.split(':').collect();
    if !(2..=3).contains(&parts.len()) {
        return None;
    }
    let h = digits(parts[0], 1..=2)?;
    let m = digits(parts[1], 2..=2)?;
    let sec = match parts.get(2) {
        Some(p) => digits(p, 2..=2)?,
        None => 0,
    };
    NaiveTime::from_hms_opt(h, m, sec)
}

fn parse_date(s: &str) -> Option<NaiveDate> {
    let parts: Vec<&str> = s.split('-').collect();
    if parts.len() != 3 {
        return None;
    }
    NaiveDate::from_ymd_opt(
        digits(parts[0], 4..=4)? as i32,
        digits(parts[1], 2..=2)?,
        digits(parts[2], 2..=2)?,
    )
}

fn parse_when(s: &str) -> Option<When> {
    match s.split_once([' ', 'T']) {
        Some((date, time)) => Some(When::At(parse_date(date)?.and_time(parse_clock(time)?))),
        None => parse_clock(s).map(When::Clock),
    }
}

/// The unix time of a local time: the first one if ambiguous, the first valid
/// one after it if it does not exist (daylight saving gap).
fn pick(zone: &dyn Zone, local: NaiveDateTime) -> Option<i64> {
    match zone.resolve(local) {
        LocalResult::Single(t) => return Some(t),
        LocalResult::Ambiguous(a, b) => return Some(a.min(b)),
        LocalResult::None => {}
    }
    (1..=26 * 3600).find_map(|i| match zone.resolve(local.checked_add_signed(TimeDelta::seconds(i))?) {
        LocalResult::Single(t) => Some(t),
        LocalResult::Ambiguous(a, b) => Some(a.min(b)),
        LocalResult::None => None,
    })
}

/// The unix time to run at, given the current unix time.
fn target(zone: &dyn Zone, now: i64, when: When) -> Result<i64, TimeError> {
    match when {
        When::At(local) => {
            let t = pick(zone, local).ok_or(TimeError::Missing)?;
            if t < now { Err(TimeError::Past) } else { Ok(t) }
        }
        When::Clock(time) => {
            let today = zone.local(now).date();
            // calendar days, so a daylight saving change comes out right
            for day in 0..3 {
                let Some(date) = today.checked_add_days(Days::new(day)) else { break };
                if let Some(t) = pick(zone, date.and_time(time)) {
                    if t >= now {
                        return Ok(t);
                    }
                }
            }
            Err(TimeError::Missing)
        }
    }
}

/// `in 1:02:03`, `in 0:59`.
fn countdown_text(secs: u64) -> String {
    let (h, m, s) = (secs / 3600, secs / 60 % 60, secs % 60);
    if h > 0 { format!("in {h}:{m:02}:{s:02}") } else { format!("in {m}:{s:02}") }
}

fn format_local(zone: &dyn Zone, unix: i64) -> String {
    zone.local(unix).format("%Y-%m-%d %H:%M:%S").to_string()
}

// ---------------------------------------------------------------- command lookup

#[cfg(windows)]
const BUILTINS: &[&str] = &[
    "echo", "dir", "copy", "del", "erase", "start", "type", "cd", "chdir", "md", "mkdir", "rd", "rmdir",
    "ren", "rename", "move", "set", "ver", "vol", "cls", "mklink", "pushd", "popd", "title", "date",
    "time", "path", "assoc", "ftype", "pause",
];

#[cfg(windows)]
fn is_builtin(cmd: &OsStr) -> bool {
    cmd.to_str().is_some_and(|c| BUILTINS.iter().any(|b| b.eq_ignore_ascii_case(c)))
}

#[cfg(not(windows))]
fn is_builtin(_cmd: &OsStr) -> bool {
    false
}

#[cfg(unix)]
fn runnable(p: &std::path::Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    p.metadata().is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

#[cfg(windows)]
fn runnable(p: &std::path::Path) -> bool {
    p.is_file()
}

/// The files to try for `base` given a PATHEXT value: the name as it is if it already ends in
/// one of the extensions (ignoring case), otherwise only the name with each extension (a file
/// without an extension, like npm's shell script, is not runnable on Windows).
#[cfg_attr(not(windows), allow(dead_code))]
fn with_pathext(base: &std::path::Path, pathext: &str) -> Vec<PathBuf> {
    let exts: Vec<&str> = pathext.split(';').filter(|e| !e.is_empty()).collect();
    let name = base.as_os_str().to_string_lossy().to_lowercase();
    if exts.iter().any(|e| name.ends_with(&e.to_lowercase())) {
        return vec![base.to_path_buf()];
    }
    exts.iter()
        .map(|e| {
            let mut s = base.as_os_str().to_os_string();
            s.push(e);
            PathBuf::from(s)
        })
        .collect()
}

/// The candidates for `base` (with the PATHEXT extensions on Windows).
fn candidates(base: PathBuf) -> Vec<PathBuf> {
    #[cfg(windows)]
    {
        let pathext = std::env::var("PATHEXT").unwrap_or_else(|_| ".COM;.EXE;.BAT;.CMD".to_string());
        with_pathext(&base, &pathext)
    }
    #[cfg(not(windows))]
    vec![base]
}

/// Finds the program the way a shell would: a path is used as it is, a bare
/// name is looked up on PATH.
fn find_command(cmd: &OsStr) -> Option<PathBuf> {
    if cmd.is_empty() {
        return None;
    }
    let has_sep = cmd
        .to_string_lossy()
        .contains(|c| c == '/' || (cfg!(windows) && c == '\\'));
    if has_sep {
        return candidates(PathBuf::from(cmd)).into_iter().find(|p| runnable(p));
    }
    let mut dirs: Vec<PathBuf> = Vec::new();
    if cfg!(windows) {
        dirs.push(PathBuf::from("."));
    }
    if let Some(path) = std::env::var_os("PATH") {
        dirs.extend(std::env::split_paths(&path));
    }
    dirs.into_iter()
        .flat_map(|d| candidates(d.join(cmd)))
        .find(|p| runnable(p))
}

// ---------------------------------------------------------------- running

/// Shell-like text of the command for the first line.
fn display_command(cmd: &[OsString]) -> String {
    let quote = |s: &OsString| {
        let t = s.to_string_lossy();
        let plain = !t.is_empty()
            && t.chars().all(|c| c.is_alphanumeric() || "_-+=.,:/@%^".contains(c));
        if plain { t.into_owned() } else { format!("'{}'", t.replace('\'', "'\\''")) }
    };
    cmd.iter().map(quote).collect::<Vec<_>>().join(" ")
}

fn now_ms() -> i128 {
    match SystemTime::now().duration_since(UNIX_EPOCH) {
        Ok(d) => d.as_millis() as i128,
        Err(e) => -(e.duration().as_millis() as i128),
    }
}

/// Waits until the wall clock reaches `unix`, in steps of at most a second so
/// it is on time after a suspend or a clock change.
fn wait_until(unix: i64) {
    let tty = std::io::stderr().is_terminal();
    let goal = i128::from(unix) * 1000;
    let mut last_len: usize = 0;
    let mut last_text = String::new();
    loop {
        let remaining = goal - now_ms();
        if remaining <= 0 {
            break;
        }
        if tty {
            let text = countdown_text(((remaining + 999) / 1000) as u64);
            if text != last_text {
                let width = term::console_width().saturating_sub(1).max(1);
                let shown: String = text.chars().take(width).collect();
                let pad = " ".repeat(last_len.saturating_sub(shown.chars().count()));
                markup::err_text(&format!("\r{shown}{pad}"));
                last_len = shown.chars().count();
                last_text = text;
            }
        }
        std::thread::sleep(Duration::from_millis(remaining.min(1000) as u64));
    }
    if tty && last_len > 0 {
        markup::err_text(&format!("\r{}\r", " ".repeat(last_len)));
    }
}

#[cfg(unix)]
fn launch(cmd: &[OsString], _builtin: bool) -> i32 {
    use std::os::unix::process::CommandExt;
    let err = std::process::Command::new(&cmd[0]).args(&cmd[1..]).exec();
    let code = if err.kind() == std::io::ErrorKind::NotFound { 127 } else { 126 };
    ui::error(&format!(
        "cannot run [bold yellow]{}[/bold yellow]: {}",
        markup::escape(&cmd[0].to_string_lossy()),
        markup::escape(&err.to_string())
    ));
    code
}

#[cfg(windows)]
fn launch(cmd: &[OsString], builtin: bool) -> i32 {
    let mut c = if builtin {
        let mut c = std::process::Command::new("cmd");
        c.arg("/C").args(cmd);
        c
    } else {
        let exe = find_command(&cmd[0]).unwrap_or_else(|| PathBuf::from(&cmd[0]));
        let mut c = std::process::Command::new(exe);
        c.args(&cmd[1..]);
        c
    };
    match c.status() {
        Ok(s) => s.code().unwrap_or(1),
        Err(e) => {
            let code = if e.kind() == std::io::ErrorKind::NotFound { 127 } else { 126 };
            ui::error(&format!(
                "cannot run [bold yellow]{}[/bold yellow]: {}",
                markup::escape(&cmd[0].to_string_lossy()),
                markup::escape(&e.to_string())
            ));
            code
        }
    }
}

#[cfg(not(any(unix, windows)))]
fn launch(_cmd: &[OsString], _builtin: bool) -> i32 {
    ui::error("runat is not supported on this platform");
    1
}

pub fn run(m: &cli::Matches) -> i32 {
    let pos = m.positionals();
    let time_arg = pos[0].to_string_lossy().into_owned();
    let cmd = &pos[1..];
    let Some(when) = pos[0].to_str().and_then(parse_when) else {
        cli::usage_error(
            &SPEC,
            &format!(
                "argument TIME: invalid time '{}' (use HH:MM, HH:MM:SS, 'YYYY-MM-DD HH:MM' or 'YYYY-MM-DD HH:MM:SS')",
                markup::escape(&time_arg)
            ),
        );
    };
    let zone = Here;
    let now = now_ms().div_euclid(1000) as i64;
    let at = match target(&zone, now, when) {
        Ok(t) => t,
        Err(TimeError::Past) => {
            ui::error(&format!("[bold yellow]{}[/bold yellow] is in the past", markup::escape(&time_arg)));
            return 1;
        }
        Err(TimeError::Missing) => {
            ui::error(&format!(
                "[bold yellow]{}[/bold yellow] does not exist in the local time zone",
                markup::escape(&time_arg)
            ));
            return 1;
        }
    };
    let builtin = is_builtin(&cmd[0]);
    if !builtin && find_command(&cmd[0]).is_none() {
        ui::error(&format!(
            "command [bold yellow]{}[/bold yellow] was not found",
            markup::escape(&cmd[0].to_string_lossy())
        ));
        let shell = if cfg!(windows) { "cmd /c \"...\"" } else { "sh -c '...'" };
        reprintln!(
            "shell aliases, functions and pipes are not commands, run them with [bold cyan]{}[/bold cyan]",
            markup::escape(shell)
        );
        return 127;
    }
    reprintln!(
        "running at [bold cyan]{}[/bold cyan]: {}",
        format_local(&zone, at),
        markup::escape(&display_command(cmd))
    );
    wait_until(at);
    launch(cmd, builtin)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hms(h: u32, m: u32, s: u32) -> NaiveTime {
        NaiveTime::from_hms_opt(h, m, s).unwrap()
    }
    fn dt(y: i32, mo: u32, d: u32, h: u32, mi: u32, s: u32) -> NaiveDateTime {
        NaiveDate::from_ymd_opt(y, mo, d).unwrap().and_time(hms(h, mi, s))
    }
    fn unix(n: NaiveDateTime, offset: i64) -> i64 {
        n.and_utc().timestamp() - offset
    }

    /// UTC+1 until `switch` (unix), then UTC+2 (spring forward) or back.
    struct Fixed {
        before: i64,
        after: i64,
        switch: i64,
    }
    impl Fixed {
        fn offset_at(&self, t: i64) -> i64 {
            if t < self.switch { self.before } else { self.after }
        }
    }
    impl Zone for Fixed {
        fn local(&self, t: i64) -> NaiveDateTime {
            chrono::DateTime::from_timestamp(t + self.offset_at(t), 0).unwrap().naive_utc()
        }
        fn resolve(&self, n: NaiveDateTime) -> LocalResult<i64> {
            let mut found: Vec<i64> = [self.before, self.after]
                .iter()
                .map(|off| (unix(n, *off), *off))
                .filter(|(t, off)| self.offset_at(*t) == *off)
                .map(|(t, _)| t)
                .collect();
            found.sort();
            found.dedup();
            match found[..] {
                [] => LocalResult::None,
                [a] => LocalResult::Single(a),
                [a, b] => LocalResult::Ambiguous(a, b),
                _ => unreachable!(),
            }
        }
    }
    fn utc() -> Fixed {
        Fixed { before: 0, after: 0, switch: 0 }
    }

    #[test]
    fn parses_times() {
        assert_eq!(parse_when("12:00"), Some(When::Clock(hms(12, 0, 0))));
        assert_eq!(parse_when("9:05"), Some(When::Clock(hms(9, 5, 0))));
        assert_eq!(parse_when("23:59:58"), Some(When::Clock(hms(23, 59, 58))));
        assert_eq!(parse_when("2026-12-24 18:30"), Some(When::At(dt(2026, 12, 24, 18, 30, 0))));
        assert_eq!(parse_when("2026-12-24T18:30:15"), Some(When::At(dt(2026, 12, 24, 18, 30, 15))));
    }

    #[test]
    fn rejects_bad_times() {
        for bad in [
            "", "12", "12:0", "24:00", "12:60", "12:00:60", "1:2:3", "ab:cd", "12:00:", ":30", "-1:00",
            "+1:00", "123:00", "12:00:00:00", "2026-13-01 10:00", "2026-02-30 10:00", "26-12-24 10:00",
            "2026-12-24", "2026-12-24 ", "2026-12-24 25:00", "tomorrow 12:00", "now", "12:00 2026-12-24",
        ] {
            assert_eq!(parse_when(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn later_today_passed_and_equal() {
        let z = utc();
        let now = unix(dt(2026, 12, 19, 10, 0, 0), 0);
        let t = |h, m| When::Clock(hms(h, m, 0));
        assert_eq!(target(&z, now, t(12, 0)), Ok(unix(dt(2026, 12, 19, 12, 0, 0), 0)));
        assert_eq!(target(&z, now, t(9, 0)), Ok(unix(dt(2026, 12, 20, 9, 0, 0), 0)));
        assert_eq!(target(&z, now, t(10, 0)), Ok(now));
    }

    #[test]
    fn month_and_year_end() {
        let z = utc();
        let now = unix(dt(2026, 12, 31, 23, 0, 0), 0);
        assert_eq!(target(&z, now, When::Clock(hms(12, 0, 0))), Ok(unix(dt(2027, 1, 1, 12, 0, 0), 0)));
        let now = unix(dt(2026, 2, 28, 23, 0, 0), 0);
        assert_eq!(target(&z, now, When::Clock(hms(1, 0, 0))), Ok(unix(dt(2026, 3, 1, 1, 0, 0), 0)));
    }

    #[test]
    fn dates() {
        let z = utc();
        let now = unix(dt(2026, 12, 19, 10, 0, 0), 0);
        let at = |n| When::At(n);
        assert_eq!(target(&z, now, at(dt(2027, 1, 2, 3, 4, 5))), Ok(unix(dt(2027, 1, 2, 3, 4, 5), 0)));
        assert_eq!(target(&z, now, at(dt(2026, 12, 19, 9, 59, 59))), Err(TimeError::Past));
        assert_eq!(target(&z, now, at(dt(2026, 12, 19, 10, 0, 0))), Ok(now));
    }

    #[test]
    fn dst_gap_moves_to_the_first_valid_time() {
        // 2027-03-28: 01:00 UTC local 02:00 jumps to 03:00 (UTC+1 -> UTC+2)
        let switch = unix(dt(2027, 3, 28, 1, 0, 0), 0);
        let z = Fixed { before: 3600, after: 7200, switch };
        let now = unix(dt(2027, 3, 27, 12, 0, 0), 3600);
        let got = target(&z, now, When::Clock(hms(2, 30, 0)));
        // 02:30 on the 28th does not exist; 03:00 local = 01:00 UTC
        assert_eq!(got, Ok(switch));
        assert_eq!(z.local(got.unwrap()), dt(2027, 3, 28, 3, 0, 0));
        // an exact date goes the same way
        assert_eq!(target(&z, now, When::At(dt(2027, 3, 28, 2, 59, 59))), Ok(switch));
    }

    #[test]
    fn dst_overlap_takes_the_first() {
        // 2027-10-31: 01:00 UTC local 03:00 (UTC+2) goes back to 02:00 (UTC+1)
        let switch = unix(dt(2027, 10, 31, 1, 0, 0), 0);
        let z = Fixed { before: 7200, after: 3600, switch };
        let now = unix(dt(2027, 10, 30, 12, 0, 0), 7200);
        let got = target(&z, now, When::Clock(hms(2, 30, 0))).unwrap();
        assert_eq!(got, unix(dt(2027, 10, 31, 2, 30, 0), 7200));
        assert!(got < switch);
    }

    #[test]
    fn tomorrow_is_a_calendar_day_across_dst() {
        // the day of the change is 23 hours long: tomorrow 12:00 is 12:00 local, not +24 h
        let switch = unix(dt(2027, 3, 28, 1, 0, 0), 0);
        let z = Fixed { before: 3600, after: 7200, switch };
        let now = unix(dt(2027, 3, 27, 13, 0, 0), 3600);
        let got = target(&z, now, When::Clock(hms(12, 0, 0))).unwrap();
        assert_eq!(z.local(got), dt(2027, 3, 28, 12, 0, 0));
        assert_eq!(got - now, 22 * 3600); // 23 wall hours, one skipped
    }

    #[test]
    fn countdown() {
        assert_eq!(countdown_text(3723), "in 1:02:03");
        assert_eq!(countdown_text(59), "in 0:59");
        assert_eq!(countdown_text(0), "in 0:00");
        assert_eq!(countdown_text(600), "in 10:00");
        assert_eq!(countdown_text(90000), "in 25:00:00");
    }

    #[test]
    fn command_display() {
        let v = |a: &[&str]| a.iter().map(OsString::from).collect::<Vec<_>>();
        assert_eq!(display_command(&v(&["echo", "a b", "", "it's", "x=*"])), "echo 'a b' '' 'it'\\''s' 'x=*'");
    }

    #[test]
    fn pathext_candidates() {
        let p = |v: &[&str]| v.iter().map(PathBuf::from).collect::<Vec<_>>();
        let ext = ".COM;.EXE;.BAT;.CMD";
        assert_eq!(with_pathext(std::path::Path::new("npm"), ext), p(&["npm.COM", "npm.EXE", "npm.BAT", "npm.CMD"]));
        assert_eq!(with_pathext(std::path::Path::new("npm.cmd"), ext), p(&["npm.cmd"]));
        assert_eq!(with_pathext(std::path::Path::new("C:\\x\\a.EXE"), ext), p(&["C:\\x\\a.EXE"]));
        assert_eq!(with_pathext(std::path::Path::new("a.py"), ".EXE;"), p(&["a.py.EXE"]));
        assert!(with_pathext(std::path::Path::new("a"), "").is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn finds_commands() {
        assert!(find_command(OsStr::new("sh")).is_some());
        assert!(find_command(OsStr::new("/bin/sh")).is_some());
        assert!(find_command(OsStr::new("/etc/passwd")).is_none());
        assert!(find_command(OsStr::new("/nonexistent/x")).is_none());
        assert!(find_command(OsStr::new("definitely-not-a-command-xyz")).is_none());
        assert!(find_command(OsStr::new("")).is_none());
    }
}
