//! UDF (ECMA-167, OSTA UDF 1.02 to 2.60) with 2048-byte sectors.

use super::*;
use std::time::SystemTime;

/// The biggest folder.
const MAX_DIR: u64 = 64 << 20;
/// The most continuation extents of one file.
const MAX_CONTINUATIONS: usize = 4096;
/// The most sectors of a volume descriptor sequence.
const MAX_VDS_SECTORS: u64 = 512;

// ---------------------------------------------------------------- descriptors

fn crc16(data: &[u8]) -> u16 {
    let mut crc = 0u16;
    for &b in data {
        crc ^= u16::from(b) << 8;
        for _ in 0..8 {
            crc = if crc & 0x8000 != 0 { (crc << 1) ^ 0x1021 } else { crc << 1 };
        }
    }
    crc
}

/// Checks the tag at the start of `b` and returns its identifier. With `crc`
/// the CRC of the descriptor is checked too (when its length fits in `b`).
fn tag(b: &[u8], crc: bool) -> Res<u16> {
    let t = slice(b, 0, 16)?;
    let sum = t.iter().enumerate().filter(|&(i, _)| i != 4).fold(0u8, |a, (_, &v)| a.wrapping_add(v));
    if sum != t[4] {
        return Err("a descriptor has a bad checksum".to_string());
    }
    let len = usize::from(le16(t, 10)?);
    if crc && len > 0 && 16 + len <= b.len() && crc16(&b[16..16 + len]) != le16(t, 8)? {
        return Err("a descriptor has a bad CRC".to_string());
    }
    le16(t, 0)
}

/// Decodes an OSTA CS0 string (a name in a file identifier descriptor).
fn decode_cs0(b: &[u8]) -> String {
    match b.split_first() {
        Some((8, rest)) => rest.iter().map(|&c| c as char).collect(),
        Some((16, rest)) => utf16be(rest),
        Some((_, rest)) => String::from_utf8_lossy(rest).into_owned(),
        None => String::new(),
    }
}

/// A 12-byte UDF timestamp.
fn timestamp(b: &[u8]) -> Option<SystemTime> {
    let ts = u16::from_le_bytes([*b.first()?, *b.get(1)?]);
    let mut tz = i64::from(ts & 0x0FFF);
    if tz >= 0x800 {
        tz -= 0x1000;
    }
    let tz = if (ts >> 12) == 1 && (-1440..=1440).contains(&tz) { tz } else { 0 };
    let year = u32::from(le16(b, 2).ok()?);
    unix_time(year, u32::from(*b.get(4)?), u32::from(*b.get(5)?), u32::from(*b.get(6)?), u32::from(*b.get(7)?), u32::from(*b.get(8)?), tz)
}

// ---------------------------------------------------------------- partitions

/// How the blocks of one partition map to sectors of the image.
enum Map {
    /// A plain partition starting at a sector.
    Direct { start: u64 },
    /// Like `Direct`, but packets that were replaced are read from the spare area.
    Sparable { start: u64, packet: u64, table: HashMap<u32, u32> },
    /// A metadata partition: `(first block, first sector, blocks)` of its pieces.
    Meta { segs: Vec<(u64, u64, u64)> },
}

struct Maps(Vec<Map>);

impl Maps {
    /// The sector of `block` of the partition map `index` and how many blocks
    /// from there are contiguous.
    fn locate(&self, index: u16, block: u64) -> Res<(u64, u64)> {
        let map = self.0.get(usize::from(index)).ok_or_else(|| format!("a partition reference ({index}) is out of range"))?;
        match map {
            Map::Direct { start } => Ok((start.checked_add(block).ok_or("a block number is too big")?, 1 << 32)),
            Map::Sparable { start, packet, table } => {
                let in_packet = block % packet;
                let first = u32::try_from(block - in_packet).ok();
                match first.and_then(|f| table.get(&f)) {
                    Some(&mapped) => Ok((u64::from(mapped) + in_packet, packet - in_packet)),
                    None => Ok((start.checked_add(block).ok_or("a block number is too big")?, packet - in_packet)),
                }
            }
            Map::Meta { segs } => segs
                .iter()
                .find(|&&(first, _, n)| block >= first && block - first < n)
                .map(|&(first, sector, n)| (sector + (block - first), n - (block - first)))
                .ok_or_else(|| format!("block {block} is outside of the metadata partition")),
        }
    }
}

struct Pd {
    vdsn: u32,
    start: u64,
}

struct Vds {
    lvd: Vec<u8>,
    pds: HashMap<u16, Pd>,
}

/// Whether `b` has the volume structure descriptor of NSR02/NSR03.
fn has_nsr<R: Read + Seek>(src: &mut Source<R>) -> bool {
    for sector in 16..16 + 32 {
        let mut b = [0u8; 8];
        if src.fill(sector * SECTOR, &mut b).is_err() {
            return false;
        }
        match &b[1..6] {
            b"NSR02" | b"NSR03" => return true,
            b"CD001" | b"BEA01" | b"TEA01" | b"BOOT2" | b"CDW02" => {}
            _ => return false,
        }
    }
    false
}

/// The main and the reserve volume descriptor sequence, as `(length, sector)`.
fn find_anchor<R: Read + Seek>(src: &mut Source<R>) -> Res<[(u32, u32); 2]> {
    let sectors = src.len() / SECTOR;
    let mut candidates = vec![256];
    if let Some(last) = sectors.checked_sub(1) {
        candidates.push(last);
        if let Some(l) = last.checked_sub(256) {
            candidates.push(l);
        }
    }
    for c in candidates {
        if c >= sectors {
            continue;
        }
        let Ok(b) = src.read_at(c * SECTOR, 32) else { continue };
        if tag(&b, false) == Ok(2) {
            return Ok([(le32(&b, 16)?, le32(&b, 20)?), (le32(&b, 24)?, le32(&b, 28)?)]);
        }
    }
    Err("no UDF anchor volume descriptor found".to_string())
}

