use super::downmix;
use crate::tools::AudioDetail;
use crate::{cli, markup, rprintln, tools, ui, util};
use std::path::{Path, PathBuf};

pub static SPEC: cli::Spec = cli::Spec {
    name: "towav",
    about: "decode audio to WAV or W64",
    args: &[cli::Arg::new("INPUT", &["input file(s)"]).multiple()],
    opts: &[
        cli::Opt::flag("-s", "--split", &["one mono file per channel"]),
        cli::Opt::val(
            "-n",
            "--names",
            "NAME",
            &[
                "channel names for [green]--split[/green]:",
                "[bold color(231)]dolby[/bold color(231)]:  L  R  C  LFE Lrs Rrs Ls Rs",
                "[bold color(231)]eac3to[/bold color(231)]: L  R  C  LFE BL  BR  SL SR",
                "[bold color(231)]ffmpeg[/bold color(231)]: FL FR FC LFE BL  BR  SL SR",
                "[bold color(231)]number[/bold color(231)]: 1  2  3  4   5   6   7  8",
            ],
        )
        .choices(&["dolby", "eac3to", "ffmpeg", "number"])
        .default("dolby"),
        cli::Opt::val("-b", "--bit-depth", "N", &["output bit depth,", "[bold color(231)]32f[/bold color(231)] is 32-bit float"])
            .choices(&["16", "24", "32", "32f"])
            .default_help("the input's, 24 for lossy codecs"),
        cli::Opt::val(
            "-rf",
            "--rf64",
            "MODE",
            &[
                "for files too big for WAV:",
                "[bold color(231)]off[/bold color(231)]: write W64",
                "[bold color(231)]auto[/bold color(231)]: WAV with RF64 header",
                "[bold color(231)]always[/bold color(231)]: RF64 header on all",
            ],
        )
        .choices(&["off", "auto", "always"])
        .default("off"),
        cli::Opt::val("-ti", "--track", "N", &["audio track to use (counted from 0)"]).default("0"),
        cli::Opt::val("-o", "--output", "DIR", &["folder for the output files, created if missing"])
            .default_help("the current directory"),
    ],
    notes: &["the output is [bold color(231)]<input name>.wav[/bold color(231)] or [bold color(231)].w64[/bold color(231)], with [green]--split[/green] [bold color(231)]<input name>_<channel>.wav[/bold color(231)]"],
};

/// Largest data size (also the largest finished file) that is written as a plain WAV: the 4 GiB
/// RIFF limit minus room for the header and the tags.
const WAV_LIMIT: u64 = u32::MAX as u64 - 1024 * 1024;

#[derive(Clone, Copy, PartialEq, Debug)]
enum Rf64 {
    Off,
    Auto,
    Always,
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Kind {
    Wav,
    Rf64Wav,
    W64,
}

impl Kind {
    fn ext(self) -> &'static str {
        if self == Kind::W64 { "w64" } else { "wav" }
    }
}

/// The file format for a file of `data_bytes` of audio.
fn pick_kind(data_bytes: u64, limit: u64, rf64: Rf64) -> Kind {
    match rf64 {
        Rf64::Always => Kind::Rf64Wav,
        _ if data_bytes <= limit => Kind::Wav,
        Rf64::Auto => Kind::Rf64Wav,
        Rf64::Off => Kind::W64,
    }
}

/// The format a plain WAV that turned out too big is written again in.
fn big_kind(rf64: Rf64) -> Kind {
    pick_kind(u64::MAX, 0, rf64)
}

/// Expected size of the audio data; `None` when the duration is unknown.
fn data_size(duration: Option<f64>, rate: u32, channels: u32, bytes: u32) -> Option<u64> {
    let d = duration?;
    let frames = (d * f64::from(rate)).round();
    Some((frames as u64).saturating_mul(u64::from(channels) * u64::from(bytes)))
}

/// An output sample format.
#[derive(Clone, Copy, PartialEq, Debug)]
struct Fmt {
    codec: &'static str,
    bytes: u32,
    label: &'static str,
}

const U8: Fmt = Fmt { codec: "pcm_u8", bytes: 1, label: "8-bit" };
const S16: Fmt = Fmt { codec: "pcm_s16le", bytes: 2, label: "16-bit" };
const S24: Fmt = Fmt { codec: "pcm_s24le", bytes: 3, label: "24-bit" };
const S32: Fmt = Fmt { codec: "pcm_s32le", bytes: 4, label: "32-bit" };
const F32: Fmt = Fmt { codec: "pcm_f32le", bytes: 4, label: "32-bit float" };
const F64: Fmt = Fmt { codec: "pcm_f64le", bytes: 8, label: "64-bit float" };

