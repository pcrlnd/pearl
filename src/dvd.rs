//! DVDs: the titles from the IFO files, which of them to remux, and copying the data of a title
//! (with a continuous timeline) out of the VOB files.

pub mod disc;
pub mod ifo;
pub mod vob;
pub mod vobsub;

use disc::{Disc, SECTOR};
use ifo::{AudioAttr, Cell, Pgc, SubAttr, Video, Vts};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io::{BufWriter, Read, Seek, Write};
use std::path::Path;

pub type Res<T> = Result<T, String>;

/// Sectors read at once while copying.
const CHUNK_SECTORS: u64 = 1024;
/// How many cells are checked for encryption, and how many places in each.
const SAMPLE_CELLS: usize = 8;
const SAMPLE_PLACES: u64 = 3;
const SAMPLE_SECTORS: u64 = 16;
/// 90 kHz ticks per second.
const TICKS: f64 = 90_000.0;

/// An audio stream the title uses.
#[derive(Debug, Clone)]
pub struct AudioTrack {
    pub attr: AudioAttr,
    /// Stream number n: the stream id is 0xC0 + n (MPEG), 0x80 + n (AC-3), 0x88 + n (DTS), 0xA0 + n (LPCM).
    pub stream: u8,
}

/// A subpicture stream the title uses.
#[derive(Debug, Clone)]
pub struct SubTrack {
    pub attr: SubAttr,
    /// Stream numbers (substream id 0x20 + n) for 4:3 and for 16:9 video.
    pub stream_43: u8,
    pub stream_wide: u8,
}

/// A title of the disc.
#[derive(Debug, Clone)]
pub struct Title {
    /// The DVD title number, from 1.
    pub number: usize,
    pub vts: u8,
    pub ms: u64,
    /// The cells to play, angle 1 only.
    pub cells: Vec<Cell>,
    /// Index into `cells` where each chapter starts.
    pub chapters: Vec<usize>,
    pub video: Video,
    pub audio: Vec<AudioTrack>,
    pub subs: Vec<SubTrack>,
    pub palette: [u32; 16],
}

impl Title {
    /// The cells as `(title set, VOB id, cell id)`.
    fn keys(&self) -> Vec<(u8, u16, u8)> {
        self.cells.iter().map(|c| (self.vts, c.vob_id, c.cell_id)).collect()
    }
}

/// The disc with its titles. A title the IFO files don't describe properly is an `Err`.
pub struct Dvd<R> {
    pub disc: Disc<R>,
    pub titles: Vec<Res<Title>>,
}

/// Parses `base.IFO`, or `base.BUP` when that is missing or broken.
fn load<R: Read + Seek, T>(disc: &mut Disc<R>, base: &str, parse: impl Fn(Vec<u8>) -> Res<T>) -> Res<Vec<T>> {
    let mut found = Vec::new();
    let mut first_error = None;
    for ext in ["IFO", "BUP"] {
        match disc.read_file(&format!("{base}.{ext}")) {
            Some(Ok(data)) => match parse(data) {
                Ok(v) => found.push(v),
                Err(e) => {
                    first_error.get_or_insert(format!("{base}.{ext}: {e}"));
                }
            },
            Some(Err(e)) => {
                first_error.get_or_insert(format!("{base}.{ext}: {e}"));
            }
            None => {}
        }
    }
    if found.is_empty() {
        return Err(first_error.unwrap_or_else(|| format!("{base}.IFO is missing, this is not a DVD")));
    }
    Ok(found)
}

impl<R: Read + Seek> Dvd<R> {
    pub fn open(mut disc: Disc<R>) -> Res<Dvd<R>> {
        let vmg = load(&mut disc, "VIDEO_TS", |d| ifo::parse_vmg(&d))?.swap_remove(0);
        let mut sets: BTreeMap<u8, Res<Vec<Vts>>> = BTreeMap::new();
        let mut titles = Vec::new();
        for (i, entry) in vmg.iter().enumerate() {
            let set = sets.entry(entry.vts).or_insert_with(|| load(&mut disc, &format!("VTS_{:02}_0", entry.vts), Vts::parse));
            titles.push(match set {
                Err(e) => Err(e.clone()),
                Ok(candidates) => build_from_any(i + 1, entry.ttn as usize, entry.vts, candidates),
            });
        }
        Ok(Dvd { disc, titles })
    }
}