fn read_vds<R: Read + Seek>(src: &mut Source<R>, first: (u32, u32)) -> Res<Vds> {
    let mut lvd: Option<(u32, Vec<u8>)> = None;
    let mut pds: HashMap<u16, Pd> = HashMap::new();
    let mut todo = vec![first];
    let mut hops = 0;
    'sequences: while let Some((len, loc)) = todo.pop() {
        let count = (u64::from(len) / SECTOR).min(MAX_VDS_SECTORS);
        for i in 0..count {
            let b = src.read_at((u64::from(loc) + i) * SECTOR, SECTOR)?;
            if b[..16].iter().all(|&v| v == 0) {
                break 'sequences;
            }
            match tag(&b, true)? {
                3 => {
                    hops += 1;
                    if hops > 16 {
                        return Err("too many volume descriptor pointers".to_string());
                    }
                    todo.push((le32(&b, 20)?, le32(&b, 24)?));
                    break;
                }
                5 => {
                    let (vdsn, number) = (le32(&b, 16)?, le16(&b, 22)?);
                    if pds.get(&number).is_none_or(|p| p.vdsn < vdsn) {
                        pds.insert(number, Pd { vdsn, start: u64::from(le32(&b, 188)?) });
                    }
                }
                6 => {
                    let vdsn = le32(&b, 16)?;
                    if lvd.as_ref().is_none_or(|(v, _)| *v < vdsn) {
                        lvd = Some((vdsn, b));
                    }
                }
                8 => break 'sequences,
                _ => {}
            }
        }
    }
    match lvd {
        Some((_, lvd)) if !pds.is_empty() => Ok(Vds { lvd, pds }),
        _ => Err("the volume descriptor sequence has no logical volume or partition".to_string()),
    }
}

/// The partition maps declared by a logical volume descriptor.
fn build_maps<R: Read + Seek>(src: &mut Source<R>, vds: &Vds) -> Res<Maps> {
    if le32(&vds.lvd, 212)? != SECTOR as u32 {
        return Err(format!("the logical block size is {}, only {SECTOR} is supported", le32(&vds.lvd, 212)?));
    }
    let count = le32(&vds.lvd, 268)? as usize;
    let table = slice(&vds.lvd, 440, le32(&vds.lvd, 264)? as usize)?;
    let start_of = |part: u16| vds.pds.get(&part).map(|p| p.start).ok_or_else(|| format!("partition {part} is missing"));
    let mut maps = Vec::new();
    let mut numbers = Vec::new();
    // (map index, underlying partition number, metadata file, mirror file)
    let mut metas = Vec::new();
    let mut pos = 0;
    for _ in 0..count.min(64) {
        let (kind, len) = (byte(table, pos)?, usize::from(byte(table, pos + 1)?));
        let m = slice(table, pos, len)?;
        pos += len.max(2);
        match kind {
            1 => {
                let part = le16(m, 4)?;
                maps.push(Map::Direct { start: start_of(part)? });
                numbers.push(part);
            }
            2 => {
                let id = slice(m, 5, 23)?;
                let part = le16(m, 38)?;
                if id.starts_with(b"*UDF Sparable Partition") {
                    let packet = u64::from(le16(m, 40)?);
                    if packet == 0 {
                        return Err("the sparable partition has no packet length".to_string());
                    }
                    let (n, size) = (usize::from(byte(m, 42)?), le32(m, 44)?);
                    let mut locs = Vec::new();
                    for i in 0..n {
                        locs.push(le32(m, 48 + 4 * i)?);
                    }
                    let table = read_sparing_table(src, &locs, size)?;
                    maps.push(Map::Sparable { start: start_of(part)?, packet, table });
                } else if id.starts_with(b"*UDF Metadata Partition") {
                    metas.push((maps.len(), part, le32(m, 40)?, le32(m, 44)?));
                    maps.push(Map::Meta { segs: Vec::new() });
                } else if id.starts_with(b"*UDF Virtual Partition") {
                    return Err("virtual partitions (incremental CD-R with a VAT) are not supported".to_string());
                } else {
                    return Err("an unknown partition map type is not supported".to_string());
                }
                numbers.push(part);
            }
            n => return Err(format!("partition map type {n} is not supported")),
        }
    }
    let mut maps = Maps(maps);
    for (index, part, main, mirror) in metas {
        let under = numbers
            .iter()
            .enumerate()
            .position(|(i, &n)| n == part && !matches!(maps.0[i], Map::Meta { .. }))
            .ok_or("the metadata partition has no underlying partition")? as u16;
        let segs = match meta_segments(src, &maps, under, main) {
            Ok(s) => s,
            Err(e) => meta_segments(src, &maps, under, mirror).map_err(|_| e)?,
        };
        maps.0[index] = Map::Meta { segs };
    }
    Ok(maps)
}

fn read_sparing_table<R: Read + Seek>(src: &mut Source<R>, locs: &[u32], size: u32) -> Res<HashMap<u32, u32>> {
    for &loc in locs {
        let Ok(b) = src.read_at(u64::from(loc) * SECTOR, u64::from(size).clamp(64, 1 << 20)) else { continue };
        if !slice(&b, 17, 18).is_ok_and(|id| id.starts_with(b"*UDF Sparing Table")) || tag(&b, false).is_err() {
            continue;
        }
        let n = usize::from(le16(&b, 48)?);
        let mut table = HashMap::new();
        for i in 0..n {
            let (orig, mapped) = (le32(&b, 56 + 8 * i)?, le32(&b, 60 + 8 * i)?);
            if orig < 0xFFFF_FFF0 {
                table.insert(orig, mapped);
            }
        }
        return Ok(table);
    }
    Err("the sparing table can't be read".to_string())
}

