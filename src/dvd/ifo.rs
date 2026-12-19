//! Parsing of the IFO files of a DVD. The data is untrusted: every read is bounds-checked.
//!
//! Numbers are big-endian; offsets inside an IFO are in sectors of 2048 bytes, relative to the
//! start of the file, or in bytes relative to the table they are in.

use crate::iso::Res;

const SECTOR: usize = 2048;
/// More programs, cells or chapters than this are not a DVD (the spec allows 99 and 255).
const MAX_ENTRIES: usize = 1000;

fn cut() -> String {
    "the IFO file is cut short".to_string()
}

fn byte(d: &[u8], o: usize) -> Res<u8> {
    d.get(o).copied().ok_or_else(cut)
}

fn be16(d: &[u8], o: usize) -> Res<u16> {
    let b = d.get(o..o.checked_add(2).ok_or_else(cut)?).ok_or_else(cut)?;
    Ok(u16::from_be_bytes([b[0], b[1]]))
}

fn be32(d: &[u8], o: usize) -> Res<u32> {
    let b = d.get(o..o.checked_add(4).ok_or_else(cut)?).ok_or_else(cut)?;
    Ok(u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
}

/// `sector * 2048` as a byte offset (0 means the table is missing).
fn sector_offset(d: &[u8], o: usize) -> Res<usize> {
    Ok(be32(d, o)? as usize * SECTOR)
}

fn bcd(x: u8) -> u64 {
    let (hi, lo) = (x >> 4, x & 15);
    if hi < 10 && lo < 10 { u64::from(hi * 10 + lo) } else { 0 }
}

/// A playback time (`hh mm ss ff`, BCD, the frame rate in the top bits of `ff`) in milliseconds.
fn playtime_ms(d: &[u8], o: usize) -> Res<u64> {
    let (h, m, s, f) = (bcd(byte(d, o)?), bcd(byte(d, o + 1)?), bcd(byte(d, o + 2)?), byte(d, o + 3)?);
    let frames = bcd(f & 0x3F);
    let ms = match f >> 6 {
        1 => frames * 1000 / 25,
        3 => frames * 1001 / 30,
        _ => 0,
    };
    Ok(((h * 60 + m) * 60 + s) * 1000 + ms)
}

/// Two letters of a language code, in the form mkvmerge knows; old codes are replaced.
fn language(b: &[u8]) -> Option<String> {
    let code: String = b.iter().take(2).map(|&c| c as char).collect();
    if code.len() != 2 || !code.bytes().all(|c| c.is_ascii_lowercase()) {
        return None;
    }
    Some(match code.as_str() {
        "iw" => "he".to_string(),
        "in" => "id".to_string(),
        "ji" => "yi".to_string(),
        _ => code,
    })
}

/// One row of the title table of VIDEO_TS.IFO.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TitleEntry {
    pub vts: u8,
    /// Number of the title inside its title set (from 1).
    pub ttn: u8,
}

