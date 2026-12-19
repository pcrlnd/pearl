//! Reading ISO images with our own code: UDF and ISO 9660.
//!
//! The readers turn an image (any `Read + Seek`) into a list of [`Entry`]
//! values in depth-first order (a folder comes before its content). The image
//! is untrusted input: every read is bounds-checked and limited, and the names
//! are made safe for the target platform by [`finalize`].

use std::collections::{HashMap, HashSet};
use std::io::{Read, Seek, SeekFrom};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub mod iso9660;
pub mod udf;

pub type Res<T> = Result<T, String>;

/// Size of a sector (UDF) and the usual size of a block (ISO 9660).
pub const SECTOR: u64 = 2048;
/// The biggest single read (descriptors and folders are read whole).
pub const MAX_READ: u64 = 64 << 20;
/// The most entries an image may list.
pub const MAX_ENTRIES: usize = 1_000_000;
/// The deepest folder nesting.
pub const MAX_DEPTH: usize = 128;
/// The most extents of all files together.
pub const MAX_EXTENTS: usize = 4_000_000;
/// The most bytes of folders all together.
pub const MAX_DIR_TOTAL: u64 = 1 << 30;
/// The most notes that are kept.
const MAX_NOTES: usize = 50;

pub enum Kind {
    Dir,
    File,
    /// The target as written in the image.
    Symlink(String),
}

/// A piece of the data of a file.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Extent {
    /// Bytes of the image.
    Data { offset: u64, len: u64 },
    /// Not recorded: zeros.
    Hole(u64),
}

impl Extent {
    pub fn len(&self) -> u64 {
        match *self {
            Extent::Data { len, .. } | Extent::Hole(len) => len,
        }
    }
}

/// Adds an extent, merging it into the last one when they are adjacent.
pub fn push_extent(list: &mut Vec<Extent>, e: Extent) {
    if e.len() == 0 {
        return;
    }
    match (list.last_mut(), e) {
        (Some(Extent::Hole(a)), Extent::Hole(b)) => *a = a.saturating_add(b),
        (Some(Extent::Data { offset, len }), Extent::Data { offset: o2, len: l2 })
            if offset.checked_add(*len) == Some(o2) =>
        {
            *len = len.saturating_add(l2);
        }
        _ => list.push(e),
    }
}

pub struct Entry {
    /// Names from the root; made safe by [`finalize`].
    pub path: Vec<String>,
    pub kind: Kind,
    /// Size of a file in bytes (never more than its data).
    pub size: u64,
    /// The size the image says, more than `size` when the data is shorter.
    pub declared: u64,
    pub extents: Vec<Extent>,
    /// The data when it sits in the descriptor itself (instead of `extents`).
    pub inline: Option<Vec<u8>>,
    pub mtime: Option<SystemTime>,
}

impl Entry {
    pub fn dir(path: Vec<String>, mtime: Option<SystemTime>) -> Entry {
        Entry { path, kind: Kind::Dir, size: 0, declared: 0, extents: Vec::new(), inline: None, mtime }
    }

    /// A file; `size` is cut to the data there is.
    pub fn file(
        path: Vec<String>,
        size: u64,
        extents: Vec<Extent>,
        inline: Option<Vec<u8>>,
        mtime: Option<SystemTime>,
    ) -> Entry {
        let have = match &inline {
            Some(d) => d.len() as u64,
            None => extents.iter().fold(0u64, |a, e| a.saturating_add(e.len())),
        };
        Entry { path, kind: Kind::File, size: size.min(have), declared: size, extents, inline, mtime }
    }

    pub fn symlink(path: Vec<String>, target: String, mtime: Option<SystemTime>) -> Entry {
        Entry { path, kind: Kind::Symlink(target), size: 0, declared: 0, extents: Vec::new(), inline: None, mtime }
    }

    pub fn is_file(&self) -> bool {
        matches!(self.kind, Kind::File)
    }
}

pub struct Image {
    /// `UDF 2.50`, `ISO 9660 + Joliet`, ...
    pub format: String,
    pub entries: Vec<Entry>,
    /// Things that were left out.
    pub notes: Vec<String>,
    /// Things that went wrong but didn't stop the listing.
    pub warnings: Vec<String>,
}

impl Image {
    pub fn new(format: String) -> Image {
        Image { format, entries: Vec::new(), notes: Vec::new(), warnings: Vec::new() }
    }

    pub fn note(&mut self, text: String) {
        if self.notes.len() < MAX_NOTES {
            self.notes.push(text);
        }
    }