/// The pieces of the metadata file at `block` of partition map `under`.
fn meta_segments<R: Read + Seek>(src: &mut Source<R>, maps: &Maps, under: u16, block: u32) -> Res<Vec<(u64, u64, u64)>> {
    let mut budget = MAX_EXTENTS;
    let (fe, partref) = read_fe(src, maps, under, u64::from(block))?;
    let (extents, _) = fe_extents(src, maps, &fe, partref, &mut budget)?;
    let (mut segs, mut pos) = (Vec::new(), 0u64);
    for e in extents {
        if let Extent::Data { offset, len } = e {
            segs.push((pos / SECTOR, offset / SECTOR, len.div_ceil(SECTOR)));
        }
        pos += e.len().div_ceil(SECTOR) * SECTOR;
    }
    Ok(segs)
}

// ---------------------------------------------------------------- file entries

struct Fe {
    file_type: u8,
    size: u64,
    mtime: Option<SystemTime>,
    ad_type: u8,
    /// The allocation descriptors, or the data itself for `ad_type` 3.
    ads: Vec<u8>,
}

/// Reads the file entry at `block` of partition map `partref` (following
/// indirect entries). Returns it with the partition map it was found in.
fn read_fe<R: Read + Seek>(src: &mut Source<R>, maps: &Maps, mut partref: u16, mut block: u64) -> Res<(Fe, u16)> {
    for _ in 0..8 {
        let (sector, _) = maps.locate(partref, block)?;
        let b = src.read_at(sector.checked_mul(SECTOR).ok_or("a sector number is too big")?, SECTOR)?;
        match tag(&b, false)? {
            id @ (261 | 266) => {
                let strategy = le16(&b, 20)?;
                if strategy != 4 {
                    return Err(format!("ICB strategy {strategy} is not supported"));
                }
                let (mtime, ea) = if id == 261 { (84, 168) } else { (92, 208) };
                let ads_start = (ea + 8usize).checked_add(le32(&b, ea)? as usize).ok_or_else(cut)?;
                let ads = slice(&b, ads_start, le32(&b, ea + 4)? as usize)?.to_vec();
                let fe = Fe {
                    file_type: byte(&b, 27)?,
                    size: le64(&b, 56)?,
                    mtime: timestamp(slice(&b, mtime, 12)?),
                    ad_type: (le16(&b, 34)? & 7) as u8,
                    ads,
                };
                return Ok((fe, partref));
            }
            259 => {
                block = u64::from(le32(&b, 40)?);
                partref = le16(&b, 44)?;
            }
            id => return Err(format!("descriptor {id} found where a file entry should be")),
        }
    }
    Err("too many indirect entries".to_string())
}

/// One allocation descriptor.
struct Ad {
    /// 0 recorded, 1 allocated but not recorded, 2 not allocated, 3 continuation.
    kind: u8,
    len: u64,
    /// Bytes of `len` that are recorded (extended descriptors only).
    recorded: u64,
    block: u64,
    partref: u16,
}

fn parse_ads(ad_type: u8, b: &[u8], partref: u16) -> Res<Vec<Ad>> {
    let step = match ad_type {
        0 => 8,
        1 => 16,
        2 => 20,
        _ => return Err("unknown allocation descriptor type".to_string()),
    };
    let mut out = Vec::new();
    for c in b.chunks_exact(step) {
        let word = le32(c, 0)?;
        if word == 0 {
            break;
        }
        let len = u64::from(word & 0x3FFF_FFFF);
        let mut ad = Ad { kind: (word >> 30) as u8, len, recorded: len, block: u64::from(le32(c, 4)?), partref };
        match ad_type {
            1 => ad.partref = le16(c, 8)?,
            2 => {
                ad.recorded = u64::from(le32(c, 4)?).min(len);
                ad.block = u64::from(le32(c, 12)?);
                ad.partref = le16(c, 16)?;
            }
            _ => {}
        }
        out.push(ad);
    }
    Ok(out)
}

/// The extents of a file and its inline data. `budget` counts down the
/// extents the whole image may have.
fn fe_extents<R: Read + Seek>(
    src: &mut Source<R>,
    maps: &Maps,
    fe: &Fe,
    partref: u16,
    budget: &mut usize,
) -> Res<(Vec<Extent>, Option<Vec<u8>>)> {
    if fe.ad_type == 3 {
        return Ok((Vec::new(), Some(fe.ads.clone())));
    }
    let mut queue = parse_ads(fe.ad_type, &fe.ads, partref)?.into_iter();
    let mut extents = Vec::new();
    let mut continuations = 0;
    loop {
        let Some(ad) = queue.next() else { break };
        match ad.kind {
            3 => {
                continuations += 1;
                if continuations > MAX_CONTINUATIONS {
                    return Err("a file has too many continuation extents".to_string());
                }
                let (sector, _) = maps.locate(ad.partref, ad.block)?;
                let b = src.read_at(sector.checked_mul(SECTOR).ok_or("a sector number is too big")?, SECTOR)?;
                if tag(&b, false)? != 258 {
                    return Err("a continuation extent isn't an allocation extent descriptor".to_string());
                }
                let bytes = slice(&b, 24, le32(&b, 20)? as usize)?;
                queue = parse_ads(fe.ad_type, bytes, partref)?.into_iter();
            }
            0 => {
                let (mut block, mut left) = (ad.block, ad.recorded);
                while left > 0 {
                    let (sector, run) = maps.locate(ad.partref, block)?;
                    let n = left.min(run.saturating_mul(SECTOR));
                    let offset = sector.checked_mul(SECTOR).ok_or("a sector number is too big")?;
                    push_extent(&mut extents, Extent::Data { offset, len: n });
                    *budget = budget.checked_sub(1).ok_or("the image has too many extents")?;
                    block += n.div_ceil(SECTOR);
                    left -= n;
                }
                push_extent(&mut extents, Extent::Hole(ad.len - ad.recorded));
            }
            _ => {
                *budget = budget.checked_sub(1).ok_or("the image has too many extents")?;
                push_extent(&mut extents, Extent::Hole(ad.len));
            }
        }
        if extents.len() > MAX_EXTENTS {
            return Err("a file has too many extents".to_string());
        }
    }
    Ok((extents, None))
}

