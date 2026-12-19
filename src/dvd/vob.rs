//! The MPEG program stream of a DVD (VOB): packs of 2048 bytes. Rewrites the timestamps so that
//! the timeline of a title is continuous, and sorts the packs: navigation, subpictures, the rest.

const SECTOR: usize = 2048;
/// Timestamps are 33 bits wide, in 90 kHz ticks.
const WRAP: i64 = 1 << 33;
/// The first VOBU of a title starts here (2 seconds), so that nothing before it goes negative.
const BASE: i64 = 2 * 90_000;

/// Start codes: private stream 2 (the navigation data) and the padding stream.
const NAV: u8 = 0xBF;
const PADDING: u8 = 0xBE;
const SYSTEM_HEADER: u8 = 0xBB;
const PRIVATE_1: u8 = 0xBD;

/// A PES packet inside a pack (`start..end` in the sector, the start code included).
#[derive(Debug, Clone, Copy)]
pub struct Packet {
    pub start: usize,
    pub end: usize,
    pub sid: u8,
}

/// The packets of a pack. `None` when the sector is not an MPEG-2 pack or the packets don't fit.
pub fn packets(s: &[u8]) -> Option<Vec<Packet>> {
    if s.len() != SECTOR || s[..4] != [0, 0, 1, 0xBA] || s[4] >> 6 != 1 {
        return None;
    }
    let mut pos = 14 + (s[13] & 7) as usize;
    let mut out = Vec::new();
    while pos + 6 <= SECTOR && s[pos..pos + 3] == [0, 0, 1] && s[pos + 3] >= SYSTEM_HEADER {
        let end = pos + 6 + u16::from_be_bytes([s[pos + 4], s[pos + 5]]) as usize;
        if end > SECTOR {
            return None;
        }
        out.push(Packet { start: pos, end, sid: s[pos + 3] });
        pos = end;
    }
    (!out.is_empty()).then_some(out)
}

fn read_ts(b: &[u8]) -> u64 {
    (u64::from(b[0] >> 1) & 7) << 30
        | u64::from(b[1]) << 22
        | u64::from(b[2] >> 1) << 15
        | u64::from(b[3]) << 7
        | u64::from(b[4] >> 1)
}

/// Writes a 33-bit timestamp, keeping the prefix (PTS or DTS marker) of the first byte.
fn write_ts(b: &mut [u8], v: u64) {
    b[0] = (b[0] & 0xF0) | ((v >> 30) as u8 & 7) << 1 | 1;
    b[1] = (v >> 22) as u8;
    b[2] = ((v >> 15) as u8 & 0x7F) << 1 | 1;
    b[3] = (v >> 7) as u8;
    b[4] = (v as u8 & 0x7F) << 1 | 1;
}

fn shift(v: u64, offset: i64) -> u64 {
    (v as i64 + offset).rem_euclid(WRAP) as u64
}

/// The system clock reference of the pack header (90 kHz part).
fn scr_base(s: &[u8]) -> u64 {
    (u64::from(s[4] >> 3) & 7) << 30
        | u64::from(s[4] & 3) << 28
        | u64::from(s[5]) << 20
        | u64::from(s[6] >> 3) << 15
        | u64::from(s[6] & 3) << 13
        | u64::from(s[7]) << 5
        | u64::from(s[8] >> 3)
}

fn write_scr_base(s: &mut [u8], v: u64) {
    s[4] = 0x44 | ((v >> 30) as u8 & 7) << 3 | (v >> 28) as u8 & 3;
    s[5] = (v >> 20) as u8;
    s[6] = ((v >> 15) as u8 & 0x1F) << 3 | 4 | (v >> 13) as u8 & 3;
    s[7] = (v >> 5) as u8;
    s[8] = (v as u8 & 0x1F) << 3 | 4 | (s[8] & 3);
}

