//! hdsync's spectrogram column (Hann-windowed FFT, scaled by the mean bin), the mapping of bins to rows and
//! the pixel colours of the dark "hdaudio-tools improved" scheme.

use realfft::{RealFftPlanner, RealToComplex};
use std::sync::{Arc, OnceLock};

pub type Rgb = [u8; 3];

/// Spectrogram value to 0..=255 (hdsync's default brightness).
pub const BRIGHTNESS: f32 = 32.0;
/// Highest frequency of the spectrogram, linear.
pub const FMAX: f64 = 8000.0;
/// Level meter range in dB below full scale.
pub const ENV_RANGE_DB: f32 = 60.0;

pub const DARK_BG: Rgb = [20, 20, 24];
/// Colour where both tracks match (hdaudio-tools improved).
pub const HT_IMPROVED_BOTH: Rgb = [242, 204, 0];
const RED_L: Rgb = [255, 0, 0];
const GREEN_L: Rgb = [0, 255, 0];

/// Silence floor for the per-column scaling, as the RMS of white noise (about -62 dBFS).
const FLOOR_RMS: f32 = 8.0e-4;

/// The FFT window choices of hdsync's settings, in ms.
pub const FFT_WINDOW_CHOICES: [f32; 8] = [10.0, 20.0, 30.0, 40.0, 60.0, 80.0, 100.0, 120.0];
/// hdsync's default FFT window setting.
pub const WINDOW_SETTING_MS: f32 = 40.0;

const FOLLOW_ZOOM_REF_WINDOW_MS: f64 = 40.0;
const FOLLOW_ZOOM_REF_STEP_MS: f64 = 1.25;

/// The menu choice nearest to `ms` (the smaller on a tie).
pub fn nearest_fft_window(ms: f32) -> f32 {
    if !ms.is_finite() {
        return 40.0;
    }
    let mut best = FFT_WINDOW_CHOICES[0];
    for c in FFT_WINDOW_CHOICES {
        if (c - ms).abs() < (best - ms).abs() {
            best = c;
        }
    }
    best
}

/// The FFT window used at `step` seconds per column, following the zoom (hdsync's default).
pub fn effective_window_ms(setting: f32, step: f64) -> f32 {
    let step_ms = step * 1000.0;
    let cap = (FOLLOW_ZOOM_REF_WINDOW_MS * (step_ms / FOLLOW_ZOOM_REF_STEP_MS).sqrt()) as f32;
    setting.min(nearest_fft_window(cap))
}

/// FFT length: the even length closest to `window_ms` at `rate` whose only prime factors are 2, 3 and 5,
/// within 64..=32768.
pub fn fft_size(rate: u32, window_ms: f32) -> usize {
    let target = rate as f64 * window_ms as f64 / 1000.0;
    nearest_smooth_even(target).clamp(64, 1 << 15)
}

/// The even 5-smooth number nearest to `target` (the smaller on a tie).
fn nearest_smooth_even(target: f64) -> usize {
    static LIST: OnceLock<Vec<usize>> = OnceLock::new();
    let list = LIST.get_or_init(|| {
        let limit = 1usize << 17;
        let mut v = Vec::new();
        let mut p2 = 2usize;
        while p2 <= limit {
            let mut p3 = p2;
            while p3 <= limit {
                let mut p5 = p3;
                while p5 <= limit {
                    v.push(p5);
                    p5 *= 5;
                }
                p3 *= 3;
            }
            p2 *= 2;
        }
        v.sort_unstable();
        v
    });
    let i = list.partition_point(|&x| (x as f64) < target);
    match (i.checked_sub(1).map(|j| list[j]), list.get(i).copied()) {
        (Some(lo), Some(hi)) => {
            if target - lo as f64 <= hi as f64 - target { lo } else { hi }
        }
        (Some(lo), None) => lo,
        (None, Some(hi)) => hi,
        (None, None) => 2,
    }
}

/// Number of source samples in the FFT window: `n`, or `n * squeeze` (even, at least 4) in resample mode.
pub fn window_len(n: usize, squeeze: f64) -> usize {
    if squeeze == 1.0 {
        n
    } else {
        (((n as f64 * squeeze) / 2.0).round() as usize * 2).max(4)
    }
}