// ---------------------------------------------------------------- walking

struct Walker<'a, R> {
    src: &'a mut Source<R>,
    maps: Maps,
    image: Image,
    seen: HashSet<u64>,
    budget: usize,
    dir_bytes: u64,
}

impl<R: Read + Seek> Walker<'_, R> {
    fn walk(&mut self, dir: &Fe, partref: u16, path: &[String]) -> Res<()> {
        if path.len() >= MAX_DEPTH {
            return Err("the folders are nested too deep".to_string());
        }
        let (extents, inline) = fe_extents(self.src, &self.maps, dir, partref, &mut self.budget)?;
        self.dir_bytes += dir.size;
        if self.dir_bytes > MAX_DIR_TOTAL {
            return Err("the folders are too big".to_string());
        }
        let data = read_data(self.src, dir.size, &extents, &inline, MAX_DIR)?;
        let mut pos = 0;
        while pos + 38 <= data.len() {
            let b = &data[pos..];
            if b[..16].iter().all(|&v| v == 0) {
                break;
            }
            if tag(b, false)? != 257 {
                return Err("a folder has a damaged entry".to_string());
            }
            let (flags, name_len) = (byte(b, 18)?, usize::from(byte(b, 19)?));
            let (block, child_ref, impl_len) = (u64::from(le32(b, 24)?), le16(b, 28)?, usize::from(le16(b, 36)?));
            let raw = slice(b, 38 + impl_len, name_len)?;
            pos += (38 + impl_len + name_len + 3) & !3;
            // Deleted, parent, or without a name.
            if flags & 0x0C != 0 || name_len == 0 {
                continue;
            }
            let name = decode_cs0(raw);
            let (fe, fe_ref) = read_fe(self.src, &self.maps, child_ref, block)?;
            let mut entry_path = path.to_vec();
            entry_path.push(name);
            let shown = entry_path.join("/");
            match fe.file_type {
                4 => {
                    let key = self.maps.locate(child_ref, block)?.0;
                    if !self.seen.insert(key) {
                        self.image.note(format!("skipped {shown}: the folder was already listed (loop)"));
                        continue;
                    }
                    self.image.add(Entry::dir(entry_path.clone(), fe.mtime))?;
                    self.walk(&fe, fe_ref, &entry_path)?;
                }
                0 | 5 => {
                    let (extents, inline) = fe_extents(self.src, &self.maps, &fe, fe_ref, &mut self.budget)?;
                    self.image.add(Entry::file(entry_path, fe.size, extents, inline, fe.mtime))?;
                }
                13 => {}
                _ => self.image.note(format!("skipped {shown}: not a regular file or folder")),
            }
        }
        Ok(())
    }
}

fn format_name(lvd: &[u8]) -> String {
    let rev = if slice(lvd, 217, 19).is_ok_and(|id| id == b"*OSTA UDF Compliant") { le16(lvd, 240).unwrap_or(0) } else { 0 };
    match rev {
        0 => "UDF".to_string(),
        r => format!("UDF {}.{:02x}", r >> 8, r & 0xFF),
    }
}

/// Lists the UDF file system of the image: `None` when there is none, an error
/// when there is one that can't be read.
pub fn read<R: Read + Seek>(src: &mut Source<R>) -> Res<Option<Image>> {
    if !has_nsr(src) {
        return Ok(None);
    }
    let [main, reserve] = find_anchor(src)?;
    let vds = match read_vds(src, main) {
        Ok(v) => v,
        Err(e) => read_vds(src, reserve).map_err(|_| e)?,
    };
    let maps = build_maps(src, &vds)?;
    // The file set descriptor: where it is is in the logical volume contents use.
    let (fsd_len, fsd_block, fsd_ref) = (le32(&vds.lvd, 248)?, u64::from(le32(&vds.lvd, 252)?), le16(&vds.lvd, 256)?);
    let mut root = None;
    for i in 0..(u64::from(fsd_len) / SECTOR).clamp(1, 64) {
        let (sector, _) = maps.locate(fsd_ref, fsd_block + i)?;
        let b = src.read_at(sector * SECTOR, SECTOR)?;
        match tag(&b, false)? {
            256 => {
                root = Some((u64::from(le32(&b, 404)?), le16(&b, 408)?));
                break;
            }
            8 => break,
            _ => {}
        }
    }
    let (block, partref) = root.ok_or("the file set descriptor is missing")?;
    let (root_fe, root_ref) = read_fe(src, &maps, partref, block)?;
    if root_fe.file_type != 4 {
        return Err("the root is not a folder".to_string());
    }
    let mut walker = Walker {
        src,
        image: Image::new(format_name(&vds.lvd)),
        seen: HashSet::from([maps.locate(partref, block)?.0]),
        maps,
        budget: MAX_EXTENTS,
        dir_bytes: 0,
    };
    walker.walk(&root_fe, root_ref, &[])?;
    Ok(Some(walker.image))
}

#[cfg(test)]
mod tests {
    use super::super::testing::*;
    use super::*;
    use std::io::Cursor;

    const PSTART: u64 = 64;

    fn set(b: &mut [u8], off: usize, v: &[u8]) {
        b[off..off + v.len()].copy_from_slice(v);
    }

    /// Gives `b` a tag: identifier, location, CRC and checksum.
    fn tagged(mut b: Vec<u8>, id: u16, loc: u32) -> Vec<u8> {
        let crc = crc16(&b[16..]);
        set(&mut b, 0, &id.to_le_bytes());
        set(&mut b, 2, &3u16.to_le_bytes());
        set(&mut b, 8, &crc.to_le_bytes());
        let crc_len = (b.len() - 16) as u16;
        set(&mut b, 10, &crc_len.to_le_bytes());
        set(&mut b, 12, &loc.to_le_bytes());
        let sum = b[..16].iter().enumerate().filter(|&(i, _)| i != 4).fold(0u8, |a, (_, &v)| a.wrapping_add(v));
        b[4] = sum;
        b
    }