    /// Adds an entry unless there are too many.
    pub fn add(&mut self, e: Entry) -> Res<()> {
        if self.entries.len() >= MAX_ENTRIES {
            return Err(format!("more than {MAX_ENTRIES} entries"));
        }
        self.entries.push(e);
        Ok(())
    }
}

// ---------------------------------------------------------------- reading

/// The image file with its length. All reads of the readers go through here.
pub struct Source<R> {
    inner: R,
    len: u64,
}

impl<R: Read + Seek> Source<R> {
    pub fn new(mut inner: R) -> Res<Source<R>> {
        let len = inner.seek(SeekFrom::End(0)).map_err(|e| e.to_string())?;
        Ok(Source { inner, len })
    }

    pub fn len(&self) -> u64 {
        self.len
    }

    /// Whether `len` bytes at `offset` are inside the file.
    pub fn check(&self, offset: u64, len: u64) -> Res<()> {
        match offset.checked_add(len) {
            Some(end) if end <= self.len => Ok(()),
            _ => Err(format!(
                "the image is truncated: {len} bytes at offset {offset} are past the end of the file ({} bytes)",
                self.len
            )),
        }
    }

    /// Fills `buf` with the bytes at `offset`.
    pub fn fill(&mut self, offset: u64, buf: &mut [u8]) -> Res<()> {
        self.check(offset, buf.len() as u64)?;
        self.inner.seek(SeekFrom::Start(offset)).map_err(|e| e.to_string())?;
        self.inner.read_exact(buf).map_err(|e| e.to_string())
    }

    /// `len` bytes at `offset` (at most [`MAX_READ`]).
    pub fn read_at(&mut self, offset: u64, len: u64) -> Res<Vec<u8>> {
        if len > MAX_READ {
            return Err(format!("a structure of {len} bytes is too big"));
        }
        self.check(offset, len)?;
        let mut buf = vec![0u8; len as usize];
        self.fill(offset, &mut buf)?;
        Ok(buf)
    }
}

/// Reads the bytes an entry's extents describe (at most `limit`), for folders.
pub fn read_data<R: Read + Seek>(
    src: &mut Source<R>,
    size: u64,
    extents: &[Extent],
    inline: &Option<Vec<u8>>,
    limit: u64,
) -> Res<Vec<u8>> {
    if size > limit {
        return Err(format!("a folder of {size} bytes is too big"));
    }
    if let Some(d) = inline {
        return Ok(d[..(size as usize).min(d.len())].to_vec());
    }
    let mut out = Vec::new();
    for e in extents {
        let left = size - out.len() as u64;
        if left == 0 {
            break;
        }
        let n = e.len().min(left);
        match *e {
            Extent::Data { offset, .. } => out.extend(src.read_at(offset, n)?),
            Extent::Hole(_) => out.resize(out.len() + n as usize, 0),
        }
    }
    Ok(out)
}

// ---------------------------------------------------------------- bounds-checked parsing

fn cut() -> String {
    "a descriptor of the image is cut short".to_string()
}

pub fn slice(b: &[u8], off: usize, len: usize) -> Res<&[u8]> {
    off.checked_add(len).and_then(|end| b.get(off..end)).ok_or_else(cut)
}

pub fn le16(b: &[u8], off: usize) -> Res<u16> {
    Ok(u16::from_le_bytes(slice(b, off, 2)?.try_into().map_err(|_| cut())?))
}

pub fn le32(b: &[u8], off: usize) -> Res<u32> {
    Ok(u32::from_le_bytes(slice(b, off, 4)?.try_into().map_err(|_| cut())?))
}

pub fn le64(b: &[u8], off: usize) -> Res<u64> {
    Ok(u64::from_le_bytes(slice(b, off, 8)?.try_into().map_err(|_| cut())?))
}

pub fn byte(b: &[u8], off: usize) -> Res<u8> {
    b.get(off).copied().ok_or_else(cut)
}

/// UTF-16 big endian, bad pairs become U+FFFD.
pub fn utf16be(b: &[u8]) -> String {
    let units = b.chunks_exact(2).map(|c| u16::from_be_bytes([c[0], c[1]]));
    char::decode_utf16(units).map(|r| r.unwrap_or('\u{FFFD}')).collect()
}

// ---------------------------------------------------------------- time

