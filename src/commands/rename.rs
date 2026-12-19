use crate::markup::escape;
use crate::{cli, rprintln, ui};
use std::collections::HashSet;
use std::path::{Path, PathBuf};

pub static SPEC: cli::Spec = cli::Spec {
    name: "rename",
    about: "replace text in file names",
    args: &[
        cli::Arg::new("FROM", &["the text to replace, case-sensitive"]).text(),
        cli::Arg::new("TO", &["the new text, empty removes FROM"]).text(),
        cli::Arg::new("FILE", &["file(s) or folder(s) to rename"]).multiple(),
    ],
    opts: &[
        cli::Opt::flag("-a", "--all", &["replace every match,", "not only the first one"]).no_config(),
        cli::Opt::flag("-n", "--dry-run", &["only show what would be renamed"]).no_config(),
    ],
    notes: &[
        "[yellow]EXAMPLES[/yellow]:",
        "  [bold cyan]pearl rename from to *mkv[/bold cyan]",
        "  [bold cyan]pearl rename -a -- -old _new *mkv[/bold cyan]",
        "",
        "Only the last part of the path changes, never the folder. Nothing is renamed if any file has a problem. Text starting with [green]-[/green] goes after [green]--[/green].",
    ],
};

/// The result of replacing in one name: the new name and the replaced parts
/// (byte ranges) in the old and the new name.
#[derive(Debug, PartialEq)]
struct Replaced {
    new: String,
    old_spans: Vec<(usize, usize)>,
    new_spans: Vec<(usize, usize)>,
}

/// Replaces the first (or every) `from` in `name`; `None` if there is no match.
fn replace(name: &str, from: &str, to: &str, all: bool) -> Option<Replaced> {
    let mut r = Replaced { new: String::new(), old_spans: vec![], new_spans: vec![] };
    let mut last = 0;
    for (at, m) in name.match_indices(from) {
        r.new.push_str(&name[last..at]);
        r.old_spans.push((at, at + m.len()));
        r.new_spans.push((r.new.len(), r.new.len() + to.len()));
        r.new.push_str(to);
        last = at + m.len();
        if !all {
            break;
        }
    }
    if r.old_spans.is_empty() {
        return None;
    }
    r.new.push_str(&name[last..]);
    Some(r)
}

/// Why `name` can't be the new name of a file, if it can't.
fn name_problem(name: &str, windows: bool) -> Option<String> {
    if name.is_empty() {
        return Some("the new name would be empty".to_string());
    }
    if name == "." || name == ".." {
        return Some(format!("the new name would be \"{name}\""));
    }
    let bad = |c: char| c == '/' || (windows && (c == '\\' || c.is_control() || "<>:\"|?*".contains(c)));
    name.chars().find(|&c| bad(c)).map(|c| {
        if c == '/' || c == '\\' {
            format!("the new name \"{}\" has a path separator", escape(name))
        } else {
            format!("the new name \"{}\" has a character that Windows doesn't allow", escape(name))
        }
    })
}

/// A file to rename.
struct Item {
    /// The path as given.
    old: PathBuf,
    /// The path with the new name.
    target: PathBuf,
    /// The path as given up to the last component, as text.
    prefix: String,
    name: String,
    new: String,
    old_spans: Vec<(usize, usize)>,
    new_spans: Vec<(usize, usize)>,
    /// Absolute path of the file / of the target, to compare paths given in different ways.
    full: PathBuf,
    target_full: PathBuf,
}

/// `s` with the byte ranges in `color`; `prefix` is not highlighted.
fn highlight(prefix: &str, s: &str, spans: &[(usize, usize)], color: &str) -> String {
    let mut out = escape(prefix);
    let mut last = 0;
    for &(a, b) in spans.iter().filter(|(a, b)| a != b) {
        out.push_str(&escape(&s[last..a]));
        out.push_str(&format!("[{color}]{}[/{color}]", escape(&s[a..b])));
        last = b;
    }
    out.push_str(&escape(&s[last..]));
    out
}

fn line(it: &Item) -> String {
    format!(
        "{} -> {}",
        highlight(&it.prefix, &it.name, &it.old_spans, "magenta"),
        highlight(&it.prefix, &it.new, &it.new_spans, "cyan")
    )
}

fn exists(p: &Path) -> bool {
    std::fs::symlink_metadata(p).is_ok()
}

/// Whether two existing paths in the same folder are the same file (a change of case on a case-insensitive file system).
fn same_file(a: &Path, b: &Path) -> bool {
    let (Some(x), Some(y)) = (a.file_name(), b.file_name()) else {
        return false;
    };
    if x.to_string_lossy().to_lowercase() != y.to_string_lossy().to_lowercase() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        match (std::fs::symlink_metadata(a), std::fs::symlink_metadata(b)) {
            (Ok(m), Ok(n)) => m.dev() == n.dev() && m.ino() == n.ino(),
            _ => false,
        }
    }
    #[cfg(not(unix))]
    {
        exists(a) && exists(b)
    }
}

