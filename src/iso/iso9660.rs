//! ISO 9660 with Joliet and Rock Ridge (SUSP).

use super::*;
use std::time::SystemTime;

/// The biggest folder.
const MAX_DIR: u64 = 64 << 20;
/// The most system use continuations of one record, and the most bytes of one.
const MAX_CE: usize = 32;
const MAX_CE_BYTES: u64 = 1 << 20;

/// A volume descriptor with a root folder.
struct Volume {
    block: u64,
    root_loc: u64,
    root_len: u64,
}

fn volume(b: &[u8]) -> Res<Volume> {
    let block = u64::from(le16(b, 128)?);
    if block < 512 || !block.is_power_of_two() {
        return Err(format!("the logical block size {block} is not supported"));
    }
    Ok(Volume { block, root_loc: u64::from(le32(b, 158)?), root_len: u64::from(le32(b, 166)?) })
}

/// A directory record time: 7 bytes.
fn record_time(b: &[u8]) -> Option<SystemTime> {
    let tz = i64::from(*b.get(6)? as i8) * 15;
    unix_time(1900 + u32::from(*b.first()?), u32::from(*b.get(1)?), u32::from(*b.get(2)?), u32::from(*b.get(3)?), u32::from(*b.get(4)?), u32::from(*b.get(5)?), tz)
}

/// A Rock Ridge TF time in the 17-byte form: `YYYYMMDDHHMMSScc` and an offset.
fn long_time(b: &[u8]) -> Option<SystemTime> {
    let num = |at: usize, n: usize| std::str::from_utf8(b.get(at..at + n)?).ok()?.parse::<u32>().ok();
    let tz = i64::from(*b.get(16)? as i8) * 15;
    unix_time(num(0, 4)?, num(4, 2)?, num(6, 2)?, num(8, 2)?, num(10, 2)?, num(12, 2)?, tz)
}

/// The Rock Ridge data of one record.
#[derive(Default)]
struct Rr {
    name: Option<String>,
    link: Option<String>,
    mtime: Option<SystemTime>,
    /// Where the folder really is (this record is a placeholder).
    child: Option<u64>,
    /// This record is the relocated folder itself.
    relocated: bool,
}

fn parse_rr(fields: &[([u8; 2], Vec<u8>)]) -> Rr {
    let mut rr = Rr::default();
    let (mut name, mut have_name) = (Vec::new(), false);
    let (mut comps, mut cont, mut have_link) = (Vec::<String>::new(), false, false);
    for (sig, d) in fields {
        match sig {
            b"NM" if !d.is_empty() => {
                if d[0] & 0x06 == 0 {
                    name.extend_from_slice(&d[1..]);
                    have_name = true;
                }
            }
            b"SL" if !d.is_empty() => {
                have_link = true;
                let mut p = 1;
                while p + 2 <= d.len() {
                    let (flags, n) = (d[p], usize::from(d[p + 1]));
                    let text = d.get(p + 2..p + 2 + n).unwrap_or(&[]);
                    p += 2 + n;
                    let text = match flags & 0x0E {
                        0x08 => String::new(),
                        0x02 => ".".to_string(),
                        0x04 => "..".to_string(),
                        _ => String::from_utf8_lossy(text).into_owned(),
                    };
                    match comps.last_mut() {
                        Some(last) if cont => last.push_str(&text),
                        _ => comps.push(text),
                    }
                    cont = flags & 1 != 0;
                }
            }
            b"TF" if !d.is_empty() => {
                let size = if d[0] & 0x80 != 0 { 17 } else { 7 };
                let before = (d[0] & 0x01) as usize;
                if d[0] & 0x02 != 0 {
                    let at = 1 + before * size;
                    let t = d.get(at..at + size).unwrap_or(&[]);
                    rr.mtime = if size == 7 { record_time(t) } else { long_time(t) };
                }
            }
            b"CL" if d.len() >= 4 => rr.child = Some(u64::from(u32::from_le_bytes([d[0], d[1], d[2], d[3]]))),
            b"RE" => rr.relocated = true,
            _ => {}
        }
    }
    if have_name {
        rr.name = Some(String::from_utf8_lossy(&name).into_owned());
    }
    if have_link {
        rr.link = Some(if comps == [""] { "/".to_string() } else { comps.join("/") });
    }
    rr
}

