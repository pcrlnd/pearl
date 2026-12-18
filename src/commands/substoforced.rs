use crate::{cli, markup, pgs, rprintln, srt, ui, util};
use std::path::Path;

pub static SPEC: cli::Spec = cli::Spec {
    name: "substoforced",
    about: "make forced subtitles from full SRTs",
    args: &[cli::Arg::new("INPUT", &["input srt file(s)"]).multiple()],
    opts: &[
        cli::Opt::val(
            "-r",
            "--reference",
            "FORCED",
            &[
                "forced subtitle(s) to match, repeatable: keep the cues that overlap one of their cues",
                "formats: [bold color(231)].srt[/bold color(231)], [bold color(231)].sup[/bold color(231)] (PGS)",
            ],
        )
        .repeat()
        .no_config(),
        cli::Opt::val(
            "-f",
            "--folder",
            "DIR",
            &[
                "folder of the SubsMask2Img images, their names are the hardsub timecodes",
                "([bold color(231)]H_MM_SS_mmm__H_MM_SS_mmm[/bold color(231)])",
                "remove the junk from it by hand first",
            ],
        )
        .no_config(),
        cli::Opt::val(
            "-k",
            "--keep",
            "RULES",
            &[
                "comma separated heuristic rules, keep the cues that are:",
                "[bold color(231)]upper[/bold color(231)]: uppercase, [bold color(231)]music[/bold color(231)]: music (♪, #, *), [bold color(231)]italic[/bold color(231)]: italic, [bold color(231)]top[/bold color(231)]: with the {\\an8} tag",
                "[bold color(231)]none[/bold color(231)]: no rules (can't be combined)",
                "a value from the config applies in every mode",
            ],
        )
        .default_help(
            "[bold color(231)]upper,music,italic,top[/bold color(231)], [bold color(231)]none[/bold color(231)] with [green]-r[/green] or [green]-f[/green]",
        ),
        cli::Opt::val(
            "-mo",
            "--min-overlap",
            "MS",
            &[
                "minimum overlap with a reference cue or timecode, in milliseconds",
                "(at most the duration of the shorter of the two)",
            ],
        )
        .default("1"),
        cli::Opt::val(
            "-d",
            "--delete",
            "INDICES",
            &[
                "events to delete after filtering, 1-based",
                "each [green]-d[/green] runs after the previous one",
                "[underline magenta]examples:[/underline magenta]",
                "[green]-d[/green] [bold color(231)]1,2,3[/bold color(231)]: deletes the first 3 events",
                "[green]-d[/green] [bold color(231)]1-3[/bold color(231)]: the same",
                "[green]-d[/green] [bold color(231)]1-3[/bold color(231)] [green]-d[/green] [bold color(231)]2[/bold color(231)]: then deletes the new 2nd event",
            ],
        )
        .repeat()
        .no_config(),
    ],
    notes: &[],
};

type Tc = (i64, i64);

fn parse_part(s: &str) -> Option<i64> {
    let v: Vec<i64> = s.split('_').map(|x| x.trim().parse::<i64>().ok()).collect::<Option<_>>()?;
    if v.len() != 4 {
        return None;
    }
    Some(((v[0] * 60 + v[1]) * 60 + v[2]) * 1000 + v[3])
}

fn parse_name(name: &str) -> Option<Tc> {
    let (a, b) = name.split_once("__")?;
    Some((parse_part(a)?, parse_part(b)?))
}

fn load_folder(dir: &Path) -> Result<Vec<Tc>, String> {
    let rd = std::fs::read_dir(dir)
        .map_err(|e| format!("couldn't read {}: {}", ui::name(dir), markup::escape(&e.to_string())))?;
    let mut tcs = Vec::new();
    let mut skipped = 0;
    for entry in rd.flatten() {
        if entry.path().is_dir() {
            continue;
        }
        match parse_name(&util::stem(&entry.path())) {
            Some(tc) => tcs.push(tc),
            None => skipped += 1,
        }
    }
    if skipped > 0 {
        ui::warn(&format!(
            "skipped [bold cyan]{skipped}[/bold cyan] file(s) in {} with unparsable timecode names.",
            ui::name(dir)
        ));
    }
    Ok(tcs)
}

/// Expands `1,3-5` into 0-based indices, sorted descending.
fn parse_indices(s: &str) -> Option<Vec<usize>> {
    let num = |x: &str| -> Option<usize> {
        let x = x.trim();
        if x.is_empty() || !x.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        x.parse::<usize>().ok().filter(|&n| n >= 1)
    };
    let mut v = Vec::new();
    for part in s.split(',') {
        match part.split_once('-') {
            Some((a, b)) => {
                let (a, b) = (num(a)?, num(b)?);
                if a > b || b - a > 10_000_000 {
                    return None;
                }
                v.extend((a..=b).map(|n| n - 1));
            }
            None => v.push(num(part)? - 1),
        }
    }
    v.sort_unstable_by(|a, b| b.cmp(a));
    v.dedup();
    Some(v)
}

#[derive(Default)]
struct Rules {
    upper: bool,
    music: bool,
    italic: bool,
    top: bool,
}

impl Rules {
    fn any(&self) -> bool {
        self.upper || self.music || self.italic || self.top
    }

