use crate::iso::{self, Entry, Extent, Image, Kind, Platform, Source};
use crate::markup::escape;
use crate::progress::{COLOR_UNPACK, End, Ui};
use crate::{cli, reprintln, rprintln, ui};
use std::collections::HashSet;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

pub static SPEC: cli::Spec = cli::Spec {
    name: "isoextract",
    about: "extract ISO images",
    args: &[cli::Arg::new("INPUT", &["ISO file(s), UDF or ISO 9660"]).multiple()],
    opts: &[
        cli::Opt::val("-o", "--output", "DIR", &["folder to extract into, created if missing"])
            .default_help("the current folder")
            .no_config(),
        cli::Opt::flag("-l", "--list", &["only list the files, write nothing"]).no_config(),
        cli::Opt::flag("-f", "--force", &["overwrite existing files"]).no_config(),
    ],
    notes: &[],
};

/// Size of the copy buffer.
const BUFFER: usize = 4 << 20;
/// How many names an error shows.
const SHOWN: usize = 3;
/// How many short files are warned about one by one.
const SHOWN_SHORT: usize = 20;

/// `45.6 GB` (powers of 1000).
fn format_size(n: u64) -> String {
    if n < 1000 {
        return format!("{n} B");
    }
    let mut size = n as f64;
    let mut unit = "B";
    for u in ["KB", "MB", "GB", "TB", "PB", "EB"] {
        if size < 1000.0 {
            break;
        }
        size /= 1000.0;
        unit = u;
    }
    format!("{size:.1} {unit}")
}

fn plural(n: usize, word: &str) -> String {
    format!("{n} {word}{}", if n == 1 { "" } else { "s" })
}

fn rel_path(e: &Entry) -> String {
    e.path.join("/")
}

/// The files of the image and their total size.
fn totals(image: &Image) -> (usize, u64) {
    let files = image.entries.iter().filter(|e| e.is_file());
    (files.clone().count(), files.map(|e| e.size).sum())
}

/// Whether two paths are the same file.
fn same_file(a: &Path, b: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if let (Ok(x), Ok(y)) = (std::fs::metadata(a), std::fs::metadata(b)) {
            return x.dev() == y.dev() && x.ino() == y.ino();
        }
    }
    matches!((std::fs::canonicalize(a), std::fs::canonicalize(b)), (Ok(x), Ok(y)) if x == y)
}

/// Fails when the data of a file is past the end of the image.
fn check_truncated<R: Read + Seek>(src: &Source<R>, entries: &[Entry]) -> Result<(), String> {
    for e in entries.iter().filter(|e| e.is_file()) {
        let mut left = e.size;
        for x in &e.extents {
            let n = x.len().min(left);
            if let Extent::Data { offset, .. } = *x {
                src.check(offset, n).map_err(|_| {
                    format!("the image is truncated: the data of {} is past the end of the file", rel_path(e))
                })?;
            }
            left -= n;
        }
    }
    Ok(())
}

/// Fails when something would be overwritten without `--force`, or can't be written at all.
fn check_targets(entries: &[Entry], out: &Path, image_file: &Path, force: bool) -> Result<(), String> {
    let (mut exist, mut blocked) = (Vec::new(), Vec::new());
    let root = std::fs::canonicalize(out).ok();
    for e in entries {
        let target = out.join(e.path.iter().collect::<PathBuf>());
        let Ok(meta) = std::fs::symlink_metadata(&target) else { continue };
        if matches!(e.kind, Kind::Dir) {
            if !meta.is_dir() && !target.is_dir() {
                blocked.push(format!("{} is a file, the image has a folder there", rel_path(e)));
            } else if meta.file_type().is_symlink()
                && !std::fs::canonicalize(&target).is_ok_and(|real| root.as_ref().is_some_and(|r| real.starts_with(r)))
            {
                blocked.push(format!("{} is a link that leads out of the output folder", rel_path(e)));
            }
            continue;
        }
        if same_file(&target, image_file) {
            return Err(format!("{} is the image itself, it is never overwritten", rel_path(e)));
        }
        if meta.is_dir() {
            blocked.push(format!("{} is a folder, the image has a file there", rel_path(e)));
        } else if !force {
            exist.push(rel_path(e));
        }
    }
    if let Some(b) = blocked.first() {
        return Err(format!("{b} ({} like this), nothing is written", blocked.len()));
    }
    if exist.is_empty() {
        return Ok(());
    }
    let mut names: Vec<&str> = exist.iter().take(SHOWN).map(String::as_str).collect();
    if exist.len() > SHOWN {
        names.push("...");
    }
    let (count, verb) = if exist.len() == 1 { ("1 file".to_string(), "exists") } else { (plural(exist.len(), "file"), "exist") };
    Err(format!("{count} already {verb} (use -f to overwrite), nothing is written: {}", names.join(", ")))
}