    fn pd(vdsn: u32, number: u16, start: u32) -> Vec<u8> {
        let mut b = vec![0u8; 512];
        set(&mut b, 16, &vdsn.to_le_bytes());
        set(&mut b, 22, &number.to_le_bytes());
        set(&mut b, 188, &start.to_le_bytes());
        set(&mut b, 192, &100_000u32.to_le_bytes());
        b
    }

    fn map1(part: u16) -> Vec<u8> {
        let mut m = vec![1, 6, 1, 0, 0, 0];
        set(&mut m, 4, &part.to_le_bytes());
        m
    }

    fn map2(id: &str, part: u16) -> Vec<u8> {
        let mut m = vec![0u8; 64];
        m[0] = 2;
        m[1] = 64;
        set(&mut m, 5, id.as_bytes());
        set(&mut m, 38, &part.to_le_bytes());
        m
    }

    fn map_meta(part: u16, main: u32, mirror: u32) -> Vec<u8> {
        let mut m = map2("*UDF Metadata Partition", part);
        set(&mut m, 40, &main.to_le_bytes());
        set(&mut m, 44, &mirror.to_le_bytes());
        m
    }

    fn map_sparable(part: u16, packet: u16, tables: &[u32]) -> Vec<u8> {
        let mut m = map2("*UDF Sparable Partition", part);
        m.resize(48 + 4 * tables.len(), 0);
        m[1] = m.len() as u8;
        set(&mut m, 40, &packet.to_le_bytes());
        m[42] = tables.len() as u8;
        set(&mut m, 44, &2048u32.to_le_bytes());
        for (i, t) in tables.iter().enumerate() {
            set(&mut m, 48 + 4 * i, &t.to_le_bytes());
        }
        m
    }

    /// The logical volume descriptor; the file set descriptor is at `fsd_ref`, block 0.
    fn lvd(vdsn: u32, maps: &[Vec<u8>], fsd_ref: u16, rev: u16) -> Vec<u8> {
        let table: Vec<u8> = maps.concat();
        let mut b = vec![0u8; 440 + table.len()];
        set(&mut b, 16, &vdsn.to_le_bytes());
        set(&mut b, 212, &2048u32.to_le_bytes());
        set(&mut b, 217, b"*OSTA UDF Compliant");
        set(&mut b, 240, &rev.to_le_bytes());
        set(&mut b, 248, &2048u32.to_le_bytes());
        set(&mut b, 256, &fsd_ref.to_le_bytes());
        set(&mut b, 264, &(table.len() as u32).to_le_bytes());
        set(&mut b, 268, &(maps.len() as u32).to_le_bytes());
        set(&mut b, 440, &table);
        b
    }

    fn stamp() -> [u8; 12] {
        let mut t = [0u8; 12];
        set(&mut t, 0, &0x1000u16.to_le_bytes());
        set(&mut t, 2, &2021u16.to_le_bytes());
        t[4..9].copy_from_slice(&[6, 15, 12, 30, 45]);
        t
    }

    fn fe(file_type: u8, size: u64, ad_type: u16, ads: &[u8], extended: bool) -> Vec<u8> {
        let (base, mtime, ea) = if extended { (216, 92, 208) } else { (176, 84, 168) };
        let mut b = vec![0u8; base + ads.len()];
        set(&mut b, 20, &4u16.to_le_bytes());
        b[27] = file_type;
        set(&mut b, 34, &ad_type.to_le_bytes());
        set(&mut b, 56, &size.to_le_bytes());
        set(&mut b, mtime, &stamp());
        set(&mut b, ea + 4, &(ads.len() as u32).to_le_bytes());
        set(&mut b, base, ads);
        tagged(b, if extended { 266 } else { 261 }, 0)
    }

    fn short_ad(kind: u32, len: u32, block: u32) -> Vec<u8> {
        [(kind << 30 | len).to_le_bytes(), block.to_le_bytes()].concat()
    }

    fn long_ad(kind: u32, len: u32, block: u32, partref: u16) -> Vec<u8> {
        let mut b = short_ad(kind, len, block);
        b.extend_from_slice(&partref.to_le_bytes());
        b.resize(16, 0);
        b
    }

    fn fid(name: &str, flags: u8, block: u32, partref: u16) -> Vec<u8> {
        let mut id = if name.chars().all(|c| (c as u32) < 256) {
            let mut v = vec![8];
            v.extend(name.chars().map(|c| c as u8));
            v
        } else {
            let mut v = vec![16];
            v.extend(name.encode_utf16().flat_map(u16::to_be_bytes));
            v
        };
        if name.is_empty() {
            id.clear();
        }
        let mut b = vec![0u8; 38 + id.len()];
        b[18] = flags;
        b[19] = id.len() as u8;
        set(&mut b, 24, &block.to_le_bytes());
        set(&mut b, 28, &partref.to_le_bytes());
        set(&mut b, 38, &id);
        let mut b = tagged(b, 257, 0);
        b.resize(b.len().div_ceil(4) * 4, 0);
        b
    }

    /// An image with volume recognition, anchor, descriptor sequences and a partition at `pstart`.
    struct Udf {
        img: Img,
        pstart: u64,
    }