/// Problems of the whole plan: two files with the same new name, and a target
/// that exists and isn't renamed away (or the file itself in another case).
fn check_targets(items: &[Item], exists: impl Fn(&Path) -> bool, same_file: impl Fn(&Path, &Path) -> bool) -> Vec<(usize, String)> {
    let mut problems = Vec::new();
    for (i, it) in items.iter().enumerate() {
        let shown = escape(&it.new);
        if let Some(o) = items[..i].iter().find(|o| o.target_full == it.target_full) {
            problems.push((i, format!("the new name \"{shown}\" is also the new name of {}", escape(&o.old.to_string_lossy()))));
        } else if exists(&it.target) && !same_file(&it.old, &it.target) && !items.iter().any(|o| o.full == it.target_full) {
            problems.push((i, format!("\"{shown}\" exists already")));
        }
    }
    problems
}

/// Indexes of the items, deeper paths first.
fn order(items: &[Item]) -> Vec<usize> {
    let mut v: Vec<usize> = (0..items.len()).collect();
    v.sort_by_key(|&i| std::cmp::Reverse(items[i].full.components().count()));
    v
}

/// Runs `step` for every item: deeper paths before their folders, and an item
/// waits while its new name is the current name of an item not done yet.
/// Returns how many are done and the problems.
fn execute(items: &[Item], mut step: impl FnMut(&Item) -> Result<(), String>) -> (usize, Vec<(usize, String)>) {
    let mut pending = order(items);
    let mut done = 0;
    let mut problems = Vec::new();
    while !pending.is_empty() {
        let blocked = |i: usize| {
            pending.iter().any(|&j| {
                j != i && (items[j].full == items[i].target_full || items[j].full.starts_with(&items[i].full))
            })
        };
        let Some(k) = pending.iter().position(|&i| !blocked(i)) else {
            for &i in &pending {
                problems.push((i, "waits for a file that waits for it".to_string()));
            }
            break;
        };
        let i = pending.remove(k);
        match step(&items[i]) {
            Ok(()) => done += 1,
            Err(e) => problems.push((i, e)),
        }
    }
    (done, problems)
}

/// The absolute path and the name of an existing file, or what is wrong with it.
fn inspect(path: &Path) -> Result<(PathBuf, String), String> {
    if !exists(path) {
        return Err("no such file".to_string());
    }
    let Some(name) = path.file_name() else {
        return Err("has no name that could be changed".to_string());
    };
    let Some(name) = name.to_str() else {
        return Err("the name is not valid UTF-8".to_string());
    };
    let dir = path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
    let dir = std::fs::canonicalize(dir).map_err(|e| format!("can't resolve the folder: {e}"))?;
    Ok((dir.join(name), name.to_string()))
}

fn report(path: &Path, msg: &str) {
    ui::error(&format!("{}: {}", escape(&path.to_string_lossy()), msg));
}

