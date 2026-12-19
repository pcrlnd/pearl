//! The files of the VIDEO_TS folder of a DVD, from an ISO image or a folder.

use crate::iso::{self, Extent, Platform, Res, Source};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

/// Sector size of a DVD.
pub const SECTOR: u64 = 2048;
/// Biggest IFO or BUP file that is read (real ones are well under 1 MB).
const MAX_IFO: u64 = 8 << 20;
/// A title set has at most this many VOB files (`VTS_01_1.VOB` .. `VTS_01_9.VOB`).
const MAX_VOB_PARTS: usize = 9;

/// Where the bytes of a file are.
enum Data {
    Path(PathBuf),
    Extents(Vec<Extent>),
    Inline(Vec<u8>),
}

struct DiscFile {
    /// Upper case.
    name: String,
    size: u64,
    data: Data,
}

/// The files of VIDEO_TS of one DVD. `R` is the reader of the ISO image.
pub struct Disc<R> {
    files: Vec<DiscFile>,
    iso: Option<Source<R>>,
    open: Option<(usize, File)>,
    /// Name of the image format (`UDF 1.02`), empty for a folder.
    pub format: String,
    /// Problems the image reader found.
    pub warnings: Vec<String>,
}

/// The VOB files of a title set, as one continuous run of sectors.
pub struct Vobs {
    /// File index and number of sectors of every part.
    parts: Vec<(usize, u64)>,
    pub sectors: u64,
}

impl Disc<File> {
    /// Opens an ISO file or a folder (the one with VIDEO_TS in it, or VIDEO_TS itself).
    pub fn open(path: &Path) -> Res<Disc<File>> {
        if path.is_dir() {
            return Disc::from_folder(path);
        }
        let file = File::open(path).map_err(|e| format!("can't open the image: {e}"))?;
        Disc::from_image(Source::new(file)?)
    }
}

impl<R> Disc<R> {
    /// A folder with VIDEO_TS in it, or VIDEO_TS itself (names in any case).
    pub fn from_folder(path: &Path) -> Res<Disc<R>> {
        let is_video_ts = |p: &Path| p.file_name().is_some_and(|n| n.to_string_lossy().eq_ignore_ascii_case("VIDEO_TS"));
        let dir = if is_video_ts(path) {
            path.to_path_buf()
        } else {
            let entries = std::fs::read_dir(path).map_err(|e| format!("can't read the folder: {e}"))?;
            let found = entries
                .flatten()
                .map(|e| e.path())
                .find(|p| is_video_ts(p) && p.is_dir());
            found.ok_or("no VIDEO_TS folder found")?
        };
        let mut files = Vec::new();
        for e in std::fs::read_dir(&dir).map_err(|e| format!("can't read the VIDEO_TS folder: {e}"))?.flatten() {
            let Ok(meta) = std::fs::metadata(e.path()) else { continue };
            if meta.is_file() {
                let name = e.file_name().to_string_lossy().to_ascii_uppercase();
                files.push(DiscFile { name, size: meta.len(), data: Data::Path(e.path()) });
            }
        }
        Ok(Disc { files, iso: None, open: None, format: String::new(), warnings: Vec::new() })
    }
}

impl<R: Read + Seek> Disc<R> {
    /// The VIDEO_TS folder of an ISO image.
    pub fn from_image(mut src: Source<R>) -> Res<Disc<R>> {
        let image = iso::list(&mut src, Platform::current())?;
        let mut files = Vec::new();
        for e in image.entries.iter().filter(|e| e.is_file()) {
            if e.path.len() == 2 && e.path[0].eq_ignore_ascii_case("VIDEO_TS") {
                let data = match &e.inline {
                    Some(d) => Data::Inline(d[..(e.size as usize).min(d.len())].to_vec()),
                    None => Data::Extents(e.extents.clone()),
                };
                files.push(DiscFile { name: e.path[1].to_ascii_uppercase(), size: e.size, data });
            }
        }
        if files.is_empty() {
            return Err("no VIDEO_TS folder found in the image".to_string());
        }
        Ok(Disc { files, iso: Some(src), open: None, format: image.format, warnings: image.warnings })
    }

    fn find(&self, name: &str) -> Option<usize> {
        self.files.iter().position(|f| f.name == name)
    }

    /// The whole content of a small file, `None` when there is no such file.
    pub fn read_file(&mut self, name: &str) -> Option<Res<Vec<u8>>> {
        let idx = self.find(name)?;
        let size = self.files[idx].size;
        if size > MAX_IFO {
            return Some(Err(format!("{name} is too big ({size} bytes)")));
        }
        let mut buf = vec![0u8; size as usize];
        Some(self.read_at(idx, 0, &mut buf).map(|()| buf))
    }

