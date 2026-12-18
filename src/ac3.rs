//! AC-3 / E-AC-3 (ATSC A/52, Annex E) bitstream scanner and the shared
//! report used by `getdialnorm` and `getchannels`.

use crate::{cli, markup, reprint, rprintln, tools, ui, util};
use std::fs::File;
use std::io::{self, Read};
use std::path::Path;
use std::process::{Command, Stdio};

/// What a frame (access unit) says about the stream.
#[derive(Debug, Clone, PartialEq)]
pub struct Info {
    /// Dialogue normalization in dB (`-31` ..= `-1`).
    pub dialnorm: i32,
    /// `5.1 (3/2+LFE)`
    pub layout: String,
}

/// Result of a scan.
#[derive(Debug, Default)]
pub struct Scan {
    /// Bytes skipped while resyncing.
    pub skipped: u64,
    /// Total length in ticks.
    pub duration: u64,
    /// Number of frames (independent substream 0).
    pub frames: u64,
}

/// Exact time unit: 1/14112000 s, the LCM of all AC-3/E-AC-3 sample rates.
const TICKS_PER_SEC: u64 = 14_112_000;

/// Ticks of `samples` samples at `rate` Hz (exact, rate divides the unit).
fn ticks(samples: u64, rate: u64) -> u64 {
    samples * (TICKS_PER_SEC / rate)
}

fn ticks_secs(t: u64) -> f64 {
    t as f64 / TICKS_PER_SEC as f64
}

/// `HH:MM:SS.mmm` of a tick count, rounded to the nearest millisecond.
fn fmt_ticks(t: u64) -> String {
    let ms = (u128::from(t) * 1000 + u128::from(TICKS_PER_SEC) / 2) / u128::from(TICKS_PER_SEC);
    util::format_hms_ms(ms as f64 / 1000.0)
}

struct Reader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl Reader<'_> {
    fn bits(&mut self, n: usize) -> u32 {
        let mut v = 0;
        for _ in 0..n {
            let byte = self.data.get(self.pos / 8).copied().unwrap_or(0);
            v = (v << 1) | u32::from((byte >> (7 - self.pos % 8)) & 1);
            self.pos += 1;
        }
        v
    }
}

/// AC-3 frame size in bytes.
fn ac3_frame_size(fscod: u32, frmsizecod: u32) -> Option<usize> {
    const KBPS: [u32; 19] = [
        32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320, 384, 448, 512, 576, 640,
    ];
    let kbps = *KBPS.get((frmsizecod / 2) as usize)?;
    let words = match fscod {
        0 => kbps * 2,
        1 => kbps * 960 / 441 + frmsizecod % 2,
        2 => kbps * 3,
        _ => return None,
    };
    Some(words as usize * 2)
}

const ACMOD_CH: [u32; 8] = [2, 1, 2, 3, 3, 4, 4, 5];
const ACMOD_NAME: [&str; 8] = ["1+1", "1/0", "2/0", "3/0", "2/1", "3/1", "2/2", "3/2"];

fn layout_label(acmod: usize, lfe: u32, extra_ch: u32, extra_lfe: u32, dependent: bool) -> String {
    let mut s = format!(
        "{}.{} ({}{}",
        ACMOD_CH[acmod] + extra_ch,
        lfe + extra_lfe,
        ACMOD_NAME[acmod],
        if lfe > 0 { "+LFE" } else { "" }
    );
    if dependent {
        s.push_str(" + dependent substream");
    }
    s.push(')');
    s
}

/// Channels (non-LFE, LFE) a dependent substream adds, from its `chanmap`
/// (bit 0 is the MSB). L, C, R, Ls, Rs and LFE replace the core's channels.
fn chanmap_extra(chanmap: u32) -> (u32, u32) {
    // 0 L, 1 C, 2 R, 3 Ls, 4 Rs, 5 Lc/Rc, 6 Lrs/Rrs, 7 Cs, 8 Ts, 9 Lsd/Rsd,
    // 10 Lw/Rw, 11 Lvh/Rvh, 12 Cvh, 13 Lts/Rts, 14 LFE2, 15 LFE
    let (mut ch, mut lfe) = (0, 0);
    for bit in 0..16 {
        if chanmap & (1 << (15 - bit)) == 0 {
            continue;
        }
        match bit {
            0..=4 | 15 => {}
            5 | 6 | 9 | 10 | 11 | 13 => ch += 2,
            14 => lfe += 1,
            _ => ch += 1,
        }
    }
    (ch, lfe)
}

struct Header {
    size: usize,
    /// Ticks in the frame (0 for a dependent substream or another program).
    advance: u64,
    dialnorm: i32,
    acmod: usize,
    lfe: u32,
    /// E-AC-3 dependent substream: extra (channels, lfe).
    dependent: Option<(u32, u32)>,
    /// Independent substream 0 (or a plain AC-3 frame): starts an access unit.
    primary: bool,
}