fn is_lossless(d: &AudioDetail) -> bool {
    let c = d.codec_name.as_str();
    if c.starts_with("pcm_") {
        return !matches!(c, "pcm_alaw" | "pcm_mulaw" | "pcm_vidc");
    }
    match c {
        "flac" | "alac" | "truehd" | "mlp" | "ape" | "tta" | "wavpack" | "tak" | "shorten" | "mp4als"
        | "wmalossless" | "ralf" => true,
        // only DTS-HD MA reports a bit depth
        "dts" => d.bits_per_raw_sample > 0,
        _ => false,
    }
}

/// The format that keeps everything of the input: its own bit depth for lossless codecs, 24-bit
/// otherwise.
fn default_format(d: &AudioDetail) -> Fmt {
    if !is_lossless(d) {
        return S24;
    }
    match d.sample_fmt.as_deref().unwrap_or("") {
        "flt" | "fltp" => return F32,
        "dbl" | "dblp" => return F64,
        _ => {}
    }
    let bits = if d.bits_per_raw_sample > 0 {
        d.bits_per_raw_sample
    } else if d.bits_per_sample > 0 {
        d.bits_per_sample
    } else {
        match d.sample_fmt.as_deref().unwrap_or("") {
            "u8" | "u8p" => 8,
            "s16" | "s16p" => 16,
            "s32" | "s32p" | "s64" | "s64p" => 32,
            _ => 24,
        }
    };
    match bits {
        0..=8 => U8,
        9..=16 => S16,
        17..=24 => S24,
        _ => S32,
    }
}

fn pick_format(choice: Option<&str>, d: &AudioDetail) -> Fmt {
    match choice {
        Some("16") => S16,
        Some("24") => S24,
        Some("32") => S32,
        Some("32f") => F32,
        _ => default_format(d),
    }
}

// ---------------------------------------------------------------- channel names

/// Channels of the layouts of `ffmpeg -layouts` that downmix's table doesn't have.
fn extra_layout(name: &str) -> Option<&'static [&'static str]> {
    Some(match name {
        "3.1.2" => &["FL", "FR", "FC", "LFE", "TFL", "TFR"],
        "5.1.2" => &["FL", "FR", "FC", "LFE", "SL", "SR", "TFL", "TFR"],
        "5.1.2(back)" => &["FL", "FR", "FC", "LFE", "BL", "BR", "TFL", "TFR"],
        "octagonal" => &["FL", "FR", "FC", "BL", "BR", "BC", "SL", "SR"],
        "cube" => &["FL", "FR", "BL", "BR", "TFL", "TFR", "TBL", "TBR"],
        "5.1.4" => &["FL", "FR", "FC", "LFE", "SL", "SR", "TFL", "TFR", "TBL", "TBR"],
        "5.1.6" => &["FL", "FR", "FC", "LFE", "SL", "SR", "TC", "TFL", "TFC", "TFR", "TBL", "TBR"],
        "7.1.2" => &["FL", "FR", "FC", "LFE", "BL", "BR", "SL", "SR", "TFL", "TFR"],
        "7.1.4" => &["FL", "FR", "FC", "LFE", "BL", "BR", "SL", "SR", "TFL", "TFR", "TBL", "TBR"],
        "7.1.6" => &[
            "FL", "FR", "FC", "LFE", "BL", "BR", "SL", "SR", "TC", "TFL", "TFC", "TFR", "TBL", "TBR",
        ],
        "7.2.3" => &["FL", "FR", "FC", "LFE", "BL", "BR", "SL", "SR", "TFL", "TFR", "TBC", "LFE2"],
        "9.1.4" => &[
            "FL", "FR", "FC", "LFE", "BL", "BR", "FLC", "FRC", "SL", "SR", "TFL", "TFR", "TBL", "TBR",
        ],
        "9.1.6" => &[
            "FL", "FR", "FC", "LFE", "BL", "BR", "FLC", "FRC", "SL", "SR", "TFL", "TFR", "TBL", "TBR", "TSL", "TSR",
        ],
        "hexadecagonal" => &[
            "FL", "FR", "FC", "BL", "BR", "BC", "SL", "SR", "TFL", "TFC", "TFR", "TBL", "TBC", "TBR", "WL", "WR",
        ],
        "binaural" => &["BIL", "BIR"],
        "downmix" => &["DL", "DR"],
        "22.2" => &[
            "FL", "FR", "FC", "LFE", "BL", "BR", "FLC", "FRC", "BC", "SL", "SR", "TC", "TFL", "TFC", "TFR", "TBL",
            "TBC", "TBR", "LFE2", "TSL", "TSR", "BFC", "BFL", "BFR",
        ],
        _ => return None,
    })
}

