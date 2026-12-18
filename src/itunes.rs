//! Apple's CoreAudioToolbox for qaac, taken out of the iTunes 64-bit installer.
//!
//! The DLLs are not redistributable, so pearl never ships them: `pearl tooldownloader` downloads
//! the installer from Apple on the user's machine and picks out the same files qaac's
//! makeportable script does (`ASL.dll`, `CoreAudioToolbox.dll`, `CoreFoundation.dll`,
//! `icudt*.dll`, `libdispatch.dll`, `libicuin.dll`, `libicuuc.dll`, `objc.dll`). Nothing in the
//! installer is ever executed; it is only read.
//!
//! Structure of `iTunes64Setup.exe` (12.13): a PE file with a cabinet in its resources (the
//! `MSCF` signature), which holds `iTunes64.msi`, `AppleMobileDeviceSupport64.msi` and
//! `SetupAdmin.exe`. The files of an MSI are in a cabinet stream inside it, stored under their
//! keys in the `File` table (`fil...`); the real names are the long name of the `FileName`
//! column (`short|Long.dll`). Older installers had the files in `AppleApplicationSupport64.msi`;
//! in the current one they are in `iTunes64.msi` itself, so every MSI of the installer is tried.

use crate::tooldl::{TempFile, install_file};
use std::collections::HashMap;
use std::fs::File;
use std::io::{self, BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::Path;

/// The files that must be in the installer (`icudt*.dll` is matched by [`wanted`]).
const REQUIRED: [&str; 7] =
    ["asl.dll", "coreaudiotoolbox.dll", "corefoundation.dll", "libdispatch.dll", "libicuin.dll", "libicuuc.dll", "objc.dll"];

/// The folder of the files, next to `qaac64.exe`.
pub const FOLDER: &str = "QTfiles64";
/// The file that tells the set is installed.
pub const MARKER: &str = "CoreAudioToolbox.dll";

const CHUNK: usize = 64 * 1024;

/// The real name of a `File` table entry: the long name of `short|Long.dll`.
fn real_name(file_name: &str) -> &str {
    file_name.rsplit_once('|').map_or(file_name, |(_, long)| long)
}

/// Whether the file belongs to the portable set.
fn wanted(name: &str) -> bool {
    let low = name.to_ascii_lowercase();
    REQUIRED.contains(&low.as_str()) || (low.starts_with("icudt") && low.ends_with(".dll"))
}

/// Cabinet key -> real name of the wanted files of an MSI's `File` table (`rows`: key and
/// `FileName` column). `None` if the MSI lacks some of them.
fn plan_files(rows: impl IntoIterator<Item = (String, String)>) -> Option<HashMap<String, String>> {
    let plan: HashMap<String, String> = rows
        .into_iter()
        .map(|(key, file_name)| (key, real_name(&file_name).to_owned()))
        .filter(|(_, name)| wanted(name))
        .collect();
    let has = |f: &str| plan.values().any(|n| n.eq_ignore_ascii_case(f));
    let complete = REQUIRED.iter().all(|f| has(f)) && plan.values().any(|n| n.to_ascii_lowercase().starts_with("icudt"));
    complete.then_some(plan)
}

/// The MSIs of the installer worth looking into, the Apple Application Support one first.
fn candidate_msis(names: &[String]) -> Vec<String> {
    let msi = |n: &&String| {
        let low = n.to_ascii_lowercase();
        low.ends_with(".msi") && !low.contains("mobiledevice")
    };
    let (support, other): (Vec<&String>, Vec<&String>) =
        names.iter().filter(msi).partition(|n| n.to_ascii_lowercase().contains("applicationsupport"));
    support.into_iter().chain(other).cloned().collect()
}

/// A view of `len` bytes of `inner` from `start` (the cabinet inside the installer's .exe).
struct Window<R> {
    inner: R,
    start: u64,
    len: u64,
    pos: u64,
}

impl<R: Read + Seek> Read for Window<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let left = self.len.saturating_sub(self.pos);
        let max = usize::try_from(left).unwrap_or(usize::MAX).min(buf.len());
        if max == 0 {
            return Ok(0);
        }
        self.inner.seek(SeekFrom::Start(self.start + self.pos))?;
        let n = self.inner.read(&mut buf[..max])?;
        self.pos += n as u64;
        Ok(n)
    }
}

impl<R: Read + Seek> Seek for Window<R> {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        let new = match pos {
            SeekFrom::Start(p) => Some(p),
            SeekFrom::Current(d) => self.pos.checked_add_signed(d),
            SeekFrom::End(d) => self.len.checked_add_signed(d),
        };
        match new {
            Some(p) => {
                self.pos = p;
                Ok(p)
            }
            None => Err(io::Error::new(io::ErrorKind::InvalidInput, "seek before the start")),
        }
    }
}