/// One file or folder of a folder, put together from its directory records.
struct Record {
    name: Vec<u8>,
    system_use: Vec<u8>,
    is_dir: bool,
    /// Where the data starts (after the extended attributes) and how long it is, per extent.
    extents: Vec<(u64, u64)>,
    time: Option<SystemTime>,
}

struct Walker<'a, R> {
    src: &'a mut Source<R>,
    block: u64,
    joliet: bool,
    /// Bytes to skip in the system use areas, `Some` when SUSP is used.
    susp_skip: Option<usize>,
    seen: HashSet<u64>,
    image: Image,
    saw_nm: bool,
    dir_bytes: u64,
}

impl<R: Read + Seek> Walker<'_, R> {
    /// The SUSP fields of a system use area, with the continuation areas.
    fn fields(&mut self, area: &[u8]) -> Res<Vec<([u8; 2], Vec<u8>)>> {
        let mut out = Vec::new();
        let mut area = area.to_vec();
        for _ in 0..=MAX_CE {
            let mut ce = None;
            let mut p = 0;
            while p + 4 <= area.len() {
                let (sig, len) = ([area[p], area[p + 1]], usize::from(area[p + 2]));
                if len < 4 || p + len > area.len() {
                    break;
                }
                let data = area[p + 4..p + len].to_vec();
                match &sig {
                    b"ST" => return Ok(out),
                    b"CE" => ce = Some(data),
                    _ => out.push((sig, data)),
                }
                p += len;
            }
            let Some(d) = ce.filter(|d| d.len() >= 20) else { break };
            let (loc, off, len) = (u64::from(le32(&d, 0)?), u64::from(le32(&d, 8)?), u64::from(le32(&d, 16)?));
            if len > MAX_CE_BYTES {
                return Err("a system use continuation is too big".to_string());
            }
            area = self.src.read_at(loc * self.block + off, len)?;
        }
        Ok(out)
    }

    fn read_dir(&mut self, loc: u64, len: u64) -> Res<Vec<u8>> {
        if len > MAX_DIR {
            return Err(format!("a folder of {len} bytes is too big"));
        }
        self.dir_bytes += len;
        if self.dir_bytes > MAX_DIR_TOTAL {
            return Err("the folders are too big".to_string());
        }
        self.src.read_at(loc * self.block, len)
    }

    /// The decoded name of a record, without the version and trailing dot of a file.
    fn plain_name(&self, raw: &[u8], is_dir: bool) -> String {
        let mut s = if self.joliet { utf16be(raw) } else { raw.iter().map(|&c| c as char).collect() };
        if !is_dir {
            if let Some(i) = s.rfind(';') {
                if s[i + 1..].bytes().all(|c| c.is_ascii_digit()) {
                    s.truncate(i);
                }
            }
            if s.len() > 1 && s.ends_with('.') {
                s.pop();
            }
        }
        s
    }

    /// The length of the folder at `loc`, from its own `.` record.
    fn dir_len(&mut self, loc: u64) -> Res<u64> {
        let b = self.src.read_at(loc * self.block, 34)?;
        Ok(u64::from(le32(&b, 10)?))
    }

    fn walk(&mut self, loc: u64, len: u64, path: &[String]) -> Res<()> {
        if path.len() >= MAX_DEPTH {
            return Err("the folders are nested too deep".to_string());
        }
        let data = self.read_dir(loc, len)?;
        let mut pending: Option<Record> = None;
        let mut pos = 0usize;
        while pos < data.len() {
            let l = usize::from(data[pos]);
            if l == 0 {
                // Records don't cross a block: the rest of it is padding.
                pos = (pos / self.block as usize + 1) * self.block as usize;
                continue;
            }
            let rec = slice(&data, pos, l)?;
            pos += l;
            if l < 34 {
                return Err("a directory record is too short".to_string());
            }
            let (flags, name_len) = (rec[25], usize::from(rec[32]));
            let name = slice(rec, 33, name_len)?;
            if (name_len == 1 && name[0] <= 1) || flags & 0x04 != 0 {
                continue; // `.`, `..`, associated files
            }
            if rec[26] != 0 || rec[27] != 0 {
                return Err("interleaved files are not supported".to_string());
            }
            let start = (u64::from(le32(rec, 2)?) + u64::from(rec[1])) * self.block;
            let extent = (start, u64::from(le32(rec, 10)?));
            if let Some(p) = pending.as_mut() {
                p.extents.push(extent);
            } else {
                let su = 33 + name_len + usize::from(name_len % 2 == 0);
                let skip = self.susp_skip.unwrap_or(0);
                pending = Some(Record {
                    name: name.to_vec(),
                    system_use: rec.get(su + skip..).unwrap_or(&[]).to_vec(),
                    is_dir: flags & 0x02 != 0,
                    extents: vec![extent],
                    time: record_time(slice(rec, 18, 7)?),
                });
            }
            if flags & 0x80 == 0 {
                let r = pending.take().ok_or("a directory record is missing")?;
                self.emit(r, path)?;
            }
        }
        Ok(())
    }

    fn emit(&mut self, r: Record, path: &[String]) -> Res<()> {
        let rr = if self.susp_skip.is_some() {
            let fields = self.fields(&r.system_use)?;
            parse_rr(&fields)
        } else {
            Rr::default()
        };
        self.saw_nm |= rr.name.is_some();
        if rr.relocated {
            return Ok(());
        }
        let name = rr.name.clone().unwrap_or_else(|| self.plain_name(&r.name, r.is_dir));
        let mut entry_path = path.to_vec();
        entry_path.push(name);
        let time = rr.mtime.or(r.time);
        if r.is_dir || rr.child.is_some() {
            let (loc, len) = match rr.child {
                Some(loc) => (loc, self.dir_len(loc)?),
                None => (r.extents[0].0 / self.block, r.extents[0].1),
            };
            if !self.seen.insert(loc) {
                self.image.note(format!("skipped {}: the folder was already listed (loop)", entry_path.join("/")));
                return Ok(());
            }
            let index = self.image.entries.len();
            self.image.add(Entry::dir(entry_path.clone(), time))?;
            self.walk(loc, len, &entry_path)?;
            // The folder for relocated folders holds only placeholders.
            let moved = entry_path.len() == 1 && entry_path[0].trim_start_matches('.').eq_ignore_ascii_case("rr_moved");
            if moved && self.image.entries.len() == index + 1 {
                self.image.entries.truncate(index);
            }
        } else if let Some(target) = rr.link {
            self.image.add(Entry::symlink(entry_path, target, time))?;
        } else {
            let mut size = 0u64;
            let mut extents = Vec::new();
            for (offset, len) in r.extents {
                size = size.checked_add(len).ok_or("a file is too big")?;
                push_extent(&mut extents, Extent::Data { offset, len });
            }
            self.image.add(Entry::file(entry_path, size, extents, None, time))?;
        }
        Ok(())
    }
}