/// The layout ffmpeg assumes for a channel count.
fn default_layout(channels: u32) -> Option<&'static str> {
    Some(match channels {
        1 => "mono",
        2 => "stereo",
        3 => "2.1",
        4 => "4.0",
        5 => "5.0",
        6 => "5.1",
        7 => "6.1",
        8 => "7.1",
        10 => "5.1.4",
        12 => "5.1.6",
        14 => "7.1.6",
        16 => "9.1.6",
        24 => "22.2",
        _ => return None,
    })
}

fn named_layout(name: &str) -> Option<Vec<String>> {
    let list = downmix::layout_channels(name).or_else(|| extra_layout(name))?;
    Some(list.iter().map(|s| s.to_string()).collect())
}

/// `3 channels (FL+FR+LFE)` or `FL+FR+LFE` as a list.
fn custom_layout(layout: &str) -> Option<Vec<String>> {
    let inner = match (layout.find('('), layout.strip_suffix(')')) {
        (Some(i), Some(rest)) if layout.contains(" channels") => &rest[i + 1..],
        _ => layout,
    };
    let list: Vec<String> = inner.split('+').map(str::to_string).collect();
    let ok = list.iter().all(|c| !c.is_empty() && c.bytes().all(|b| b.is_ascii_uppercase() || b.is_ascii_digit()));
    ok.then_some(list)
}

