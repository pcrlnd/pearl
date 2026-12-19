//! The `.idx` file that goes with the `.sub` file of subpictures (VobSub).

/// 90 kHz ticks per millisecond.
const TICKS_PER_MS: u64 = 90;

/// A DVD palette entry (`0 Y Cr Cb`) as `rrggbb`: BT.601, video range, like players and vobsub tools do it.
pub fn rgb_hex(entry: u32) -> String {
    let (y, cr, cb) = (f64::from((entry >> 16) as u8), f64::from((entry >> 8) as u8), f64::from(entry as u8));
    let y = 1.164 * (y - 16.0);
    let channel = |v: f64| v.round().clamp(0.0, 255.0) as u8;
    let r = channel(y + 1.596 * (cr - 128.0));
    let g = channel(y - 0.813 * (cr - 128.0) - 0.392 * (cb - 128.0));
    let b = channel(y + 2.017 * (cb - 128.0));
    format!("{r:02x}{g:02x}{b:02x}")
}

/// `HH:MM:SS:mmm` of a time in 90 kHz ticks (before the zero point: 0).
fn timestamp(pts: u64, zero: i64) -> String {
    let ms = (pts as i64 - zero).max(0) as u64 / TICKS_PER_MS;
    format!("{:02}:{:02}:{:02}:{:03}", ms / 3_600_000, ms / 60_000 % 60, ms / 1000 % 60, ms % 1000)
}

/// One subpicture stream: its language code (`--` if unknown) and the `(pts, file position)` of its units.
pub struct Stream<'a> {
    pub lang: &'a str,
    pub units: &'a [(u64, u64)],
}

/// The text of the `.idx` file. `zero` is the time (90 kHz) that is 0 in the MKV.
pub fn idx_text(size: (u32, u32), palette: &[u32; 16], streams: &[Stream], zero: i64) -> String {
    let colors: Vec<String> = palette.iter().map(|&c| rgb_hex(c)).collect();
    let mut s = String::from("# VobSub index file, v7 (do not modify this line!)\n");
    s.push_str(&format!("size: {}x{}\n", size.0, size.1));
    s.push_str(&format!("palette: {}\n", colors.join(", ")));
    s.push_str("custom colors: OFF, tridx: 0000, colors: 000000, 000000, 000000, 000000\n");
    s.push_str("langidx: 0\n");
    for (i, st) in streams.iter().enumerate() {
        s.push_str(&format!("\nid: {}, index: {i}\n", st.lang));
        for &(pts, pos) in st.units {
            s.push_str(&format!("timestamp: {}, filepos: {pos:09x}\n", timestamp(pts, zero)));
        }
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colors() {
        assert_eq!(rgb_hex(0x0010_8080), "000000");
        assert_eq!(rgb_hex(0x00EB_8080), "ffffff");
        // a red-ish color: high Cr
        let red = rgb_hex(0x0051_F05A);
        assert!(red.starts_with('f') || red.starts_with('e'), "{red}");
    }

    #[test]
    fn index_file() {
        let mut pal = [0x0010_8080u32; 16];
        pal[1] = 0x00EB_8080;
        let units = [(180_000 + 90 * 1500, 0u64), (180_000 + 90 * 3_723_004, 4096)];
        let text = idx_text((720, 576), &pal, &[Stream { lang: "hu", units: &units }, Stream { lang: "--", units: &[] }], 180_000);
        assert!(text.starts_with("# VobSub index file, v7"));
        assert!(text.contains("size: 720x576\n"));
        assert!(text.contains("palette: 000000, ffffff, 000000"));
        assert!(text.contains("\nid: hu, index: 0\ntimestamp: 00:00:01:500, filepos: 000000000\n"));
        assert!(text.contains("timestamp: 01:02:03:004, filepos: 000001000\n"));
        assert!(text.contains("\nid: --, index: 1\n"));
        assert_eq!(timestamp(10, 1000), "00:00:00:000");
    }
}