    impl Udf {
        fn new(pstart: u64, maps: &[Vec<u8>], fsd_ref: u16, rev: u16, parts: &[Vec<u8>]) -> Udf {
            let mut img = Img::default();
            img.put(16 * 2048 + 1, b"BEA01");
            img.put(17 * 2048 + 1, b"NSR03");
            img.put(18 * 2048 + 1, b"TEA01");
            let anchor = {
                let mut b = vec![0u8; 512 - 16];
                b[0..4].copy_from_slice(&(6u32 * 2048).to_le_bytes());
                b[4..8].copy_from_slice(&32u32.to_le_bytes());
                b[8..12].copy_from_slice(&(6u32 * 2048).to_le_bytes());
                b[12..16].copy_from_slice(&40u32.to_le_bytes());
                let mut full = vec![0u8; 16];
                full.extend(b);
                full
            };
            img.put(256 * 2048, &tagged(anchor, 2, 256));
            for (base, vdsn) in [(32u64, 2u32), (40, 1)] {
                for (i, p) in parts.iter().enumerate() {
                    let mut p = p.clone();
                    set(&mut p, 16, &vdsn.to_le_bytes());
                    img.put((base + i as u64) * 2048, &tagged(p, 5, 0));
                }
                let mut l = lvd(vdsn, maps, fsd_ref, rev);
                l[16..20].copy_from_slice(&vdsn.to_le_bytes());
                let n = parts.len() as u64;
                img.put((base + n) * 2048, &tagged(l, 6, 0));
                img.put((base + n + 1) * 2048, &tagged(vec![0u8; 512], 8, 0));
            }
            Udf { img, pstart }
        }

        /// One plain partition 0 starting at `pstart`.
        fn simple(pstart: u64) -> Udf {
            Udf::new(pstart, &[map1(0)], 0, 0x201, &[pd(0, 0, pstart as u32)])
        }

        fn block(&mut self, n: u64, data: &[u8]) {
            self.img.put((self.pstart + n) * 2048, data);
        }

        /// File set descriptor at block 0 with the root at block 1.
        fn fsd(&mut self) {
            let mut b = vec![0u8; 512];
            set(&mut b, 400, &long_ad(0, 2048, 1, 0));
            self.block(0, &tagged(b, 256, 0));
        }
    }

    fn list_dense(img: &Img) -> Res<Image> {
        let mut src = Source::new(Cursor::new(img.dense())).unwrap();
        list(&mut src, Platform::Unix)
    }

    /// A small image with the usual cases; returns it and the data of "a.txt".
    fn sample() -> Udf {
        let mut u = Udf::simple(PSTART);
        u.fsd();
        // Root: block 1 holds the entry, its short_ad points at block 2.
        let root = [
            fid("", 0x0A, 1, 0),
            fid("a.txt", 0, 10, 0),
            fid("sub", 2, 11, 0),
            fid("gone", 0x04, 10, 0),
            fid("empty", 0, 12, 0),
            fid("inline", 0, 13, 0),
            fid("holey", 0, 14, 0),
            fid("é😀.txt", 0, 15, 0),
            fid("streams", 0, 16, 0),
        ]
        .concat();
        u.block(1, &fe(4, root.len() as u64, 0, &short_ad(0, root.len() as u32, 2), false));
        u.block(2, &root);
        u.block(10, &fe(5, 11, 0, &short_ad(0, 11, 20), false));
        u.block(20, b"hello world");
        let sub = [fid("", 0x08, 1, 0), fid("b.txt", 0, 17, 0)].concat();
        u.block(11, &fe(4, sub.len() as u64, 0, &short_ad(0, sub.len() as u32, 3), true));
        u.block(3, &sub);
        u.block(12, &fe(5, 0, 0, &[], false));
        u.block(13, &fe(5, 5, 3, b"inlin", false));
        // data(2048) hole(4096) data(100): a file of 6244 bytes.
        let ads = [short_ad(0, 2048, 21), short_ad(1, 4096, 0), short_ad(0, 100, 22)].concat();
        u.block(14, &fe(5, 6244, 0, &ads, false));
        u.block(21, &[7u8; 2048]);
        u.block(22, &[9u8; 100]);
        u.block(15, &fe(5, 3, 1, &long_ad(0, 3, 23, 0), true));
        u.block(23, b"abc");
        u.block(16, &fe(13, 0, 0, &[], false));
        u.block(17, &fe(5, 2, 0, &short_ad(0, 2, 24), false));
        u.block(24, b"b!");
        u
    }

    #[test]
    fn lists_the_sample() {
        let u = sample();
        let mut src = Source::new(Cursor::new(u.img.dense())).unwrap();
        let image = list(&mut src, Platform::Unix).unwrap();
        assert_eq!(image.format, "UDF 2.01");
        let got = summary(&image);
        let want: Vec<(String, char, u64)> = [
            ("a.txt", 'f', 11),
            ("sub", 'd', 0),
            ("sub/b.txt", 'f', 2),
            ("empty", 'f', 0),
            ("inline", 'f', 5),
            ("holey", 'f', 6244),
            ("é😀.txt", 'f', 3),
        ]
        .iter()
        .map(|&(p, k, s)| (p.to_string(), k, s))
        .collect();
        assert_eq!(got, want);
        assert_eq!(file_data(&mut src, find(&image, "a.txt")), b"hello world");
        assert_eq!(file_data(&mut src, find(&image, "sub/b.txt")), b"b!");
        assert_eq!(file_data(&mut src, find(&image, "inline")), b"inlin");
        assert_eq!(file_data(&mut src, find(&image, "é😀.txt")), b"abc");
        let holey = file_data(&mut src, find(&image, "holey"));
        assert_eq!(holey.len(), 6244);
        assert!(holey[..2048].iter().all(|&b| b == 7));
        assert!(holey[2048..6144].iter().all(|&b| b == 0));
        assert!(holey[6144..].iter().all(|&b| b == 9));
        assert!(matches!(find(&image, "holey").extents[1], Extent::Hole(4096)));
        assert!(find(&image, "a.txt").mtime.is_some());
        assert!(image.notes.is_empty(), "{:?}", image.notes);
    }

    #[test]
    fn revisions_are_shown() {
        for (rev, name) in [(0x102, "UDF 1.02"), (0x150, "UDF 1.50"), (0x250, "UDF 2.50"), (0x260, "UDF 2.60")] {
            let mut u = Udf::new(PSTART, &[map1(0)], 0, rev, &[pd(0, 0, 64)]);
            u.fsd();
            u.block(1, &fe(4, 0, 3, &[], false));
            assert_eq!(list_dense(&u.img).unwrap().format, name);
        }
    }