/// Builds a title from the first of the IFO and BUP copies that is fine.
fn build_from_any(number: usize, ttn: usize, vts_number: u8, candidates: &[Vts]) -> Res<Title> {
    let mut first_error = None;
    for vts in candidates {
        match build_title(number, ttn, vts_number, vts) {
            Ok(t) => return Ok(t),
            Err(e) => {
                first_error.get_or_insert(e);
            }
        }
    }
    Err(first_error.unwrap_or_default())
}

fn build_title(number: usize, ttn: usize, vts_number: u8, vts: &Vts) -> Res<Title> {
    let ptts = vts.ptts(ttn)?;
    if ptts.is_empty() {
        return Err("the title has no chapters".to_string());
    }
    // The distinct PGCs in order, each with the map from its cell numbers to the title's cells.
    let mut pgcs: Vec<(u16, Pgc, Vec<usize>)> = Vec::new();
    let mut cells: Vec<Cell> = Vec::new();
    for &(pgcn, _) in &ptts {
        if pgcs.iter().any(|p| p.0 == pgcn) {
            continue;
        }
        let pgc = vts.pgc(pgcn as usize)?;
        let mut map = Vec::new();
        let mut block_first: Option<usize> = None;
        for c in &pgc.cells {
            match (c.block_type == 1 && c.block_mode != 0, block_first) {
                (true, None) if c.block_mode == 1 => {
                    block_first = Some(cells.len());
                    map.push(cells.len());
                    cells.push(*c);
                }
                (true, Some(first)) if c.block_mode != 1 => {
                    map.push(first);
                    if c.block_mode == 3 {
                        block_first = None;
                    }
                }
                _ => {
                    map.push(cells.len());
                    cells.push(*c);
                }
            }
        }
        pgcs.push((pgcn, pgc, map));
    }
    if cells.is_empty() {
        return Err("the title has no cells".to_string());
    }
    let mut chapters = Vec::new();
    for &(pgcn, pgn) in &ptts {
        let (_, pgc, map) = pgcs.iter().find(|p| p.0 == pgcn).ok_or("no PGC")?;
        let entry = pgc.programs.get((pgn as usize).wrapping_sub(1)).ok_or("a chapter refers to a program that doesn't exist")?;
        let cell = map.get((*entry as usize).wrapping_sub(1)).ok_or("a chapter refers to a cell that doesn't exist")?;
        chapters.push(*cell);
    }
    let mut ms: u64 = pgcs.iter().map(|p| p.1.ms).sum();
    if ms == 0 {
        ms = cells.iter().map(|c| c.ms).sum();
    }
    let mut audio = Vec::new();
    for (k, attr) in vts.audio.iter().enumerate() {
        if let Some(stream) = pgcs.iter().find_map(|p| p.1.audio[k]) {
            audio.push(AudioTrack { attr: attr.clone(), stream });
        }
    }
    let mut subs = Vec::new();
    for (k, attr) in vts.subs.iter().enumerate() {
        if let Some((stream_43, stream_wide)) = pgcs.iter().find_map(|p| p.1.subs[k]) {
            subs.push(SubTrack { attr: attr.clone(), stream_43, stream_wide });
        }
    }
    let palette = pgcs[0].1.palette;
    Ok(Title { number, vts: vts_number, ms, cells, chapters, video: vts.video, audio, subs, palette })
}

// ---------------------------------------------------------------- choosing titles

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Mode {
    Auto,
    Series,
    Movie,
}