/// The channels in ffmpeg's order, from the layout or, if that is missing or doesn't fit, from
/// ffmpeg's default layout for the channel count.
fn channel_list(layout: Option<&str>, channels: u32) -> Option<Vec<String>> {
    let fits = |l: &Vec<String>| l.len() == channels as usize;
    layout
        .and_then(|l| named_layout(l).or_else(|| custom_layout(l)))
        .filter(fits)
        .or_else(|| default_layout(channels).and_then(named_layout))
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Names {
    Dolby,
    Eac3to,
    Ffmpeg,
    Number,
}

fn numbers(n: usize) -> Vec<String> {
    let width = if n >= 10 { 2 } else { 1 };
    (1..=n).map(|i| format!("{i:0width$}")).collect()
}

fn unique(names: &[String]) -> bool {
    let mut seen = std::collections::HashSet::new();
    names.iter().all(|n| seen.insert(n.as_str()))
}

/// The names of the channels of the layout (`None`: unknown, numbers) in the convention.
fn channel_names(list: Option<&[String]>, count: usize, conv: Names) -> Vec<String> {
    let Some(list) = list else { return numbers(count) };
    let has = |c: &str| list.iter().any(|x| x == c);
    let sides = has("SL") && has("SR");
    let mapped: Vec<String> = list
        .iter()
        .map(|c| {
            let c = c.as_str();
            let n = match conv {
                Names::Number => return String::new(),
                Names::Ffmpeg => c,
                Names::Dolby => match c {
                    "FL" => "L",
                    "FR" => "R",
                    "FC" => "C",
                    "SL" => "Ls",
                    "SR" => "Rs",
                    "BL" if sides => "Lrs",
                    "BR" if sides => "Rrs",
                    "BL" => "Ls",
                    "BR" => "Rs",
                    "BC" => "Cs",
                    "FLC" => "Lc",
                    "FRC" => "Rc",
                    "WL" => "Lw",
                    "WR" => "Rw",
                    "TFL" => "Ltf",
                    "TFR" => "Rtf",
                    "TSL" => "Ltm",
                    "TSR" => "Rtm",
                    "TBL" => "Ltr",
                    "TBR" => "Rtr",
                    other => other,
                },
                Names::Eac3to => match c {
                    "FL" => "L",
                    "FR" => "R",
                    "FC" => "C",
                    "BL" if !sides => "SL",
                    "BR" if !sides => "SR",
                    other => other,
                },
            };
            n.to_string()
        })
        .collect();
    if conv == Names::Number {
        return numbers(count);
    }
    if unique(&mapped) {
        mapped
    } else if unique(list) {
        list.to_vec()
    } else {
        numbers(count)
    }
}

// ---------------------------------------------------------------- running

pub fn run(m: &cli::Matches) -> i32 {
    let split = m.flag("--split");
    let conv = match m.value("--names") {
        Some("eac3to") => Names::Eac3to,
        Some("ffmpeg") => Names::Ffmpeg,
        Some("number") => Names::Number,
        _ => Names::Dolby,
    };
    let rf64 = match m.value("--rf64") {
        Some("auto") => Rf64::Auto,
        Some("always") => Rf64::Always,
        _ => Rf64::Off,
    };
    let bits = m.value("--bit-depth").map(str::to_owned);
    let track: usize = m.parsed("--track").unwrap_or(0);
    let outdir = m.value("--output").map(PathBuf::from).unwrap_or_default();
    let ffmpeg = tools::find("ffmpeg");
    tools::find("ffprobe");
    if let Err(e) = std::fs::create_dir_all(&outdir) {
        let dir = markup::escape(&outdir.to_string_lossy());
        ui::fail(&format!("could not create {dir}: {}", markup::escape(&e.to_string())));
    }
    let inputs = m.paths();
    let job = Job { ffmpeg: &ffmpeg, split, conv, rf64, bits: bits.as_deref(), track, outdir: &outdir, inputs: &inputs };
    let mut failed = false;
    let mut bases: Vec<PathBuf> = Vec::new();
    for input in &inputs {
        let name = ui::name(input);
        let base = outdir.join(util::stem(input));
        if bases.contains(&base) {
            ui::error(&format!(
                "{name}: {}.* would be written more than once",
                markup::escape(&base.to_string_lossy())
            ));
            failed = true;
            continue;
        }
        let plain = input.file_name().map_or_else(String::new, |n| n.to_string_lossy().into_owned());
        let plain = markup::escape(&plain);
        match process(&job, input, &plain) {
            Ok(line) => {
                // only what was written counts for the duplicate check
                bases.push(base);
                rprintln!("{name} {line}");
            }
            Err(e) => {
                ui::error(&format!("{name}: {}", markup::escape(&e)));
                failed = true;
            }
        }
    }
    i32::from(failed)
}

struct Job<'a> {
    ffmpeg: &'a Path,
    split: bool,
    conv: Names,
    rf64: Rf64,
    bits: Option<&'a str>,
    track: usize,
    outdir: &'a Path,
    /// All the inputs, none of them may be overwritten.
    inputs: &'a [PathBuf],
}