/// Lists the ISO 9660 file system of the image: `None` when there is none.
pub fn read<R: Read + Seek>(src: &mut Source<R>) -> Res<Option<Image>> {
    let (mut primary, mut joliet) = (None, None);
    for sector in 16..16 + 64 {
        let mut b = vec![0u8; SECTOR as usize];
        if src.fill(sector * SECTOR, &mut b).is_err() || &b[1..6] != b"CD001" {
            break;
        }
        match b[0] {
            1 if primary.is_none() => primary = Some(volume(&b)?),
            2 if joliet.is_none() && [&b"%/@"[..], b"%/C", b"%/E"].iter().any(|e| b[88..120].starts_with(e)) => {
                joliet = Some(volume(&b)?);
            }
            255 => break,
            _ => {}
        }
    }
    let Some(primary) = primary else { return Ok(None) };

    // Is there Rock Ridge? The `.` record of the root starts with an SP field.
    let mut susp_skip = None;
    let dot = src.read_at(primary.root_loc * primary.block, 48)?;
    let su = 33 + usize::from(dot[32]) + usize::from(dot[32] % 2 == 0);
    if let Some(sp) = dot.get(su..su + 7) {
        if usize::from(dot[0]) >= su + 7 && &sp[..2] == b"SP" && sp[4] == 0xBE && sp[5] == 0xEF {
            susp_skip = Some(usize::from(sp[6]));
        }
    }

    let walk = |src: &mut Source<R>, vol: &Volume, joliet: bool, skip: Option<usize>| -> Res<(Image, bool)> {
        let mut w = Walker {
            src,
            block: vol.block,
            joliet,
            susp_skip: skip,
            seen: HashSet::from([vol.root_loc]),
            image: Image::new(String::new()),
            saw_nm: false,
            dir_bytes: 0,
        };
        w.walk(vol.root_loc, vol.root_len, &[])?;
        Ok((w.image, w.saw_nm))
    };
    let (mut image, label) = match (susp_skip, &joliet) {
        (Some(skip), _) => match walk(src, &primary, false, Some(skip))? {
            (img, true) => (img, "ISO 9660 + Rock Ridge"),
            (img, false) => match &joliet {
                Some(j) => (walk(src, j, true, None)?.0, "ISO 9660 + Joliet"),
                None => (img, "ISO 9660"),
            },
        },
        (None, Some(j)) => (walk(src, j, true, None)?.0, "ISO 9660 + Joliet"),
        (None, None) => (walk(src, &primary, false, None)?.0, "ISO 9660"),
    };
    image.format = label.to_string();
    Ok(Some(image))
}