/// Whether `head` (at least 26 bytes) is the header of a cabinet of at most `max` bytes:
/// `MSCF`, a zero, the size, a zero, the offset of the files, a zero, version 1.3.
fn cabinet_header_size(head: &[u8], max: u64) -> Option<u64> {
    if head.len() < 26 || &head[..4] != b"MSCF" || head[4..8] != [0; 4] || head[12..16] != [0; 4] || head[20..24] != [0; 4] {
        return None;
    }
    if head[24] != 3 || head[25] != 1 {
        return None;
    }
    let size = u64::from(u32::from_le_bytes(head[8..12].try_into().ok()?));
    (size >= 36 && size <= max).then_some(size)
}

/// Offset and size of the cabinet in the resources of the installer's .exe.
fn find_cabinet(file: &mut File) -> Result<(u64, u64), String> {
    let total = file.metadata().map_err(|e| e.to_string())?.len();
    file.seek(SeekFrom::Start(0)).map_err(|e| e.to_string())?;
    let mut reader = BufReader::with_capacity(1 << 20, &*file);
    let mut buf = vec![0u8; 1 << 20];
    let mut base = 0u64; // file offset of buf[0]
    let mut keep = 0usize; // bytes carried over from the previous chunk
    loop {
        let n = reader.read(&mut buf[keep..]).map_err(|e| e.to_string())?;
        if n == 0 {
            return Err("no cabinet found in the installer".to_owned());
        }
        let end = keep + n;
        let mut i = 0;
        while i + 26 <= end {
            if buf[i] == b'M'
                && let Some(size) = cabinet_header_size(&buf[i..end], total - (base + i as u64))
            {
                return Ok((base + i as u64, size));
            }
            i += 1;
        }
        // a header may straddle the chunk border
        keep = end - i;
        buf.copy_within(i..end, 0);
        base += i as u64;
    }
}

/// Copies `size` bytes of `reader` into `dest`; `report` gets the bytes done so far.
/// `pe`: the data must start like a Windows program.
fn copy_to(reader: &mut dyn Read, dest: &Path, size: u64, pe: bool, report: &mut dyn FnMut(u64)) -> Result<(), String> {
    let fail = |e: io::Error| format!("cannot write {}: {e}", dest.display());
    let mut out = BufWriter::with_capacity(1 << 20, File::create(dest).map_err(fail)?);
    let mut buf = vec![0u8; CHUNK];
    let mut done = 0u64;
    let mut first = true;
    loop {
        let n = reader.read(&mut buf).map_err(|e| format!("cannot unpack {}: {e}", dest.display()))?;
        if n == 0 {
            break;
        }
        if first && pe && !buf[..n].starts_with(b"MZ") {
            return Err("an extracted file is not a Windows program".to_owned());
        }
        first = false;
        out.write_all(&buf[..n]).map_err(fail)?;
        done += n as u64;
        report(done.min(size));
    }
    out.flush().map_err(fail)?;
    if done != size {
        return Err(format!("{} is truncated ({done} of {size} bytes)", dest.display()));
    }
    Ok(())
}

/// The names (in cabinet order) and sizes of all files of a cabinet.
fn cabinet_files<R: Read + Seek>(cabinet: &cab::Cabinet<R>) -> Vec<(String, u64)> {
    cabinet
        .folder_entries()
        .flat_map(|folder| folder.file_entries())
        .map(|f| (f.name().to_owned(), u64::from(f.uncompressed_size())))
        .collect()
}

/// What an MSI holds of the portable set.
struct Found {
    /// Cabinet key -> real name.
    plan: HashMap<String, String>,
    /// The embedded cabinets (stream names).
    cabinets: Vec<String>,
}

fn msi_rows(pkg: &mut msi::Package<File>, table: &str, columns: &[&str]) -> Result<Vec<Vec<String>>, String> {
    let rows = pkg.select_rows(msi::Select::table(table)).map_err(|e| e.to_string())?;
    Ok(rows
        .map(|row| columns.iter().map(|c| row[*c].as_str().unwrap_or("").to_owned()).collect())
        .collect())
}

/// Looks into the MSI: `None` if it does not hold the whole set.
fn look_into(pkg: &mut msi::Package<File>) -> Result<Option<Found>, String> {
    let files = msi_rows(pkg, "File", &["File", "FileName"])?;
    let Some(plan) = plan_files(files.into_iter().map(|mut r| (std::mem::take(&mut r[0]), std::mem::take(&mut r[1])))) else {
        return Ok(None);
    };
    let cabinets = msi_rows(pkg, "Media", &["Cabinet"])?
        .into_iter()
        .filter_map(|r| r[0].strip_prefix('#').map(str::to_owned))
        .collect();
    Ok(Some(Found { plan, cabinets }))
}

