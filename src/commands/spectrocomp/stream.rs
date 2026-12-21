//! One track's columns computed while its samples stream past: a sliding buffer holds the samples the
//! current column needs, nothing else is kept.

use super::spectrum::{self, Fft, RowBins};
use super::timemap::Mapping;
use std::io::Read;
use std::sync::atomic::{AtomicBool, Ordering};

/// What one track needs to know to compute its columns.
pub struct TrackParams {
    pub rate: u32,
    pub cols: usize,
    /// Timeline time of the left edge of the plot.
    pub start: f64,
    /// Seconds per column.
    pub step: f64,
    pub map: Mapping,
    /// FFT size of the spectrogram (the window of the setting).
    pub n: usize,
    /// Rows of the spectrogram pane.
    pub rows: usize,
}

/// The source samples one column reads (end exclusive).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Need {
    pub win_start: i64,
    pub win_end: i64,
    /// The waveform span, as hdsync's `wave_column` takes it (a narrow column also takes the sample before).
    pub lo: i64,
    pub hi: i64,
}

impl Need {
    fn first(&self) -> i64 {
        self.win_start.min(self.lo)
    }
    fn last(&self) -> i64 {
        self.win_end.max(self.hi)
    }
}

/// Timeline time of the centre of column `c`.
pub fn column_time(p: &TrackParams, c: usize) -> f64 {
    p.start + (c as f64 + 0.5) * p.step
}

pub fn window_samples(p: &TrackParams) -> usize {
    spectrum::window_len(p.n, p.map.squeeze())
}

pub fn need_of(p: &TrackParams, m: usize, c: usize) -> Need {
    let t = column_time(p, c);
    let rate = p.rate as f64;
    let center = p.map.source_time(t) * rate;
    let win_start = spectrum::window_start(center, m);
    let half = p.step / 2.0;
    let a = p.map.source_time(t - half) * rate;
    let b = p.map.source_time(t + half) * rate;
    // Whole samples; a column narrower than a few samples also takes the one before, so the line stays connected.
    let (mut lo, mut hi) = (a.floor() as i64, b.floor() as i64);
    if hi <= lo {
        hi = lo + 1;
    }
    if hi - lo < 3 {
        lo -= 1;
    }
    Need { win_start, win_end: win_start + m as i64, lo, hi }
}

pub fn needs(p: &TrackParams) -> Vec<Need> {
    let m = window_samples(p);
    (0..p.cols).map(|c| need_of(p, m, c)).collect()
}

/// The first source sample any column reads (0 at the least).
pub fn first_sample(needs: &[Need]) -> i64 {
    needs.iter().map(Need::first).min().unwrap_or(0).max(0)
}

/// The end of the samples any column reads.
pub fn last_sample(needs: &[Need]) -> i64 {
    needs.iter().map(Need::last).max().unwrap_or(0)
}

/// What a track shows in every column.
pub struct TrackCols {
    /// `cols * rows` spectrogram values, column by column.
    pub vals: Vec<u8>,
    /// RMS of the FFT window in dB (-200 for a column outside the file).
    pub level_db: Vec<f32>,
    /// Lowest and highest sample of the waveform span, `None` outside the file.
    pub wave: Vec<Option<(f32, f32)>>,
}

/// Samples from `base` on.
struct Window<R: Read> {
    reader: R,
    data: Vec<i16>,
    /// Source sample index of `data[0]`.
    base: i64,
    eof: bool,
    carry: Option<u8>,
    chunk: Vec<u8>,
}

impl<R: Read> Window<R> {
    fn end(&self) -> i64 {
        self.base + self.data.len() as i64
    }

    /// Reads until the samples up to `end` (exclusive) are in, or the stream ends.
    fn fill_to(&mut self, end: i64, abort: &AtomicBool, progress: &mut dyn FnMut(i64)) -> Result<(), String> {
        while self.end() < end && !self.eof {
            if abort.load(Ordering::Relaxed) {
                return Err("cancelled".to_string());
            }
            let n = match self.reader.read(&mut self.chunk) {
                Ok(n) => n,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(format!("could not read the decoded audio: {e}")),
            };
            if n == 0 {
                self.eof = true;
                break;
            }
            let mut bytes = &self.chunk[..n];
            if let Some(lo) = self.carry.take() {
                self.data.push(i16::from_le_bytes([lo, bytes[0]]));
                bytes = &bytes[1..];
            }
            let pairs = bytes.chunks_exact(2);
            if let [b] = pairs.remainder() {
                self.carry = Some(*b);
            }
            self.data.extend(pairs.map(|b| i16::from_le_bytes([b[0], b[1]])));
            progress(self.end());
        }
        Ok(())
    }