/// First source sample of a window of `m` samples centred on `center`.
pub fn window_start(center: f64, m: usize) -> i64 {
    (center - m as f64 / 2.0 + 1e-6).round() as i64
}

pub struct Column {
    /// Bin magnitudes divided by their mean. Empty when the column lies outside the file.
    pub bins: Box<[f32]>,
    pub rms_db: f32,
}

impl Column {
    pub fn outside() -> Column {
        Column { bins: Box::new([]), rms_db: -200.0 }
    }
}

fn db(v: f32) -> f32 {
    20.0 * v.max(1e-7).log10()
}

/// The FFT of one track: window length `m` (`n * squeeze` samples), bins of the `n` point resolution.
pub struct Fft {
    n: usize,
    m: usize,
    plan: Arc<dyn RealToComplex<f32>>,
    window: Vec<f32>,
}

impl Fft {
    pub fn new(n: usize, m: usize) -> Fft {
        let plan = RealFftPlanner::<f32>::new().plan_fft_forward(m);
        let window = (0..m).map(|i| 0.5 - 0.5 * (std::f32::consts::TAU * i as f32 / m as f32).cos()).collect();
        Fft { n, m, plan, window }
    }

    /// The column of the `m` samples in `buf` (they are overwritten).
    pub fn column(&self, buf: &mut [f32]) -> Column {
        let (n, m) = (self.n, self.m);
        assert_eq!(buf.len(), m);
        let mut sum_sq = 0f64;
        for &v in buf.iter() {
            sum_sq += (v as f64) * (v as f64);
        }
        let rms = (sum_sq / m as f64).sqrt() as f32;
        for (v, w) in buf.iter_mut().zip(self.window.iter()) {
            *v *= w;
        }
        let mut spectrum = self.plan.make_output_vec();
        self.plan.process(buf, &mut spectrum).expect("fft length");
        // A full-scale sine gives 1.0 in its bin.
        let scale = 4.0 / m as f32;
        let keep = (m / 2).min(n / 2);
        let mut mags: Vec<f32> = spectrum[..keep].iter().map(|c| c.norm() * scale).collect();
        let mean = mags[1..].iter().sum::<f32>() / (keep - 1).max(1) as f32;
        // Mean bin magnitude of white noise at FLOOR_RMS.
        let floor = FLOOR_RMS * 4.0 * (3.0 / (8.0 * m as f32)).sqrt();
        let inv = 1.0 / mean.max(floor);
        for v in &mut mags {
            *v *= inv;
        }
        Column { bins: mags.into_boxed_slice(), rms_db: db(rms) }
    }
}

/// Frequency at a vertical position, 0 = top, 1 = bottom (linear, low frequencies at the bottom).
pub fn freq_at(v: f64) -> f64 {
    FMAX * (1.0 - v)
}

/// Which bins make up one row of the picture.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum RowBins {
    None,
    /// Interpolate between `lo` and `lo + 1`.
    Lerp(u32, f32),
    /// Several bins fall into this row: take the loudest.
    Max(u32, u32),
}

pub fn row_map(rows: usize, n: usize, rate: u32) -> Vec<RowBins> {
    let bin_hz = rate as f64 / n as f64;
    let nbins = n / 2;
    (0..rows)
        .map(|y| {
            let f_mid = freq_at((y as f64 + 0.5) / rows as f64);
            if f_mid >= rate as f64 / 2.0 || f_mid < 0.0 {
                return RowBins::None;
            }
            let fa = freq_at(y as f64 / rows as f64);
            let fb = freq_at((y + 1) as f64 / rows as f64);
            let (b_lo, b_hi) = (fa.min(fb) / bin_hz, fa.max(fb) / bin_hz);
            if b_hi - b_lo > 1.0 {
                let lo = (b_lo.round() as usize).min(nbins - 1);
                let hi = (b_hi.round() as usize).clamp(lo + 1, nbins);
                RowBins::Max(lo as u32, hi as u32)
            } else {
                let b = f_mid / bin_hz;
                let lo = (b.floor() as usize).min(nbins - 2);
                RowBins::Lerp(lo as u32, (b - lo as f64) as f32)
            }
        })
        .collect()
}