/// Takes the portable set out of the downloaded installer into `dest` (`QTfiles64`); `tmp` is a
/// folder for the temporary MSI. `progress` gets 0 to 1. Returns the names of the files written.
pub fn extract_portable_set(installer: &Path, dest: &Path, tmp: &Path, progress: &dyn Fn(f64)) -> Result<Vec<String>, String> {
    let mut exe = File::open(installer).map_err(|e| format!("cannot read the installer: {e}"))?;
    let (start, len) = find_cabinet(&mut exe)?;
    let window = Window { inner: BufReader::new(exe), start, len, pos: 0 };
    let mut outer = cab::Cabinet::new(window).map_err(|e| format!("cannot read the installer's cabinet: {e}"))?;
    let entries = cabinet_files(&outer);
    let names: Vec<String> = entries.iter().map(|(n, _)| n.clone()).collect();
    let msi_path = TempFile::new(tmp, "itunes", "msi");
    for name in candidate_msis(&names) {
        let size = entries.iter().find(|(n, _)| *n == name).map_or(0, |e| e.1);
        let mut reader = outer.read_file(&name).map_err(|e| format!("cannot unpack {name}: {e}"))?;
        copy_to(&mut reader, &msi_path.path, size, false, &mut |done| progress(done as f64 / size.max(1) as f64 * 0.5))?;
        drop(reader);
        let file = File::open(&msi_path.path).map_err(|e| e.to_string())?;
        let Ok(mut pkg) = msi::Package::open(file) else { continue };
        let Some(found) = look_into(&mut pkg)? else { continue };
        return install_from(&mut pkg, &found, dest, tmp, &|f| progress(0.5 + f * 0.5));
    }
    Err("the installer does not contain the CoreAudioToolbox files".to_owned())
}