/// Whether the stream has the PES header with flags (all but the special streams).
fn has_header(sid: u8) -> bool {
    !matches!(sid, 0xBC | PADDING | NAV | 0xF0 | 0xF1 | 0xF2 | 0xF8 | 0xFF)
}

/// Where the payload of a PES packet starts, `None` for streams without the extension header.
fn payload_start(p: &[u8]) -> Option<usize> {
    if !has_header(p[3]) || p.len() < 9 || p[6] >> 6 != 2 {
        return None;
    }
    let start = 9 + p[8] as usize;
    (start <= p.len()).then_some(start)
}

/// The PTS of a PES packet, `None` without one.
#[cfg(test)]
pub fn pes_pts(p: &[u8]) -> Option<u64> {
    let start = payload_start(p)?;
    (p[7] >> 6 >= 2 && start >= 14).then(|| read_ts(&p[9..14]))
}

/// Adds `offset` to the PTS and DTS of a PES packet; returns the new PTS.
fn shift_pes(p: &mut [u8], offset: i64) -> Option<u64> {
    let start = payload_start(p)?;
    let flags = p[7] >> 6;
    let mut pts = None;
    if flags >= 2 && start >= 14 {
        let v = shift(read_ts(&p[9..14]), offset);
        write_ts(&mut p[9..14], v);
        pts = Some(v);
    }
    if flags == 3 && start >= 19 {
        let v = shift(read_ts(&p[14..19]), offset);
        write_ts(&mut p[14..19], v);
    }
    pts
}

/// The substream id (first payload byte) of a private stream 1 packet.
fn substream(p: &[u8]) -> Option<u8> {
    let start = payload_start(p)?;
    (p[3] == PRIVATE_1 && start < p.len()).then(|| p[start])
}

/// Whether a pack of audio or video is scrambled (CSS encrypted).
pub fn is_scrambled(s: &[u8]) -> bool {
    let Some(list) = packets(s) else { return false };
    list.iter().any(|p| p.sid != NAV && has_header(p.sid) && p.end - p.start >= 7 && s[p.start + 6] >> 6 == 2 && (s[p.start + 6] >> 4) & 3 != 0)
}

/// What to do with a sector after [`Timeline::feed`].
#[derive(Debug, PartialEq)]
pub enum Action {
    /// Navigation pack, a VOBU of another cell or a broken sector: leave out.
    Drop,
    /// Audio, video and the rest: into the VOB.
    Data,
    /// A packet of subpicture stream `stream` (0x20..=0x3F); `pts` (new) when a unit starts here.
    Sub { stream: u8, pts: Option<u64> },
}

/// Rewrites the timestamps of the sectors of a title so that its timeline is continuous.
#[derive(Default)]
pub struct Timeline {
    offset: i64,
    /// `vobu_e_ptm` of the previous VOBU, raw and in the new timeline.
    prev_end: Option<(i64, i64)>,
    /// Whether the current VOBU is wanted (its DSI matches the cell).
    wanted: bool,
    pending_cell: Option<usize>,
    /// Per cell: the start of its first VOBU in the new timeline (90 kHz).
    pub starts: Vec<(usize, i64)>,
    /// The lowest PTS of audio and video in the new timeline: mkvmerge makes it the zero point.
    pub min_pts: Option<u64>,
    /// Sectors that were not packs.
    pub bad: u64,
}

impl Timeline {
    pub fn new() -> Timeline {
        Timeline { wanted: true, ..Timeline::default() }
    }

    /// The next sectors belong to cell number `index` of the title.
    pub fn start_cell(&mut self, index: usize) {
        self.pending_cell = Some(index);
        self.wanted = true;
    }