/// The title table of VIDEO_TS.IFO.
pub fn parse_vmg(d: &[u8]) -> Res<Vec<TitleEntry>> {
    if d.get(..12) != Some(b"DVDVIDEO-VMG") {
        return Err("not a VIDEO_TS.IFO".to_string());
    }
    let t = sector_offset(d, 0xC4)?;
    if t == 0 {
        return Err("VIDEO_TS.IFO has no title table".to_string());
    }
    let count = be16(d, t)? as usize;
    let mut out = Vec::with_capacity(count.min(MAX_ENTRIES));
    for i in 0..count {
        let o = t + 8 + 12 * i;
        out.push(TitleEntry { vts: byte(d, o + 6)?, ttn: byte(d, o + 7)? });
    }
    Ok(out)
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Video {
    pub mpeg2: bool,
    pub pal: bool,
    pub wide: bool,
    pub width: u32,
    pub height: u32,
}

impl Video {
    /// `MPEG-2 PAL 16:9 720x576`
    pub fn describe(&self) -> String {
        format!(
            "{} {} {} {}x{}",
            if self.mpeg2 { "MPEG-2" } else { "MPEG-1" },
            if self.pal { "PAL" } else { "NTSC" },
            if self.wide { "16:9" } else { "4:3" },
            self.width,
            self.height
        )
    }
}

fn parse_video(d: &[u8]) -> Res<Video> {
    let (a, b) = (byte(d, 0x200)?, byte(d, 0x201)?);
    let pal = (a >> 4) & 3 == 1;
    let resolution = (b >> 3) & 7;
    let width = match resolution {
        0 => 720,
        1 => 704,
        _ => 352,
    };
    let full = if pal { 576 } else { 480 };
    Ok(Video {
        mpeg2: a >> 6 == 1,
        pal,
        wide: (a >> 2) & 3 == 3,
        width,
        height: if resolution == 3 { full / 2 } else { full },
    })
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Codec {
    Ac3,
    Mpeg1,
    Mpeg2,
    Lpcm,
    Dts,
    Other,
}

impl Codec {
    pub fn name(self) -> &'static str {
        match self {
            Codec::Ac3 => "AC-3",
            Codec::Mpeg1 => "MPEG-1 audio",
            Codec::Mpeg2 => "MPEG-2 audio",
            Codec::Lpcm => "LPCM",
            Codec::Dts => "DTS",
            Codec::Other => "unknown audio",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct AudioAttr {
    pub codec: Codec,
    pub channels: u8,
    pub lang: Option<String>,
    /// Code extension: 2 = for the visually impaired, 3 and 4 = commentary.
    pub ext: u8,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SubAttr {
    pub lang: Option<String>,
    /// Code extension: 9 = forced, 5 to 7 = captions, 13 to 15 = commentary.
    pub ext: u8,
}

fn parse_audio(d: &[u8], o: usize) -> Res<AudioAttr> {
    let (a, b) = (byte(d, o)?, byte(d, o + 1)?);
    let codec = match a >> 5 {
        0 => Codec::Ac3,
        2 => Codec::Mpeg1,
        3 => Codec::Mpeg2,
        4 => Codec::Lpcm,
        6 => Codec::Dts,
        _ => Codec::Other,
    };
    let lang = if (a >> 2) & 3 == 1 { d.get(o + 2..o + 4).and_then(language) } else { None };
    Ok(AudioAttr { codec, channels: (b & 7) + 1, lang, ext: byte(d, o + 5)? })
}

fn parse_sub(d: &[u8], o: usize) -> Res<SubAttr> {
    let lang = if (byte(d, o)? >> 2) & 3 == 1 { d.get(o + 2..o + 4).and_then(language) } else { None };
    Ok(SubAttr { lang, ext: byte(d, o + 5)? })
}

/// One cell of a PGC.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Cell {
    pub vob_id: u16,
    pub cell_id: u8,
    pub first: u32,
    pub last: u32,
    /// 0 normal, 1 first, 2 in, 3 last cell of a block.
    pub block_mode: u8,
    /// 0 normal, 1 angle block.
    pub block_type: u8,
    pub interleaved: bool,
    pub ms: u64,
}

/// A program chain: the cells of a title (or a menu) in playback order.
#[derive(Debug, Clone)]
pub struct Pgc {
    pub ms: u64,
    pub cells: Vec<Cell>,
    /// Entry cell (from 1) of every program.
    pub programs: Vec<u8>,
    /// Per audio stream of the title set: its stream number when the PGC uses it.
    pub audio: [Option<u8>; 8],
    /// Per subpicture stream of the title set: the 4:3 and the wide stream number when the PGC uses it.
    pub subs: [Option<(u8, u8)>; 32],
    /// 16 colors, `0 Y Cr Cb`.
    pub palette: [u32; 16],
}

/// A title set: the attributes of its streams and the tables of titles and PGCs.
pub struct Vts {
    data: Vec<u8>,
    pub video: Video,
    pub audio: Vec<AudioAttr>,
    pub subs: Vec<SubAttr>,
}

impl Vts {
    pub fn parse(data: Vec<u8>) -> Res<Vts> {
        if data.get(..12) != Some(b"DVDVIDEO-VTS") {
            return Err("not a VTS IFO".to_string());
        }
        let video = parse_video(&data)?;
        let audio_count = (be16(&data, 0x202)? as usize).min(8);
        let audio = (0..audio_count).map(|i| parse_audio(&data, 0x204 + 8 * i)).collect::<Res<Vec<_>>>()?;
        let sub_count = (be16(&data, 0x254)? as usize).min(32);
        let subs = (0..sub_count).map(|i| parse_sub(&data, 0x256 + 6 * i)).collect::<Res<Vec<_>>>()?;
        let vts = Vts { data, video, audio, subs };
        // The tables must be there; the rest is checked when they are used.
        if vts.pgcit()? == 0 || sector_offset(&vts.data, 0xC8)? == 0 {
            return Err("the VTS IFO has no title or PGC table".to_string());
        }
        Ok(vts)
    }

    fn pgcit(&self) -> Res<usize> {
        sector_offset(&self.data, 0xCC)
    }

    /// The chapters of title `ttn` (from 1): `(pgc number, program number)` pairs, both from 1.
    pub fn ptts(&self, ttn: usize) -> Res<Vec<(u16, u16)>> {
        let d = &self.data;
        let p = sector_offset(d, 0xC8)?;
        let count = be16(d, p)? as usize;
        if ttn == 0 || ttn > count {
            return Err(format!("title {ttn} is not in the title set ({count} titles)"));
        }
        let end = be32(d, p + 4)? as usize + 1;
        let start = be32(d, p + 8 + 4 * (ttn - 1))? as usize;
        let stop = if ttn < count { be32(d, p + 8 + 4 * ttn)? as usize } else { end };
        if start > stop || stop - start > MAX_ENTRIES * 4 || p.checked_add(stop).is_none_or(|e| e > d.len()) {
            return Err("the chapter table is damaged".to_string());
        }
        (start..stop).step_by(4).filter(|o| o + 4 <= stop).map(|o| Ok((be16(d, p + o)?, be16(d, p + o + 2)?))).collect()
    }

    /// PGC number `pgcn` (from 1).
    pub fn pgc(&self, pgcn: usize) -> Res<Pgc> {
        let d = &self.data;
        let q = self.pgcit()?;
        let count = be16(d, q)? as usize;
        if pgcn == 0 || pgcn > count {
            return Err(format!("PGC {pgcn} doesn't exist"));
        }
        let g = q + be32(d, q + 8 + 8 * (pgcn - 1) + 4)? as usize;
        let (programs_n, cells_n) = (byte(d, g + 2)? as usize, byte(d, g + 3)? as usize);
        let ms = playtime_ms(d, g + 4)?;
        let mut audio = [None; 8];
        for (k, slot) in audio.iter_mut().enumerate() {
            let c = be16(d, g + 0xC + 2 * k)?;
            if c & 0x8000 != 0 {
                *slot = Some(((c >> 8) & 7) as u8);
            }
        }
        let mut subs = [None; 32];
        for (k, slot) in subs.iter_mut().enumerate() {
            let o = g + 0x1C + 4 * k;
            if byte(d, o)? & 0x80 != 0 {
                *slot = Some((byte(d, o)? & 0x1F, byte(d, o + 1)? & 0x1F));
            }
        }
        let mut palette = [0u32; 16];
        for (k, c) in palette.iter_mut().enumerate() {
            *c = be32(d, g + 0xA4 + 4 * k)?;
        }
        let (map, play, pos) = (be16(d, g + 0xE6)? as usize, be16(d, g + 0xE8)? as usize, be16(d, g + 0xEA)? as usize);
        let mut programs = Vec::new();
        if programs_n > 0 {
            if map == 0 {
                return Err(format!("PGC {pgcn} has no program map"));
            }
            for i in 0..programs_n {
                programs.push(byte(d, g + map + i)?);
            }
        }
        let mut cells = Vec::new();
        if cells_n > 0 && (play == 0 || pos == 0) {
            return Err(format!("PGC {pgcn} has no cell table"));
        }
        for i in 0..cells_n {
            let (o, x) = (g + play + 24 * i, g + pos + 4 * i);
            let cat = byte(d, o)?;
            cells.push(Cell {
                vob_id: be16(d, x)?,
                cell_id: byte(d, x + 3)?,
                first: be32(d, o + 8)?,
                last: be32(d, o + 20)?,
                block_mode: cat >> 6,
                block_type: (cat >> 4) & 3,
                interleaved: cat & 4 != 0,
                ms: playtime_ms(d, o + 4)?,
            });
        }
        Ok(Pgc { ms, cells, programs, audio, subs, palette })
    }
}

/// Builders of IFO files for the tests.
#[cfg(test)]
pub mod testing {
    pub fn put16(d: &mut [u8], o: usize, v: u16) {
        d[o..o + 2].copy_from_slice(&v.to_be_bytes());
    }

    pub fn put32(d: &mut [u8], o: usize, v: u32) {
        d[o..o + 4].copy_from_slice(&v.to_be_bytes());
    }

    /// `(vts, ttn)` pairs.
    pub fn vmg(titles: &[(u8, u8)]) -> Vec<u8> {
        let mut d = vec![0u8; 2048 * 2];
        d[..12].copy_from_slice(b"DVDVIDEO-VMG");
        put32(&mut d, 0xC4, 1);
        put16(&mut d, 2048, titles.len() as u16);
        for (i, (vts, ttn)) in titles.iter().enumerate() {
            let o = 2048 + 8 + 12 * i;
            d[o] = 0x14;
            d[o + 1] = 1;
            d[o + 6] = *vts;
            d[o + 7] = *ttn;
        }
        d
    }

    pub struct TestCell {
        pub vob: u16,
        pub cell: u8,
        pub first: u32,
        pub last: u32,
        pub cat: u8,
    }

    pub struct TestPgc {
        pub cells: Vec<TestCell>,
        pub programs: Vec<u8>,
        pub audio: Vec<(usize, u8)>,
        pub subs: Vec<(usize, u8, u8)>,
    }

    /// A VTS IFO: PTT table in sector 1, PGC table in sector 2, `ttns[i]` = the `(pgc, pgn)` list of title i + 1.
    pub fn vts(audio: &[[u8; 8]], subs: &[[u8; 6]], ttns: &[Vec<(u16, u16)>], pgcs: &[TestPgc]) -> Vec<u8> {
        let mut d = vec![0u8; 2048 * 3];
        d[..12].copy_from_slice(b"DVDVIDEO-VTS");
        put32(&mut d, 0xC8, 1);
        put32(&mut d, 0xCC, 2);
        d[0x200] = 0x53;
        put16(&mut d, 0x202, audio.len() as u16);
        for (i, a) in audio.iter().enumerate() {
            d[0x204 + 8 * i..0x20C + 8 * i].copy_from_slice(a);
        }
        put16(&mut d, 0x254, subs.len() as u16);
        for (i, s) in subs.iter().enumerate() {
            d[0x256 + 6 * i..0x25C + 6 * i].copy_from_slice(s);
        }
        // PTT table
        let p = 2048;
        put16(&mut d, p, ttns.len() as u16);
        let mut at = 8 + 4 * ttns.len();
        for (i, t) in ttns.iter().enumerate() {
            put32(&mut d, p + 8 + 4 * i, at as u32);
            for (pgc, pgn) in t {
                d.resize(d.len().max(p + at + 4), 0);
                put16(&mut d, p + at, *pgc);
                put16(&mut d, p + at + 2, *pgn);
                at += 4;
            }
        }
        put32(&mut d, p + 4, at as u32 - 1);
        // PGC table in its own sectors
        d.resize(2048 * 3 + 2048 * 4, 0);
        let q = 2048 * 3;
        put32(&mut d, 0xCC, 3);
        put16(&mut d, q, pgcs.len() as u16);
        let mut at = 8 + 8 * pgcs.len();
        for (i, g) in pgcs.iter().enumerate() {
            put32(&mut d, q + 8 + 8 * i, 0x8100_0000);
            put32(&mut d, q + 8 + 8 * i + 4, at as u32);
            let o = q + at;
            d.resize(d.len().max(o + 0x400 + 24 * g.cells.len()), 0);
            d[o + 2] = g.programs.len() as u8;
            d[o + 3] = g.cells.len() as u8;
            d[o + 7] = 0x40 | 0x10;
            for (k, n) in &g.audio {
                put16(&mut d, o + 0xC + 2 * k, 0x8000 | (u16::from(*n) << 8));
            }
            for (k, n43, wide) in &g.subs {
                d[o + 0x1C + 4 * k] = 0x80 | n43;
                d[o + 0x1C + 4 * k + 1] = *wide;
            }
            for c in 0..16 {
                put32(&mut d, o + 0xA4 + 4 * c, 0x0010_8080 + ((c as u32) << 16));
            }
            put16(&mut d, o + 0xE6, 0xF0);
            put16(&mut d, o + 0xE8, 0x100);
            put16(&mut d, o + 0xEA, 0x100 + 24 * g.cells.len() as u16);
            for (c, p) in g.programs.iter().enumerate() {
                d[o + 0xF0 + c] = *p;
            }
            for (c, cell) in g.cells.iter().enumerate() {
                let co = o + 0x100 + 24 * c;
                d[co] = cell.cat;
                d[co + 4..co + 8].copy_from_slice(&[0, 0, 0x10, 0x40 | 0x25]);
                put32(&mut d, co + 8, cell.first);
                put32(&mut d, co + 20, cell.last);
                let po = o + 0x100 + 24 * g.cells.len() + 4 * c;
                put16(&mut d, po, cell.vob);
                d[po + 3] = cell.cell;
            }
            at += 0x100 + 28 * g.cells.len() + 8;
        }
        put32(&mut d, q + 4, at as u32 - 1);
        d
    }
}

#[cfg(test)]
mod tests {
    use super::testing::*;
    use super::*;

    fn cell(vob: u16, cell: u8, first: u32, last: u32) -> TestCell {
        TestCell { vob, cell, first, last, cat: 0 }
    }

    fn audio_attr(lang: &[u8; 2], ext: u8) -> [u8; 8] {
        [0x04, 0xC1, lang[0], lang[1], 0, ext, 0, 0]
    }

    #[test]
    fn vmg_titles() {
        let d = vmg(&[(1, 1), (2, 1), (2, 2)]);
        assert_eq!(
            parse_vmg(&d).unwrap(),
            [TitleEntry { vts: 1, ttn: 1 }, TitleEntry { vts: 2, ttn: 1 }, TitleEntry { vts: 2, ttn: 2 }]
        );
        assert!(parse_vmg(&d[..100]).is_err());
        assert!(parse_vmg(b"junk").is_err());
    }

    #[test]
    fn vts_tables() {
        let pgc = TestPgc {
            cells: vec![cell(1, 1, 0, 99), cell(1, 2, 100, 199)],
            programs: vec![1, 2],
            audio: vec![(0, 0), (1, 1)],
            subs: vec![(0, 3, 4)],
        };
        let d = vts(
            &[audio_attr(b"hu", 0), audio_attr(b"iw", 3)],
            &[[0x04, 0, b'e', b'n', 0, 9]],
            &[vec![(1, 1), (1, 2)]],
            &[pgc],
        );
        let v = Vts::parse(d).unwrap();
        assert_eq!(v.video.describe(), "MPEG-2 PAL 4:3 720x576");
        assert_eq!((v.audio[0].lang.as_deref(), v.audio[0].codec, v.audio[0].channels), (Some("hu"), Codec::Ac3, 2));
        assert_eq!((v.audio[1].lang.as_deref(), v.audio[1].ext), (Some("he"), 3));
        assert_eq!((v.subs[0].lang.as_deref(), v.subs[0].ext), (Some("en"), 9));
        assert_eq!(v.ptts(1).unwrap(), [(1, 1), (1, 2)]);
        assert!(v.ptts(2).is_err() && v.ptts(0).is_err());
        let g = v.pgc(1).unwrap();
        assert_eq!(g.ms, 400);
        assert_eq!(g.programs, [1, 2]);
        assert_eq!((g.audio[0], g.audio[1], g.audio[2]), (Some(0), Some(1), None));
        assert_eq!(g.subs[0], Some((3, 4)));
        assert_eq!(g.cells.len(), 2);
        assert_eq!((g.cells[1].vob_id, g.cells[1].cell_id, g.cells[1].first, g.cells[1].last), (1, 2, 100, 199));
        assert_eq!(g.palette[1], 0x0011_8080);
        assert!(v.pgc(2).is_err());
    }

    #[test]
    fn times_and_languages() {
        assert_eq!(playtime_ms(&[0x01, 0x31, 0x52, 0x40 | 0x10], 0).unwrap(), (3600 + 31 * 60 + 52) * 1000 + 400);
        assert_eq!(playtime_ms(&[0, 0, 1, 0xC0 | 0x15], 0).unwrap(), 1000 + 15 * 1001 / 30);
        assert_eq!(playtime_ms(&[0xFF, 0, 0, 0], 0).unwrap(), 0);
        assert_eq!(language(b"ji").as_deref(), Some("yi"));
        assert_eq!(language(b"in").as_deref(), Some("id"));
        assert_eq!(language(&[0, 0]), None);
        assert_eq!(language(b"HU"), None);
    }

    /// Damaged files never panic.
    #[test]
    fn damaged_files_are_errors_not_panics() {
        let pgc = TestPgc {
            cells: vec![cell(1, 1, 0, 99), cell(1, 2, 100, 199)],
            programs: vec![1, 2],
            audio: vec![(0, 0)],
            subs: vec![(0, 3, 4)],
        };
        let good = vts(&[audio_attr(b"hu", 0)], &[[0x04, 0, b'e', b'n', 0, 9]], &[vec![(1, 1), (1, 2)]], &[pgc]);
        let mut seed = 0x2545F4914F6CDD1Du64;
        let mut next = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        for round in 0..3000 {
            let mut d = good.clone();
            for _ in 0..1 + next() % 8 {
                let at = (next() % d.len() as u64) as usize;
                d[at] = match next() % 3 {
                    0 => 0xFF,
                    1 => 0,
                    _ => next() as u8,
                };
            }
            if round % 7 == 0 {
                d.truncate((next() % d.len() as u64) as usize);
            }
            if let Ok(v) = Vts::parse(d.clone()) {
                for t in 0..4 {
                    let _ = v.ptts(t);
                }
                for g in 0..4 {
                    let _ = v.pgc(g);
                }
            }
            let _ = parse_vmg(&d);
        }
    }
}