#[cfg(test)]
mod tests {
    use super::super::testing::*;
    use super::*;
    use std::io::Cursor;

    const DIR: u8 = 2;

    fn both32(v: u32) -> Vec<u8> {
        [v.to_le_bytes(), v.to_be_bytes()].concat()
    }

    /// A directory record with the system use bytes `su` and `ear` extended attribute blocks.
    fn record(name: &[u8], loc: u32, len: u32, flags: u8, su: &[u8], ear: u8) -> Vec<u8> {
        let mut r = vec![0u8, ear];
        r.extend(both32(loc));
        r.extend(both32(len));
        r.extend([120, 6, 15, 12, 30, 45, 0]);
        r.extend([flags, 0, 0, 1, 0, 0, 1]);
        r.push(name.len() as u8);
        r.extend(name);
        if name.len() % 2 == 0 {
            r.push(0);
        }
        r.extend(su);
        if r.len() % 2 == 1 {
            r.push(0);
        }
        r[0] = r.len() as u8;
        r
    }

    fn rec(name: &str, loc: u32, len: u32, flags: u8) -> Vec<u8> {
        record(name.as_bytes(), loc, len, flags, &[], 0)
    }

    fn field(sig: &[u8; 2], data: &[u8]) -> Vec<u8> {
        let mut f = sig.to_vec();
        f.extend([(data.len() + 4) as u8, 1]);
        f.extend(data);
        f
    }

    fn nm(name: &str, cont: bool) -> Vec<u8> {
        field(b"NM", &[&[u8::from(cont)][..], name.as_bytes()].concat())
    }

    /// The bytes of a folder: `.` and `..` first, then the records, none crossing a block.
    fn folder(loc: u32, parent: u32, dot_su: &[u8], records: &[Vec<u8>]) -> Vec<u8> {
        let mut all = vec![record(&[0], loc, 0, DIR, dot_su, 0), record(&[1], parent, 0, DIR, &[], 0)];
        all.extend(records.iter().cloned());
        let mut out: Vec<u8> = Vec::new();
        for r in all {
            if out.len() % 2048 + r.len() > 2048 {
                out.resize(out.len().div_ceil(2048) * 2048, 0);
            }
            out.extend(r);
        }
        out.resize(out.len().div_ceil(2048) * 2048, 0);
        // The real length goes into the `.` record.
        let len = out.len() as u32;
        out[10..14].copy_from_slice(&len.to_le_bytes());
        out[14..18].copy_from_slice(&len.to_be_bytes());
        out
    }