fn same_file(a: &Path, b: &Path) -> bool {
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

fn process(job: &Job, input: &Path, name: &str) -> Result<String, String> {
    let d = tools::probe_audio_detail(input, job.track)?;
    if d.channels == 0 {
        return Err(format!("no channels found in audio stream {}", job.track));
    }
    let fmt = pick_format(job.bits, &d);
    let n = d.channels as usize;
    let list = channel_list(d.channel_layout.as_deref(), d.channels);
    let stem = util::stem(input);
    // the name of each file without the extension
    let stems: Vec<String> = if job.split {
        channel_names(list.as_deref(), n, job.conv).iter().map(|c| format!("{stem}_{c}")).collect()
    } else {
        vec![stem.clone()]
    };
    let paths = |kind: Kind| -> Vec<PathBuf> {
        stems.iter().map(|s| job.outdir.join(format!("{s}.{}", kind.ext()))).collect()
    };
    for kind in [Kind::Wav, Kind::W64] {
        let outs = paths(kind);
        if outs.iter().any(|p| same_file(input, p)) {
            return Err("the output would overwrite the input, use -o to write elsewhere".to_string());
        }
        if let Some(other) = job.inputs.iter().find(|i| outs.iter().any(|p| same_file(i, p))) {
            let other = other.file_name().map_or_else(String::new, |n| n.to_string_lossy().into_owned());
            return Err(format!("the output would overwrite the input {other}, use -o to write elsewhere"));
        }
    }
    let per_file = if job.split { 1 } else { d.channels };
    let expected = data_size(d.duration, d.sample_rate, per_file, fmt.bytes);
    let mut kind = match expected {
        Some(size) => pick_kind(size, WAV_LIMIT, job.rf64),
        None => pick_kind(0, WAV_LIMIT, job.rf64),
    };
    let secs = d.duration.unwrap_or(0.0);
    let mut outs = paths(kind);
    encode(job, input, name, fmt, kind, &outs, secs)?;
    if kind == Kind::Wav {
        let biggest = outs.iter().filter_map(|p| std::fs::metadata(p).ok()).map(|m| m.len()).max().unwrap_or(0);
        if biggest > WAV_LIMIT {
            remove_all(&outs);
            kind = big_kind(job.rf64);
            outs = paths(kind);
            encode(job, input, name, fmt, kind, &outs, secs)?;
        }
    }
    let shown = d.channel_layout.clone().filter(|l| l != "unknown").unwrap_or_else(|| format!("{} ch", d.channels));
    let target = if job.split && n > 1 {
        let tags: Vec<&str> = stems.iter().map(|s| &s[stem.len() + 1..]).collect();
        job.outdir.join(format!("{stem}_{{{}}}.{}", tags.join(","), kind.ext()))
    } else {
        outs[0].clone()
    };
    Ok(format!(
        "({}, {}, {} Hz, {}) -> {}",
        markup::escape(&d.codec_name),
        markup::escape(&shown),
        d.sample_rate,
        fmt.label,
        markup::escape(&target.to_string_lossy())
    ))
}

fn remove_all(outs: &[PathBuf]) {
    for p in outs {
        let _ = std::fs::remove_file(p);
    }
}

/// One ffmpeg call writing all `outs`; removes them if it fails.
fn encode(job: &Job, input: &Path, name: &str, fmt: Fmt, kind: Kind, outs: &[PathBuf], secs: f64) -> Result<(), String> {
    let t = job.track;
    let mut args: Vec<String> = ["-y", "-v", "error", "-drc_scale", "0", "-i"].iter().map(|s| s.to_string()).collect();
    args.push(input.to_string_lossy().into_owned());
    // bit-exact: asplit copies and channelmap only reorders, nothing goes through float
    let splitting = job.split && outs.len() > 1;
    if splitting {
        let n = outs.len();
        let labels: String = (0..n).map(|i| format!("[s{i}]")).collect();
        let mut graph = format!("[0:a:{t}]asplit={n}{labels}");
        for i in 0..n {
            graph.push_str(&format!(";[s{i}]channelmap=map={i}:channel_layout=mono[o{i}]"));
        }
        args.extend(["-filter_complex".to_string(), graph]);
    }
    for (i, out) in outs.iter().enumerate() {
        let map = if splitting { format!("[o{i}]") } else { format!("0:a:{t}") };
        args.extend(["-map".to_string(), map, "-c:a".to_string(), fmt.codec.to_string()]);
        match kind {
            Kind::W64 => args.extend(["-f".to_string(), "w64".to_string()]),
            Kind::Wav => args.extend(["-f", "wav", "-rf64", "never"].map(String::from)),
            Kind::Rf64Wav => args.extend(["-f", "wav", "-rf64", "always"].map(String::from)),
        }
        args.push(out.to_string_lossy().into_owned());
    }
    let label = if outs.len() > 1 { "splitting" } else { "decoding" };
    let result = downmix::run_ffmpeg(job.ffmpeg, &args, name, label, secs);
    if result.is_err() {
        remove_all(outs);
    }
    result.map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(layout: &str, channels: u32, conv: Names) -> Vec<String> {
        let list = channel_list(Some(layout), channels);
        channel_names(list.as_deref(), channels as usize, conv)
    }

    fn all(layout: &str, channels: u32) -> [String; 3] {
        [Names::Dolby, Names::Eac3to, Names::Ffmpeg].map(|c| names(layout, channels, c).join(" "))
    }

    #[test]
    fn kind_around_the_limit() {
        assert_eq!(pick_kind(WAV_LIMIT, WAV_LIMIT, Rf64::Off), Kind::Wav);
        assert_eq!(pick_kind(WAV_LIMIT + 1, WAV_LIMIT, Rf64::Off), Kind::W64);
        assert_eq!(pick_kind(WAV_LIMIT, WAV_LIMIT, Rf64::Auto), Kind::Wav);
        assert_eq!(pick_kind(WAV_LIMIT + 1, WAV_LIMIT, Rf64::Auto), Kind::Rf64Wav);
        assert_eq!(pick_kind(0, WAV_LIMIT, Rf64::Always), Kind::Rf64Wav);
        assert_eq!(pick_kind(5, 10, Rf64::Off), Kind::Wav);
        assert_eq!(pick_kind(11, 10, Rf64::Off), Kind::W64);
        assert_eq!(big_kind(Rf64::Off), Kind::W64);
        assert_eq!(big_kind(Rf64::Auto), Kind::Rf64Wav);
        assert!(WAV_LIMIT < u32::MAX as u64);
    }

    #[test]
    fn sizes() {
        assert_eq!(data_size(Some(2.0), 48000, 6, 3), Some(2 * 48000 * 6 * 3));
        assert_eq!(data_size(None, 48000, 6, 3), None);
        // one hour of 7.1 at 96 kHz 32-bit is over the limit, one mono channel of it is not
        let big = data_size(Some(3600.0), 96000, 8, 4).unwrap();
        assert!(big > WAV_LIMIT);
        assert!(data_size(Some(3600.0), 96000, 1, 4).unwrap() < WAV_LIMIT);
    }

    fn det(codec: &str, fmt: &str, bits: u32, raw: u32) -> AudioDetail {
        AudioDetail {
            codec_name: codec.into(),
            sample_fmt: Some(fmt.into()),
            bits_per_sample: bits,
            bits_per_raw_sample: raw,
            channels: 2,
            ..Default::default()
        }
    }

    #[test]
    fn bit_depths() {
        assert_eq!(default_format(&det("flac", "s16", 0, 16)), S16);
        assert_eq!(default_format(&det("flac", "s32", 0, 24)), S24);
        assert_eq!(default_format(&det("flac", "s32", 0, 20)), S24);
        assert_eq!(default_format(&det("flac", "s32", 0, 32)), S32);
        assert_eq!(default_format(&det("alac", "s32p", 0, 24)), S24);
        assert_eq!(default_format(&det("truehd", "s32", 0, 24)), S24);
        assert_eq!(default_format(&det("wavpack", "fltp", 0, 0)), F32);
        assert_eq!(default_format(&det("wavpack", "s32p", 0, 32)), S32);
        assert_eq!(default_format(&det("pcm_s16le", "s16", 16, 0)), S16);
        assert_eq!(default_format(&det("pcm_s24le", "s32", 24, 0)), S24);
        assert_eq!(default_format(&det("pcm_s32le", "s32", 32, 0)), S32);
        assert_eq!(default_format(&det("pcm_f32le", "flt", 32, 0)), F32);
        assert_eq!(default_format(&det("pcm_f64le", "dbl", 64, 0)), F64);
        assert_eq!(default_format(&det("pcm_u8", "u8", 8, 0)), U8);
        assert_eq!(default_format(&det("pcm_s8", "u8", 8, 0)), U8);
        assert_eq!(default_format(&det("pcm_bluray", "s32", 24, 24)), S24);
        assert_eq!(default_format(&det("pcm_dvd", "s16", 16, 16)), S16);
        assert_eq!(default_format(&det("flac", "s32", 0, 0)), S32);
        assert_eq!(default_format(&det("flac", "s16p", 0, 0)), S16);
        // lossy and others
        assert_eq!(default_format(&det("aac", "fltp", 0, 0)), S24);
        assert_eq!(default_format(&det("ac3", "fltp", 0, 0)), S24);
        assert_eq!(default_format(&det("opus", "fltp", 0, 0)), S24);
        assert_eq!(default_format(&det("pcm_alaw", "s16", 8, 0)), S24);
        assert_eq!(default_format(&det("pcm_mulaw", "s16", 8, 0)), S24);
        assert_eq!(default_format(&det("adpcm_ima_wav", "s16", 4, 0)), S24);
        assert_eq!(default_format(&det("dsd_lsbf", "fltp", 1, 0)), S24);
        assert_eq!(default_format(&det("dts", "fltp", 0, 0)), S24);
        assert_eq!(default_format(&det("dts", "s32p", 0, 24)), S24);
        assert_eq!(default_format(&det("dts", "s32p", 0, 16)), S16);
        // explicit choices win
        assert_eq!(pick_format(Some("16"), &det("flac", "s32", 0, 24)), S16);
        assert_eq!(pick_format(Some("32f"), &det("flac", "s32", 0, 24)), F32);
        assert_eq!(pick_format(None, &det("flac", "s32", 0, 24)), S24);
    }

    #[test]
    fn help_examples_match_the_names() {
        let opt = SPEC.opts.iter().find(|o| o.long == "--names").unwrap();
        let lines: Vec<String> = opt.help[1..].iter().map(|l| markup::strip(l)).collect();
        let list = channel_list(Some("7.1"), 8);
        for (line, conv) in lines.iter().zip([Names::Dolby, Names::Eac3to, Names::Ffmpeg, Names::Number]) {
            let shown: Vec<&str> = line.split_once(": ").unwrap().1.split_whitespace().collect();
            assert_eq!(shown, channel_names(list.as_deref(), 8, conv).iter().map(|s| s.as_str()).collect::<Vec<_>>(), "{line}");
        }
    }

    #[test]
    fn stereo_names() {
        assert_eq!(all("stereo", 2), ["L R", "L R", "FL FR"]);
    }

    #[test]
    fn surround_names() {
        assert_eq!(all("5.1", 6), ["L R C LFE Ls Rs", "L R C LFE SL SR", "FL FR FC LFE BL BR"]);
        assert_eq!(all("5.1(side)", 6), ["L R C LFE Ls Rs", "L R C LFE SL SR", "FL FR FC LFE SL SR"]);
        assert_eq!(all("6.1", 7), ["L R C LFE Cs Ls Rs", "L R C LFE BC SL SR", "FL FR FC LFE BC SL SR"]);
        assert_eq!(
            all("7.1", 8),
            ["L R C LFE Lrs Rrs Ls Rs", "L R C LFE BL BR SL SR", "FL FR FC LFE BL BR SL SR"]
        );
        assert_eq!(
            all("7.1.4", 12),
            [
                "L R C LFE Lrs Rrs Ls Rs Ltf Rtf Ltr Rtr",
                "L R C LFE BL BR SL SR TFL TFR TBL TBR",
                "FL FR FC LFE BL BR SL SR TFL TFR TBL TBR"
            ]
        );
        assert_eq!(all("mono", 1), ["C", "C", "FC"]);
    }

    #[test]
    fn custom_and_unknown_layouts() {
        assert_eq!(all("3 channels (FL+FR+LFE)", 3), ["L R LFE", "L R LFE", "FL FR LFE"]);
        assert_eq!(all("2 channels (BL+BR)", 2), ["Ls Rs", "SL SR", "BL BR"]);
        assert_eq!(all("9.1.6", 16)[0], "L R C LFE Lrs Rrs Lc Rc Ls Rs Ltf Rtf Ltr Rtr Ltm Rtm");
        // unknown layout: ffmpeg's default for the count
        assert_eq!(all("weird", 6), ["L R C LFE Ls Rs", "L R C LFE SL SR", "FL FR FC LFE BL BR"]);
        assert_eq!(all("weird", 8)[0], "L R C LFE Lrs Rrs Ls Rs");
    }

    #[test]
    fn unknown_counts_get_numbers() {
        assert_eq!(names("weird", 9, Names::Dolby).join(" "), "1 2 3 4 5 6 7 8 9");
        assert_eq!(names("weird", 11, Names::Ffmpeg)[0], "01");
        assert_eq!(names("weird", 11, Names::Ffmpeg)[10], "11");
        assert_eq!(names("5.1", 6, Names::Number).join(" "), "1 2 3 4 5 6");
        assert_eq!(names("7.1.4", 12, Names::Number)[0], "01");
        assert!(channel_list(Some("nonsense"), 9).is_none());
        assert!(channel_list(None, 7).is_some());
    }

    #[test]
    fn names_are_unique() {
        let layouts = [
            "mono", "stereo", "5.1", "5.1(side)", "7.1", "7.1(wide)", "7.1.4", "9.1.6", "22.2", "hexadecagonal",
            "octagonal", "cube", "quad", "6.0(front)", "7.2.3",
        ];
        for l in layouts {
            let list = named_layout(l).unwrap();
            for c in [Names::Dolby, Names::Eac3to, Names::Ffmpeg, Names::Number] {
                let n = channel_names(Some(&list), list.len(), c);
                assert_eq!(n.len(), list.len(), "{l}");
                assert!(unique(&n), "{l} {c:?} {n:?}");
            }
        }
        // a made-up list with the same channel twice falls back to numbers
        let dup = vec!["FL".to_string(), "FL".to_string()];
        assert_eq!(channel_names(Some(&dup), 2, Names::Dolby), ["1", "2"]);
    }
}