fn install_from(
    pkg: &mut msi::Package<File>,
    found: &Found,
    dest: &Path,
    tmp: &Path,
    progress: &dyn Fn(f64),
) -> Result<Vec<String>, String> {
    std::fs::create_dir_all(dest).map_err(|e| format!("cannot create {}: {e}", dest.display()))?;
    let mut written: Vec<String> = Vec::new();
    let mut total = 0u64;
    let mut done = 0u64;
    for stream in &found.cabinets {
        let reader = pkg.read_stream(stream).map_err(|e| format!("cannot read {stream} of the MSI: {e}"))?;
        let mut cabinet = cab::Cabinet::new(reader).map_err(|e| format!("cannot read {stream}: {e}"))?;
        let entries: Vec<(String, u64)> =
            cabinet_files(&cabinet).into_iter().filter(|(n, _)| found.plan.contains_key(n)).collect();
        total += entries.iter().map(|e| e.1).sum::<u64>();
        for (key, size) in entries {
            let name = &found.plan[&key];
            let part = TempFile::new(tmp, name, "part");
            let mut reader = cabinet.read_file(&key).map_err(|e| format!("cannot unpack {name}: {e}"))?;
            let base = done;
            copy_to(&mut reader, &part.path, size, true, &mut |d| progress((base + d) as f64 / total.max(1) as f64))?;
            drop(reader);
            install_file(&part.path, &dest.join(name))?;
            done += size;
            written.push(name.clone());
        }
    }
    for required in REQUIRED {
        if !written.iter().any(|n| n.eq_ignore_ascii_case(required)) {
            return Err(format!("{required} is missing from the installer's cabinet"));
        }
    }
    // an older icudt*.dll is no use next to the new one
    for stale in std::fs::read_dir(dest).into_iter().flatten().flatten() {
        let name = stale.file_name().to_string_lossy().into_owned();
        let low = name.to_ascii_lowercase();
        if low.starts_with("icudt") && low.ends_with(".dll") && !written.contains(&name) {
            let _ = std::fs::remove_file(stale.path());
        }
    }
    progress(1.0);
    Ok(written)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rows(items: &[(&str, &str)]) -> Vec<(String, String)> {
        items.iter().map(|(k, n)| ((*k).to_owned(), (*n).to_owned())).collect()
    }

    fn full_set() -> Vec<(&'static str, &'static str)> {
        vec![
            ("fil1", "ASL.dll"),
            ("fil2", "pnq5eqwa.dll|CoreAudioToolbox.dll"),
            ("fil3", "xoxe0rbm.dll|CoreFoundation.dll"),
            ("fil4", "icudt62.dll"),
            ("fil5", "sgz4-irb.dll|libdispatch.dll"),
            ("fil6", "libicuin.dll"),
            ("fil7", "libicuuc.dll"),
            ("fil8", "objc.dll"),
            ("fil9", "-cto7gz-.dll|CFNetwork.dll"),
            ("filA", "SQLite3.dll"),
        ]
    }

    #[test]
    fn long_names_follow_the_bar() {
        assert_eq!(real_name("pnq5eqwa.dll|CoreAudioToolbox.dll"), "CoreAudioToolbox.dll");
        assert_eq!(real_name("ASL.dll"), "ASL.dll");
        assert_eq!(real_name("a|b|c.dll"), "c.dll");
    }

    #[test]
    fn the_portable_set() {
        for n in ["ASL.dll", "CoreAudioToolbox.dll", "corefoundation.dll", "icudt62.dll", "icudt70.dll", "libdispatch.dll", "libicuin.dll", "libicuuc.dll", "objc.dll"] {
            assert!(wanted(n), "{n}");
        }
        for n in ["CFNetwork.dll", "icudt62.txt", "SQLite3.dll", "libxml2.dll", "iTunes.exe"] {
            assert!(!wanted(n), "{n}");
        }
    }

    #[test]
    fn file_table_mapping() {
        let plan = plan_files(rows(&full_set())).expect("complete");
        assert_eq!(plan.len(), 8);
        assert_eq!(plan["fil2"], "CoreAudioToolbox.dll");
        assert_eq!(plan["fil5"], "libdispatch.dll");
        assert_eq!(plan["fil4"], "icudt62.dll");
        assert!(!plan.contains_key("fil9"));
        // an MSI without CoreAudioToolbox, or without any icudt, is no match
        let mut missing = full_set();
        missing.remove(1);
        assert!(plan_files(rows(&missing)).is_none());
        let mut no_icu = full_set();
        no_icu.remove(3);
        assert!(plan_files(rows(&no_icu)).is_none());
        assert!(plan_files(rows(&[])).is_none());
    }

    #[test]
    fn msi_order() {
        let names: Vec<String> =
            ["iTunes64.msi", "AppleMobileDeviceSupport64.msi", "SetupAdmin.exe", "AppleApplicationSupport64.msi"]
                .map(String::from)
                .to_vec();
        assert_eq!(candidate_msis(&names), vec!["AppleApplicationSupport64.msi", "iTunes64.msi"]);
        let current: Vec<String> = ["iTunes64.msi", "AppleMobileDeviceSupport64.msi", "SetupAdmin.exe"].map(String::from).to_vec();
        assert_eq!(candidate_msis(&current), vec!["iTunes64.msi"]);
    }

    fn header(size: u32) -> Vec<u8> {
        let mut h = b"MSCF".to_vec();
        h.extend([0; 4]);
        h.extend(size.to_le_bytes());
        h.extend([0; 4]);
        h.extend(44u32.to_le_bytes());
        h.extend([0; 4]);
        h.extend([3, 1]);
        h
    }

    #[test]
    fn cabinet_headers() {
        assert_eq!(cabinet_header_size(&header(1000), 5000), Some(1000));
        // bigger than what is left of the file, or a wrong version
        assert_eq!(cabinet_header_size(&header(9000), 5000), None);
        let mut v2 = header(1000);
        v2[24] = 2;
        assert_eq!(cabinet_header_size(&v2, 5000), None);
        assert_eq!(cabinet_header_size(b"MSCF", 5000), None);
    }

    #[test]
    fn finds_a_cabinet_across_chunk_borders() {
        let dir = std::env::temp_dir().join(format!("pearl-itunes-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for pad in [0usize, 100, (1 << 20) - 10, (1 << 20) - 26, (1 << 20) + 7, 3 << 20] {
            let mut data = vec![b'M'; pad];
            let at = data.len() as u64;
            let mut cab = header(500);
            cab.resize(500, 0);
            data.extend(cab);
            let path = dir.join("exe");
            std::fs::write(&path, &data).unwrap();
            let mut f = File::open(&path).unwrap();
            assert_eq!(find_cabinet(&mut f), Ok((at, 500)), "pad {pad}");
        }
        std::fs::write(dir.join("none"), vec![0u8; 5000]).unwrap();
        assert!(find_cabinet(&mut File::open(dir.join("none")).unwrap()).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn window_reads_its_part() {
        let data: Vec<u8> = (0..100u8).collect();
        let mut w = Window { inner: io::Cursor::new(data), start: 10, len: 20, pos: 0 };
        let mut all = Vec::new();
        w.read_to_end(&mut all).unwrap();
        assert_eq!(all, (10..30u8).collect::<Vec<_>>());
        w.seek(SeekFrom::End(-5)).unwrap();
        let mut tail = Vec::new();
        w.read_to_end(&mut tail).unwrap();
        assert_eq!(tail, (25..30u8).collect::<Vec<_>>());
        assert!(w.seek(SeekFrom::Current(-100)).is_err());
    }
}