    fn matches(&self, c: &str) -> bool {
        (self.music
            && (c.contains('♪')
                || c.starts_with('#')
                || c.starts_with('*')
                || c.starts_with("<i>*")
                || c.starts_with("<i>#")))
            || (self.italic && c.starts_with("<i>"))
            || (self.top && c.starts_with("{\\an8}"))
            || (self.upper && c.split('\n').any(srt::is_upper))
    }
}

fn parse_rules(m: &cli::Matches, selectors: bool) -> Rules {
    let all = Rules { upper: true, music: true, italic: true, top: true };
    let Some(v) = m.value("--keep") else {
        return if selectors { Rules::default() } else { all };
    };
    let mut r = Rules::default();
    let items: Vec<&str> = v.split(',').map(str::trim).collect();
    let mut none = false;
    for item in &items {
        match *item {
            "upper" => r.upper = true,
            "music" => r.music = true,
            "italic" => r.italic = true,
            "top" => r.top = true,
            "none" => none = true,
            _ => cli::usage_error(
                m.spec(),
                &format!(
                    "argument -k/--keep: invalid rule: '{}' (choose from upper, music, italic, top, none)",
                    markup::escape(item)
                ),
            ),
        }
    }
    if none && items.len() > 1 {
        cli::usage_error(m.spec(), "argument -k/--keep: none can't be combined with other rules");
    }
    r
}

fn load_reference(path: &Path) -> Result<Vec<Tc>, String> {
    let ext = path.extension().map_or_else(String::new, |e| e.to_string_lossy().to_lowercase());
    match ext.as_str() {
        "srt" => Ok(srt::read(path)?.into_iter().map(|c| (c.start, c.end)).collect()),
        "sup" => {
            let data = std::fs::read(path).map_err(|e| {
                format!("couldn't read {}: {}", ui::name(path), markup::escape(&e.to_string()))
            })?;
            pgs::parse(&data).map_err(|e| format!("{}: {e}", ui::name(path)))
        }
        _ => Err(format!("{}: unsupported reference format, use .srt or .sup", ui::name(path))),
    }
}

/// Overlap of at least `min(min_overlap, shorter duration)` ms, and more than 0.
fn overlaps(a: Tc, b: Tc, min_overlap: i64) -> bool {
    let ov = a.1.min(b.1) - a.0.max(b.0);
    let need = min_overlap.min(a.1 - a.0).min(b.1 - b.0);
    ov > 0 && ov >= need
}

fn process(path: &Path, rules: &Rules, tcs: &[Tc], mo: i64, deletes: &[Vec<usize>]) -> Result<(), String> {
    let cues = srt::read(path)?;
    let total = cues.len();
    let mut filtered: Vec<srt::Cue> = cues
        .into_iter()
        .filter(|c| rules.matches(&c.content) || tcs.iter().any(|&t| overlaps((c.start, c.end), t, mo)))
        .collect();
    for d in deletes {
        for &i in d {
            if i < filtered.len() {
                filtered.remove(i);
            }
        }
    }
    let name = markup::escape(&path.file_name().map_or_else(String::new, |n| n.to_string_lossy().into_owned()));
    if filtered.is_empty() {
        rprintln!("[bold yellow]{name}[/bold yellow] ([magenta]{total}[/magenta]) didn't contain any forced subs.");
        return Ok(());
    }
    let suffix = path.extension().map_or_else(String::new, |e| format!(".{}", e.to_string_lossy()));
    let out = util::out_in_cwd(path, &format!("_forced{suffix}"));
    srt::write(&out, &filtered)?;
    rprintln!(
        "[bold yellow]{name}[/bold yellow] ([magenta]{total}[/magenta]) [color(231)]->[/color(231)] {} ([magenta]{}[/magenta])",
        ui::name(&out),
        filtered.len()
    );
    Ok(())
}

pub fn run(m: &cli::Matches) -> i32 {
    let refs = m.values("--reference");
    let folder = m.value("--folder");
    let rules = parse_rules(m, !refs.is_empty() || folder.is_some());
    if !rules.any() && refs.is_empty() && folder.is_none() {
        cli::usage_error(m.spec(), "nothing to keep: use -r, -f or -k");
    }
    let mo: i64 = m.parsed::<u32>("--min-overlap").map_or(1, i64::from);
    let deletes: Vec<Vec<usize>> = m
        .values("--delete")
        .into_iter()
        .map(|s| {
            parse_indices(s).unwrap_or_else(|| {
                cli::usage_error(
                    m.spec(),
                    &format!("argument -d/--delete: invalid indices: '{}'", markup::escape(s)),
                )
            })
        })
        .collect();
    let mut tcs: Vec<Tc> = Vec::new();
    for r in refs {
        let p = Path::new(r);
        match load_reference(p) {
            Ok(v) => {
                rprintln!("{}: [magenta]{}[/magenta] cues", ui::name(p), v.len());
                tcs.extend(v);
            }
            Err(e) => ui::fail(&e),
        }
    }
    if let Some(f) = folder {
        let dir = Path::new(f);
        if !dir.is_dir() {
            ui::fail(&format!("not a directory: {}", ui::name(dir)));
        }
        match load_folder(dir) {
            Ok(t) => tcs.extend(t),
            Err(e) => ui::fail(&e),
        }
    }
    let mut code = 0;
    for p in m.paths() {
        if let Err(e) = process(&p, &rules, &tcs, mo, &deletes) {
            ui::error(&e);
            code = 1;
        }
    }
    code
}