    #[test]
    fn highest_sequence_number_wins_and_reserve_is_used() {
        // The main sequence (vdsn 2) says partition starts at 64, the reserve (vdsn 1) too: damage the main one.
        let mut u = sample();
        assert!(list_dense(&u.img).is_ok());
        u.img.put(33 * 2048 + 5, &[0xEE]);
        assert!(list_dense(&u.img).is_ok(), "reserve sequence");
        let mut u2 = sample();
        u2.img.put(33 * 2048 + 5, &[0xEE]);
        u2.img.put(41 * 2048 + 5, &[0xEE]);
        assert!(list_dense(&u2.img).is_err());
        // A second partition descriptor with a lower number is ignored.
        let mut v = Udf::new(PSTART, &[map1(0)], 0, 0x201, &[pd(0, 0, 64), pd(0, 0, 9999)]);
        v.fsd();
        v.block(1, &fe(4, 0, 3, &[], false));
        // Both have vdsn 2 in the helper, so the first stays.
        assert!(list_dense(&v.img).is_ok());
    }

    #[test]
    fn anchor_at_the_end() {
        let u = sample();
        let mut bytes = u.img.dense();
        let anchor = bytes[256 * 2048..257 * 2048].to_vec();
        bytes[256 * 2048..257 * 2048].fill(0);
        assert!(list(&mut Source::new(Cursor::new(bytes.clone())).unwrap(), Platform::Unix).is_err());
        bytes.resize(bytes.len() + 2048 * 10, 0);
        let last = bytes.len() - 2048;
        bytes[last..].copy_from_slice(&anchor);
        assert!(list(&mut Source::new(Cursor::new(bytes)).unwrap(), Platform::Unix).is_ok());
    }

    #[test]
    fn metadata_partition() {
        // Partition 0 at sector 64; the metadata file is at its block 3 and its data at block 20..28.
        let maps = [map1(0), map_meta(0, 3, 4)];
        let mut u = Udf::new(PSTART, &maps, 1, 0x250, &[pd(0, 0, 64)]);
        u.block(3, &fe(5, 8 * 2048, 0, &short_ad(0, 8 * 2048, 20), true));
        // Metadata block k is physical block 20 + k.
        let fsd_at = |k: u64| (PSTART + 20 + k) * 2048;
        let mut f = vec![0u8; 512];
        set(&mut f, 400, &long_ad(0, 2048, 1, 1));
        u.img.put(fsd_at(0), &tagged(f, 256, 0));
        let root = [fid("", 0x08, 1, 1), fid("big.bin", 0, 2, 1), fid("d", 2, 3, 1)].concat();
        u.img.put(fsd_at(1), &fe(4, root.len() as u64, 3, &root, true));
        // The file entry is in the metadata partition, its data in the physical one (long_ad).
        u.img.put(fsd_at(2), &fe(5, 5000, 1, &long_ad(0, 5000, 40, 0), true));
        u.img.put(fsd_at(3), &fe(4, 0, 3, &[], true));
        u.block(40, &[3u8; 5000]);
        let mut src = Source::new(Cursor::new(u.img.dense())).unwrap();
        let image = list(&mut src, Platform::Unix).unwrap();
        assert_eq!(image.format, "UDF 2.50");
        assert_eq!(summary(&image), [("big.bin".to_string(), 'f', 5000), ("d".to_string(), 'd', 0)]);
        assert!(file_data(&mut src, find(&image, "big.bin")).iter().all(|&b| b == 3));
    }

    #[test]
    fn metadata_mirror_is_used_when_the_main_file_is_bad() {
        let maps = [map1(0), map_meta(0, 3, 4)];
        let mut u = Udf::new(PSTART, &maps, 1, 0x250, &[pd(0, 0, 64)]);
        u.block(3, &[0xFFu8; 64]);
        u.block(4, &fe(5, 2 * 2048, 0, &short_ad(0, 2 * 2048, 20), true));
        let mut f = vec![0u8; 512];
        set(&mut f, 400, &long_ad(0, 2048, 1, 1));
        u.block(20, &tagged(f, 256, 0));
        u.block(21, &fe(4, 0, 3, &[], true));
        assert!(list_dense(&u.img).is_ok());
    }

    #[test]
    fn sparable_partition_applies_the_sparing_table() {
        // Packets of 32 blocks; the packet at block 32 of the partition is mapped to sector 500.
        let maps = [map_sparable(0, 32, &[300])];
        let mut u = Udf::new(PSTART, &maps, 0, 0x150, &[pd(0, 0, 64)]);
        u.fsd();
        let root = [fid("", 0x08, 1, 0), fid("f", 0, 40, 0)].concat();
        u.block(1, &fe(4, root.len() as u64, 3, &root, false));
        // File entry at block 40: in the remapped packet, so physically at sector 500 + 8.
        u.img.put((500 + 8) * 2048, &fe(5, 4, 0, &short_ad(0, 4, 70), false));
        // Its data at block 70: packet 64..95 isn't remapped.
        u.block(70, b"data");
        let mut t = vec![0u8; 56 + 16];
        set(&mut t, 17, b"*UDF Sparing Table");
        set(&mut t, 48, &2u16.to_le_bytes());
        set(&mut t, 56, &32u32.to_le_bytes());
        set(&mut t, 60, &500u32.to_le_bytes());
        set(&mut t, 64, &0xFFFF_FFFFu32.to_le_bytes());
        let mut table = tagged(t, 0, 300);
        table.resize(2048, 0);
        u.img.put(300 * 2048, &table);
        let mut src = Source::new(Cursor::new(u.img.dense())).unwrap();
        let image = list(&mut src, Platform::Unix).unwrap();
        assert_eq!(file_data(&mut src, find(&image, "f")), b"data");
        // Without the table it is an error.
        let mut u2 = Udf::new(PSTART, &[map_sparable(0, 32, &[301])], 0, 0x150, &[pd(0, 0, 64)]);
        u2.fsd();
        assert!(list_dense(&u2.img).is_err());
    }