impl Mode {
    pub fn parse(s: &str) -> Option<Mode> {
        match s {
            "auto" => Some(Mode::Auto),
            "series" => Some(Mode::Series),
            "movie" => Some(Mode::Movie),
            _ => None,
        }
    }
}

/// `2`, `2 and 3`, `2, 3 and 4`
fn number_list(numbers: &[usize]) -> String {
    match numbers {
        [] => String::new(),
        [one] => one.to_string(),
        [rest @ .., last] => format!("{} and {last}", rest.iter().map(usize::to_string).collect::<Vec<_>>().join(", ")),
    }
}

/// For every title `None` when it is wanted, else why not.
pub fn verdicts(titles: &[Res<Title>], mode: Mode, min_seconds: u64) -> Vec<Option<String>> {
    let mut out: Vec<Option<String>> = vec![None; titles.len()];
    for (i, t) in titles.iter().enumerate() {
        out[i] = match t {
            Err(e) => Some(format!("unreadable: {e}")),
            Ok(_) if mode == Mode::Series && i == 0 => Some("the first title of a series disc (all episodes in one)".to_string()),
            Ok(t) if t.ms < min_seconds * 1000 => Some(format!("shorter than {min_seconds} seconds")),
            Ok(_) => None,
        };
    }
    if mode != Mode::Auto {
        return out;
    }
    let sets: Vec<Option<BTreeSet<(u8, u16, u8)>>> = titles.iter().map(|t| t.as_ref().ok().map(|t| t.keys().into_iter().collect())).collect();
    let alive: Vec<usize> = (0..titles.len()).filter(|&i| out[i].is_none()).collect();
    let mut unique = Vec::new();
    for &i in &alive {
        let same = |j: &usize| titles[*j].as_ref().ok().zip(titles[i].as_ref().ok()).is_some_and(|(a, b)| a.keys() == b.keys());
        match (0..i).find(same) {
            Some(j) => out[i] = Some(format!("the same as title {}", j + 1)),
            None => unique.push(i),
        }
    }
    for &i in &unique {
        let Some(whole) = &sets[i] else { continue };
        let parts: Vec<usize> = unique
            .iter()
            .copied()
            .filter(|&j| j != i && sets[j].as_ref().is_some_and(|s| !s.is_empty() && s.is_subset(whole)))
            .collect();
        let union: BTreeSet<_> = parts.iter().filter_map(|&j| sets[j].as_ref()).flatten().copied().collect();
        if parts.len() >= 2 && union == *whole {
            let numbers: Vec<usize> = parts.iter().map(|j| j + 1).collect();
            out[i] = Some(format!("plays titles {} together", number_list(&numbers)));
        }
    }
    out
}

// ---------------------------------------------------------------- copying

/// What copying a title produced besides the VOB.
pub struct Copied {
    /// The timeline position (90 kHz) of the first VOBU of each cell that has data, by cell index.
    pub starts: Vec<(usize, i64)>,
    /// What is 0 in the MKV: the lowest audio or video timestamp (90 kHz).
    pub zero: i64,
    /// The subpicture units `(pts, position in the .sub file)` per substream id.
    pub subs: BTreeMap<u8, Vec<(u64, u64)>>,
    /// Sectors that were not valid packs.
    pub bad: u64,
}

/// Fails when the data looks CSS encrypted.
fn check_encryption<R: Read + Seek>(disc: &mut Disc<R>, vobs: &disc::Vobs, cells: &[Cell]) -> Res<()> {
    let step = cells.len().div_ceil(SAMPLE_CELLS).max(1);
    for c in cells.iter().step_by(step) {
        let (first, last) = (u64::from(c.first), u64::from(c.last));
        for place in 0..SAMPLE_PLACES {
            let at = first + (last - first) * place / (SAMPLE_PLACES - 1).max(1);
            let n = SAMPLE_SECTORS.min(last + 1 - at);
            let mut buf = vec![0u8; (n * SECTOR) as usize];
            disc.read_sectors(vobs, at, &mut buf)?;
            if buf.chunks_exact(SECTOR as usize).any(vob::is_scrambled) {
                return Err("the DVD is encrypted (CSS), pearl can't read it".to_string());
            }
        }
    }
    Ok(())
}