    /// Handles the sector in place. `filter` is the `(VOB id, cell id)` of the cell when only the
    /// VOBUs of that cell are wanted.
    pub fn feed(&mut self, s: &mut [u8], filter: Option<(u16, u8)>) -> Action {
        let Some(list) = packets(s) else {
            self.bad += 1;
            return Action::Drop;
        };
        if list.iter().any(|p| p.sid == NAV) {
            self.nav(s, &list, filter);
            return Action::Drop;
        }
        if !self.wanted {
            return Action::Drop;
        }
        let scr = shift(scr_base(s), self.offset);
        write_scr_base(s, scr);
        let mut action = Action::Data;
        let mut first = true;
        for p in &list {
            let pts = shift_pes(&mut s[p.start..p.end], self.offset);
            if !first || matches!(p.sid, SYSTEM_HEADER | PADDING) {
                continue;
            }
            first = false;
            let sub = substream(&s[p.start..p.end]);
            match sub {
                Some(id @ 0x20..=0x3F) => action = Action::Sub { stream: id, pts },
                _ => {
                    let media = matches!(p.sid, 0xC0..=0xEF) || matches!(sub, Some(0x80..=0xCF));
                    if let (true, Some(v)) = (media, pts) {
                        self.min_pts = Some(self.min_pts.map_or(v, |m| m.min(v)));
                    }
                }
            }
        }
        action
    }

    fn nav(&mut self, s: &[u8], list: &[Packet], filter: Option<(u16, u8)>) {
        let find = |id: u8| list.iter().find(|p| p.sid == NAV && p.end - p.start >= 7 + 28 && s[p.start + 6] == id);
        let (Some(pci), Some(dsi)) = (find(0), find(1)) else {
            self.bad += 1;
            self.wanted = false;
            return;
        };
        let be32 = |at: usize| i64::from(u32::from_be_bytes([s[at], s[at + 1], s[at + 2], s[at + 3]]));
        let (vob, cell) = (u16::from_be_bytes([s[dsi.start + 31], s[dsi.start + 32]]), s[dsi.start + 34]);
        self.wanted = filter.is_none_or(|f| f == (vob, cell));
        if !self.wanted {
            return;
        }
        let (start, end) = (be32(pci.start + 19), be32(pci.start + 23));
        match self.prev_end {
            None => self.offset = BASE - start,
            Some((raw, _)) if raw == start => {}
            Some((_, new)) => self.offset = new - start,
        }
        if let Some(c) = self.pending_cell.take() {
            self.starts.push((c, start + self.offset));
        }
        self.prev_end = Some((end, end + self.offset));
    }
}

/// Builders of sectors for the tests.
#[cfg(test)]
pub mod testing {
    use super::*;

    fn pack_header(s: &mut [u8], scr: u64) {
        s[..4].copy_from_slice(&[0, 0, 1, 0xBA]);
        s[4] = 0x44;
        s[8] = 4;
        write_scr_base(s, scr);
        s[9] = 1;
        s[10..13].copy_from_slice(&[0x01, 0x89, 0xC3]);
        s[13] = 0xF8;
    }

    fn put_ts(b: &mut [u8], prefix: u8, v: u64) {
        b[0] = prefix << 4;
        write_ts(b, v);
    }

    /// A pack with one PES packet of `sid` (and `sub` as first payload byte), padded to 2048 bytes.
    pub fn pes_pack(sid: u8, sub: Option<u8>, scr: u64, pts: Option<u64>, dts: Option<u64>) -> Vec<u8> {
        let mut s = vec![0u8; SECTOR];
        pack_header(&mut s, scr);
        let hdr = match (pts, dts) {
            (Some(_), Some(_)) => 10,
            (Some(_), None) => 5,
            _ => 0,
        };
        let body = SECTOR - 14 - 6;
        s[14..17].copy_from_slice(&[0, 0, 1]);
        s[17] = sid;
        s[18..20].copy_from_slice(&(body as u16).to_be_bytes());
        s[20] = 0x80;
        s[21] = match (pts, dts) {
            (Some(_), Some(_)) => 0xC0,
            (Some(_), None) => 0x80,
            _ => 0,
        };
        s[22] = hdr as u8;
        if let Some(p) = pts {
            put_ts(&mut s[23..28], if dts.is_some() { 3 } else { 2 }, p);
        }
        if let Some(d) = dts {
            put_ts(&mut s[28..33], 1, d);
        }
        if let Some(sub) = sub {
            s[23 + hdr] = sub;
        }
        s
    }