fn parse_header(b: &[u8]) -> Option<Header> {
    let bsid = b[5] >> 3;
    let mut r = Reader { data: b, pos: 16 };
    let dn = |v: u32| if v == 0 { -31 } else { -(v as i32) };
    if bsid <= 10 {
        r.bits(16); // crc1
        let fscod = r.bits(2);
        let frmsizecod = r.bits(6);
        let size = ac3_frame_size(fscod, frmsizecod)?;
        r.bits(8); // bsid, bsmod
        let acmod = r.bits(3) as usize;
        if acmod & 1 != 0 && acmod != 1 {
            r.bits(2);
        }
        if acmod & 4 != 0 {
            r.bits(2);
        }
        if acmod == 2 {
            r.bits(2);
        }
        let lfe = r.bits(1);
        let dialnorm = dn(r.bits(5));
        let rate = [48000, 44100, 32000][fscod as usize];
        Some(Header {
            size,
            advance: ticks(1536, rate),
            dialnorm,
            acmod,
            lfe,
            dependent: None,
            primary: true,
        })
    } else if bsid <= 16 {
        let strmtyp = r.bits(2);
        let substreamid = r.bits(3);
        let size = (r.bits(11) as usize + 1) * 2;
        let fscod = r.bits(2);
        let (rate, blocks) = if fscod == 3 {
            let fscod2 = r.bits(2);
            if fscod2 == 3 {
                return None;
            }
            ([24000, 22050, 16000][fscod2 as usize], 6)
        } else {
            ([48000, 44100, 32000][fscod as usize], [1, 2, 3, 6][r.bits(2) as usize])
        };
        let acmod = r.bits(3) as usize;
        let lfe = r.bits(1);
        r.bits(5); // bsid
        let dialnorm = dn(r.bits(5));
        if r.bits(1) == 1 {
            r.bits(8); // compr
        }
        if acmod == 0 {
            r.bits(5); // dialnorm2
            if r.bits(1) == 1 {
                r.bits(8);
            }
        }
        let dependent = if strmtyp == 1 {
            let map = if r.bits(1) == 1 { r.bits(16) } else { 0 };
            Some(chanmap_extra(map))
        } else {
            None
        };
        if strmtyp == 3 || size < 8 {
            return None;
        }
        let primary = strmtyp != 1 && substreamid == 0;
        Some(Header {
            size,
            advance: if primary { ticks(blocks as u64 * 256, rate) } else { 0 },
            dialnorm,
            acmod,
            lfe,
            dependent,
            primary,
        })
    } else {
        None
    }
}

struct Buffer<R> {
    src: R,
    buf: Vec<u8>,
    pos: usize,
    eof: bool,
}

impl<R: Read> Buffer<R> {
    /// Makes at least `need` bytes available if the source has them.
    fn fill(&mut self, need: usize) -> io::Result<bool> {
        if self.pos > (1 << 20) {
            self.buf.drain(..self.pos);
            self.pos = 0;
        }
        while self.buf.len() - self.pos < need && !self.eof {
            let old = self.buf.len();
            self.buf.resize(old + (1 << 16), 0);
            let n = loop {
                match self.src.read(&mut self.buf[old..]) {
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                    r => break r?,
                }
            };
            self.buf.truncate(old + n);
            self.eof = n == 0;
        }
        Ok(self.buf.len() - self.pos >= need)
    }
    fn avail(&self) -> usize {
        self.buf.len() - self.pos
    }
}

/// Scans the whole stream; `on_unit(start_ticks, frame_number, info)` is called
/// once per access unit (an independent substream 0 frame with its dependent
/// frames).
pub fn scan<R: Read>(src: R, mut on_unit: impl FnMut(u64, u64, &Info)) -> io::Result<Scan> {
    let mut b = Buffer { src, buf: Vec::new(), pos: 0, eof: false };
    let mut out = Scan::default();
    let mut time = 0u64;
    let mut frame = 0u64;
    // (start time, header of the independent frame, dependent extras)
    type Pending = (u64, u64, Header, Option<(u32, u32)>);
    let mut pending: Option<Pending> = None;
    let flush = |p: Option<Pending>, f: &mut dyn FnMut(u64, u64, &Info)| {
        if let Some((t, n, h, dep)) = p {
            let (ch, lfe) = dep.unwrap_or((0, 0));
            let info = Info {
                dialnorm: h.dialnorm,
                layout: layout_label(h.acmod, h.lfe, ch, lfe, dep.is_some()),
            };
            f(t, n, &info);
        }
    };
    loop {
        if !b.fill(16)? {
            out.skipped += b.avail() as u64;
            break;
        }
        let data = &b.buf[b.pos..];
        if data[0] == 0x0B && data[1] == 0x77 {
            if let Some(h) = parse_header(data) {
                let size = h.size;
                let have = b.fill(size + 2)?;
                if !have && b.avail() < size {
                    out.skipped += b.avail() as u64;
                    break;
                }
                let data = &b.buf[b.pos..];
                if data.len() < size + 2 || (data[size] == 0x0B && data[size + 1] == 0x77) {
                    b.pos += size;
                    if h.primary {
                        flush(pending.take(), &mut on_unit);
                        time += h.advance;
                        pending = Some((time - h.advance, frame, h, None));
                        frame += 1;
                    } else if let (Some(dep), Some(p)) = (h.dependent, pending.as_mut()) {
                        let e = p.3.get_or_insert((0, 0));
                        e.0 += dep.0;
                        e.1 += dep.1;
                    }
                    continue;
                }
            }
        }
        out.skipped += 1;
        b.pos += 1;
    }
    flush(pending.take(), &mut on_unit);
    out.duration = time;
    out.frames = frame;
    Ok(out)
}