    #[test]
    fn virtual_partition_is_not_supported() {
        let mut u = Udf::new(PSTART, &[map1(0), map2("*UDF Virtual Partition", 0)], 0, 0x150, &[pd(0, 0, 64)]);
        u.fsd();
        let e = list_dense(&u.img).err().unwrap();
        assert!(e.contains("virtual") && e.contains("not supported"), "{e}");
    }

    #[test]
    fn continuation_extents() {
        let mut u = Udf::simple(PSTART);
        u.fsd();
        let root = [fid("", 0x08, 1, 0), fid("f", 0, 5, 0)].concat();
        u.block(1, &fe(4, root.len() as u64, 3, &root, false));
        // The entry holds one extent and a continuation at block 6 with two more.
        let ads = [short_ad(0, 2048, 10), short_ad(3, 48, 6)].concat();
        u.block(5, &fe(5, 3 * 2048, 0, &ads, false));
        let more = [short_ad(0, 2048, 12), short_ad(0, 2048, 11)].concat();
        let mut aed = vec![0u8; 24 + more.len()];
        set(&mut aed, 20, &(more.len() as u32).to_le_bytes());
        set(&mut aed, 24, &more);
        u.block(6, &tagged(aed, 258, 0));
        u.block(10, &[1u8; 2048]);
        u.block(11, &[3u8; 2048]);
        u.block(12, &[2u8; 2048]);
        let mut src = Source::new(Cursor::new(u.img.dense())).unwrap();
        let image = list(&mut src, Platform::Unix).unwrap();
        let data = file_data(&mut src, find(&image, "f"));
        assert_eq!((data[0], data[2048], data[4096]), (1, 2, 3));
    }

    #[test]
    fn big_offsets_and_sizes() {
        // The partition starts at sector 3,000,000 (6.1 GB); a file of 5 x ~1 GiB lies in it.
        let start = 3_000_000u64;
        let mut u = Udf::simple(start);
        u.fsd();
        let root = [fid("", 0x08, 1, 0), fid("huge.bin", 0, 5, 0), fid("tail.bin", 0, 6, 0)].concat();
        u.block(1, &fe(4, root.len() as u64, 3, &root, true));
        const PIECE: u32 = 0x3FFF_F800;
        let ads: Vec<u8> = (0..5).flat_map(|i| short_ad(0, PIECE, 1000 + i * (PIECE / 2048))).collect();
        u.block(5, &fe(5, 5 * u64::from(PIECE), 0, &ads, true));
        u.block(6, &fe(5, 4, 0, &short_ad(0, 4, 3_000_000), true));
        u.block(3_000_000, b"tail");
        let total = (start + 3_001_000) * 2048 + 100;
        let mut src = Source::new(u.img.sparse(total)).unwrap();
        // The extents of huge.bin reach past the end of this image, but the listing doesn't care.
        let image = list(&mut src, Platform::Unix).unwrap();
        let huge = find(&image, "huge.bin");
        assert_eq!(huge.size, 5 * u64::from(PIECE));
        assert!(huge.size > 1 << 32);
        assert_eq!(huge.extents, [Extent::Data { offset: (start + 1000) * 2048, len: 5 * u64::from(PIECE) }]);
        let tail = find(&image, "tail.bin");
        assert_eq!(tail.extents, [Extent::Data { offset: (start + 3_000_000) * 2048, len: 4 }]);
        assert!((start + 3_000_000) * 2048 > 1 << 32);
    }

    #[test]
    fn folder_loop_is_cut() {
        let mut u = Udf::simple(PSTART);
        u.fsd();
        // Root contains "again", a folder that is the root itself.
        let root = [fid("", 0x08, 1, 0), fid("again", 2, 1, 0), fid("f", 0, 5, 0)].concat();
        u.block(1, &fe(4, root.len() as u64, 3, &root, false));
        u.block(5, &fe(5, 0, 3, &[], false));
        let image = list_dense(&u.img).unwrap();
        assert_eq!(summary(&image).len(), 1);
        assert_eq!(image.notes.len(), 1);
    }

    #[test]
    fn deep_nesting_is_an_error_not_a_crash() {
        let mut u = Udf::simple(400);
        u.fsd();
        // Block 1 is a folder containing a folder at block 2, which contains a folder at block 3, ...
        for i in 0..200u32 {
            let d = [fid("", 0x08, 1, 0), fid("d", 2, 1 + i + 1, 0)].concat();
            u.block(1 + u64::from(i), &fe(4, d.len() as u64, 3, &d, false));
        }
        let e = list_dense(&u.img).err().unwrap();
        assert!(e.contains("deep"), "{e}");
    }

    #[test]
    fn bad_descriptors_are_errors() {
        let mut u = sample();
        // Damage the checksum of the root file entry.
        u.img.put((PSTART + 1) * 2048 + 4, &[0x55]);
        assert!(list_dense(&u.img).err().unwrap().contains("checksum"));
        // Directory entry with a name length that runs out of the folder.
        let mut u = Udf::simple(PSTART);
        u.fsd();
        let mut bad = fid("x", 0, 5, 0);
        bad[19] = 200;
        let bad = tagged(bad[..].to_vec(), 257, 0);
        u.block(1, &fe(4, bad.len() as u64, 3, &bad, false));
        assert!(list_dense(&u.img).is_err());
    }

    #[test]
    fn no_udf_is_none() {
        let mut src = Source::new(Cursor::new(vec![0u8; 300 * 2048])).unwrap();
        assert!(read(&mut src).unwrap().is_none());
    }

    #[test]
    fn truncated_and_damaged_images_do_not_crash() {
        let bytes = sample().img.dense();
        for cut in [0, 100, 16 * 2048, 17 * 2048 + 3, 40 * 2048, 100 * 2048, bytes.len() - 1] {
            let mut src = Source::new(Cursor::new(bytes[..cut.min(bytes.len())].to_vec())).unwrap();
            let _ = list(&mut src, Platform::Unix);
        }
        fuzz(&bytes, 4000);
    }
}