    fn descriptor(kind: u8, root: &[u8], escapes: &[u8]) -> Vec<u8> {
        let mut d = vec![0u8; 2048];
        d[0] = kind;
        d[1..6].copy_from_slice(b"CD001");
        d[6] = 1;
        d[88..88 + escapes.len()].copy_from_slice(escapes);
        d[128..130].copy_from_slice(&2048u16.to_le_bytes());
        d[156..156 + root.len()].copy_from_slice(root);
        d
    }

    struct Iso {
        img: Img,
    }

    impl Iso {
        /// Descriptors with the primary root at sector 20 and, if wanted, a Joliet root at `joliet`.
        fn new(root_len: u32, joliet: Option<(u32, u32)>) -> Iso {
            let mut img = Img::default();
            img.put(16 * 2048, &descriptor(1, &record(&[0], 20, root_len, DIR, &[], 0), &[]));
            let mut next = 17;
            if let Some((loc, len)) = joliet {
                img.put(next * 2048, &descriptor(2, &record(&[0], loc, len, DIR, &[], 0), b"%/E"));
                next += 1;
            }
            img.put(next * 2048, &descriptor(255, &[], &[]));
            Iso { img }
        }

        fn at(&mut self, sector: u64, data: &[u8]) {
            self.img.put(sector * 2048, data);
        }
    }

    fn list_dense(img: &Img) -> Res<Image> {
        let mut src = Source::new(Cursor::new(img.dense())).unwrap();
        list(&mut src, Platform::Unix)
    }

    fn plain_sample() -> Iso {
        let sub = folder(22, 20, &[], &[rec("IN.TXT;1", 30, 2, 0)]);
        let root = folder(
            20,
            20,
            &[],
            &[
                rec("README.TXT;1", 25, 5, 0),
                rec("NODOT.;1", 26, 3, 0),
                rec("SUB", 22, sub.len() as u32, DIR),
                rec("ASSOC.TXT;1", 27, 1, 4),
                record(b"EAR.TXT;1", 28, 4, 0, &[], 1),
                rec("EMPTY.;1", 0, 0, 0),
            ],
        );
        let mut iso = Iso::new(root.len() as u32, None);
        iso.at(20, &root);
        iso.at(22, &sub);
        iso.at(25, b"hello");
        iso.at(26, b"xyz");
        iso.at(28, &[0u8; 2048]);
        iso.at(29, b"data");
        iso.at(30, b"in");
        iso
    }

    #[test]
    fn plain_names() {
        let iso = plain_sample();
        let mut src = Source::new(Cursor::new(iso.img.dense())).unwrap();
        let image = list(&mut src, Platform::Unix).unwrap();
        assert_eq!(image.format, "ISO 9660");
        let got: Vec<String> = summary(&image).iter().map(|(p, k, s)| format!("{p} {k} {s}")).collect();
        assert_eq!(got, ["README.TXT f 5", "NODOT f 3", "SUB d 0", "SUB/IN.TXT f 2", "EAR.TXT f 4", "EMPTY f 0"]);
        assert_eq!(file_data(&mut src, find(&image, "README.TXT")), b"hello");
        // The extended attribute block is skipped.
        assert_eq!(file_data(&mut src, find(&image, "EAR.TXT")), b"data");
        assert!(find(&image, "NODOT").mtime.is_some());
    }

    #[test]
    fn joliet_beats_plain_names() {
        let ucs = |s: &str| s.encode_utf16().flat_map(u16::to_be_bytes).collect::<Vec<u8>>();
        let jsub = folder(23, 21, &[], &[record(&ucs("in é.txt;1"), 30, 2, 0, &[], 0)]);
        let jroot = folder(21, 21, &[], &[record(&ucs("Long name 😀.txt;1"), 25, 5, 0, &[], 0), record(&ucs("Sub"), 23, jsub.len() as u32, DIR, &[], 0)]);
        let mut iso = plain_sample();
        iso.img.put(17 * 2048, &descriptor(2, &record(&[0], 21, jroot.len() as u32, DIR, &[], 0), b"%/@"));
        iso.at(18, &descriptor(255, &[], &[]));
        iso.at(21, &jroot);
        iso.at(23, &jsub);
        let image = list_dense(&iso.img).unwrap();
        assert_eq!(image.format, "ISO 9660 + Joliet");
        let paths: Vec<String> = summary(&image).into_iter().map(|s| s.0).collect();
        assert_eq!(paths, ["Long name 😀.txt", "Sub", "Sub/in é.txt"]);
    }