pub fn sample(bins: &[f32], map: RowBins) -> f32 {
    if bins.is_empty() {
        return 0.0;
    }
    match map {
        RowBins::None => 0.0,
        RowBins::Lerp(lo, a) => {
            let lo = lo as usize;
            // Bins the column lacks count as silent.
            let at = |i: usize| bins.get(i).copied().unwrap_or(0.0);
            at(lo) + (at(lo + 1) - at(lo)) * a
        }
        RowBins::Max(lo, hi) => {
            let hi = (hi as usize).min(bins.len());
            bins.get(lo as usize..hi).map_or(0.0, |b| b.iter().copied().fold(0.0, f32::max))
        }
    }
}

/// The 0..=255 value of a row of a column.
pub fn row_value(bins: &[f32], map: RowBins) -> u8 {
    (sample(bins, map) * BRIGHTNESS).min(255.0) as u8
}

/// Dark theme spectrogram pixel: (v1, v2, 0) over the dark background, which shows through where silent.
/// The part both tracks share, min(v1, v2), is drawn in `both`.
pub fn dark_pixel(v1: u8, v2: u8, both: Rgb) -> Rgb {
    let bg = DARK_BG;
    let k = 1.0 - v1.max(v2) as f32 / 255.0;
    let m = v1.min(v2) as f32;
    let ch = |only: f32, both: u8, b: u8| (only + m * both as f32 / 255.0 + b as f32 * k).round().clamp(0.0, 255.0) as u8;
    [ch(v1 as f32 - m, both[0], bg[0]), ch(v2 as f32 - m, both[1], bg[1]), ch(0.0, both[2], bg[2])]
}

/// A colour at the 215/255 brightness of the dark level meter fills.
pub fn scale_215(c: Rgb) -> Rgb {
    let s = |v: u8| (v as f32 * 215.0 / 255.0).round() as u8;
    [s(c[0]), s(c[1]), s(c[2])]
}

/// Level meter colours: [original, second track, overlap].
pub fn meter_colors() -> [Rgb; 3] {
    [scale_215(RED_L), scale_215(GREEN_L), HT_IMPROVED_BOTH]
}