/// Copies the cells of `title` into one VOB at `vob_path` with a continuous timeline; subpictures go
/// to `sub_path` (created only when there are some). `progress` gets 0.0 to 1.0.
pub fn copy_title<R: Read + Seek>(
    disc: &mut Disc<R>,
    title: &Title,
    vob_path: &Path,
    sub_path: &Path,
    progress: &mut dyn FnMut(f64),
) -> Res<Copied> {
    let vobs = disc.vobs(title.vts)?;
    for (i, c) in title.cells.iter().enumerate() {
        if c.last < c.first {
            return Err(format!("cell {} ends before it starts", i + 1));
        }
        if u64::from(c.last) >= vobs.sectors {
            return Err(format!("cell {} is past the end of the VOB files", i + 1));
        }
    }
    check_encryption(disc, &vobs, &title.cells)?;
    let total: u64 = title.cells.iter().map(|c| u64::from(c.last - c.first) + 1).sum();
    let io = |e: std::io::Error| e.to_string();
    let mut out = BufWriter::with_capacity(1 << 20, File::create(vob_path).map_err(|e| format!("can't create the temporary file: {e}"))?);
    let mut sub: Option<BufWriter<File>> = None;
    let mut sub_pos = 0u64;
    let mut subs: BTreeMap<u8, Vec<(u64, u64)>> = BTreeMap::new();
    let mut timeline = vob::Timeline::new();
    let mut buf = vec![0u8; (CHUNK_SECTORS * SECTOR) as usize];
    let mut done = 0u64;
    for (index, cell) in title.cells.iter().enumerate() {
        timeline.start_cell(index);
        let filter = (cell.interleaved || cell.block_type == 1).then_some((cell.vob_id, cell.cell_id));
        let (mut at, last) = (u64::from(cell.first), u64::from(cell.last));
        while at <= last {
            let n = CHUNK_SECTORS.min(last + 1 - at);
            let chunk = &mut buf[..(n * SECTOR) as usize];
            disc.read_sectors(&vobs, at, chunk)?;
            for sector in chunk.chunks_exact_mut(SECTOR as usize) {
                match timeline.feed(sector, filter) {
                    vob::Action::Drop => {}
                    vob::Action::Data => out.write_all(sector).map_err(io)?,
                    vob::Action::Sub { stream, pts } => {
                        if sub.is_none() {
                            let f = File::create(sub_path).map_err(|e| format!("can't create the temporary file: {e}"))?;
                            sub = Some(BufWriter::new(f));
                        }
                        if let Some(w) = sub.as_mut() {
                            w.write_all(sector).map_err(io)?;
                        }
                        let units = subs.entry(stream).or_default();
                        if let Some(p) = pts {
                            units.push((p, sub_pos));
                        }
                        sub_pos += SECTOR;
                    }
                }
            }
            at += n;
            done += n;
            progress(done as f64 / total as f64);
        }
    }
    out.flush().map_err(io)?;
    if let Some(w) = sub.as_mut() {
        w.flush().map_err(io)?;
    }
    let zero = timeline.min_pts.ok_or("the title has no audio or video data")? as i64;
    Ok(Copied { starts: timeline.starts, zero, subs, bad: timeline.bad })
}