/// Makes the folder `rel` inside `out`, folder by folder. A symlink of the
/// output folder is followed only when it leads to a folder inside `root`.
/// Returns whether the last folder was created now.
fn ensure_dir(out: &Path, root: &Path, rel: &[String], verified: &mut HashSet<PathBuf>) -> Result<bool, String> {
    let mut path = out.to_path_buf();
    let mut created = false;
    for (i, name) in rel.iter().enumerate() {
        path.push(name);
        created = false;
        if verified.contains(&path) {
            continue;
        }
        let shown = || rel[..=i].join("/");
        match std::fs::symlink_metadata(&path) {
            Ok(m) if m.is_dir() => {}
            Ok(m) if m.file_type().is_symlink() => {
                let real = std::fs::canonicalize(&path).map_err(|e| format!("{}: {e}", shown()))?;
                if !real.is_dir() || !real.starts_with(root) {
                    return Err(format!("{} is a link that leads out of the output folder", shown()));
                }
            }
            Ok(_) => return Err(format!("{} exists and is not a folder", shown())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                std::fs::create_dir(&path).map_err(|e| format!("can't create {}: {e}", shown()))?;
                created = true;
            }
            Err(e) => return Err(format!("{}: {e}", shown())),
        }
        verified.insert(path.clone());
    }
    Ok(created)
}

/// A new file that doesn't exist yet and isn't followed when it is a link.
fn create_new(path: &Path) -> std::io::Result<File> {
    let open = || File::options().write(true).create_new(true).open(path);
    match open() {
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            std::fs::remove_file(path)?;
            open()
        }
        r => r,
    }
}

/// Writes the data of `e` into `f`; holes are skipped over so that the file stays sparse.
fn fill_file<R: Read + Seek>(
    src: &mut Source<R>,
    e: &Entry,
    f: &mut File,
    buf: &mut [u8],
    progress: &mut dyn FnMut(u64),
) -> Result<(), String> {
    let io = |e: std::io::Error| e.to_string();
    if let Some(data) = &e.inline {
        f.write_all(&data[..(e.size as usize).min(data.len())]).map_err(io)?;
        progress(e.size);
        return Ok(());
    }
    let (mut left, mut hole_at_end) = (e.size, false);
    for x in &e.extents {
        let n = x.len().min(left);
        left -= n;
        match *x {
            Extent::Hole(_) => {
                let skip = i64::try_from(n).map_err(|_| "a file is too big".to_string())?;
                f.seek(SeekFrom::Current(skip)).map_err(io)?;
                progress(n);
                hole_at_end = true;
            }
            Extent::Data { offset, .. } => {
                hole_at_end = false;
                let mut done = 0;
                while done < n {
                    let k = (n - done).min(buf.len() as u64) as usize;
                    src.fill(offset + done, &mut buf[..k])?;
                    f.write_all(&buf[..k]).map_err(io)?;
                    done += k as u64;
                    progress(k as u64);
                }
            }
        }
        if left == 0 {
            break;
        }
    }
    if hole_at_end {
        f.set_len(e.size).map_err(io)?;
    }
    Ok(())
}