pub fn run(m: &cli::Matches) -> i32 {
    let p = m.positionals();
    let text = |i: usize, name: &str| match p[i].to_str() {
        Some(s) => s.to_string(),
        None => cli::usage_error(m.spec(), &format!("argument {name}: not valid UTF-8")),
    };
    let (from, to) = (text(0, "FROM"), text(1, "TO"));
    if from.is_empty() {
        cli::usage_error(m.spec(), "argument FROM: can't be empty");
    }
    let (all, dry) = (m.flag("--all"), m.flag("--dry-run"));

    let mut failed = false;
    let mut items: Vec<Item> = Vec::new();
    let mut seen: HashSet<PathBuf> = HashSet::new();
    let mut unmatched = 0;
    for path in m.paths().into_iter().skip(2) {
        let (full, name) = match inspect(&path) {
            Ok(x) => x,
            Err(e) => {
                report(&path, &e);
                failed = true;
                continue;
            }
        };
        if !seen.insert(full.clone()) {
            continue;
        }
        let Some(r) = replace(&name, &from, &to, all).filter(|r| r.new != name) else {
            unmatched += 1;
            continue;
        };
        if let Some(why) = name_problem(&r.new, cfg!(windows)) {
            report(&path, &why);
            failed = true;
            continue;
        }
        let shown = path.to_string_lossy();
        let trimmed = shown.trim_end_matches(|c| c == '/' || (cfg!(windows) && c == '\\'));
        items.push(Item {
            target: path.with_file_name(&r.new),
            prefix: trimmed.strip_suffix(name.as_str()).unwrap_or("").to_string(),
            target_full: full.with_file_name(&r.new),
            old: path,
            name,
            new: r.new,
            old_spans: r.old_spans,
            new_spans: r.new_spans,
            full,
        });
    }
    for (i, why) in check_targets(&items, exists, same_file) {
        report(&items[i].old, &why);
        failed = true;
    }
    if failed {
        ui::error("nothing was renamed");
        return 1;
    }
    if items.is_empty() {
        rprintln!("nothing to rename");
        return 0;
    }

    let (done, problems) = if dry {
        for i in order(&items) {
            rprintln!("{}", line(&items[i]));
        }
        (items.len(), vec![])
    } else {
        execute(&items, |it| {
            // look again right before: never overwrite
            if exists(&it.target) && !same_file(&it.old, &it.target) {
                return Err(format!("\"{}\" exists already", escape(&it.new)));
            }
            std::fs::rename(&it.old, &it.target).map_err(|e| escape(&e.to_string()))?;
            rprintln!("{}", line(it));
            Ok(())
        })
    };
    for (i, why) in &problems {
        report(&items[*i].old, why);
    }
    let mut summary = format!("{done} {}", if dry { "would be renamed" } else { "renamed" });
    if unmatched > 0 {
        summary.push_str(&format!(", {unmatched} without a match"));
    }
    rprintln!("{summary}");
    i32::from(!problems.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::collections::HashSet;

    fn rep(name: &str, from: &str, to: &str, all: bool) -> Option<String> {
        replace(name, from, to, all).map(|r| r.new)
    }

    #[test]
    fn replaces_first_or_all() {
        assert_eq!(rep("a.from.from.mkv", "from", "to", false).unwrap(), "a.to.from.mkv");
        assert_eq!(rep("a.from.from.mkv", "from", "to", true).unwrap(), "a.to.to.mkv");
        assert_eq!(rep("aaaa", "aa", "b", true).unwrap(), "bb");
        assert_eq!(rep("A.mkv", "a", "b", true), None);
        assert_eq!(rep("[Group] é😀 x.mkv", "[Group] ", "", false).unwrap(), "é😀 x.mkv");
        assert_eq!(rep("a.mkv", "mkv", "", false).unwrap(), "a.");
    }

    #[test]
    fn spans() {
        let r = replace("xabxab", "ab", "Z", true).unwrap();
        assert_eq!(r.old_spans, [(1, 3), (4, 6)]);
        assert_eq!(r.new_spans, [(1, 2), (3, 4)]);
        assert_eq!(r.new, "xZxZ");
        assert_eq!(highlight("d/", &r.new, &r.new_spans, "cyan"), "d/x[cyan]Z[/cyan]x[cyan]Z[/cyan]");
        assert_eq!(highlight("", "a[b", &[(1, 2)], "cyan"), "a[cyan]\\[[/cyan]b");
        assert_eq!(highlight("", "ab", &[(1, 1)], "cyan"), "ab");
    }

    #[test]
    fn bad_names() {
        assert!(name_problem("", false).is_some());
        assert!(name_problem(".", false).is_some());
        assert!(name_problem("..", false).is_some());
        assert!(name_problem("a/b", false).is_some());
        assert!(name_problem("a\\b", false).is_none());
        assert!(name_problem("a\\b", true).is_some());
        assert!(name_problem("a:b", false).is_none());
        assert!(name_problem("a:b", true).is_some());
        assert!(name_problem("a b é😀 [x].mkv", true).is_none());
    }

    fn item(old: &str, new: &str) -> Item {
        let old = PathBuf::from(old);
        let name = old.file_name().unwrap().to_str().unwrap().to_string();
        Item {
            target: old.with_file_name(new),
            prefix: String::new(),
            new: new.to_string(),
            old_spans: vec![],
            new_spans: vec![],
            full: Path::new("/r").join(&old),
            target_full: Path::new("/r").join(old.with_file_name(new)),
            old,
            name,
        }
    }

    #[test]
    fn plan_problems() {
        let items = [item("a", "x"), item("b", "x"), item("c", "d"), item("d", "e"), item("f", "g")];
        let present: HashSet<PathBuf> = ["a", "b", "c", "d", "g"].iter().map(PathBuf::from).collect();
        let p = check_targets(&items, |p| present.contains(p), |_, _| false);
        // b: same new name as a; f: g exists; c -> d is fine (d is renamed away)
        assert_eq!(p.iter().map(|(i, _)| *i).collect::<Vec<_>>(), [1, 4]);
        // the same file in another case is fine
        let p = check_targets(&items[4..], |p| present.contains(p), |_, _| true);
        assert!(p.is_empty());
    }

    #[test]
    fn order_and_waiting() {
        // a -> aa, aa -> aaa: aa goes first
        let items = [item("a", "aa"), item("aa", "aaa")];
        let log = RefCell::new(Vec::new());
        let (done, problems) = execute(&items, |it| {
            log.borrow_mut().push(it.name.clone());
            Ok(())
        });
        assert_eq!((done, problems.len()), (2, 0));
        assert_eq!(*log.borrow(), ["aa", "a"]);
        // a folder after what is in it
        let items = [item("d", "e"), item("d/f", "d/g")];
        let log = RefCell::new(Vec::new());
        execute(&items, |it| {
            log.borrow_mut().push(it.name.clone());
            Ok(())
        });
        assert_eq!(*log.borrow(), ["f", "d"]);
        // a swap can't go on; a failing step doesn't stop the others
        let items = [item("a", "b"), item("b", "a")];
        let (done, problems) = execute(&items, |_| Ok(()));
        assert_eq!((done, problems.len()), (0, 2));
        let items = [item("a", "x"), item("b", "y")];
        let (done, problems) = execute(&items, |it| if it.name == "a" { Err("no".into()) } else { Ok(()) });
        assert_eq!((done, problems.len()), (1, 1));
    }
}