    fn sp() -> Vec<u8> {
        field(b"SP", &[0xBE, 0xEF, 0])
    }

    #[test]
    fn rock_ridge_names_links_and_times() {
        let sl = |flags: u8, parts: &[(u8, &str)]| {
            let mut d = vec![flags];
            for (f, t) in parts {
                d.push(*f);
                d.push(t.len() as u8);
                d.extend(t.as_bytes());
            }
            field(b"SL", &d)
        };
        // A time as 7 bytes: 2001-02-03 04:05:06 UTC.
        let tf = field(b"TF", &[0x02, 101, 2, 3, 4, 5, 6, 0]);
        // The rest of the NM of "second" is in a continuation area at sector 40.
        let ce = {
            let mut d = Vec::new();
            for v in [40u32, 0, 20] {
                d.extend(both32(v));
            }
            field(b"CE", &d)
        };
        let su1 = [nm("a long name ", true), nm("with spaces.txt", false), tf.clone()].concat();
        let su2 = [nm("second", true), ce].concat();
        let su3 = [sl(0, &[(0, "..")]), sl(0, &[(0, "x"), (1, "y"), (0, "z")]), nm("link", false)].concat();
        let su4 = [sl(0, &[(8, "")]), sl(0, &[(0, "etc")]), nm("abs", false)].concat();
        let root = folder(
            20,
            20,
            &sp(),
            &[
                record(b"A.;1", 25, 1, 0, &su1, 0),
                record(b"B.;1", 26, 1, 0, &su2, 0),
                record(b"LINK.;1", 0, 0, 0, &su3, 0),
                record(b"ABS.;1", 0, 0, 0, &su4, 0),
                record(b"PLAIN.;1", 27, 1, 0, &[], 0),
            ],
        );
        let mut iso = Iso::new(root.len() as u32, None);
        iso.at(20, &root);
        iso.at(25, b"1");
        iso.at(26, b"2");
        iso.at(27, b"3");
        let mut area = nm("-part.txt", false);
        area.resize(20, 0);
        iso.img.put(40 * 2048, &area);
        let image = list_dense(&iso.img).unwrap();
        assert_eq!(image.format, "ISO 9660 + Rock Ridge");
        let got: Vec<(String, char)> = summary(&image).into_iter().map(|(p, k, _)| (p, k)).collect();
        assert_eq!(
            got,
            [
                ("a long name with spaces.txt".to_string(), 'f'),
                ("second-part.txt".to_string(), 'f'),
                ("link".to_string(), 'l'),
                ("abs".to_string(), 'l'),
                ("PLAIN".to_string(), 'f')
            ]
        );
        let target = |p: &str| match &find(&image, p).kind {
            Kind::Symlink(t) => t.clone(),
            _ => panic!(),
        };
        assert_eq!(target("link"), "../x/yz");
        assert_eq!(target("abs"), "/etc");
        let t = find(&image, "a long name with spaces.txt").mtime.unwrap().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
        assert_eq!(t, 981_173_106);
    }

    #[test]
    fn susp_without_names_falls_back_to_joliet() {
        let ucs = |s: &str| s.encode_utf16().flat_map(u16::to_be_bytes).collect::<Vec<u8>>();
        let root = folder(20, 20, &sp(), &[rec("F.;1", 25, 1, 0)]);
        let jroot = folder(21, 21, &[], &[record(&ucs("Real name.txt"), 25, 1, 0, &[], 0)]);
        let mut iso = Iso::new(root.len() as u32, Some((21, jroot.len() as u32)));
        iso.at(20, &root);
        iso.at(21, &jroot);
        let image = list_dense(&iso.img).unwrap();
        assert_eq!(summary(&image)[0].0, "Real name.txt");
    }