/// Writes a file under a temporary name next to `target` and renames it when it is complete.
fn write_file<R: Read + Seek>(
    src: &mut Source<R>,
    e: &Entry,
    target: &Path,
    number: usize,
    buf: &mut [u8],
    progress: &mut dyn FnMut(u64),
) -> Result<(), String> {
    let dir = target.parent().unwrap_or(Path::new("."));
    let tmp = dir.join(format!(".pearl-{}-{number}.tmp", std::process::id()));
    let fail = |what: &str, err: std::io::Error| format!("can't write {}: {what}{err}", rel_path(e));
    let mut f = create_new(&tmp).map_err(|err| fail("", err))?;
    let result = fill_file(src, e, &mut f, buf, progress);
    if result.is_ok() {
        if let Some(t) = e.mtime {
            let _ = f.set_modified(t);
        }
    }
    drop(f);
    let result = result.and_then(|()| std::fs::rename(&tmp, target).map_err(|err| fail("", err)));
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

/// Checks a symlink of the image, `None` when it is fine to create, else why not.
#[cfg_attr(not(unix), allow(dead_code))]
fn link_problem(e: &Entry, target: &str) -> Option<&'static str> {
    if target.is_empty() || target.starts_with('/') || target.starts_with('\\') || target.contains(':') {
        return Some("it is an absolute link");
    }
    let mut depth = e.path.len() as i64 - 1;
    for part in target.split('/') {
        match part {
            "" | "." => {}
            ".." => depth -= 1,
            _ => depth += 1,
        }
        if depth < 0 {
            return Some("it leads out of the output folder");
        }
    }
    None
}

#[cfg(unix)]
fn make_link(e: &Entry, target: &str, link: &Path, root: &Path) -> Result<(), String> {
    if let Some(why) = link_problem(e, target) {
        return Err(why.to_string());
    }
    if std::fs::symlink_metadata(link).is_ok_and(|m| !m.is_dir()) {
        std::fs::remove_file(link).map_err(|err| err.to_string())?;
    }
    std::os::unix::fs::symlink(target, link).map_err(|err| err.to_string())?;
    // A chain of links can still lead out: check where it really goes.
    if std::fs::canonicalize(link).is_ok_and(|real| !real.starts_with(root)) {
        let _ = std::fs::remove_file(link);
        return Err("it leads out of the output folder".to_string());
    }
    Ok(())
}

#[cfg(not(unix))]
fn make_link(_: &Entry, _: &str, _: &Path, _: &Path) -> Result<(), String> {
    Err("links are not supported on Windows".to_string())
}

struct Outcome {
    files: usize,
    bytes: u64,
    notes: Vec<String>,
}

/// Checks everything that can be checked before writing, then creates the
/// output folder. Returns its real path.
fn prepare<R: Read + Seek>(
    src: &Source<R>,
    image: &Image,
    out: &Path,
    image_file: &Path,
    force: bool,
) -> Result<PathBuf, String> {
    check_truncated(src, &image.entries)?;
    check_targets(&image.entries, out, image_file, force)?;
    std::fs::create_dir_all(out).map_err(|e| format!("can't create the output folder: {e}"))?;
    std::fs::canonicalize(out).map_err(|e| e.to_string())
}

/// Writes the entries of `image` into `out` (`root` is its real path).
fn extract<R: Read + Seek>(
    src: &mut Source<R>,
    image: &Image,
    out: &Path,
    root: &Path,
    progress: &mut dyn FnMut(u64),
) -> Result<Outcome, String> {
    let mut buf = vec![0u8; BUFFER];
    let (mut verified, mut made_dirs, mut links) = (HashSet::new(), Vec::new(), Vec::new());
    let mut outcome = Outcome { files: 0, bytes: 0, notes: Vec::new() };
    for (number, e) in image.entries.iter().enumerate() {
        let target = out.join(e.path.iter().collect::<PathBuf>());
        match &e.kind {
            Kind::Dir => {
                if ensure_dir(out, root, &e.path, &mut verified)? {
                    made_dirs.push((target, e.mtime));
                }
            }
            Kind::File => {
                ensure_dir(out, root, &e.path[..e.path.len() - 1], &mut verified)?;
                write_file(src, e, &target, number, &mut buf, progress)?;
                outcome.files += 1;
                outcome.bytes += e.size;
            }
            Kind::Symlink(t) => links.push((e, t, target)),
        }
    }
    for (e, t, link) in links {
        ensure_dir(out, root, &e.path[..e.path.len() - 1], &mut verified)?;
        if let Err(why) = make_link(e, t, &link, root) {
            outcome.notes.push(format!("skipped the link {} -> {}: {why}", rel_path(e), t));
        }
    }
    // Last, so that writing the content doesn't change them again.
    for (dir, time) in made_dirs.into_iter().rev() {
        if let (Some(t), Ok(f)) = (time, File::open(&dir)) {
            let _ = f.set_modified(t);
        }
    }
    Ok(outcome)
}

