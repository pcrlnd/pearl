use crate::dvd::ifo::Codec;
use crate::dvd::vobsub::{self, Stream};
use crate::dvd::{self, Copied, Dvd, Mode, Title, disc::Disc};
use crate::markup::escape;
use crate::progress::{COLOR_UNPACK, End, Ui};
use crate::{cli, mkv, rprintln, tools, ui, util};
use std::collections::HashSet;
use std::fs::File;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;

pub static SPEC: cli::Spec = cli::Spec {
    name: "dvdtomkv",
    about: "remux DVD titles to MKV with mkvmerge",
    args: &[cli::Arg::new("INPUT", &["DVD ISO file(s) or folder(s) (with VIDEO_TS in it,", "or the VIDEO_TS folder itself)"]).multiple()],
    opts: &[
        cli::Opt::val(
            "-m",
            "--mode",
            "MODE",
            &[
                "which titles to remux:",
                "[bold color(231)]auto[/bold color(231)]: skip titles that only repeat others",
                "[bold color(231)]series[/bold color(231)]: skip the first title of every source",
                "[bold color(231)]movie[/bold color(231)]: all titles",
            ],
        )
        .choices(&["auto", "series", "movie"])
        .default("auto"),
        cli::Opt::val("-t", "--title", "N", &["only this title (counted from 1), repeatable,", "ignores -m and -ml"])
            .repeat()
            .no_config(),
        cli::Opt::val("-ml", "--min-length", "SECONDS", &["skip titles shorter than this"]).default("120"),
        cli::Opt::flag("-l", "--list", &["only list the titles, write nothing"]).no_config(),
        cli::Opt::val("-o", "--output", "DIR", &["folder for the output files, created if missing"]).default_help("the current directory").no_config(),
        cli::Opt::flag("-f", "--force", &["overwrite existing files"]).no_config(),
    ],
    notes: &[
        "the output is [bold color(231)]<source>_t01.mkv[/bold color(231)] with the title number, or [bold color(231)]<source>.mkv[/bold color(231)] when only",
        "one title of the source is remuxed; encrypted (CSS) DVDs can't be read",
    ],
};

/// Files to delete when Ctrl-C ends the run.
static CLEANUP: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

fn set_cleanup(paths: Vec<PathBuf>) {
    if let Ok(mut list) = CLEANUP.lock() {
        *list = paths;
    }
}

fn install_ctrl_c() {
    let _ = ctrlc::set_handler(|| {
        if let Ok(list) = CLEANUP.lock() {
            for f in list.iter() {
                let _ = std::fs::remove_file(f);
            }
        }
        std::process::exit(130);
    });
}

/// A source with its titles.
struct Source {
    /// `<source>` of the output names.
    name: String,
    dvd: Dvd<File>,
}

/// One title to remux.
struct Job {
    source: usize,
    title: usize,
    out: PathBuf,
}

/// The name outputs get: the ISO's name without the extension, the folder's name (the parent's
/// for a VIDEO_TS folder).
fn source_name(input: &Path) -> String {
    let abs = std::path::absolute(input).unwrap_or_else(|_| input.to_path_buf());
    let abs = if abs.file_name().is_some() { abs } else { std::fs::canonicalize(input).unwrap_or(abs) };
    let text = |p: &Path| p.file_name().map(|n| n.to_string_lossy().into_owned());
    if abs.is_dir() {
        let name = text(&abs).unwrap_or_default();
        if name.eq_ignore_ascii_case("VIDEO_TS") {
            if let Some(parent) = abs.parent().and_then(text) {
                return parent;
            }
        }
        if !name.is_empty() {
            return name;
        }
    } else if let Some(stem) = abs.file_stem() {
        return stem.to_string_lossy().into_owned();
    }
    "dvd".to_string()
}

fn plural(n: usize, word: &str) -> String {
    format!("{n} {word}{}", if n == 1 { "" } else { "s" })
}

fn channels(n: u8) -> String {
    match n {
        1 => "mono".to_string(),
        2 => "stereo".to_string(),
        6 => "5.1".to_string(),
        8 => "7.1".to_string(),
        n => format!("{n} channels"),
    }
}

fn lang_of(l: &Option<String>) -> &str {
    l.as_deref().unwrap_or("und")
}