/// Seconds since 1970 of a civil time, `None` when it isn't a real date.
/// `tz_minutes` is the offset of the time from UTC (east is positive).
pub fn unix_time(y: u32, mo: u32, d: u32, h: u32, mi: u32, s: u32, tz_minutes: i64) -> Option<SystemTime> {
    if !(1970..=9999).contains(&y) || !(1..=12).contains(&mo) || !(1..=31).contains(&d) {
        return None;
    }
    if h > 23 || mi > 59 || s > 60 {
        return None;
    }
    // Days since 1970-01-01 (the civil-from-days algorithm of H. Hinnant).
    let (y, m, d) = (i64::from(y) - i64::from(mo <= 2), i64::from(mo), i64::from(d));
    let era = y / 400;
    let yoe = y - era * 400;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    let secs = days * 86_400 + i64::from(h) * 3600 + i64::from(mi) * 60 + i64::from(s) - tz_minutes * 60;
    u64::try_from(secs).ok().map(|s| UNIX_EPOCH + Duration::from_secs(s))
}

// ---------------------------------------------------------------- names

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Platform {
    Unix,
    Mac,
    Windows,
}

impl Platform {
    pub fn current() -> Platform {
        if cfg!(windows) {
            Platform::Windows
        } else if cfg!(target_os = "macos") {
            Platform::Mac
        } else {
            Platform::Unix
        }
    }

    fn ignores_case(self) -> bool {
        self != Platform::Unix
    }
}

const MAX_NAME: usize = 255;

const RESERVED: &[&str] = &["CON", "PRN", "AUX", "NUL"];

fn is_reserved(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or("").trim_end().to_ascii_uppercase();
    RESERVED.contains(&stem.as_str())
        || (stem.len() == 4
            && (stem.starts_with("COM") || stem.starts_with("LPT"))
            && matches!(stem.as_bytes()[3], b'1'..=b'9'))
}