    /// A navigation pack of a VOBU `[start, end]` of `(vob, cell)`.
    pub fn nav_pack(scr: u64, start: u32, end: u32, vob: u16, cell: u8) -> Vec<u8> {
        let mut s = vec![0u8; SECTOR];
        pack_header(&mut s, scr);
        s[14..20].copy_from_slice(&[0, 0, 1, SYSTEM_HEADER, 0, 18]);
        s[38..42].copy_from_slice(&[0, 0, 1, NAV]);
        s[42..44].copy_from_slice(&0x03D4u16.to_be_bytes());
        s[44] = 0;
        s[57..61].copy_from_slice(&start.to_be_bytes());
        s[61..65].copy_from_slice(&end.to_be_bytes());
        s[1024..1028].copy_from_slice(&[0, 0, 1, NAV]);
        s[1028..1030].copy_from_slice(&0x03FAu16.to_be_bytes());
        s[1030] = 1;
        s[1055..1057].copy_from_slice(&vob.to_be_bytes());
        s[1058] = cell;
        s
    }

    pub fn scr_of(s: &[u8]) -> u64 {
        scr_base(s)
    }

    pub fn pts_of(s: &[u8]) -> Option<u64> {
        let p = packets(s)?;
        pes_pts(&s[p[0].start..p[0].end])
    }

    pub fn dts_of(s: &[u8]) -> u64 {
        let p = packets(s).unwrap();
        read_ts(&s[p[0].start + 14..p[0].start + 19])
    }
}

#[cfg(test)]
mod tests {
    use super::testing::*;
    use super::*;

    #[test]
    fn timestamps_roundtrip_and_wrap() {
        let mut b = [0x21u8, 0, 0, 0, 0];
        for v in [0u64, 1, 90_000, (1 << 33) - 1, 0x1_2345_6789] {
            write_ts(&mut b, v);
            assert_eq!(read_ts(&b), v);
            assert_eq!(b[0] >> 4, 2);
            assert_eq!((b[0] & 1, b[2] & 1, b[4] & 1), (1, 1, 1));
        }
        assert_eq!(shift(5, -10), WRAP as u64 - 5);
        assert_eq!(shift(WRAP as u64 - 1, 3), 2);
        let mut h = vec![0u8; 14];
        h[4] = 0x44;
        h[8] = 4 | 3;
        for v in [0u64, 12345, (1 << 33) - 1, 0x1_2345_6789] {
            write_scr_base(&mut h, v);
            assert_eq!(scr_base(&h), v);
            assert_eq!(h[8] & 3, 3, "the extension is kept");
        }
    }

    #[test]
    fn nav_makes_the_timeline_continuous() {
        let mut t = Timeline::new();
        t.start_cell(0);
        let mut nav = nav_pack(1000, 5000, 6800, 1, 1);
        assert_eq!(t.feed(&mut nav, None), Action::Drop);
        let mut v = pes_pack(0xE0, None, 1000, Some(5000 + 7200), Some(5000 + 3600));
        assert_eq!(t.feed(&mut v, None), Action::Data);
        assert_eq!(pts_of(&v), Some(5000 + 7200 + BASE as u64 - 5000));
        assert_eq!(dts_of(&v), 3600 + BASE as u64);
        assert_eq!(scr_of(&v), 1000 + BASE as u64 - 5000);
        // continues: no change
        let mut nav = nav_pack(0, 6800, 8600, 1, 1);
        t.feed(&mut nav, None);
        let mut a = pes_pack(0xC0, None, 0, Some(6900), None);
        assert_eq!(t.feed(&mut a, None), Action::Data);
        assert_eq!(pts_of(&a), Some(6900 - 5000 + BASE as u64));
        // a jump back (new cell, timestamps restart): continues at the previous end
        t.start_cell(1);
        let mut nav = nav_pack(0, 100, 1900, 1, 2);
        t.feed(&mut nav, None);
        let mut a = pes_pack(0xC0, None, 0, Some(150), None);
        t.feed(&mut a, None);
        assert_eq!(pts_of(&a), Some(8600 - 5000 + BASE as u64 + 50));
        assert_eq!(t.starts, [(0, BASE), (1, 8600 - 5000 + BASE)]);
        assert_eq!(t.min_pts, Some(BASE as u64 + 1900));
        assert_eq!(t.bad, 0);
    }