fn print_list(name: &str, image: &Image, several: bool) {
    let (count, total) = totals(image);
    if several {
        rprintln!("[bold cyan]{}[/bold cyan] ({}):", escape(name), escape(&image.format));
    }
    let width = total.to_string().len().max(1);
    for e in image.entries.iter().filter(|e| e.is_file()) {
        rprintln!("{:>width$}  {}", e.size, escape(&rel_path(e)));
    }
    rprintln!("{}, {}", plural(count, "file"), format_size(total));
}

/// Warnings for the files whose data is shorter than the image says.
fn short_files(image: &Image) -> Vec<String> {
    image
        .entries
        .iter()
        .filter(|e| e.is_file() && e.declared > e.size)
        .map(|e| format!("{}: the image has only {} of its {} bytes", rel_path(e), e.size, e.declared))
        .collect()
}

/// Returns whether some file was short.
fn extract_one(input: &Path, out: &Path, list: bool, force: bool, several: bool) -> Result<bool, String> {
    let name = input.file_name().map_or_else(|| input.to_string_lossy(), |n| n.to_string_lossy()).into_owned();
    let file = File::open(input).map_err(|e| format!("can't open the image: {e}"))?;
    let mut src = Source::new(file)?;
    let image = iso::list(&mut src, Platform::current())?;
    for w in &image.warnings {
        ui::warn(&escape(w));
    }
    for n in &image.notes {
        reprintln!("[dim]note: {}[/dim]", escape(n));
    }
    let short = short_files(&image);
    for w in short.iter().take(SHOWN_SHORT) {
        ui::warn(&escape(w));
    }
    if short.len() > SHOWN_SHORT {
        ui::warn(&format!("and {} more files with missing data", short.len() - SHOWN_SHORT));
    }
    if list {
        print_list(&name, &image, several);
        return Ok(false);
    }
    let (_, total) = totals(&image);
    let root = prepare(&src, &image, out, input, force)?;
    let screen = Ui::new(1);
    let bar = screen.add_bar(0, "", "", COLOR_UNPACK, &name);
    let mut done = 0u64;
    let mut progress = |n: u64| {
        done += n;
        bar.percent(done as f64 / total.max(1) as f64 * 100.0);
    };
    let result = extract(&mut src, &image, out, &root, &mut progress);
    match &result {
        Ok(_) => screen.finish(bar, End::Done),
        Err(e) => screen.finish(bar, End::Failed(e)),
    }
    screen.flush();
    let outcome = result?;
    for n in &outcome.notes {
        reprintln!("[dim]note: {}[/dim]", escape(n));
    }
    let shown = std::path::absolute(out).unwrap_or_else(|_| out.to_path_buf());
    rprintln!(
        "[bold cyan]{}[/bold cyan] ({}) -> [bold cyan]{}[/bold cyan]: {}, {}",
        escape(&name),
        escape(&image.format),
        escape(&shown.to_string_lossy()),
        plural(outcome.files, "file"),
        format_size(outcome.bytes)
    );
    Ok(!short.is_empty())
}