    /// The VOB files of title set `vts` (`VTS_01_1.VOB`, `_2`, ...), at least one.
    pub fn vobs(&self, vts: u8) -> Res<Vobs> {
        let mut parts = Vec::new();
        for n in 1..=MAX_VOB_PARTS {
            match self.find(&format!("VTS_{vts:02}_{n}.VOB")) {
                Some(idx) => parts.push((idx, self.files[idx].size / SECTOR)),
                None => break,
            }
        }
        let sectors = parts.iter().map(|p| p.1).sum();
        if sectors == 0 {
            return Err(format!("VTS_{vts:02}_1.VOB is missing"));
        }
        Ok(Vobs { parts, sectors })
    }

    /// Reads whole sectors, starting at sector `start` of the title set's VOB data, until `buf` is full.
    pub fn read_sectors(&mut self, vobs: &Vobs, start: u64, buf: &mut [u8]) -> Res<()> {
        let want = buf.len() as u64;
        if start.checked_mul(SECTOR).and_then(|b| b.checked_add(want)).is_none_or(|end| end > vobs.sectors * SECTOR) {
            return Err("a cell is past the end of the VOB files".to_string());
        }
        let (mut pos, mut done) = (start * SECTOR, 0usize);
        for &(idx, sectors) in &vobs.parts {
            let bytes = sectors * SECTOR;
            if pos >= bytes {
                pos -= bytes;
                continue;
            }
            let n = ((bytes - pos) as usize).min(buf.len() - done);
            self.read_at(idx, pos, &mut buf[done..done + n])?;
            done += n;
            pos = 0;
            if done == buf.len() {
                break;
            }
        }
        Ok(())
    }

    /// Fills `buf` from `offset` of file `idx`.
    fn read_at(&mut self, idx: usize, offset: u64, buf: &mut [u8]) -> Res<()> {
        let file = &self.files[idx];
        if offset.checked_add(buf.len() as u64).is_none_or(|end| end > file.size) {
            return Err(format!("{} is shorter than its IFO says", file.name));
        }
        match &file.data {
            Data::Inline(d) => {
                buf.copy_from_slice(&d[offset as usize..offset as usize + buf.len()]);
                Ok(())
            }
            Data::Path(p) => {
                if self.open.as_ref().is_none_or(|(i, _)| *i != idx) {
                    let f = File::open(p).map_err(|e| format!("can't open {}: {e}", file.name))?;
                    self.open = Some((idx, f));
                }
                let (_, f) = self.open.as_mut().ok_or("no open file")?;
                f.seek(SeekFrom::Start(offset)).map_err(|e| e.to_string())?;
                f.read_exact(buf).map_err(|e| format!("can't read {}: {e}", file.name))
            }
            Data::Extents(list) => {
                let src = self.iso.as_mut().ok_or("no image")?;
                let (mut skip, mut done) = (offset, 0usize);
                for x in list {
                    let len = x.len();
                    if skip >= len {
                        skip -= len;
                        continue;
                    }
                    let n = ((len - skip) as usize).min(buf.len() - done);
                    match *x {
                        Extent::Data { offset: at, .. } => src.fill(at + skip, &mut buf[done..done + n])?,
                        Extent::Hole(_) => buf[done..done + n].fill(0),
                    }
                    done += n;
                    skip = 0;
                    if done == buf.len() {
                        return Ok(());
                    }
                }
                if done == buf.len() { Ok(()) } else { Err(format!("{} is shorter than its IFO says", file.name)) }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("pearl_dvd_disc_{}_{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn folder_with_any_case_and_vob_parts() {
        let dir = scratch("folder");
        let vt = dir.join("dvd").join("Video_TS");
        std::fs::create_dir_all(&vt).unwrap();
        std::fs::write(vt.join("video_ts.ifo"), b"hello").unwrap();
        let mut a = vec![1u8; 4096];
        a[2048] = 7;
        std::fs::write(vt.join("VTS_01_1.VOB"), &a).unwrap();
        std::fs::write(vt.join("vts_01_2.vob"), vec![9u8; 2048]).unwrap();
        for p in [dir.join("dvd"), vt.clone()] {
            let mut d: Disc<Cursor<Vec<u8>>> = Disc::from_folder(&p).unwrap();
            assert_eq!(d.read_file("VIDEO_TS.IFO").unwrap().unwrap(), b"hello");
            assert!(d.read_file("NOPE.IFO").is_none());
            let v = d.vobs(1).unwrap();
            assert_eq!(v.sectors, 3);
            let mut buf = vec![0u8; 2 * 2048];
            d.read_sectors(&v, 1, &mut buf).unwrap();
            assert_eq!((buf[0], buf[2048]), (7, 9));
            assert!(d.read_sectors(&v, 2, &mut buf).is_err());
            assert!(d.vobs(2).is_err());
        }
        assert!(Disc::<Cursor<Vec<u8>>>::from_folder(&dir).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