/// Lists the titles of a source.
fn print_list(s: &Source, mode: Mode, min: u64, wanted: &[usize], several: bool) {
    let verdicts = dvd::verdicts(&s.dvd.titles, mode, min);
    let format = if s.dvd.disc.format.is_empty() { String::new() } else { format!(" ({})", escape(&s.dvd.disc.format)) };
    if several {
        rprintln!("[bold cyan]{}[/bold cyan]{format}:", escape(&s.name));
    }
    for (i, t) in s.dvd.titles.iter().enumerate() {
        let skip = match (&verdicts[i], wanted.is_empty(), wanted.contains(&(i + 1))) {
            (_, false, true) => None,
            (_, false, false) => Some("not in the -t list".to_string()),
            (v, true, _) => v.clone(),
        };
        match t {
            Err(e) => rprintln!("title {}: [red]unreadable[/red]: {}", i + 1, escape(e)),
            Ok(t) => {
                rprintln!(
                    "title {}: {}, {}, {}",
                    t.number,
                    util::format_hms(t.ms as f64 / 1000.0),
                    plural(t.chapters.len(), "chapter"),
                    t.video.describe()
                );
                for (n, a) in t.audio.iter().enumerate() {
                    rprintln!("  audio {}: {}, {}, {}", n + 1, lang_of(&a.attr.lang), a.attr.codec.name(), channels(a.attr.channels));
                }
                for (n, a) in t.subs.iter().enumerate() {
                    rprintln!("  subtitle {}: {}", n + 1, lang_of(&a.attr.lang));
                }
            }
        }
        if let (Some(why), Ok(_)) = (skip, t) {
            rprintln!("  [yellow]skipped[/yellow]: {}", escape(&why));
        }
    }
}

/// The titles to remux and the skipped ones with the reason.
fn pick(s: &Source, mode: Mode, min: u64, wanted: &[usize]) -> Result<(Vec<usize>, Vec<(usize, String)>), String> {
    let titles = &s.dvd.titles;
    if !wanted.is_empty() {
        let mut keep = Vec::new();
        for &n in wanted {
            match titles.get(n.wrapping_sub(1)) {
                None => return Err(format!("title {n} doesn't exist, the disc has {}", plural(titles.len(), "title"))),
                Some(Err(e)) => return Err(format!("title {n} is unreadable: {e}")),
                Some(Ok(_)) => keep.push(n - 1),
            }
        }
        return Ok((keep, Vec::new()));
    }
    let verdicts = dvd::verdicts(titles, mode, min);
    let keep = (0..titles.len()).filter(|&i| verdicts[i].is_none()).collect();
    let skipped = verdicts.into_iter().enumerate().filter_map(|(i, v)| v.map(|v| (i, v))).collect();
    Ok((keep, skipped))
}

fn print_skipped(s: &Source, skipped: &[(usize, String)]) {
    for (i, why) in skipped {
        let length = s.dvd.titles[*i].as_ref().map_or(String::new(), |t| format!(" ({})", util::format_hms(t.ms as f64 / 1000.0)));
        rprintln!("[dim]skipped title {}{length}: {}[/dim]", i + 1, escape(why));
    }
}

/// Fails when an output exists (without `-f`) or two jobs write the same file.
fn check_outputs(jobs: &[Job], force: bool) -> Result<(), String> {
    let mut seen: HashSet<PathBuf> = HashSet::new();
    let mut exist = Vec::new();
    for j in jobs {
        let abs = std::path::absolute(&j.out).unwrap_or_else(|_| j.out.clone());
        if !seen.insert(abs.clone()) {
            return Err(format!("two titles would be written to {}", abs.display()));
        }
        if !force && std::fs::symlink_metadata(&j.out).is_ok() {
            exist.push(j.out.to_string_lossy().into_owned());
        }
    }
    if exist.is_empty() {
        return Ok(());
    }
    let more = if exist.len() > 3 { ", ..." } else { "" };
    Err(format!("{} already exist (use -f to overwrite), nothing is written: {}{more}", plural(exist.len(), "file"), exist[..exist.len().min(3)].join(", ")))
}

/// The language codes mkvmerge accepts, `None` if it can't be asked.
fn known_languages(mkvmerge: &Path) -> Option<HashSet<String>> {
    let o = Command::new(mkvmerge).arg("--list-languages").output().ok()?;
    let text = String::from_utf8_lossy(&o.stdout);
    let set: HashSet<String> = text
        .lines()
        .filter_map(|l| l.split('|').nth(2))
        .map(|c| c.trim().to_string())
        .filter(|c| c.len() == 2)
        .collect();
    (!set.is_empty()).then_some(set)
}