/// Cuts `s` to at most `max` bytes at a character border.
fn cut_to(s: &str, max: usize) -> &str {
    let mut end = max.min(s.len());
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

/// Makes one name of the image a safe file name on `platform`: no separator,
/// NUL or control character, not empty, not `.` or `..`, not longer than 255
/// bytes, and on Windows no forbidden character, trailing dot or space and
/// no reserved device name. Bad characters become `_`.
pub fn clean_name(name: &str, platform: Platform) -> String {
    let windows = platform == Platform::Windows;
    let mut s: String = name
        .chars()
        .map(|c| {
            let bad = c == '/'
                || c.is_control()
                || matches!(c, '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}')
                || (windows && "\\:*?\"<>|".contains(c));
            if bad { '_' } else { c }
        })
        .collect();
    if windows {
        let kept = s.trim_end_matches(['.', ' ']).len();
        let trailing = s.len() - kept;
        s.truncate(kept);
        s.push_str(&"_".repeat(trailing));
    }
    if s.is_empty() || s == "." || s == ".." {
        s = "_".to_string();
    }
    if windows && is_reserved(&s) {
        s.insert(0, '_');
    }
    cut_to(&s, MAX_NAME).to_string()
}

/// `name` with ` (n)` before the extension, cut so that it fits.
fn numbered(name: &str, n: u32) -> String {
    let (stem, ext) = match name.rfind('.') {
        Some(i) if i > 0 => name.split_at(i),
        _ => (name, ""),
    };
    let suffix = format!(" ({n})");
    let room = MAX_NAME.saturating_sub(suffix.len() + ext.len());
    format!("{}{suffix}{ext}", cut_to(stem, room))
}

/// Makes every path safe and unique, in place. The entries must come in
/// depth-first order. Two entries with the same path (the same up to case on
/// Windows and macOS) keep the first and number the later ones.
pub fn finalize(entries: &mut [Entry], platform: Platform) {
    let fold = |s: &str| if platform.ignores_case() { s.to_lowercase() } else { s.to_string() };
    // The final path of every folder, by its path in the image.
    let mut dirs: HashMap<Vec<String>, Vec<String>> = HashMap::new();
    let mut used: HashSet<String> = HashSet::new();
    let mut next: HashMap<String, u32> = HashMap::new();
    for e in entries.iter_mut() {
        let Some((last, parent_raw)) = e.path.split_last() else { continue };
        let mut parent = dirs.get(parent_raw).cloned().unwrap_or_default();
        let mut name = clean_name(last, platform);
        let prefix: String = parent.iter().map(|c| format!("{}/", fold(c))).collect();
        let mut key = format!("{prefix}{}", fold(&name));
        if used.contains(&key) {
            let base = key.clone();
            let mut n = next.get(&base).copied().unwrap_or(2);
            loop {
                let candidate = numbered(&clean_name(last, platform), n);
                key = format!("{prefix}{}", fold(&candidate));
                n += 1;
                if !used.contains(&key) {
                    name = candidate;
                    break;
                }
            }
            next.insert(base, n);
        }
        used.insert(key);
        let raw = std::mem::take(&mut e.path);
        parent.push(name);
        if matches!(e.kind, Kind::Dir) {
            dirs.insert(raw, parent.clone());
        }
        e.path = parent;
    }
}

// ---------------------------------------------------------------- opening

/// Lists the image: UDF when there is one, else ISO 9660. The paths are safe
/// for `platform`.
pub fn list<R: Read + Seek>(src: &mut Source<R>, platform: Platform) -> Res<Image> {
    let mut udf_error = None;
    let mut image = match udf::read(src) {
        Ok(img) => img,
        Err(e) => {
            udf_error = Some(e);
            None
        }
    };
    if image.is_none() {
        match iso9660::read(src) {
            Ok(Some(mut img)) => {
                if let Some(e) = &udf_error {
                    img.warnings.push(format!("can't read the UDF file system ({e}), using ISO 9660"));
                }
                image = Some(img);
            }
            Ok(None) => {
                if let Some(e) = udf_error {
                    return Err(format!("can't read the UDF file system: {e}"));
                }
            }
            Err(e) => {
                return Err(match udf_error {
                    Some(u) => format!("UDF: {u}; ISO 9660: {e}"),
                    None => e,
                });
            }
        }
    }
    let mut image = image.ok_or("not an ISO image (no UDF or ISO 9660 volume descriptors)")?;
    finalize(&mut image.entries, platform);
    Ok(image)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn names(list: &[&str], p: Platform) -> Vec<String> {
        list.iter().map(|n| clean_name(n, p)).collect()
    }

    #[test]
    fn bad_names_are_replaced() {
        let u = Platform::Unix;
        assert_eq!(names(&["", ".", "..", "a/b", "a\0b", "a\nb", "a\u{7f}b"], u), ["_", "_", "_", "a_b", "a_b", "a_b", "a_b"]);
        assert_eq!(clean_name("a\\b:c*d", u), "a\\b:c*d");
        assert_eq!(clean_name("x\u{202E}y", u), "x_y");
        assert_eq!(clean_name("é😀 ok", u), "é😀 ok");
    }

    #[test]
    fn windows_rules() {
        let w = Platform::Windows;
        assert_eq!(clean_name("a\\b:c*d?e\"f<g>h|i", w), "a_b_c_d_e_f_g_h_i");
        assert_eq!(clean_name("name. . ", w), "name____");
        assert_eq!(clean_name("con", w), "_con");
        assert_eq!(clean_name("NUL.txt", w), "_NUL.txt");
        assert_eq!(clean_name("com1", w), "_com1");
        assert_eq!(clean_name("LPT9.x.y", w), "_LPT9.x.y");
        assert_eq!(clean_name("com0", w), "com0");
        assert_eq!(clean_name("console", w), "console");
        assert_eq!(clean_name("con", Platform::Unix), "con");
        assert_eq!(clean_name("...", w), "___");
    }

    #[test]
    fn long_names_are_cut_at_a_character() {
        let n = clean_name(&"é".repeat(200), Platform::Unix);
        assert_eq!(n.len(), 254);
        assert!(clean_name(&"a".repeat(1000), Platform::Unix).len() == 255);
    }

    fn file(path: &[&str]) -> Entry {
        Entry::file(path.iter().map(|s| s.to_string()).collect(), 0, vec![], None, None)
    }

    fn dir(path: &[&str]) -> Entry {
        Entry::dir(path.iter().map(|s| s.to_string()).collect(), None)
    }

    fn paths(e: &[Entry]) -> Vec<String> {
        e.iter().map(|e| e.path.join("/")).collect()
    }

    #[test]
    fn duplicates_are_numbered() {
        let mut e = vec![file(&["a.txt"]), file(&["a.txt"]), file(&["a.txt"]), file(&["b"]), file(&["b"]), file(&[".x"]), file(&[".x"])];
        finalize(&mut e, Platform::Unix);
        assert_eq!(paths(&e), ["a.txt", "a (2).txt", "a (3).txt", "b", "b (2)", ".x", ".x (2)"]);
    }

    #[test]
    fn duplicates_ignore_case_off_unix() {
        let list = || vec![file(&["Readme"]), file(&["README"])];
        let mut e = list();
        finalize(&mut e, Platform::Unix);
        assert_eq!(paths(&e), ["Readme", "README"]);
        for p in [Platform::Windows, Platform::Mac] {
            let mut e = list();
            finalize(&mut e, p);
            assert_eq!(paths(&e), ["Readme", "README (2)"]);
        }
    }

    #[test]
    fn children_follow_their_renamed_folder() {
        let mut e = vec![dir(&["d"]), file(&["d", "x"]), dir(&["d"]), file(&["d", "x"]), file(&["d", "y"])];
        finalize(&mut e, Platform::Unix);
        assert_eq!(paths(&e), ["d", "d/x", "d (2)", "d (2)/x", "d (2)/y"]);
    }

    #[test]
    fn escape_attempts_stay_inside() {
        let mut e = vec![dir(&["..", ".."]), file(&["..", "..", "etc"]), file(&["/abs"]), file(&["a/../b"])];
        e.insert(0, dir(&[".."]));
        finalize(&mut e, Platform::Unix);
        for p in paths(&e) {
            assert!(!p.starts_with('/'));
            assert!(p.split('/').all(|c| c != ".." && c != "." && !c.is_empty()), "{p}");
        }
    }

    #[test]
    fn numbered_fits_the_limit() {
        let n = numbered(&format!("{}.txt", "a".repeat(255 - 4)), 2);
        assert_eq!(n.len(), 255);
        assert!(n.ends_with(" (2).txt"));
    }

    #[test]
    fn extents_merge() {
        let mut l = Vec::new();
        push_extent(&mut l, Extent::Data { offset: 0, len: 10 });
        push_extent(&mut l, Extent::Data { offset: 10, len: 5 });
        push_extent(&mut l, Extent::Hole(3));
        push_extent(&mut l, Extent::Hole(4));
        push_extent(&mut l, Extent::Data { offset: 100, len: 1 });
        push_extent(&mut l, Extent::Hole(0));
        assert_eq!(l, [Extent::Data { offset: 0, len: 15 }, Extent::Hole(7), Extent::Data { offset: 100, len: 1 }]);
    }

    #[test]
    fn time_conversion() {
        let t = |y, mo, d, h, mi, s, tz| unix_time(y, mo, d, h, mi, s, tz).map(|t| t.duration_since(UNIX_EPOCH).unwrap().as_secs());
        assert_eq!(t(1970, 1, 1, 0, 0, 0, 0), Some(0));
        assert_eq!(t(2000, 3, 1, 0, 0, 0, 0), Some(951_868_800));
        assert_eq!(t(2024, 2, 29, 12, 0, 0, 0), Some(1_709_208_000));
        assert_eq!(t(2024, 2, 29, 12, 0, 0, 60), Some(1_709_208_000 - 3600));
        assert_eq!(t(1969, 1, 1, 0, 0, 0, 0), None);
        assert_eq!(t(2000, 13, 1, 0, 0, 0, 0), None);
        assert_eq!(t(2000, 0, 0, 0, 0, 0, 0), None);
    }

    #[test]
    fn source_checks_bounds() {
        let mut s = Source::new(Cursor::new(vec![1u8; 100])).unwrap();
        assert_eq!(s.read_at(90, 10).unwrap().len(), 10);
        assert!(s.read_at(91, 10).unwrap_err().contains("truncated"));
        assert!(s.read_at(u64::MAX, 2).unwrap_err().contains("truncated"));
        assert!(s.read_at(0, MAX_READ + 1).is_err());
    }

    #[test]
    fn parsing_helpers_check_bounds() {
        let b = [1u8, 2, 3, 4, 5];
        assert_eq!(le32(&b, 0).unwrap(), 0x04030201);
        assert!(le32(&b, 2).is_err());
        assert!(le16(&b, usize::MAX).is_err());
        assert!(slice(&b, 5, 0).is_ok());
        assert!(slice(&b, 6, 0).is_err());
        assert_eq!(utf16be(&[0, 0x41, 0xD8, 0x3D, 0xDE, 0x00]), "A😀");
        assert_eq!(utf16be(&[0xD8, 0x3D, 0, 0x41]), "\u{FFFD}A");
    }

    #[test]
    fn not_an_image() {
        let mut s = Source::new(Cursor::new(vec![0u8; 100_000])).unwrap();
        let e = list(&mut s, Platform::Unix).err().unwrap();
        assert!(e.contains("not an ISO"), "{e}");
    }
}

/// Images built in memory for the tests of the readers.
#[cfg(test)]
pub mod testing {
    use super::*;
    use std::io::Cursor;

    /// An image as a list of pieces at offsets; the rest is zeros.
    #[derive(Default, Clone)]
    pub struct Img {
        pub patches: Vec<(u64, Vec<u8>)>,
    }

    impl Img {
        pub fn put(&mut self, offset: u64, data: &[u8]) {
            self.patches.push((offset, data.to_vec()));
        }

        /// The whole image, a whole number of sectors long.
        pub fn dense(&self) -> Vec<u8> {
            let end = self.patches.iter().map(|(o, d)| o + d.len() as u64).max().unwrap_or(0);
            let mut v = vec![0u8; (end.div_ceil(SECTOR) * SECTOR) as usize];
            for (o, d) in &self.patches {
                v[*o as usize..*o as usize + d.len()].copy_from_slice(d);
            }
            v
        }

        /// A reader of `len` bytes that never allocates them.
        pub fn sparse(&self, len: u64) -> Sparse {
            Sparse { len, pos: 0, patches: self.patches.clone() }
        }
    }

    pub struct Sparse {
        len: u64,
        pos: u64,
        patches: Vec<(u64, Vec<u8>)>,
    }

    impl Read for Sparse {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            let n = (buf.len() as u64).min(self.len.saturating_sub(self.pos)) as usize;
            buf[..n].fill(0);
            for (o, d) in &self.patches {
                let (lo, hi) = ((*o).max(self.pos), (o + d.len() as u64).min(self.pos + n as u64));
                if lo < hi {
                    buf[(lo - self.pos) as usize..(hi - self.pos) as usize].copy_from_slice(&d[(lo - o) as usize..(hi - o) as usize]);
                }
            }
            self.pos += n as u64;
            Ok(n)
        }
    }

    impl Seek for Sparse {
        fn seek(&mut self, to: SeekFrom) -> std::io::Result<u64> {
            self.pos = match to {
                SeekFrom::Start(p) => p,
                SeekFrom::End(d) => self.len.checked_add_signed(d).ok_or(std::io::ErrorKind::InvalidInput)?,
                SeekFrom::Current(d) => self.pos.checked_add_signed(d).ok_or(std::io::ErrorKind::InvalidInput)?,
            };
            Ok(self.pos)
        }
    }

    /// `(path, kind letter, size)` of every entry.
    pub fn summary(image: &Image) -> Vec<(String, char, u64)> {
        image
            .entries
            .iter()
            .map(|e| {
                let k = match e.kind {
                    Kind::Dir => 'd',
                    Kind::File => 'f',
                    Kind::Symlink(_) => 'l',
                };
                (e.path.join("/"), k, e.size)
            })
            .collect()
    }

    pub fn file_data<R: Read + Seek>(src: &mut Source<R>, e: &Entry) -> Vec<u8> {
        read_data(src, e.size, &e.extents, &e.inline, MAX_READ).unwrap()
    }

    pub fn find<'a>(image: &'a Image, path: &str) -> &'a Entry {
        image.entries.iter().find(|e| e.path.join("/") == path).unwrap_or_else(|| panic!("{path} is not listed"))
    }

    /// Runs the reader on many damaged copies of `bytes`: nothing may panic or hang.
    pub fn fuzz(bytes: &[u8], rounds: usize) {
        let used: Vec<usize> = (0..bytes.len() / 2048).filter(|s| bytes[s * 2048..(s + 1) * 2048].iter().any(|&b| b != 0)).collect();
        let mut seed = 0x2545F4914F6CDD1Du64;
        let mut next = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        for round in 0..rounds {
            let mut v = bytes.to_vec();
            for _ in 0..1 + next() % 6 {
                let sector = used[(next() % used.len() as u64) as usize];
                let at = sector * 2048 + (next() % 2048) as usize;
                match next() % 4 {
                    0 => v[at] = next() as u8,
                    1 => v[at] ^= 1 << (next() % 8),
                    2 => v[at] = 0xFF,
                    _ => v[at] = 0,
                }
            }
            if round % 10 == 0 {
                v.truncate((next() % v.len() as u64) as usize);
            }
            if let Ok(mut src) = Source::new(Cursor::new(v)) {
                let _ = list(&mut src, Platform::Unix);
            }
        }
    }
}
