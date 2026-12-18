//! Minimal PGS (.sup) reader: only the display timings are extracted.

use crate::ui;

/// A display period `[start, end)` in milliseconds.
pub type Cue = (i64, i64);

struct Set {
    pts: i64,
    objects: usize,
    forced: bool,
}

/// Parses the bytes of a .sup file into cues.
/// With forced-flagged objects in the file only the forced display sets are used.
pub fn parse(data: &[u8]) -> Result<Vec<Cue>, String> {
    let mut sets: Vec<Set> = Vec::new();
    let mut shown = false;
    let mut pos = 0usize;
    while pos < data.len() {
        if data.len() - pos < 13 {
            ui::warn("truncated PGS segment header at the end of the file, ignoring it.");
            break;
        }
        let h = &data[pos..pos + 13];
        if &h[0..2] != b"PG" {
            return Err(format!("bad PGS segment magic at byte {pos}"));
        }
        let pts = u32::from_be_bytes([h[2], h[3], h[4], h[5]]) as i64 / 90;
        let kind = h[10];
        let size = u16::from_be_bytes([h[11], h[12]]) as usize;
        let start = pos + 13;
        if start + size > data.len() {
            ui::warn("truncated PGS segment at the end of the file, ignoring it.");
            break;
        }
        let p = &data[start..start + size];
        pos = start + size;
        if kind != 0x16 || p.len() < 11 {
            continue;
        }
        let palette_only = p[8] & 0x80 != 0;
        let n = p[10] as usize;
        if palette_only && n > 0 && shown {
            continue;
        }
        let mut forced = false;
        let mut q = 11;
        for _ in 0..n {
            if q + 8 > p.len() {
                break;
            }
            let flags = p[q + 3];
            forced |= flags & 0x40 != 0;
            q += 8 + if flags & 0x80 != 0 { 8 } else { 0 };
        }
        shown = n > 0;
        sets.push(Set { pts, objects: n, forced });
    }
    // (start, end, forced)
    let mut cues: Vec<(i64, Option<i64>, bool)> = Vec::new();
    for s in &sets {
        if let Some(last) = cues.last_mut()
            && last.1.is_none()
        {
            last.1 = Some(s.pts);
        }
        if s.objects > 0 {
            cues.push((s.pts, None, s.forced));
        }
    }
    let any_forced = cues.iter().any(|c| c.2);
    let mut out = Vec::new();
    let mut open_end = false;
    for (s, e, f) in cues {
        if any_forced && !f {
            continue;
        }
        match e {
            Some(e) => out.push((s, e)),
            None => {
                open_end = true;
                out.push((s, s + 5000));
            }
        }
    }
    if open_end {
        ui::warn("the last PGS cue has no end, giving it 5 seconds.");
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seg(pts_ms: u32, kind: u8, payload: &[u8]) -> Vec<u8> {
        let mut v = b"PG".to_vec();
        v.extend((pts_ms * 90).to_be_bytes());
        v.extend(0u32.to_be_bytes());
        v.push(kind);
        v.extend((payload.len() as u16).to_be_bytes());
        v.extend(payload);
        v
    }

    fn pcs(objs: &[u8]) -> Vec<u8> {
        let mut p = vec![7, 128, 4, 56, 0, 0, 1, 0, 0, 0, objs.len() as u8];
        for &f in objs {
            p.extend([0, 0, 0, f, 0, 0, 0, 0]);
        }
        p
    }

    #[test]
    fn timings_and_forced() {
        let mut d = Vec::new();
        d.extend(seg(1000, 0x16, &pcs(&[0x00])));
        d.extend(seg(1000, 0x80, &[]));
        d.extend(seg(2000, 0x16, &pcs(&[])));
        d.extend(seg(5000, 0x16, &pcs(&[0x00])));
        d.extend(seg(6000, 0x16, &pcs(&[])));
        assert_eq!(parse(&d).unwrap(), vec![(1000, 2000), (5000, 6000)]);
        let mut d = Vec::new();
        d.extend(seg(1000, 0x16, &pcs(&[0x00])));
        d.extend(seg(2000, 0x16, &pcs(&[])));
        d.extend(seg(5000, 0x16, &pcs(&[0x40])));
        d.extend(seg(6000, 0x16, &pcs(&[])));
        assert_eq!(parse(&d).unwrap(), vec![(5000, 6000)]);
    }

    #[test]
    fn bad_and_truncated() {
        assert!(parse(b"XX0123456789012345").is_err());
        let mut d = seg(1000, 0x16, &pcs(&[0x00]));
        d.extend(&seg(2000, 0x16, &pcs(&[]))[..10]);
        assert_eq!(parse(&d).unwrap(), vec![(1000, 6000)]);
    }
}