fn is_raw_ext(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| ["ac3", "eac3", "ec3"].contains(&e.to_ascii_lowercase().as_str()))
}

fn scan_file(path: &Path, track: usize, on_unit: &mut dyn FnMut(u64, u64, &Info)) -> Result<Scan, String> {
    if is_raw_ext(path) {
        let mut f = File::open(path).map_err(|e| format!("could not open the file: {e}"))?;
        let mut magic = [0u8; 2];
        if f.read_exact(&mut magic).is_ok() && magic == [0x0B, 0x77] {
            let f = File::open(path).map_err(|e| format!("could not open the file: {e}"))?;
            return scan(f, on_unit).map_err(|e| format!("read error: {e}"));
        }
    }
    let stream = tools::probe_audio(path, track)?;
    let fmt = match stream.codec_name.as_str() {
        "ac3" => "ac3",
        "eac3" => "eac3",
        other => return Err(format!("not AC-3/E-AC-3 ({other})")),
    };
    let mut child = Command::new(tools::find("ffmpeg"))
        .args(["-nostdin", "-v", "error", "-i"])
        .arg(path)
        .args(["-map", &format!("0:a:{track}"), "-c", "copy", "-f", fmt, "-"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .spawn()
        .map_err(|e| format!("could not run ffmpeg: {e}"))?;
    let stdout = child.stdout.take().ok_or("no ffmpeg output")?;
    let res = scan(stdout, on_unit);
    let status = child.wait().map_err(|e| e.to_string())?;
    let scan = res.map_err(|e| format!("read error: {e}"))?;
    if !status.success() {
        return Err("ffmpeg failed to extract the audio stream".to_string());
    }
    Ok(scan)
}

/// Shared body of `getdialnorm` and `getchannels`: prints, per input, the
/// time ranges where `key(info)` stays the same.
pub fn run_report(m: &cli::Matches, key: fn(&Info) -> String) -> i32 {
    let track: usize = m.parsed("--track").unwrap_or(0);
    let mut failed = false;
    for path in m.paths() {
        // (start ticks, first frame, value)
        let mut segs: Vec<(u64, u64, String)> = Vec::new();
        let mut shown = String::new();
        let mut on_unit = |t: u64, n: u64, info: &Info| {
            let k = key(info);
            if segs.last().is_none_or(|s| s.2 != k) {
                segs.push((t, n, k));
            }
            let hms = util::format_hms(ticks_secs(t));
            if hms != shown {
                reprint!("\r  {hms}");
                shown = hms;
            }
        };
        let res = scan_file(&path, track, &mut on_unit);
        reprint!("\r{}\r", " ".repeat(shown.len() + 2));
        let name = ui::name(&path);
        match res {
            Err(e) => {
                ui::error(&format!("{name}: {}", markup::escape(&e)));
                failed = true;
            }
            Ok(_) if segs.is_empty() => {
                ui::error(&format!("{name}: no AC-3/E-AC-3 frames found"));
                failed = true;
            }
            Ok(s) => {
                if s.skipped > 0 {
                    ui::warn(&format!("{name}: skipped {} bytes of damaged data", s.skipped));
                }
                let frames: Vec<String> = segs
                    .iter()
                    .enumerate()
                    .map(|(i, seg)| {
                        let last = segs.get(i + 1).map_or(s.frames, |n| n.1) - 1;
                        format!("frames {}-{}", seg.1, last)
                    })
                    .collect();
                let width = frames.iter().map(String::len).max().unwrap_or(0);
                rprintln!("{name}:");
                for (i, (start, _, value)) in segs.iter().enumerate() {
                    let end = segs.get(i + 1).map_or(s.duration, |n| n.0);
                    rprintln!(
                        "  {} - {}  {:<width$}  [bold color(231)]{}[/bold color(231)]",
                        fmt_ticks(*start),
                        fmt_ticks(end),
                        frames[i],
                        markup::escape(value)
                    );
                }
            }
        }
    }
    i32::from(failed)
}