    #[test]
    fn multi_extent_file_above_4_gib() {
        let first = 0xFFFF_F800u32;
        let second = 0x4000_0000u32;
        let start = 3_000_000u32;
        let root = folder(
            20,
            20,
            &[],
            &[
                rec("BIG.BIN;1", start, first, 0x80),
                rec("BIG.BIN;1", start + first / 2048, second, 0),
                rec("AFTER.TXT;1", 25, 1, 0),
            ],
        );
        let mut iso = Iso::new(root.len() as u32, None);
        iso.at(20, &root);
        iso.at(25, b"z");
        let len = (u64::from(start) + 3_000_000) * 2048;
        let mut src = Source::new(iso.img.sparse(len)).unwrap();
        let image = list(&mut src, Platform::Unix).unwrap();
        let big = find(&image, "BIG.BIN");
        assert_eq!(big.size, u64::from(first) + u64::from(second));
        assert!(big.size > 1 << 32);
        // The two pieces follow each other and are merged.
        assert_eq!(big.extents, [Extent::Data { offset: u64::from(start) * 2048, len: big.size }]);
        assert_eq!(find(&image, "AFTER.TXT").size, 1);
    }

    #[test]
    fn interleaved_files_are_an_error() {
        let mut r = rec("X.;1", 25, 4, 0);
        r[26] = 1;
        let root = folder(20, 20, &[], &[r]);
        let mut iso = Iso::new(root.len() as u32, None);
        iso.at(20, &root);
        assert!(list_dense(&iso.img).err().unwrap().contains("interleaved"));
    }

    #[test]
    fn relocated_folders() {
        // /deep is a placeholder with CL to the folder at 24, which sits in /rr_moved with RE.
        let cl = field(b"CL", &both32(24));
        let re = field(b"RE", &[]);
        let moved = folder(24, 22, &[], &[rec("F.TXT;1", 30, 2, 0)]);
        let rr_moved = folder(22, 20, &[], &[record(b"DEEP", 24, moved.len() as u32, DIR, &re, 0)]);
        let root = folder(
            20,
            20,
            &sp(),
            &[record(b"DEEP", 0, 0, 0, &cl, 0), record(b"RR_MOVED", 22, rr_moved.len() as u32, DIR, &[], 0), rec("A.;1", 31, 1, 0)],
        );
        let mut iso = Iso::new(root.len() as u32, None);
        iso.at(20, &root);
        iso.at(22, &rr_moved);
        iso.at(24, &moved);
        iso.at(30, b"in");
        iso.at(31, b"a");
        let image = list_dense(&iso.img).unwrap();
        let paths: Vec<String> = summary(&image).into_iter().map(|s| s.0).collect();
        assert_eq!(paths, ["DEEP", "DEEP/F.TXT", "A"]);
    }

    #[test]
    fn folder_loop_is_cut() {
        let sub = folder(22, 20, &[], &[rec("BACK", 20, 2048, DIR), rec("F.;1", 30, 1, 0)]);
        let root = folder(20, 20, &[], &[rec("SUB", 22, sub.len() as u32, DIR)]);
        let mut iso = Iso::new(root.len() as u32, None);
        iso.at(20, &root);
        iso.at(22, &sub);
        let image = list_dense(&iso.img).unwrap();
        assert_eq!(summary(&image).len(), 2);
        assert_eq!(image.notes.len(), 1);
    }

    #[test]
    fn bad_records_are_errors() {
        // A folder bigger than the image.
        let mut iso = Iso::new(0x7FFF_F800, None);
        iso.at(20, &folder(20, 20, &[], &[]));
        let e = list_dense(&iso.img).err().unwrap();
        assert!(e.contains("too big") || e.contains("truncated"), "{e}");
        let mut iso = Iso::new(10 * 2048, None);
        iso.at(20, &folder(20, 20, &[], &[]));
        assert!(list_dense(&iso.img).err().unwrap().contains("truncated"));
    }

    #[test]
    fn truncated_and_damaged_images_do_not_crash() {
        let bytes = plain_sample().img.dense();
        for cut in [0, 100, 16 * 2048, 16 * 2048 + 200, 21 * 2048, bytes.len() - 1] {
            let mut src = Source::new(Cursor::new(bytes[..cut.min(bytes.len())].to_vec())).unwrap();
            let _ = list(&mut src, Platform::Unix);
        }
        fuzz(&bytes, 3000);
    }
}