fn language(code: &Option<String>, known: &Option<HashSet<String>>) -> Option<String> {
    code.clone().filter(|c| known.as_ref().is_none_or(|k| k.contains(c)))
}

/// `(stream_id, sub_stream_id)` mkvmerge reports for audio stream number `n` of a codec.
fn audio_ids(codec: Codec, n: u8) -> Option<(u64, Option<u64>)> {
    let n = u64::from(n);
    match codec {
        Codec::Ac3 => Some((0xBD, Some(0x80 + n))),
        Codec::Dts => Some((0xBD, Some(0x88 + n))),
        Codec::Lpcm => Some((0xBD, Some(0xA0 + n))),
        Codec::Mpeg1 | Codec::Mpeg2 => Some((0xC0 + n, None)),
        Codec::Other => None,
    }
}

/// A track of the temporary VOB as mkvmerge sees it.
struct Found {
    id: u64,
    kind: String,
    stream_id: u64,
    sub_stream_id: Option<u64>,
}

fn found_tracks(json: &serde_json::Value) -> Vec<Found> {
    json["tracks"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|t| {
                    Some(Found {
                        id: t["id"].as_u64()?,
                        kind: t["type"].as_str()?.to_string(),
                        stream_id: t["properties"]["stream_id"].as_u64().unwrap_or(0),
                        sub_stream_id: t["properties"]["sub_stream_id"].as_u64(),
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

/// `mkvmerge -J` that looks at `percent` of the file.
fn identify_deeper(mkvmerge: &Path, input: &Path, percent: f64) -> Result<serde_json::Value, String> {
    let o = Command::new(mkvmerge)
        .arg("-J")
        .arg("--probe-range-percentage")
        .arg(percent.to_string())
        .arg(input)
        .output()
        .map_err(|e| format!("could not run mkvmerge: {e}"))?;
    if o.status.code().is_none_or(|c| c > 1) {
        return Err("mkvmerge could not read the file".to_string());
    }
    serde_json::from_slice(&o.stdout).map_err(|e| format!("could not read mkvmerge's output: {e}"))
}

/// The track of the IFO audio stream `i` of the title, among the tracks mkvmerge found.
fn match_audio<'a>(title: &Title, i: usize, tracks: &'a [Found]) -> Option<&'a Found> {
    let a = &title.audio[i];
    let (stream_id, sub) = audio_ids(a.attr.codec, a.stream)?;
    tracks.iter().find(|t| t.kind == "audio" && t.stream_id == stream_id && t.sub_stream_id == sub)
}

/// A chapter file for mkvmerge, `None` when there would be a single chapter at 0.
fn chapter_file(times: &[f64]) -> Option<String> {
    if times.is_empty() || (times.len() == 1 && times[0] < 0.0005) {
        return None;
    }
    let mut s = String::new();
    for (i, t) in times.iter().enumerate() {
        s.push_str(&format!("CHAPTER{n:02}={}\nCHAPTER{n:02}NAME=Chapter {n:02}\n", util::format_hms_ms(*t), n = i + 1));
    }
    Some(s)
}

/// Everything `remux` needs to describe the subtitle tracks.
struct SubOut {
    lang: Option<String>,
    ext: u8,
    units: Vec<(u64, u64)>,
}

fn sub_tracks(title: &Title, copied: &mut Copied, known: &Option<HashSet<String>>) -> Vec<SubOut> {
    let mut out = Vec::new();
    for s in &title.subs {
        let n = if title.video.wide { s.stream_wide } else { s.stream_43 };
        if let Some(units) = copied.subs.remove(&(0x20 + n)).filter(|u| !u.is_empty()) {
            out.push(SubOut { lang: language(&s.attr.lang, known), ext: s.attr.ext, units });
        }
    }
    out
}

/// The mkvmerge flag options of a code extension: `(option)`.
fn audio_flag(ext: u8) -> Option<&'static str> {
    match ext {
        2 => Some("--visual-impaired-flag"),
        3 | 4 => Some("--commentary-flag"),
        _ => None,
    }
}

fn sub_flag(ext: u8) -> Option<&'static str> {
    match ext {
        9 => Some("--forced-display-flag"),
        5..=7 => Some("--hearing-impaired-flag"),
        13..=15 => Some("--commentary-flag"),
        _ => None,
    }
}

/// Remuxes one title into `out`. Returns warnings.
fn remux(
    mkvmerge: &Path,
    known: &Option<HashSet<String>>,
    dvd: &mut Dvd<File>,
    title: &Title,
    out: &Path,
    bar: &crate::progress::Bar,
) -> Result<Vec<String>, String> {
    let dir = out.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
    let out_name = out.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let temp = |ext: &str| dir.join(format!(".{out_name}.pearl-{}.{ext}", std::process::id()));
    let (vob, sub, idx, chapters, part) = (temp("vob"), temp("sub"), temp("idx"), temp("chapters.txt"), temp("part"));
    let all = vec![vob.clone(), sub.clone(), idx.clone(), chapters.clone(), part.clone()];
    set_cleanup(all.clone());
    let _files = mkv::TempFiles(all);
    let result = remux_inner(mkvmerge, known, dvd, title, out, bar, [&vob, &sub, &idx, &chapters, &part]);
    set_cleanup(Vec::new());
    result
}

fn remux_inner(
    mkvmerge: &Path,
    known: &Option<HashSet<String>>,
    dvd: &mut Dvd<File>,
    title: &Title,
    out: &Path,
    bar: &crate::progress::Bar,
    files: [&PathBuf; 5],
) -> Result<Vec<String>, String> {
    let [vob, sub, idx, chapters, part] = files;
    let mut warnings = Vec::new();
    let mut copied = dvd::copy_title(&mut dvd.disc, title, vob, sub, &mut |f| bar.percent(f * 50.0))?;
    if copied.bad > 0 {
        warnings.push(format!("{} sectors that are not valid packs were skipped", copied.bad));
    }
    let mut json = mkv::identify(mkvmerge, vob)?;
    let mut tracks = found_tracks(&json);
    if (0..title.audio.len()).any(|i| match_audio(title, i, &tracks).is_none()) {
        if let Ok(deeper) = identify_deeper(mkvmerge, vob, 5.0) {
            json = deeper;
            tracks = found_tracks(&json);
        }
    }
    let subs = sub_tracks(title, &mut copied, known);

    let times = dvd::chapter_times(title, &copied.starts, copied.zero);
    let has_chapters = match chapter_file(&times) {
        Some(text) => {
            std::fs::write(chapters, text).map_err(|e| format!("can't write the chapter file: {e}"))?;
            true
        }
        None => false,
    };
    if !subs.is_empty() {
        let streams: Vec<Stream> = subs
            .iter()
            .map(|s| Stream { lang: s.lang.as_deref().unwrap_or("--"), units: &s.units })
            .collect();
        let text = vobsub::idx_text((title.video.width, title.video.height), &title.palette, &streams, copied.zero);
        std::fs::write(idx, text).map_err(|e| format!("can't write the index file: {e}"))?;
    }

    let mut cmd = Command::new(mkvmerge);
    cmd.arg("-o").arg(part).arg("--title").arg(util::stem(out));
    if has_chapters {
        cmd.arg("--chapters").arg(chapters);
    }
    let mut order: Vec<String> = Vec::new();
    for t in tracks.iter().filter(|t| t.kind == "video") {
        order.push(format!("0:{}", t.id));
    }
    let mut used: Vec<u64> = Vec::new();
    let mut first_audio = true;
    for (i, a) in title.audio.iter().enumerate() {
        let Some(t) = match_audio(title, i, &tracks) else {
            warnings.push(format!("audio stream {} ({}, {}) was not found in the video data", i + 1, lang_of(&a.attr.lang), a.attr.codec.name()));
            continue;
        };
        used.push(t.id);
        cmd.arg("--language").arg(format!("{}:{}", t.id, language(&a.attr.lang, known).as_deref().unwrap_or("und")));
        cmd.arg("--default-track-flag").arg(format!("{}:{}", t.id, u8::from(first_audio)));
        first_audio = false;
        if let Some(flag) = audio_flag(a.attr.ext) {
            cmd.arg(flag).arg(format!("{}:1", t.id));
        }
        order.push(format!("0:{}", t.id));
    }
    for t in tracks.iter().filter(|t| t.kind == "audio" && !used.contains(&t.id)) {
        warnings.push(format!("an audio stream that the IFO doesn't list was kept (track {})", t.id));
        order.push(format!("0:{}", t.id));
    }
    cmd.arg(vob);
    if !subs.is_empty() {
        for (i, s) in subs.iter().enumerate() {
            cmd.arg("--language").arg(format!("{i}:{}", s.lang.as_deref().unwrap_or("und")));
            cmd.arg("--default-track-flag").arg(format!("{i}:0"));
            if let Some(flag) = sub_flag(s.ext) {
                cmd.arg(flag).arg(format!("{i}:1"));
            }
            order.push(format!("1:{i}"));
        }
        cmd.arg(idx);
    }
    cmd.arg("--track-order").arg(order.join(","));
    for w in mkv::run_mkv_tool(cmd, "mkvmerge", bar, 50.0, 100.0)? {
        warnings.push(format!("mkvmerge: {w}"));
    }
    std::fs::rename(part, out).map_err(|e| format!("can't write {}: {e}", out.display()))?;
    Ok(warnings)
}

pub fn run(m: &cli::Matches) -> i32 {
    let inputs = m.paths();
    let mode = Mode::parse(m.value("--mode").unwrap_or("auto")).unwrap_or(Mode::Auto);
    let min: u64 = m.parsed("--min-length").unwrap_or(120);
    let mut wanted: Vec<usize> = Vec::new();
    for v in m.values("--title") {
        match v.parse::<usize>() {
            Ok(n) if n > 0 => wanted.push(n),
            _ => cli::usage_error(&SPEC, &format!("argument -t/--title: invalid value: '{}'", escape(v))),
        }
    }
    wanted.sort_unstable();
    wanted.dedup();
    let (list, force) = (m.flag("--list"), m.flag("--force"));
    let out_dir = m.value("--output").map_or_else(|| PathBuf::from("."), PathBuf::from);
    let mut failed = false;

    // 1. open the sources and choose their titles
    let mut sources: Vec<Source> = Vec::new();
    let mut picked: Vec<Vec<usize>> = Vec::new();
    for input in &inputs {
        let shown = escape(&input.to_string_lossy());
        let dvd = match Disc::open(input).and_then(Dvd::open) {
            Ok(d) => d,
            Err(e) => {
                ui::error(&format!("{shown}: {}", escape(&e)));
                failed = true;
                continue;
            }
        };
        for w in &dvd.disc.warnings {
            ui::warn(&escape(w));
        }
        let source = Source { name: source_name(input), dvd };
        if list {
            print_list(&source, mode, min, &wanted, inputs.len() > 1);
            continue;
        }
        match pick(&source, mode, min, &wanted) {
            Ok((keep, skipped)) => {
                print_skipped(&source, &skipped);
                if keep.is_empty() {
                    ui::error(&format!("{shown}: no title is left to remux, try -m movie, a smaller -ml or -t"));
                    failed = true;
                    continue;
                }
                picked.push(keep);
                sources.push(source);
            }
            Err(e) => {
                ui::error(&format!("{shown}: {}", escape(&e)));
                failed = true;
            }
        }
    }
    if list || sources.is_empty() {
        return i32::from(failed);
    }

    // 2. name the outputs and check them before any work starts
    let mut jobs: Vec<Job> = Vec::new();
    for (si, (s, keep)) in sources.iter().zip(&picked).enumerate() {
        for &ti in keep {
            let file = if keep.len() == 1 { format!("{}.mkv", s.name) } else { format!("{}_t{:02}.mkv", s.name, ti + 1) };
            jobs.push(Job { source: si, title: ti, out: out_dir.join(file) });
        }
    }
    if let Err(e) = check_outputs(&jobs, force) {
        ui::error(&escape(&e));
        return 1;
    }
    let mkvmerge = tools::find("mkvmerge");
    if let Err(e) = std::fs::create_dir_all(&out_dir) {
        ui::error(&format!("can't create the output folder: {}", escape(&e.to_string())));
        return 1;
    }
    install_ctrl_c();
    let known = known_languages(&mkvmerge);

    // 3. remux
    let screen = Ui::new(jobs.len());
    let mut warnings: Vec<String> = Vec::new();
    for (n, job) in jobs.iter().enumerate() {
        let name = job.out.file_name().map_or_else(String::new, |f| f.to_string_lossy().into_owned());
        let bar = screen.add_bar(n, "", "", COLOR_UNPACK, &name);
        let src = &mut sources[job.source];
        let result = match src.dvd.titles[job.title].clone() {
            Ok(title) => remux(&mkvmerge, &known, &mut src.dvd, &title, &job.out, &bar),
            Err(e) => Err(e),
        };
        match result {
            Ok(w) => {
                warnings.extend(w.into_iter().map(|w| format!("{name}: {}", escape(&w))));
                screen.finish(bar, End::Done);
            }
            Err(e) => {
                failed = true;
                screen.finish(bar, End::Failed(&e));
            }
        }
    }
    screen.flush();
    for w in warnings {
        ui::warn(&w);
    }
    i32::from(failed)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn job(out: &str) -> Job {
        Job { source: 0, title: 0, out: PathBuf::from(out) }
    }

    #[test]
    fn chapter_files() {
        assert_eq!(chapter_file(&[]), None);
        assert_eq!(chapter_file(&[0.0]), None);
        assert_eq!(chapter_file(&[0.0, 61.5]).unwrap(), "CHAPTER01=00:00:00.000\nCHAPTER01NAME=Chapter 01\nCHAPTER02=00:01:01.500\nCHAPTER02NAME=Chapter 02\n");
        assert!(chapter_file(&[5.0]).is_some());
    }

    #[test]
    fn output_checks() {
        assert!(check_outputs(&[job("/nonexistent/a.mkv"), job("/nonexistent/b.mkv")], false).is_ok());
        let e = check_outputs(&[job("/nonexistent/a.mkv"), job("/nonexistent/a.mkv")], false).err().unwrap();
        assert!(e.contains("two titles"), "{e}");
        let dir = std::env::temp_dir().join(format!("pearl_dvdtomkv_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("x.mkv");
        std::fs::write(&f, "x").unwrap();
        let e = check_outputs(&[Job { source: 0, title: 0, out: f.clone() }], false).err().unwrap();
        assert!(e.contains("1 file already exist"), "{e}");
        assert!(check_outputs(&[Job { source: 0, title: 0, out: f }], true).is_ok());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn source_names() {
        let dir = std::env::temp_dir().join(format!("pearl_dvdtomkv_names_{}", std::process::id()));
        std::fs::create_dir_all(dir.join("My Disc").join("video_ts")).unwrap();
        assert_eq!(source_name(&dir.join("My Disc")), "My Disc");
        assert_eq!(source_name(&dir.join("My Disc").join("video_ts")), "My Disc");
        assert_eq!(source_name(Path::new("/x/Some.Movie.iso")), "Some.Movie");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn stream_ids_and_flags() {
        assert_eq!(audio_ids(Codec::Ac3, 1), Some((0xBD, Some(0x81))));
        assert_eq!(audio_ids(Codec::Dts, 0), Some((0xBD, Some(0x88))));
        assert_eq!(audio_ids(Codec::Lpcm, 2), Some((0xBD, Some(0xA2))));
        assert_eq!(audio_ids(Codec::Mpeg2, 1), Some((0xC1, None)));
        assert_eq!(audio_ids(Codec::Other, 0), None);
        assert_eq!(sub_flag(9), Some("--forced-display-flag"));
        assert_eq!(audio_flag(3), Some("--commentary-flag"));
        assert_eq!(audio_flag(0), None);
        let known = Some(HashSet::from(["hu".to_string()]));
        assert_eq!(language(&Some("hu".to_string()), &known).as_deref(), Some("hu"));
        assert_eq!(language(&Some("zz".to_string()), &known), None);
        assert_eq!(language(&Some("zz".to_string()), &None).as_deref(), Some("zz"));
    }

    #[test]
    fn found_tracks_read_the_ids() {
        let j: serde_json::Value = serde_json::from_str(
            r#"{"tracks":[{"id":0,"type":"video","properties":{"stream_id":224}},{"id":1,"type":"audio","properties":{"stream_id":189,"sub_stream_id":128}}]}"#,
        )
        .unwrap();
        let t = found_tracks(&j);
        assert_eq!((t[1].id, t[1].stream_id, t[1].sub_stream_id), (1, 189, Some(128)));
        assert_eq!(t[0].sub_stream_id, None);
    }
}
