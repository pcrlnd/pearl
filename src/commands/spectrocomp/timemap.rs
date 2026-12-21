//! Frame rates and the mapping from timeline time to source time (hdsync's `second_time`).

/// How the second track is brought to the frame rate of the original.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Mode {
    /// Compared as it is.
    Untouched,
    /// Read faster or slower by the ratio: timing and pitch change.
    Resample,
    /// Timing scaled by the ratio, the spectrum stays.
    TimeStretch,
}

/// Where a track is read for a timeline time.
#[derive(Clone, Copy, Debug)]
pub struct Mapping {
    pub mode: Mode,
    /// Output fps / input fps.
    pub ratio: f64,
    /// The track shows source time `t + offset` at timeline time `t` (before the ratio).
    pub offset: f64,
}

impl Mapping {
    /// The original track: timeline time is source time.
    pub const IDENTITY: Mapping = Mapping { mode: Mode::Untouched, ratio: 1.0, offset: 0.0 };

    /// Source time shown at timeline time `t`.
    pub fn source_time(&self, t: f64) -> f64 {
        match self.mode {
            Mode::Untouched => t + self.offset,
            _ => (t + self.offset) * self.ratio,
        }
    }

    /// The inverse of [`Self::source_time`].
    pub fn timeline_time(&self, s: f64) -> f64 {
        match self.mode {
            Mode::Untouched => s - self.offset,
            _ => s / self.ratio - self.offset,
        }
    }

    /// How many source samples go into one FFT window, relative to its length.
    pub fn squeeze(&self) -> f64 {
        match self.mode {
            Mode::Resample => self.ratio,
            _ => 1.0,
        }
    }
}

/// Parses `pal` (25), `ntsc` (24000/1001), `25`, `23.976` or `24000/1001`. The rounded NTSC rates 23.976, 29.97 and 59.94 mean the
/// exact fractions.
pub fn parse_fps(text: &str) -> Option<f64> {
    let text = text.trim();
    if text.eq_ignore_ascii_case("pal") {
        return Some(25.0);
    }
    if text.eq_ignore_ascii_case("ntsc") {
        return Some(24000.0 / 1001.0);
    }
    let value = match text.split_once('/') {
        Some((a, b)) => a.trim().parse::<f64>().ok()? / b.trim().parse::<f64>().ok()?,
        None => text.parse::<f64>().ok()?,
    };
    if !(value.is_finite() && value > 0.0) {
        return None;
    }
    if !text.contains('/') {
        for (rounded, num) in [(23.976, 24000.0), (29.97, 30000.0), (59.94, 60000.0)] {
            if (value - rounded).abs() < 1e-9 {
                return Some(num / 1001.0);
            }
        }
    }
    Some(value)
}

/// A frame rate for the settings line: `25`, `23.976`, `29.97`.
pub fn fps_label(v: f64) -> String {
    let s = format!("{v:.3}");
    s.trim_end_matches('0').trim_end_matches('.').to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_fractions_and_decimals() {
        assert_eq!(parse_fps("25"), Some(25.0));
        assert_eq!(parse_fps(" 24 "), Some(24.0));
        assert!((parse_fps("24000/1001").unwrap() - 23.976_023_976).abs() < 1e-8);
        assert_eq!(parse_fps("0"), None);
        assert_eq!(parse_fps("abc"), None);
        assert_eq!(parse_fps("1/0"), None);
        assert_eq!(parse_fps("-5"), None);
        assert_eq!(parse_fps("nan"), None);
    }

    #[test]
    fn pal_and_ntsc() {
        assert_eq!(parse_fps("pal"), Some(25.0));
        assert_eq!(parse_fps(" PAL "), Some(25.0));
        assert_eq!(parse_fps("ntsc"), parse_fps("24000/1001"));
        assert_eq!(parse_fps("NtSc"), parse_fps("23.976"));
        assert_eq!(parse_fps("pals"), None);
    }

    #[test]
    fn ntsc_decimals_are_the_fractions() {
        assert_eq!(parse_fps("23.976"), parse_fps("24000/1001"));
        assert_eq!(parse_fps("29.97"), parse_fps("30000/1001"));
        assert_eq!(parse_fps("59.94"), parse_fps("60000/1001"));
        assert_eq!(parse_fps("23.98"), Some(23.98));
    }

    #[test]
    fn labels() {
        assert_eq!(fps_label(25.0), "25");
        assert_eq!(fps_label(parse_fps("24000/1001").unwrap()), "23.976");
        assert_eq!(fps_label(29.97), "29.97");
    }

    #[test]
    fn time_mapping_and_delay_sign() {
        // --delay 120: the second track is shown 120 ms later, so the timeline 0.12 s shows its start.
        let m = Mapping { mode: Mode::Untouched, ratio: 1.0, offset: -0.120 };
        assert!((m.source_time(0.120)).abs() < 1e-12);
        assert!((m.source_time(1.0) - 0.88).abs() < 1e-12);
        assert!((m.timeline_time(0.0) - 0.120).abs() < 1e-12);
        let r = Mapping { mode: Mode::Resample, ratio: 0.96, offset: -0.5 };
        assert!((r.source_time(10.5) - 9.6).abs() < 1e-12);
        assert!((r.timeline_time(r.source_time(7.0)) - 7.0).abs() < 1e-12);
        assert_eq!(r.squeeze(), 0.96);
        let t = Mapping { mode: Mode::TimeStretch, ratio: 0.96, offset: 0.0 };
        assert!((t.source_time(10.0) - 9.6).abs() < 1e-12);
        assert_eq!(t.squeeze(), 1.0);
        assert_eq!(m.squeeze(), 1.0);
        assert_eq!(Mapping::IDENTITY.source_time(3.5), 3.5);
    }
}