pub fn run(m: &cli::Matches) -> i32 {
    let inputs = m.paths();
    let out = m.value("--output").map_or_else(|| PathBuf::from("."), PathBuf::from);
    let (list, force) = (m.flag("--list"), m.flag("--force"));
    let mut code = 0;
    for input in &inputs {
        match extract_one(input, &out, list, force, inputs.len() > 1) {
            Ok(short) => {
                if short && !list {
                    code = 1;
                }
            }
            Err(e) => {
                let name = input.to_string_lossy();
                ui::error(&format!("{}: {}", escape(&name), escape(&e)));
                code = 1;
            }
        }
    }
    code
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;
    use std::time::{Duration, UNIX_EPOCH};

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("pearl_isoextract_{}_{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn p(path: &str) -> Vec<String> {
        path.split('/').map(String::from).collect()
    }

    fn file(path: &str, data: &[u8], at: u64) -> Entry {
        let extents = vec![Extent::Data { offset: at, len: data.len() as u64 }];
        Entry::file(p(path), data.len() as u64, extents, None, None)
    }

    /// An image of 64 KiB whose bytes at 4096.. hold "0123456789".
    fn source() -> Source<Cursor<Vec<u8>>> {
        let mut bytes = vec![0u8; 65536];
        bytes[4096..4106].copy_from_slice(b"0123456789");
        Source::new(Cursor::new(bytes)).unwrap()
    }

    fn image(entries: Vec<Entry>) -> Image {
        let mut i = Image::new("UDF 2.01".to_string());
        i.entries = entries;
        i
    }

    fn run_extract(img: &Image, out: &Path, iso: &Path, force: bool) -> Result<Outcome, String> {
        let mut src = source();
        let root = prepare(&src, img, out, iso, force)?;
        extract(&mut src, img, out, &root, &mut |_| {})
    }

    fn leftovers(dir: &Path) -> usize {
        walk(dir).iter().filter(|n| n.contains(".pearl-")).count()
    }

    fn walk(dir: &Path) -> Vec<String> {
        let mut out = Vec::new();
        for e in std::fs::read_dir(dir).unwrap().flatten() {
            out.push(e.path().to_string_lossy().into_owned());
            if e.file_type().unwrap().is_dir() {
                out.extend(walk(&e.path()));
            }
        }
        out
    }

    #[test]
    fn writes_folders_files_holes_inline_and_times() {
        let dir = scratch("write");
        let mtime = UNIX_EPOCH + Duration::from_secs(1_000_000_000);
        let mut hole = Entry::file(
            p("d/hole.bin"),
            10 + 5000 + 3,
            vec![Extent::Data { offset: 4096, len: 10 }, Extent::Hole(5000), Extent::Data { offset: 4099, len: 3 }],
            None,
            Some(mtime),
        );
        hole.size = 5013;
        let tail = Entry::file(p("d/tail.bin"), 100, vec![Extent::Data { offset: 4096, len: 2 }, Extent::Hole(98)], None, None);
        let img = image(vec![
            Entry::dir(p("d"), Some(mtime)),
            file("d/a.txt", b"0123456789", 4096),
            hole,
            tail,
            Entry::file(p("d/inline"), 3, vec![], Some(b"abc".to_vec()), None),
            Entry::file(p("empty"), 0, vec![], None, None),
            Entry::dir(p("emptydir"), None),
        ]);
        let out = run_extract(&img, &dir.join("out"), Path::new("/x.iso"), false).unwrap();
        assert_eq!((out.files, out.bytes), (5, 10 + 5013 + 100 + 3));
        let o = dir.join("out");
        assert_eq!(std::fs::read(o.join("d/a.txt")).unwrap(), b"0123456789");
        let h = std::fs::read(o.join("d/hole.bin")).unwrap();
        assert_eq!(h.len(), 5013);
        assert!(&h[..10] == b"0123456789" && h[10..5010].iter().all(|&b| b == 0) && &h[5010..] == b"345");
        let t = std::fs::read(o.join("d/tail.bin")).unwrap();
        assert_eq!((t.len(), &t[..3]), (100, &b"01\0"[..]));
        assert_eq!(std::fs::read(o.join("d/inline")).unwrap(), b"abc");
        assert_eq!(std::fs::metadata(o.join("empty")).unwrap().len(), 0);
        assert!(o.join("emptydir").is_dir());
        assert_eq!(std::fs::metadata(o.join("d/hole.bin")).unwrap().modified().unwrap(), mtime);
        assert_eq!(std::fs::metadata(o.join("d")).unwrap().modified().unwrap(), mtime);
        assert_eq!(leftovers(&o), 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn existing_files_stop_everything_unless_forced() {
        let dir = scratch("exist");
        let o = dir.join("out");
        std::fs::create_dir_all(o.join("sub")).unwrap();
        for n in ["a", "b", "c", "sub/d", "sub/e"] {
            std::fs::write(o.join(n), "old").unwrap();
        }
        let img = image(vec![
            file("new", b"n", 4096),
            Entry::dir(p("sub"), None),
            file("a", b"1", 4096),
            file("b", b"1", 4096),
            file("c", b"1", 4096),
            file("sub/d", b"1", 4096),
            file("sub/e", b"1", 4096),
        ]);
        let e = run_extract(&img, &o, Path::new("/x.iso"), false).err().unwrap();
        assert!(e.contains("5 files already exist") && e.contains("a, b, c, ..."), "{e}");
        assert!(!o.join("new").exists(), "nothing is written");
        assert_eq!(std::fs::read(o.join("a")).unwrap(), b"old");
        run_extract(&img, &o, Path::new("/x.iso"), true).unwrap();
        assert_eq!(std::fs::read(o.join("a")).unwrap(), b"0");
        assert_eq!(std::fs::read(o.join("sub/e")).unwrap(), b"0");
        assert_eq!(leftovers(&o), 0);
        let one = image(vec![file("a", b"1", 4096)]);
        assert!(run_extract(&one, &o, Path::new("/x.iso"), false).err().unwrap().contains("1 file already exists"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_image_is_never_overwritten() {
        let dir = scratch("self");
        let iso = dir.join("a.iso");
        std::fs::write(&iso, "image").unwrap();
        let img = image(vec![file("a.iso", b"x", 4096)]);
        for force in [false, true] {
            let e = run_extract(&img, &dir, &iso, force).err().unwrap();
            assert!(e.contains("the image itself"), "{e}");
        }
        assert_eq!(std::fs::read(&iso).unwrap(), b"image");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn files_where_folders_belong_and_the_other_way_round() {
        let dir = scratch("kinds");
        std::fs::write(dir.join("f"), "x").unwrap();
        std::fs::create_dir(dir.join("d")).unwrap();
        let e = run_extract(&image(vec![Entry::dir(p("f"), None)]), &dir, Path::new("/x.iso"), true).err().unwrap();
        assert!(e.contains("is a file"), "{e}");
        let e = run_extract(&image(vec![file("d", b"1", 4096)]), &dir, Path::new("/x.iso"), true).err().unwrap();
        assert!(e.contains("is a folder"), "{e}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn truncated_image_writes_nothing() {
        let dir = scratch("trunc");
        let img = image(vec![file("ok", b"1", 4096), Entry::file(p("cut"), 100, vec![Extent::Data { offset: 65500, len: 100 }], None, None)]);
        let e = run_extract(&img, &dir.join("out"), Path::new("/x.iso"), false).err().unwrap();
        assert!(e.contains("truncated") && e.contains("cut"), "{e}");
        assert!(!dir.join("out").exists());
        // Padding after the data that isn't needed is no problem.
        let padded = image(vec![Entry::file(p("p"), 10, vec![Extent::Data { offset: 4096, len: 100_000 }], None, None)]);
        assert!(run_extract(&padded, &dir.join("out"), Path::new("/x.iso"), false).is_ok());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_failing_copy_removes_its_temporary_file() {
        let dir = scratch("tmp");
        let img = image(vec![Entry::file(p("cut"), 100, vec![Extent::Data { offset: 65500, len: 100 }], None, None)]);
        let mut src = source();
        // Skip the check on purpose: the copy itself fails.
        std::fs::create_dir_all(&dir).unwrap();
        let root = std::fs::canonicalize(&dir).unwrap();
        assert!(extract(&mut src, &img, &dir, &root, &mut |_| {}).is_err());
        assert!(!dir.join("cut").exists());
        assert_eq!(leftovers(&dir), 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn links_are_checked() {
        let dir = scratch("links");
        let o = dir.join("out");
        let link = |path: &str, t: &str| Entry::symlink(p(path), t.to_string(), None);
        let img = image(vec![
            Entry::dir(p("d"), None),
            file("d/f", b"x", 4096),
            link("d/ok", "f"),
            link("d/up", "../d/f"),
            link("d/out", "../../x"),
            link("abs", "/etc/passwd"),
            link("d/deep", "a/b/../../../../x"),
            link("top", "d"),
            link("via", "top/.."),
            link("empty", ""),
        ]);
        let out = run_extract(&img, &o, Path::new("/x.iso"), false).unwrap();
        assert!(std::fs::symlink_metadata(o.join("d/ok")).unwrap().file_type().is_symlink());
        assert_eq!(std::fs::read(o.join("d/ok")).unwrap(), b"0");
        assert!(std::fs::symlink_metadata(o.join("d/up")).is_ok());
        for n in ["d/out", "abs", "d/deep", "empty"] {
            assert!(std::fs::symlink_metadata(o.join(n)).is_err(), "{n}");
        }
        assert_eq!(out.notes.len(), 4, "{:?}", out.notes);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn a_link_chain_that_leads_out_is_removed() {
        let dir = scratch("chain");
        let o = dir.join("out");
        // sub/a -> ../x (inside, a folder); then "sub/a/../.." goes out for real but looks fine lexically.
        let link = |path: &str, t: &str| Entry::symlink(p(path), t.to_string(), None);
        let img = image(vec![Entry::dir(p("x"), None), Entry::dir(p("sub"), None), link("sub/a", "../x"), link("sub/b", "a/../..")]);
        let out = run_extract(&img, &o, Path::new("/x.iso"), false).unwrap();
        assert!(std::fs::symlink_metadata(o.join("sub/a")).is_ok());
        assert!(std::fs::symlink_metadata(o.join("sub/b")).is_err());
        assert_eq!(out.notes.len(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn nothing_is_written_through_a_link_that_leads_out() {
        let dir = scratch("through");
        let (o, outside) = (dir.join("out"), dir.join("outside"));
        std::fs::create_dir_all(&o).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::os::unix::fs::symlink("../outside", o.join("d")).unwrap();
        let img = image(vec![file("first", b"1", 4096), Entry::dir(p("d"), None), file("d/f", b"1", 4096)]);
        let e = run_extract(&img, &o, Path::new("/x.iso"), true).err().unwrap();
        assert!(e.contains("leads out"), "{e}");
        assert_eq!(std::fs::read_dir(&outside).unwrap().count(), 0);
        assert!(!o.join("first").exists(), "found before writing");
        // A link that stays inside is followed.
        std::fs::remove_file(o.join("d")).unwrap();
        std::fs::create_dir(o.join("real")).unwrap();
        std::os::unix::fs::symlink("real", o.join("d")).unwrap();
        run_extract(&img, &o, Path::new("/x.iso"), true).unwrap();
        assert!(o.join("real/f").is_file());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn an_existing_link_as_target_is_replaced_not_followed() {
        let dir = scratch("target");
        let (o, victim) = (dir.join("out"), dir.join("victim"));
        std::fs::create_dir_all(&o).unwrap();
        std::fs::write(&victim, "keep").unwrap();
        std::os::unix::fs::symlink(&victim, o.join("f")).unwrap();
        let img = image(vec![file("f", b"1", 4096)]);
        assert!(run_extract(&img, &o, Path::new("/x.iso"), false).is_err());
        run_extract(&img, &o, Path::new("/x.iso"), true).unwrap();
        assert_eq!(std::fs::read(&victim).unwrap(), b"keep");
        assert_eq!(std::fs::read(o.join("f")).unwrap(), b"0");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn link_targets() {
        let at = |path: &str| Entry::symlink(p(path), String::new(), None);
        assert_eq!(link_problem(&at("a"), "b"), None);
        assert_eq!(link_problem(&at("a"), "./b/../c"), None);
        assert!(link_problem(&at("a"), "..").is_some());
        assert_eq!(link_problem(&at("d/a"), ".."), None);
        assert!(link_problem(&at("d/a"), "../..").is_some());
        assert!(link_problem(&at("a"), "/x").is_some());
        assert!(link_problem(&at("a"), "C:x").is_some());
        assert!(link_problem(&at("a"), "").is_some());
    }

    #[test]
    fn short_data_is_reported() {
        let short = Entry::file(p("s"), 100, vec![Extent::Data { offset: 4096, len: 40 }], None, None);
        assert_eq!((short.size, short.declared), (40, 100));
        let img = image(vec![short, file("ok", b"1", 4096)]);
        let w = short_files(&img);
        assert_eq!(w, ["s: the image has only 40 of its 100 bytes"]);
    }

    #[test]
    fn sizes() {
        assert_eq!(format_size(0), "0 B");
        assert_eq!(format_size(999), "999 B");
        assert_eq!(format_size(1000), "1.0 KB");
        assert_eq!(format_size(5_000_000), "5.0 MB");
        assert_eq!(format_size(45_600_000_000), "45.6 GB");
        assert_eq!(format_size(u64::MAX), "18.4 EB");
    }
}