    #[test]
    fn vobus_of_other_cells_are_left_out() {
        let mut t = Timeline::new();
        t.start_cell(0);
        let mut nav = nav_pack(0, 0, 100, 1, 1);
        t.feed(&mut nav, Some((1, 1)));
        let mut a = pes_pack(0xC0, None, 0, Some(10), None);
        assert_eq!(t.feed(&mut a, Some((1, 1))), Action::Data);
        let mut nav = nav_pack(0, 0, 900, 1, 2);
        t.feed(&mut nav, Some((1, 1)));
        let mut b = pes_pack(0xC0, None, 0, Some(10), None);
        let before = b.clone();
        assert_eq!(t.feed(&mut b, Some((1, 1))), Action::Drop);
        assert_eq!(b, before, "untouched");
        let mut nav = nav_pack(0, 100, 200, 1, 1);
        t.feed(&mut nav, Some((1, 1)));
        let mut c = pes_pack(0xC0, None, 0, Some(110), None);
        assert_eq!(t.feed(&mut c, Some((1, 1))), Action::Data);
        assert_eq!(pts_of(&c), Some(110 + BASE as u64));
    }

    #[test]
    fn subpictures_are_told_apart() {
        let mut t = Timeline::new();
        t.start_cell(0);
        let mut nav = nav_pack(0, 0, 100, 1, 1);
        t.feed(&mut nav, None);
        let mut s = pes_pack(PRIVATE_1, Some(0x21), 0, Some(50), None);
        assert_eq!(t.feed(&mut s, None), Action::Sub { stream: 0x21, pts: Some(50 + BASE as u64) });
        let mut s = pes_pack(PRIVATE_1, Some(0x21), 0, None, None);
        assert_eq!(t.feed(&mut s, None), Action::Sub { stream: 0x21, pts: None });
        let mut ac3 = pes_pack(PRIVATE_1, Some(0x80), 0, Some(30), None);
        assert_eq!(t.feed(&mut ac3, None), Action::Data);
        assert_eq!(t.min_pts, Some(30 + BASE as u64));
        let mut junk = vec![1u8; 2048];
        assert_eq!(t.feed(&mut junk, None), Action::Drop);
        assert_eq!(t.bad, 1);
    }

    #[test]
    fn scrambling_is_found() {
        let mut v = pes_pack(0xE0, None, 0, Some(5), None);
        assert!(!is_scrambled(&v));
        v[20] |= 0x10;
        assert!(is_scrambled(&v));
        let nav = nav_pack(0, 0, 1, 1, 1);
        assert!(!is_scrambled(&nav));
    }

    #[test]
    fn broken_sectors_are_no_packs() {
        assert!(packets(&[0u8; 2048]).is_none());
        let mut v = pes_pack(0xE0, None, 0, Some(5), None);
        v[18] = 0xFF;
        assert!(packets(&v).is_none());
        let mut seed = 7u64;
        for _ in 0..2000 {
            let mut v = pes_pack(0xBD, Some(0x21), 0, Some(5), Some(2));
            for _ in 0..4 {
                seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                v[(seed >> 33) as usize % 64] = (seed >> 20) as u8;
            }
            let mut t = Timeline::new();
            t.feed(&mut v, None);
            let _ = is_scrambled(&v);
        }
    }
}