/// The meter height of a level in dB, 0..=`rows`.
pub fn meter_level(rms_db: f32, rows: usize) -> f32 {
    ((rms_db + ENV_RANGE_DB) / ENV_RANGE_DB).clamp(0.0, 1.0) * rows as f32
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The dark hdaudio-tools pixel formula before the overlap colour became a parameter.
    fn old_dark_pixel(v1: u8, v2: u8) -> Rgb {
        let bg = DARK_BG;
        let k = 1.0 - v1.max(v2) as f32 / 255.0;
        let ch = |c: u8, b: u8| (c as f32 + b as f32 * k).round().clamp(0.0, 255.0) as u8;
        [ch(v1, bg[0]), ch(v2, bg[1]), ch(0, bg[2])]
    }

    #[test]
    fn hdaudio_tools_pixels_unchanged() {
        for v1 in 0..=255u8 {
            for v2 in 0..=255u8 {
                assert_eq!(dark_pixel(v1, v2, [255, 255, 0]), old_dark_pixel(v1, v2), "{v1} {v2}");
            }
        }
    }

    #[test]
    fn overlap_colours() {
        assert_eq!(dark_pixel(255, 255, [255, 255, 0]), [255, 255, 0]);
        assert_eq!(dark_pixel(255, 255, HT_IMPROVED_BOTH), HT_IMPROVED_BOTH);
        assert_eq!(dark_pixel(255, 0, HT_IMPROVED_BOTH), [255, 0, 0]);
        assert_eq!(dark_pixel(0, 255, HT_IMPROVED_BOTH), [0, 255, 0]);
        assert_eq!(dark_pixel(0, 0, HT_IMPROVED_BOTH), DARK_BG);
    }

    #[test]
    fn meter_colours() {
        assert_eq!(meter_colors(), [[215, 0, 0], [0, 215, 0], [242, 204, 0]]);
        assert_eq!(meter_level(0.0, 100), 100.0);
        assert_eq!(meter_level(-60.0, 100), 0.0);
        assert_eq!(meter_level(-30.0, 100), 50.0);
        assert_eq!(meter_level(-200.0, 100), 0.0);
    }

    #[test]
    fn smooth_even_nearest() {
        assert_eq!(nearest_smooth_even(1008.0), 1000);
        assert_eq!(nearest_smooth_even(2064.0), 2048);
        assert_eq!(nearest_smooth_even(4080.0), 4096);
        assert_eq!(nearest_smooth_even(1012.0), 1000);
        assert_eq!(nearest_smooth_even(1012.1), 1024);
        assert_eq!(nearest_smooth_even(1.0), 2);
    }

    #[test]
    fn sizes() {
        let got: Vec<usize> = FFT_WINDOW_CHOICES.iter().map(|&ms| fft_size(48000, ms)).collect();
        assert_eq!(got, [480, 960, 1440, 1920, 2880, 3840, 4800, 5760]);
        let got: Vec<usize> = FFT_WINDOW_CHOICES.iter().map(|&ms| fft_size(44100, ms)).collect();
        assert_eq!(got, [432, 864, 1296, 1728, 2592, 3456, 4374, 5184]);
        assert_eq!(fft_size(48000, 0.1), 64);
        assert_eq!(fft_size(192000, 1000.0), 32768);
    }

    #[test]
    fn window_follows_zoom() {
        // 10 ms per column and wider: the setting; 1.25 ms: 40 ms; finer: shorter, 10 ms at the least.
        assert_eq!(effective_window_ms(40.0, 0.010), 40.0);
        assert_eq!(effective_window_ms(40.0, 3.0), 40.0);
        assert_eq!(effective_window_ms(40.0, 0.00125), 40.0);
        assert_eq!(effective_window_ms(40.0, 0.000625), 30.0);
        assert_eq!(effective_window_ms(40.0, 0.00001), 10.0);
    }

    #[test]
    fn window_helpers() {
        assert_eq!(window_len(1920, 1.0), 1920);
        assert_eq!(window_len(1920, 0.96), 1844);
        assert_eq!(window_start(1000.0, 100), 950);
        assert_eq!(window_start(1000.5, 100), 951);
    }

    #[test]
    fn rows_cover_the_spectrum() {
        let map = row_map(100, 1920, 48000);
        assert!(matches!(map[0], RowBins::Max(..)));
        // Top row is 8 kHz, bottom row 0 Hz.
        if let RowBins::Max(lo, hi) = map[0] {
            assert!(lo >= 310 && hi <= 330, "{lo} {hi}");
        }
        assert!(matches!(map[99], RowBins::Max(0, _)));
        // A 16 kHz file has nothing above 8 kHz: every row is inside.
        assert!(row_map(100, 960, 16000).iter().all(|m| *m != RowBins::None));
        // An 8 kHz file has no rows at all above 4 kHz.
        let low = row_map(100, 480, 8000);
        assert!(low[..50].iter().all(|m| *m == RowBins::None));
    }

    #[test]
    fn sine_peaks_at_its_bin() {
        let (n, rate) = (1920usize, 48000u32);
        let fft = Fft::new(n, n);
        let mut buf: Vec<f32> = (0..n).map(|i| (std::f32::consts::TAU * 3000.0 * i as f32 / rate as f32).sin() * 0.5).collect();
        let col = fft.column(&mut buf);
        let peak = col.bins.iter().enumerate().max_by(|a, b| a.1.total_cmp(b.1)).unwrap().0;
        assert_eq!(peak, 3000 * n / rate as usize);
        assert!((col.rms_db - (-9.03)).abs() < 0.05, "{}", col.rms_db);
        assert_eq!(col.bins.len(), n / 2);
    }

    #[test]
    fn squeezed_window_keeps_the_bins_of_n() {
        let (n, m) = (1920usize, 1844usize);
        let fft = Fft::new(n, m);
        let mut buf = vec![0.1f32; m];
        let col = fft.column(&mut buf);
        assert_eq!(col.bins.len(), m / 2);
    }
}