    /// Forgets the samples before `pos` (in big steps, so the cost stays small).
    fn discard_before(&mut self, pos: i64) {
        let drop = (pos - self.base).clamp(0, self.data.len() as i64) as usize;
        if drop >= 1 << 16 {
            self.data.drain(..drop);
            self.base += drop as i64;
        }
    }

    /// The sample at `i`, 0 outside the buffer.
    fn at(&self, i: i64) -> f32 {
        let k = i - self.base;
        if k < 0 {
            return 0.0;
        }
        self.data.get(k as usize).map_or(0.0, |&v| v as f32 * (1.0 / 32768.0))
    }
}

/// Computes the columns of a track from its decoded samples (mono s16le from the sample `s0` on).
/// `progress` gets the end of the samples read so far.
pub fn extract<R: Read>(
    reader: R,
    s0: i64,
    p: &TrackParams,
    needs: &[Need],
    row_map: &[RowBins],
    abort: &AtomicBool,
    progress: &mut dyn FnMut(i64),
) -> Result<TrackCols, String> {
    let m = window_samples(p);
    let fft = Fft::new(p.n, m);
    let mut w = Window { reader, data: Vec::new(), base: s0, eof: false, carry: None, chunk: vec![0u8; 1 << 16] };
    let mut out = TrackCols {
        vals: vec![0u8; p.cols * p.rows],
        level_db: vec![-200.0; p.cols],
        wave: vec![None; p.cols],
    };
    let mut buf = vec![0f32; m];
    for (c, need) in needs.iter().enumerate() {
        w.fill_to(need.last(), abort, progress)?;
        let len = w.eof.then(|| w.end());

        // Spectrogram and level meter: the FFT window.
        let col = if need.win_end <= 0 || len.is_some_and(|l| need.win_start >= l) {
            spectrum::Column::outside()
        } else {
            for (k, v) in buf.iter_mut().enumerate() {
                *v = w.at(need.win_start + k as i64);
            }
            fft.column(&mut buf)
        };
        let vals = &mut out.vals[c * p.rows..(c + 1) * p.rows];
        for (v, map) in vals.iter_mut().zip(row_map) {
            *v = spectrum::row_value(&col.bins, *map);
        }
        out.level_db[c] = col.rms_db;

        // Waveform: the lowest and highest sample of the span.
        let lo = need.lo.max(0);
        let hi = len.map_or(need.hi, |l| need.hi.min(l));
        if hi > lo {
            let (mut mn, mut mx) = (f32::MAX, f32::MIN);
            for i in lo..hi {
                let v = w.at(i);
                mn = mn.min(v);
                mx = mx.max(v);
            }
            out.wave[c] = Some((mn.clamp(-1.0, 1.0), mx.clamp(-1.0, 1.0)));
        }

        if let Some(next) = needs.get(c + 1) {
            w.discard_before(next.first().min(need.first()) - 4);
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::spectrocomp::timemap::Mode;

    /// Reads a few bytes at a time, to hit the odd-byte carry.
    struct Trickle(std::io::Cursor<Vec<u8>>, usize);

    impl Read for Trickle {
        fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
            self.1 = self.1 % 5 + 1;
            let n = self.1.min(out.len());
            self.0.read(&mut out[..n])
        }
    }

    fn signal(len: usize, rate: f32) -> Vec<i16> {
        let mut state = 12345u64;
        (0..len)
            .map(|i| {
                state = state.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                let noise = ((state >> 33) as f64 / (1u64 << 31) as f64 - 0.5) as f32;
                let t = i as f32 / rate;
                let sweep = (std::f32::consts::TAU * (300.0 * t + 400.0 * t * t)).sin();
                let gate = if (i / 3000) % 3 == 0 { 1.0 } else { 0.2 };
                ((sweep * 0.5 * gate + noise * 0.1) * 32767.0) as i16
            })
            .collect()
    }

    fn bytes(s: &[i16]) -> Vec<u8> {
        s.iter().flat_map(|v| v.to_le_bytes()).collect()
    }

    /// The columns computed straight from the whole signal, the way hdsync reads a finished source.
    fn direct(sig: &[i16], p: &TrackParams, row_map: &[RowBins]) -> TrackCols {
        let m = window_samples(p);
        let fft = Fft::new(p.n, m);
        let len = sig.len() as i64;
        let get = |i: i64| if i >= 0 && i < len { sig[i as usize] as f32 / 32768.0 } else { 0.0 };
        let mut out = TrackCols { vals: vec![0; p.cols * p.rows], level_db: vec![-200.0; p.cols], wave: vec![None; p.cols] };
        for c in 0..p.cols {
            let need = need_of(p, m, c);
            let col = if need.win_end <= 0 || need.win_start >= len {
                spectrum::Column::outside()
            } else {
                let mut buf: Vec<f32> = (0..m as i64).map(|k| get(need.win_start + k)).collect();
                fft.column(&mut buf)
            };
            for (y, map) in row_map.iter().enumerate() {
                out.vals[c * p.rows + y] = spectrum::row_value(&col.bins, *map);
            }
            out.level_db[c] = col.rms_db;
            let (lo, hi) = (need.lo.max(0), need.hi.min(len));
            if hi > lo {
                let vals = (lo..hi).map(get);
                out.wave[c] = Some((vals.clone().fold(f32::MAX, f32::min), vals.fold(f32::MIN, f32::max)));
            }
        }
        out
    }

    fn check(sig: &[i16], p: &TrackParams) {
        let rm = spectrum::row_map(p.rows, p.n, p.rate);
        let want = direct(sig, p, &rm);
        let nd = needs(p);
        let s0 = first_sample(&nd);
        let skip = (s0 as usize).min(sig.len());
        let reader = Trickle(std::io::Cursor::new(bytes(&sig[skip..])), 0);
        let got = extract(reader, s0, p, &nd, &rm, &AtomicBool::new(false), &mut |_| {}).unwrap();
        assert_eq!(got.vals, want.vals);
        assert_eq!(got.level_db, want.level_db);
        assert_eq!(got.wave, want.wave);
    }

    fn params(rate: u32, cols: usize, start: f64, step: f64, map: Mapping) -> TrackParams {
        TrackParams { rate, cols, start, step, map, n: spectrum::fft_size(rate, 40.0), rows: 120 }
    }

    #[test]
    fn streaming_equals_direct_untouched() {
        let rate = 16000;
        let sig = signal(rate as usize * 12, rate as f32);
        // Timeline from before the file to past its end: silence on both sides.
        check(&sig, &params(rate, 300, -1.0, 14.0 / 300.0, Mapping::IDENTITY));
        // A narrow range inside: the waveform spans are a few samples.
        check(&sig, &params(rate, 200, 3.0, 0.002, Mapping::IDENTITY));
        // A range that starts late (the decoder seeks).
        check(&sig, &params(rate, 150, 6.5, 0.01, Mapping::IDENTITY));
        // Wide columns: long spans, the buffer slides over most of the signal.
        check(&sig, &params(rate, 12, 0.0, 1.0, Mapping::IDENTITY));
    }

    #[test]
    fn streaming_equals_direct_with_delay_and_ratio() {
        let rate = 16000;
        let sig = signal(rate as usize * 12, rate as f32);
        let delayed = Mapping { mode: Mode::Untouched, ratio: 1.0, offset: -0.25 };
        check(&sig, &params(rate, 240, 0.0, 0.05, delayed));
        let resample = Mapping { mode: Mode::Resample, ratio: 24000.0 / 1001.0 / 25.0, offset: -0.1 };
        check(&sig, &params(rate, 240, 1.0, 0.04, resample));
        let stretch = Mapping { mode: Mode::TimeStretch, ratio: 25.0 / (24000.0 / 1001.0), offset: 0.3 };
        check(&sig, &params(rate, 240, 0.5, 0.04, stretch));
    }

    #[test]
    fn needs_cover_the_seek() {
        let p = params(16000, 100, 6.5, 0.01, Mapping::IDENTITY);
        let nd = needs(&p);
        let (first, last) = (first_sample(&nd), last_sample(&nd));
        assert!(first > 0 && first < 6 * 16000 + 16000 / 2);
        assert!(last > first && last < 8 * 16000);
        // Before the file: nothing to read.
        let before = params(16000, 20, -5.0, 0.1, Mapping::IDENTITY);
        assert_eq!(first_sample(&needs(&before)), 0);
        assert!(last_sample(&needs(&before)) <= 0);
    }

    #[test]
    fn nothing_to_read_is_silence() {
        let p = params(16000, 20, -5.0, 0.1, Mapping::IDENTITY);
        let rm = spectrum::row_map(p.rows, p.n, p.rate);
        let nd = needs(&p);
        let got = extract(std::io::empty(), 0, &p, &nd, &rm, &AtomicBool::new(false), &mut |_| {}).unwrap();
        assert!(got.vals.iter().all(|&v| v == 0));
        assert!(got.wave.iter().all(Option::is_none));
        assert!(got.level_db.iter().all(|&l| l == -200.0));
    }

    #[test]
    fn abort_stops() {
        let sig = signal(16000, 16000.0);
        let p = params(16000, 20, 0.0, 0.05, Mapping::IDENTITY);
        let rm = spectrum::row_map(p.rows, p.n, p.rate);
        let nd = needs(&p);
        let r = extract(std::io::Cursor::new(bytes(&sig)), 0, &p, &nd, &rm, &AtomicBool::new(true), &mut |_| {});
        assert!(r.is_err());
    }
}