/// The start of each chapter in seconds in the MKV. A chapter whose cell has no data is left out;
/// the first chapter starts at 0.
pub fn chapter_times(title: &Title, starts: &[(usize, i64)], zero: i64) -> Vec<f64> {
    let first_cell = starts.first().map(|s| s.0);
    title
        .chapters
        .iter()
        .filter_map(|&cell| {
            let start = starts.iter().find(|s| s.0 == cell)?.1;
            Some(if Some(cell) == first_cell { 0.0 } else { ((start - zero) as f64 / TICKS).max(0.0) })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::ifo::testing::*;
    use super::*;
    use std::io::Cursor;
    use std::path::PathBuf;

    fn title(number: usize, ms: u64, cells: &[(u16, u8)]) -> Res<Title> {
        let cells: Vec<Cell> = cells
            .iter()
            .map(|&(vob_id, cell_id)| Cell { vob_id, cell_id, first: 0, last: 0, block_mode: 0, block_type: 0, interleaved: false, ms: 0 })
            .collect();
        Ok(Title {
            number,
            vts: 1,
            ms,
            chapters: vec![0],
            cells,
            video: Video { mpeg2: true, pal: true, wide: false, width: 720, height: 576 },
            audio: vec![],
            subs: vec![],
            palette: [0; 16],
        })
    }

    fn reasons(v: &[Option<String>]) -> Vec<Option<&str>> {
        v.iter().map(|r| r.as_deref()).collect()
    }

    #[test]
    fn modes() {
        let t = vec![title(1, 600_000, &[(1, 1)]), title(2, 60_000, &[(2, 1)]), title(3, 300_000, &[(3, 1)])];
        let v = verdicts(&t, Mode::Movie, 120);
        assert_eq!(reasons(&v), [None, Some("shorter than 120 seconds"), None]);
        assert_eq!(reasons(&verdicts(&t, Mode::Movie, 0)), [None, None, None]);
        let v = verdicts(&t, Mode::Series, 120);
        assert_eq!(v[0].as_deref(), Some("the first title of a series disc (all episodes in one)"));
        assert_eq!(v[2], None);
    }

    #[test]
    fn auto_skips_play_all_and_duplicates() {
        let t = vec![
            title(1, 900_000, &[(1, 1), (1, 2), (1, 3)]),
            title(2, 300_000, &[(1, 1)]),
            title(3, 300_000, &[(1, 2)]),
            title(4, 300_000, &[(1, 3)]),
            title(5, 300_000, &[(1, 3)]),
            title(6, 30_000, &[(1, 4)]),
        ];
        let v = verdicts(&t, Mode::Auto, 120);
        assert_eq!(v[0].as_deref(), Some("plays titles 2, 3 and 4 together"));
        assert_eq!(reasons(&v[1..4]), [None, None, None]);
        assert_eq!(v[4].as_deref(), Some("the same as title 4"));
        assert_eq!(v[5].as_deref(), Some("shorter than 120 seconds"));
        // Short parts don't count: the title is a movie then.
        let t = vec![title(1, 900_000, &[(1, 1), (1, 2)]), title(2, 30_000, &[(1, 1)]), title(3, 30_000, &[(1, 2)])];
        assert_eq!(verdicts(&t, Mode::Auto, 120)[0], None);
        // One part is not enough, a part that is not all of it neither.
        let t = vec![title(1, 900_000, &[(1, 1), (1, 2)]), title(2, 300_000, &[(1, 1)]), title(3, 300_000, &[(1, 5)])];
        assert_eq!(verdicts(&t, Mode::Auto, 120)[0], None);
        // Another title set with the same ids is not the same cell.
        let mut other = title(2, 300_000, &[(1, 1)]).unwrap();
        other.vts = 2;
        let t = vec![title(1, 900_000, &[(1, 1)]), Ok(other)];
        assert_eq!(reasons(&verdicts(&t, Mode::Auto, 120)), [None, None]);
        assert_eq!(number_list(&[7]), "7");
    }

    #[test]
    fn broken_titles_are_skipped() {
        let t = vec![Err("bad".to_string()), title(2, 300_000, &[(1, 1)])];
        let v = verdicts(&t, Mode::Movie, 0);
        assert_eq!(v[0].as_deref(), Some("unreadable: bad"));
        assert_eq!(v[1], None);
    }

    #[test]
    fn chapter_times_use_the_new_timeline() {
        let mut t = title(1, 0, &[(1, 1), (1, 2), (1, 3)]).unwrap();
        t.chapters = vec![0, 1, 2];
        let starts = [(0, 180_000), (1, 180_000 + 90_000 * 60), (2, 180_000 + 90_000 * 120)];
        // audio starts 0.1 s before the first VOBU
        let times = chapter_times(&t, &starts, 180_000 - 9000);
        assert_eq!(times.len(), 3);
        assert_eq!(times[0], 0.0);
        assert!((times[1] - 60.1).abs() < 1e-9 && (times[2] - 120.1).abs() < 1e-9);
        // a cell without data drops its chapter
        assert_eq!(chapter_times(&t, &starts[..2], 180_000).len(), 2);
    }

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("pearl_dvd_{}_{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn cell(vob: u16, cell: u8, first: u32, last: u32, cat: u8) -> TestCell {
        TestCell { vob, cell, first, last, cat }
    }

    #[test]
    fn titles_from_ifo_files_with_angles_and_bup() {
        let dir = scratch("titles");
        let vt = dir.join("VIDEO_TS");
        std::fs::create_dir_all(&vt).unwrap();
        std::fs::write(vt.join("VIDEO_TS.IFO"), vmg(&[(1, 1), (1, 2), (1, 9)])).unwrap();
        let pgc1 = TestPgc {
            cells: vec![
                cell(1, 1, 0, 9, 0),
                cell(1, 2, 10, 19, 0x50),
                cell(1, 3, 20, 29, 0x90),
                cell(1, 4, 30, 39, 0xD0),
                cell(1, 5, 40, 49, 0),
            ],
            programs: vec![1, 2, 5],
            audio: vec![(0, 0), (1, 1)],
            subs: vec![(0, 2, 3)],
        };
        let pgc2 = TestPgc { cells: vec![cell(2, 1, 50, 59, 0)], programs: vec![1], audio: vec![], subs: vec![] };
        let attr = [[0x04, 0xC1, b'h', b'u', 0, 0, 0, 0], [0x04, 0xC1, b'e', b'n', 0, 3, 0, 0]];
        let good = vts(&attr, &[[0x04, 0, b'h', b'u', 0, 9]], &[vec![(1, 1), (1, 2), (1, 3)], vec![(2, 1)]], &[pgc1, pgc2]);
        // The IFO is broken, the BUP is fine.
        let mut broken = good.clone();
        broken[0] = b'X';
        std::fs::write(vt.join("VTS_01_0.IFO"), &broken).unwrap();
        std::fs::write(vt.join("VTS_01_0.BUP"), &good).unwrap();
        let disc: Disc<Cursor<Vec<u8>>> = Disc::from_folder(&dir).unwrap();
        let dvd = Dvd::open(disc).unwrap();
        assert_eq!(dvd.titles.len(), 3);
        let t = dvd.titles[0].as_ref().unwrap();
        // the angle block (cells 2 to 4) is one cell, the first
        assert_eq!(t.cells.iter().map(|c| c.cell_id).collect::<Vec<_>>(), [1, 2, 5]);
        assert_eq!(t.chapters, [0, 1, 2]);
        assert_eq!(t.audio.len(), 2);
        assert_eq!((t.audio[1].stream, t.audio[1].attr.ext), (1, 3));
        assert_eq!((t.subs[0].stream_43, t.subs[0].stream_wide), (2, 3));
        assert_eq!(t.number, 1);
        let t2 = dvd.titles[1].as_ref().unwrap();
        assert_eq!((t2.cells.len(), t2.audio.len()), (1, 0));
        assert!(dvd.titles[2].is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn not_a_dvd() {
        let dir = scratch("empty");
        std::fs::create_dir_all(dir.join("VIDEO_TS")).unwrap();
        let disc: Disc<Cursor<Vec<u8>>> = Disc::from_folder(&dir).unwrap();
        assert!(Dvd::open(disc).err().unwrap().contains("not a DVD"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
