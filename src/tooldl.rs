//! `pearl tooldownloader`: downloads the external tools into the `tools` folder next to pearl,
//! each tool in its own subfolder (`tools/ffmpeg`, `tools/sox`, `tools/qaac`, `tools/dovi_tool`,
//! `tools/hdr10plus_tool`).
//!
//! ffmpeg and ffprobe (the latest stable or nightly GPL static build from BtbN on Windows and
//! Linux, from martin-riedl.de on macOS), sox (the sox_ng builds of pcrlnd/sox-builds), qaac
//! (the latest release of nu774/qaac, plus Apple's CoreAudioToolbox taken out of Apple's iTunes
//! installer, see `itunes.rs`) and dovi_tool and hdr10plus_tool (the latest releases of
//! quietvoid/dovi_tool and quietvoid/hdr10plus_tool). Only what is missing or out of date is
//! downloaded, every file is verified with its SHA-256 where one is published, and the commands
//! find the tools there before the PATH. `--path` also adds the folders to the PATH
//! (`pathenv.rs`).

use crate::markup::escape;
use crate::progress::{Bar, COLOR_DOWNLOAD, COLOR_UNPACK, End, Ui};
use crate::{itunes, net, pathenv, tools, ui};
use sha2::{Digest, Sha256};
use std::cmp::Ordering;
use std::fmt::Write as _;
use std::fs::File;
use std::io::{self, BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::Duration;
use ureq::ResponseExt;

const GITHUB_API: &str = "https://api.github.com/repos";
const BTBN_REPO: &str = "FFmpeg-Builds/FFmpeg-Builds";
const SOX_REPO: &str = "pcrlnd/sox-builds";
const QAAC_REPO: &str = "nu774/qaac";
const MACOS_FFMPEG: &str = "https://ffmpeg.martin-riedl.de/redirect/latest/macos";
/// Apple's redirect to the current 64-bit iTunes installer for Windows.
const ITUNES_URL: &str = "https://www.apple.com/itunes/download/win64";
const ITUNES_NAME: &str = "iTunes64Setup.exe";

/// The tools, in the order they are listed. `QTfiles64` is Apple's CoreAudioToolbox for qaac.
const NAMES: [&str; 7] = ["ffmpeg", "ffprobe", "sox", "qaac", "QTfiles64", "dovi_tool", "hdr10plus_tool"];
const FFMPEG: usize = 0;
const FFPROBE: usize = 1;
const SOX: usize = 2;
const QAAC: usize = 3;
const QTFILES: usize = 4;
const DOVI: usize = 5;
const HDR10PLUS: usize = 6;

/// What the command line can ask for, and the tools (indexes into [`NAMES`]) each one is.
pub const CHOICES: [&str; 5] = ["ffmpeg", "sox", "qaac", "dovi_tool", "hdr10plus_tool"];

fn ids_for(choice: &str) -> &'static [usize] {
    match choice {
        "ffmpeg" => &[FFMPEG, FFPROBE],
        "sox" => &[SOX],
        "qaac" => &[QAAC, QTFILES],
        "dovi_tool" => &[DOVI],
        "hdr10plus_tool" => &[HDR10PLUS],
        _ => unreachable!("not a tool of CHOICES: {choice}"),
    }
}

/// A transfer that gets no data for this long fails.
const IDLE_TIMEOUT: Duration = Duration::from_secs(30);
const CHUNK: usize = 64 * 1024;
/// Temp files of an interrupted run older than this are removed.
const STALE_AFTER: Duration = Duration::from_secs(3600);
const TEMP_PREFIX: &str = ".pearl-tools-";

// --- platform ---

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Os {
    Linux,
    Windows,
    MacOs,
    Other,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Arch {
    X86_64,
    Aarch64,
    Other,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Platform {
    pub os: Os,
    pub arch: Arch,
    /// Linux running under WSL, where Windows programs run through interop.
    pub wsl: bool,
}

impl Platform {
    pub fn current() -> Platform {
        let os = if cfg!(target_os = "linux") {
            Os::Linux
        } else if cfg!(target_os = "windows") {
            Os::Windows
        } else if cfg!(target_os = "macos") {
            Os::MacOs
        } else {
            Os::Other
        };
        let arch = if cfg!(target_arch = "x86_64") {
            Arch::X86_64
        } else if cfg!(target_arch = "aarch64") {
            Arch::Aarch64
        } else {
            Arch::Other
        };
        #[cfg(target_os = "linux")]
        let wsl = crate::util::is_wsl();
        #[cfg(not(target_os = "linux"))]
        let wsl = false;
        Platform { os, arch, wsl }
    }

    pub fn describe(self) -> String {
        let os = match self.os {
            Os::Linux if self.wsl => "Linux (WSL)",
            Os::Linux => "Linux",
            Os::Windows => "Windows",
            Os::MacOs => "macOS",
            Os::Other => "this OS",
        };
        let arch = match self.arch {
            Arch::X86_64 => "x86_64",
            Arch::Aarch64 => "aarch64",
            Arch::Other => "this CPU",
        };
        format!("{os} {arch}")
    }

    /// qaac is a Windows x64 program: it runs on Windows and, through interop, in WSL.
    fn runs_qaac(self) -> bool {
        self.arch == Arch::X86_64 && (self.os == Os::Windows || (self.os == Os::Linux && self.wsl))
    }
}

fn exe_name(name: &str) -> String {
    if cfg!(windows) { format!("{name}.exe") } else { name.to_owned() }
}

/// The subfolder of the tools folder a tool lives in (one of [`tools::TOOL_FOLDERS`]).
fn folder_name(id: usize) -> &'static str {
    match id {
        FFMPEG | FFPROBE => "ffmpeg",
        SOX => "sox",
        QAAC | QTFILES => "qaac",
        DOVI => "dovi_tool",
        HDR10PLUS => "hdr10plus_tool",
        _ => unreachable!("no tool {id}"),
    }
}

/// The folder of tool `id` inside the tools folder `root`.
fn tool_dir(root: &Path, id: usize) -> PathBuf {
    root.join(folder_name(id))
}

/// The file name of a tool in its folder (`None` for the QTfiles64 folder).
fn file_name(id: usize) -> Option<String> {
    match id {
        QAAC => Some("qaac64.exe".to_owned()),
        QTFILES => None,
        _ => Some(exe_name(NAMES[id])),
    }
}

// --- versions ---

/// The numbers of `9.0.2`, `v14.4.2`, `n9.0.2-982-gabc`, `3.07` or `9.0.2-https://...`: at
/// least two.
fn numbers(version: &str) -> Option<Vec<u64>> {
    let core = version.trim().trim_start_matches(['v', 'n']).split(['+', '-']).next()?;
    let parts: Option<Vec<u64>> = core.split('.').map(|p| p.parse().ok()).collect();
    parts.filter(|p| p.len() >= 2)
}

/// Compares the first `depth` numbers, a missing one counts as 0.
fn cmp_numbers(a: &[u64], b: &[u64], depth: usize) -> Ordering {
    let len = a.len().max(b.len()).min(depth);
    for i in 0..len {
        let order = a.get(i).unwrap_or(&0).cmp(b.get(i).unwrap_or(&0));
        if order != Ordering::Equal {
            return order;
        }
    }
    Ordering::Equal
}

/// `n9.0.2-982-g836df4e858-2026...` of `ffmpeg version n9.0.2-982-g836df4e858-2026... Copyright`.
fn parse_ffmpeg_version(output: &str) -> Option<String> {
    let word = output.lines().next()?.split_whitespace().nth(2)?;
    let version = word.replace(',', "").replace("-static", "");
    (!version.is_empty()).then_some(version)
}

/// `14.4.2` of `sox:      SoX v14.4.2` (or the `SoX_ng` line of sox_ng).
fn parse_sox_version(output: &str) -> Option<String> {
    output
        .lines()
        .take(3)
        .flat_map(str::split_whitespace)
        .map(|w| w.trim_start_matches('v'))
        .find(|w| w.starts_with(|c: char| c.is_ascii_digit()) && numbers(w).is_some())
        .map(str::to_owned)
}

/// qaac's version and CoreAudioToolbox's of the first line of `qaac64.exe --check`:
/// `qaac 3.07, CoreAudioToolbox 7.10.9.0` (`3.07`, `7.10.9.0`).
fn parse_qaac_check(output: &str) -> Option<(String, Option<String>)> {
    let line = output.lines().map(str::trim).find(|l| !l.is_empty())?;
    let rest = line.strip_prefix("qaac ")?;
    let (version, toolbox) = match rest.split_once(',') {
        Some((v, t)) => (v.trim(), Some(t)),
        None => (rest.trim(), None),
    };
    numbers(version)?;
    let toolbox = toolbox
        .and_then(|t| t.trim().strip_prefix("CoreAudioToolbox "))
        .map(str::trim)
        .filter(|t| t.starts_with(|c: char| c.is_ascii_digit()))
        .map(str::to_owned);
    Some((version.to_owned(), toolbox))
}

/// `2.3.4` of the first line of `dovi_tool --version`: `dovi_tool 2.3.4` (the first word has to
/// be `name`).
fn parse_quietvoid_version(output: &str, name: &str) -> Option<String> {
    let mut words = output.lines().next()?.split_whitespace();
    if words.next()? != name {
        return None;
    }
    let version = words.next()?;
    numbers(version)?;
    Some(version.to_owned())
}

/// What the program of tool `id` at `path` says about its version (qaac: and CoreAudioToolbox's).
fn probe(id: usize, path: &Path) -> Option<(String, Option<String>)> {
    let arg = match id {
        SOX | DOVI | HDR10PLUS => "--version",
        QAAC => "--check",
        FFMPEG | FFPROBE => "-version",
        _ => return None,
    };
    let out = std::process::Command::new(path)
        .arg(arg)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .output()
        .ok()?;
    let mut text = String::from_utf8_lossy(&out.stdout).into_owned();
    text.push('\n');
    text.push_str(&String::from_utf8_lossy(&out.stderr));
    let text = text.trim_start().to_owned();
    match id {
        // the minimal builds have no spectrogram effect: a different build of the same version
        SOX => parse_sox_version(&text).map(|v| {
            let v = if crate::tools::sox_has_spectrogram(path) { v } else { format!("{v} (minimal)") };
            (v, None)
        }),
        QAAC => parse_qaac_check(&text),
        DOVI | HDR10PLUS => parse_quietvoid_version(&text, NAMES[id]).map(|v| (v, None)),
        _ => parse_ffmpeg_version(&text).map(|v| (v, None)),
    }
}

/// A tool as found on this computer.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Current {
    Missing,
    /// Not in the tools folder, but on the PATH: not installed by pearl, so it still counts as
    /// missing.
    Elsewhere { path: PathBuf, version: Option<String> },
    /// In the tools folder, but its version can't be read.
    Unknown(PathBuf),
    Found { path: PathBuf, version: String },
}

impl Current {
    /// The installed version for display.
    fn text(&self) -> String {
        match self {
            Current::Missing => "not installed".to_owned(),
            Current::Elsewhere { version: Some(v), .. } => format!("not installed (elsewhere: {v})"),
            Current::Elsewhere { version: None, .. } => "not installed (elsewhere)".to_owned(),
            Current::Unknown(_) => "unknown".to_owned(),
            Current::Found { version, .. } => version.clone(),
        }
    }
}

/// The tool `id` in its folder of the tools folder `root` (and CoreAudioToolbox's version for
/// qaac); one elsewhere (on the PATH) is noted.
fn installed(root: &Path, id: usize) -> (Current, Option<String>) {
    let dir = tool_dir(root, id);
    if id == QTFILES {
        let marker = dir.join(itunes::FOLDER).join(itunes::MARKER);
        let current = if marker.is_file() {
            Current::Found { path: marker, version: "present".to_owned() }
        } else {
            Current::Missing
        };
        return (current, None);
    }
    let Some(file) = file_name(id) else { return (Current::Missing, None) };
    let path = dir.join(&file);
    if path.is_file() {
        return match probe(id, &path) {
            Some((version, toolbox)) => (Current::Found { path, version }, toolbox),
            None => (Current::Unknown(path), None),
        };
    }
    match find_on_path(&file) {
        Some(path) => {
            let version = probe(id, &path);
            let toolbox = version.as_ref().and_then(|v| v.1.clone());
            (Current::Elsewhere { path, version: version.map(|v| v.0) }, toolbox)
        }
        None => (Current::Missing, None),
    }
}

fn find_on_path(file: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path).filter(|d| !d.as_os_str().is_empty()).map(|d| d.join(file)).find(|p| p.is_file())
}

// --- sources ---

/// Where a job gets its files from.
#[derive(Clone, Debug)]
enum Source {
    /// BtbN's ffmpeg builds (ffmpeg and ffprobe in one archive). `tag` is `linux64` or `win64`;
    /// `nightly`: the newest git build of the autobuilds instead of the stable release.
    Btbn { tag: &'static str, nightly: bool },
    /// martin-riedl.de redirect to the latest build of one program (`nightly`: the snapshot
    /// channel instead of the release one).
    MacUrl { url: String, nightly: bool },
    /// A single binary of the latest release of pcrlnd/sox-builds.
    Sox { asset: &'static str },
    /// `<name>-<version>-<target>` of the latest release of `quietvoid/<name>` (dovi_tool,
    /// hdr10plus_tool); `target` is `x86_64-unknown-linux-musl.tar.gz` and the like.
    Quietvoid { name: &'static str, target: &'static str },
    /// `qaac_X.YY.zip` of the latest release of nu774/qaac.
    Qaac,
    /// Apple's iTunes installer, for the CoreAudioToolbox files.
    Apple,
}

impl Source {
    /// How many numbers of the versions are compared: BtbN names its builds by the branch (`n9.0`).
    fn depth(&self) -> usize {
        if matches!(self, Source::Btbn { .. }) { 2 } else { usize::MAX }
    }

    /// Whether this is the nightly channel of ffmpeg (versions like `N-128227-g4811625b5f`).
    fn nightly(&self) -> bool {
        matches!(self, Source::Btbn { nightly: true, .. } | Source::MacUrl { nightly: true, .. })
    }

    /// Whether an installed version string comes from the build scheme of this source, so it can
    /// be compared with the latest version. A distro build or the other channel does not: it is
    /// replaced.
    fn same_scheme(&self, installed: &str) -> bool {
        let installed = installed.trim();
        match self {
            // `N-128227-g4811625b5f-20261031`
            Source::Btbn { nightly: true, .. } => nightly_count(installed).is_some(),
            // `N-129895-g2e35c08f41-https://www.martin-riedl.de`
            Source::MacUrl { nightly: true, .. } => {
                nightly_count(installed).is_some() && installed.contains("-https://www.martin")
            }
            // `n9.0.2-982-g836df4e858-2026...`
            Source::Btbn { .. } => installed.strip_prefix('n').is_some_and(|rest| {
                rest.starts_with(|c: char| c.is_ascii_digit()) && numbers(installed).is_some() && rest.contains('-')
            }),
            // `9.0.2-https://www.martin-riedl.de`
            Source::MacUrl { .. } => {
                installed.starts_with(|c: char| c.is_ascii_digit())
                    && numbers(installed).is_some()
                    && installed.contains("-https://www.martin")
            }
            Source::Sox { .. } | Source::Quietvoid { .. } | Source::Qaac | Source::Apple => true,
        }
    }
}

/// The ffmpeg/ffprobe URL of martin-riedl.de for the architecture pearl runs on, of the
/// `release` or (`nightly`) the `snapshot` channel.
fn macos_url(platform: Platform, tool: &str, nightly: bool) -> Option<String> {
    let arch = match platform.arch {
        Arch::Aarch64 => "arm64",
        Arch::X86_64 => "amd64",
        Arch::Other => return None,
    };
    let channel = if nightly { "snapshot" } else { "release" };
    Some(format!("{MACOS_FFMPEG}/{arch}/{channel}/{tool}.zip"))
}

/// `linux64` / `win64` in the names of the BtbN builds.
fn btbn_tag(platform: Platform) -> Option<&'static str> {
    match (platform.os, platform.arch) {
        (Os::Linux, Arch::X86_64) => Some("linux64"),
        (Os::Windows, Arch::X86_64) => Some("win64"),
        _ => None,
    }
}

/// The asset of pcrlnd/sox-builds for the platform (macOS has one universal binary).
fn sox_asset(platform: Platform) -> Option<&'static str> {
    match (platform.os, platform.arch) {
        (Os::Linux, Arch::X86_64) => Some("sox-linux-x86_64-full"),
        (Os::Windows, Arch::X86_64) => Some("sox-windows-x86_64-full.exe"),
        (Os::MacOs, Arch::X86_64 | Arch::Aarch64) => Some("sox-macos-universal-full"),
        _ => None,
    }
}

/// The end of the asset names of dovi_tool and hdr10plus_tool (`<name>-<version>-<target>`) for
/// the platform: Linux and Windows on x86_64 and aarch64, one universal build for macOS.
fn quietvoid_target(platform: Platform) -> Option<&'static str> {
    match (platform.os, platform.arch) {
        (Os::Linux, Arch::X86_64) => Some("x86_64-unknown-linux-musl.tar.gz"),
        (Os::Linux, Arch::Aarch64) => Some("aarch64-unknown-linux-musl.tar.gz"),
        (Os::Windows, Arch::X86_64) => Some("x86_64-pc-windows-msvc.zip"),
        (Os::Windows, Arch::Aarch64) => Some("aarch64-pc-windows-msvc.zip"),
        (Os::MacOs, Arch::X86_64 | Arch::Aarch64) => Some("universal-macOS.zip"),
        _ => None,
    }
}

/// The asset that is exactly `<name>-<version>-<target>` (no libdovi, `.sha256` or other target).
fn pick_quietvoid<'a>(names: &[&'a str], name: &str, target: &str) -> Option<&'a str> {
    names.iter().copied().find(|n| {
        n.strip_prefix(name)
            .and_then(|r| r.strip_prefix('-'))
            .and_then(|r| r.strip_suffix(target))
            .and_then(|r| r.strip_suffix('-'))
            .is_some_and(|version| numbers(version).is_some())
    })
}

/// The version of `ffmpeg-nX.Y-latest-<tag>-gpl-X.Y.<tar.xz|zip>`, if `name` is exactly such a
/// stable build (no master, lgpl, shared or other platform).
fn btbn_version(name: &str, tag: &str) -> Option<Vec<u64>> {
    let rest = name.strip_prefix("ffmpeg-n")?;
    let (version, rest) = rest.split_once("-latest-")?;
    let rest = rest.strip_prefix(tag)?.strip_prefix("-gpl-")?;
    let ext = rest.strip_prefix(version)?.strip_prefix('.')?;
    if ext != "tar.xz" && ext != "zip" {
        return None;
    }
    let parts: Option<Vec<u64>> = version.split('.').map(|p| p.parse().ok()).collect();
    parts.filter(|p| p.len() >= 2)
}

/// The stable GPL static build with the highest version.
fn pick_btbn<'a>(names: &[&'a str], tag: &str) -> Option<&'a str> {
    names.iter().filter_map(|&n| btbn_version(n, tag).map(|v| (v, n))).max_by(|a, b| a.0.cmp(&b.0)).map(|(_, n)| n)
}

/// The git build count of a nightly version: `128227` of `N-128227-g4811625b5f-20261031` (or
/// of `N-128227-g4811625b5f`). `None` for anything that is not a nightly version.
fn nightly_count(version: &str) -> Option<u64> {
    let rest = version.trim().strip_prefix("N-")?;
    let (count, rest) = rest.split_once('-')?;
    if count.is_empty() || !count.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let hash = rest.split('-').next()?.strip_prefix('g')?;
    if hash.is_empty() || !hash.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    count.parse().ok()
}

/// The version `N-<count>-g<hash>` and the count of
/// `ffmpeg-N-<count>-g<hash>-<tag>-gpl.<tar.xz|zip>`, if `name` is exactly such a nightly build
/// (no lgpl, shared, other platform or `nX.Y` stable build).
fn btbn_nightly(name: &str, tag: &str) -> Option<(u64, String)> {
    let rest = name.strip_prefix("ffmpeg-")?;
    let (version, rest) = rest.split_once(&format!("-{tag}-gpl."))?;
    if rest != "tar.xz" && rest != "zip" {
        return None;
    }
    // exactly `N-<count>-g<hash>`, nothing after the hash
    if version.matches('-').count() != 2 {
        return None;
    }
    nightly_count(version).map(|count| (count, version.to_owned()))
}

/// The nightly GPL static build with the highest count.
fn pick_btbn_nightly<'a>(names: &[&'a str], tag: &str) -> Option<(&'a str, String)> {
    names
        .iter()
        .filter_map(|&n| btbn_nightly(n, tag).map(|(count, version)| (count, version, n)))
        .max_by_key(|(count, ..)| *count)
        .map(|(_, version, n)| (n, version))
}

/// The qaac release archive, `qaac_X.YY.zip`.
fn pick_qaac<'a>(names: &[&'a str]) -> Option<&'a str> {
    names.iter().copied().find(|n| {
        n.strip_prefix("qaac_").and_then(|r| r.strip_suffix(".zip")).is_some_and(|v| numbers(v).is_some())
    })
}

// --- checksums and releases ---

fn is_sha256(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

/// The SHA-256 of `name` out of a checksum file: `<hex>  name` lines (sha256sum format), or a
/// bare `<hex>`.
fn parse_sha256(text: &str, name: &str) -> Option<String> {
    for line in text.lines() {
        let mut tokens = line.split_whitespace();
        let Some(hash) = tokens.next().filter(|h| is_sha256(h)) else { continue };
        match tokens.next() {
            None => return Some(hash.to_ascii_lowercase()),
            Some(file) => {
                let file = file.trim_start_matches('*').trim_start_matches("./");
                if file == name {
                    return Some(hash.to_ascii_lowercase());
                }
            }
        }
    }
    None
}

/// The last path segment of a URL, without any `?query` or `#fragment`.
fn url_file_name(url: &str) -> &str {
    let path = url.split(['?', '#']).next().unwrap_or(url);
    path.rsplit('/').next().unwrap_or(path)
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().fold(String::new(), |mut s, b| {
        let _ = write!(s, "{b:02x}");
        s
    })
}

#[derive(Clone, Debug)]
struct Asset {
    name: String,
    url: String,
    digest: Option<String>,
}

struct Release {
    tag: String,
    assets: Vec<Asset>,
}

/// The tag and assets out of the JSON of a GitHub release.
fn parse_release(text: &str, repo: &str) -> Result<Release, String> {
    let json: serde_json::Value = serde_json::from_str(text).map_err(|e| e.to_string())?;
    release_from(&json, repo)
}

/// The releases (newest first) out of the JSON list of GitHub's `releases` endpoint.
fn parse_releases(text: &str, repo: &str) -> Result<Vec<Release>, String> {
    let json: serde_json::Value = serde_json::from_str(text).map_err(|e| e.to_string())?;
    let list = json.as_array().ok_or_else(|| format!("the releases of {repo} are not a list"))?;
    Ok(list.iter().filter_map(|r| release_from(r, repo).ok()).collect())
}

fn release_from(json: &serde_json::Value, repo: &str) -> Result<Release, String> {
    let assets = json
        .get("assets")
        .and_then(|a| a.as_array())
        .ok_or_else(|| format!("a release of {repo} has no assets"))?;
    let field = |a: &serde_json::Value, key: &str| a.get(key).and_then(|v| v.as_str()).map(str::to_owned);
    let assets = assets
        .iter()
        .filter_map(|a| Some(Asset { name: field(a, "name")?, url: field(a, "browser_download_url")?, digest: field(a, "digest") }))
        .collect();
    Ok(Release { tag: field(json, "tag_name").unwrap_or_default(), assets })
}

fn get(agent: &ureq::Agent, url: &str) -> Result<ureq::http::Response<ureq::Body>, String> {
    let mut response = agent.get(url).header("Accept", "application/vnd.github+json, */*").call().map_err(|e| e.to_string())?;
    let status = response.status().as_u16();
    if (200..300).contains(&status) {
        return Ok(response);
    }
    let body = response.body_mut().read_to_string().unwrap_or_default();
    let hint = if status == 403 && url.starts_with(GITHUB_API) { " (GitHub's rate limit?)" } else { "" };
    Err(format!("HTTP {status}{hint} from {url}: {}", net::excerpt(&body, 120)))
}

fn get_text(agent: &ureq::Agent, url: &str) -> Result<String, String> {
    get(agent, url)?.body_mut().read_to_string().map_err(|e| e.to_string())
}

/// Reads a release of `repo`: `which` is "latest" (GitHub's latest release) or
/// "tags/latest" (the release tagged `latest`).
fn release(agent: &ureq::Agent, repo: &str, which: &str) -> Result<Release, String> {
    let text = get_text(agent, &format!("{GITHUB_API}/{repo}/releases/{which}"))
        .map_err(|e| format!("cannot read the release {which} of {repo}: {e}"))?;
    parse_release(&text, repo)
}

/// The newest releases of `repo`.
fn recent_releases(agent: &ureq::Agent, repo: &str) -> Result<Vec<Release>, String> {
    let text = get_text(agent, &format!("{GITHUB_API}/{repo}/releases?per_page=5"))
        .map_err(|e| format!("cannot read the releases of {repo}: {e}"))?;
    parse_releases(&text, repo)
}

/// The newest dated autobuild with a nightly GPL build for `tag`: its release and the asset name
/// and version (`N-<count>-g<hash>`) of the build. GitHub's latest release is not always the
/// dated one (the release tagged `latest` is updated after it and only has `ffmpeg-master-...`
/// and `ffmpeg-nX.Y-latest-...` names), so the newest releases are looked through.
fn pick_nightly_release(releases: Vec<Release>, tag: &str) -> Option<(Release, String, String)> {
    releases.into_iter().find_map(|release| {
        let (name, version) = {
            let names: Vec<&str> = release.assets.iter().map(|a| a.name.as_str()).collect();
            let (name, version) = pick_btbn_nightly(&names, tag)?;
            (name.to_owned(), version)
        };
        Some((release, name, version))
    })
}

/// What a download is: an archive to unpack, the program itself or Apple's installer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    TarXz,
    TarGz,
    Zip,
    Raw,
    /// The iTunes installer: the CoreAudioToolbox files are taken out of it (`itunes.rs`).
    Installer,
}

impl Kind {
    fn of(name: &str) -> Kind {
        if name.ends_with(".tar.xz") {
            Kind::TarXz
        } else if name.ends_with(".tar.gz") {
            Kind::TarGz
        } else if name.ends_with(".zip") {
            Kind::Zip
        } else {
            Kind::Raw
        }
    }
}

/// Where the expected SHA-256 of a download comes from.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Checksum {
    Known(String),
    /// A text file with the hash of `name`.
    Url { url: String, name: String },
    /// `<final URL after the redirects>.sha256`
    NextToFinalUrl,
    /// Nothing is published: the download can't be verified.
    None,
}

#[derive(Clone, Debug)]
struct Plan {
    url: String,
    /// The name shown on the progress line.
    label: String,
    kind: Kind,
    checksum: Checksum,
    /// The download must end up on this domain or a subdomain of it, after the redirects.
    host: Option<&'static str>,
}

/// The plan for an asset of a GitHub release: a `.sha256` file next to it, else the checksum list
/// of the release (`list`), else the digest GitHub computed (`digest_only`: no checksum is an
/// error unless `optional`).
fn plan_for_asset(assets: &[Asset], asset: &Asset, list: Option<&str>, optional: bool) -> Result<Plan, String> {
    let find = |name: &str| assets.iter().find(|a| a.name == name);
    let checksum = if let Some(side) = find(&format!("{}.sha256", asset.name)) {
        Checksum::Url { url: side.url.clone(), name: asset.name.clone() }
    } else if let Some(list) = list.and_then(find) {
        Checksum::Url { url: list.url.clone(), name: asset.name.clone() }
    } else if let Some(hash) = asset.digest.as_deref().and_then(|d| d.strip_prefix("sha256:")).filter(|h| is_sha256(h)) {
        Checksum::Known(hash.to_ascii_lowercase())
    } else if optional {
        Checksum::None
    } else {
        return Err(format!("no SHA-256 is published for {}", asset.name));
    };
    Ok(Plan { url: asset.url.clone(), label: asset.name.clone(), kind: Kind::of(&asset.name), checksum, host: None })
}

/// `v14.9.0.1` as `14.9.0.1`, `None` if it is not a version number.
fn clean_version(tag: &str) -> Option<String> {
    let version = tag.trim().trim_start_matches('v');
    numbers(version).map(|_| version.to_owned())
}

/// The version in the final URL of a martin-riedl download (`.../arm64/1789931890_9.0.2/ffmpeg.zip`).
fn macos_url_version(final_url: &str) -> Option<String> {
    let path = final_url.split(['?', '#']).next()?;
    let folder = path.rsplit('/').nth(1)?;
    let version = folder.split_once('_')?.1;
    // the snapshot channel: `1797088830_N-129895-g2e35c08f41`
    if nightly_count(version).is_some() {
        return Some(version.to_owned());
    }
    clean_version(version)
}

/// The version from the `Location` of a 3xx answer.
fn redirect_version(status: u16, location: Option<&str>) -> Option<String> {
    if !(300..400).contains(&status) {
        return None;
    }
    macos_url_version(location?)
}

/// Whether `url` is https on `domain` or one of its subdomains.
fn url_on_domain(url: &str, domain: &str) -> bool {
    let Some(rest) = url.strip_prefix("https://") else { return false };
    let host = rest.split(['/', '?', '#']).next().unwrap_or("");
    // no credentials or port tricks: `apple.com@evil.com`, `evil.com:443`
    let host = host.split_once(':').map_or(host, |(h, port)| if port.bytes().all(|b| b.is_ascii_digit()) { h } else { "" });
    let host = host.to_ascii_lowercase();
    host == domain || host.strip_suffix(domain).is_some_and(|p| p.ends_with('.') && !p.contains(['@', '/']))
}

/// A download plan and the version it gets (`None`: not known beforehand).
#[derive(Clone, Debug)]
struct Resolved {
    plan: Plan,
    latest: Option<String>,
    /// Shown before the download starts.
    warning: Option<String>,
}

fn resolve(agent: &ureq::Agent, source: &Source) -> Result<Resolved, String> {
    match source {
        Source::Btbn { tag, nightly: true } => {
            let releases = recent_releases(agent, BTBN_REPO)?;
            let (release, name, version) = pick_nightly_release(releases, tag)
                .ok_or_else(|| format!("no nightly {tag} GPL build in the newest releases of {BTBN_REPO}"))?;
            let asset = release.assets.iter().find(|a| a.name == name).expect("picked asset");
            Ok(Resolved {
                plan: plan_for_asset(&release.assets, asset, Some("checksums.sha256"), false)?,
                latest: Some(version),
                warning: None,
            })
        }
        Source::Btbn { tag, nightly: false } => {
            // GitHub's latest release may be either one; only the release tagged `latest`
            // has the `ffmpeg-nX.Y-latest-...` names.
            let release = release(agent, BTBN_REPO, "tags/latest")?;
            let names: Vec<&str> = release.assets.iter().map(|a| a.name.as_str()).collect();
            let name = pick_btbn(&names, tag).ok_or_else(|| format!("no stable {tag} GPL build in the release tagged latest of {BTBN_REPO}"))?;
            let asset = release.assets.iter().find(|a| a.name == name).expect("picked asset");
            Ok(Resolved {
                plan: plan_for_asset(&release.assets, asset, Some("checksums.sha256"), false)?,
                latest: btbn_version(name, tag).map(|v| v.iter().map(u64::to_string).collect::<Vec<_>>().join(".")),
                warning: None,
            })
        }
        Source::Sox { asset: wanted } => {
            let release = release(agent, SOX_REPO, "latest")?;
            let asset = release
                .assets
                .iter()
                .find(|a| a.name == *wanted)
                .ok_or_else(|| format!("no {wanted} asset in the latest release of {SOX_REPO}"))?;
            Ok(Resolved {
                plan: plan_for_asset(&release.assets, asset, Some("SHA256SUMS"), false)?,
                latest: clean_version(&release.tag),
                warning: None,
            })
        }
        Source::Quietvoid { name, target } => {
            let repo = format!("quietvoid/{name}");
            let release = release(agent, &repo, "latest")?;
            let names: Vec<&str> = release.assets.iter().map(|a| a.name.as_str()).collect();
            let picked = pick_quietvoid(&names, name, target)
                .ok_or_else(|| format!("no {name}-X.Y.Z-{target} asset in the latest release of {repo}"))?;
            let asset = release.assets.iter().find(|a| a.name == picked).expect("picked asset");
            Ok(Resolved {
                plan: plan_for_asset(&release.assets, asset, None, false)?,
                latest: clean_version(&release.tag),
                warning: None,
            })
        }
        Source::Qaac => {
            let release = release(agent, QAAC_REPO, "latest")?;
            let names: Vec<&str> = release.assets.iter().map(|a| a.name.as_str()).collect();
            let name = pick_qaac(&names).ok_or_else(|| format!("no qaac_X.YY.zip asset in the latest release of {QAAC_REPO}"))?;
            let asset = release.assets.iter().find(|a| a.name == name).expect("picked asset");
            let plan = plan_for_asset(&release.assets, asset, None, true)?;
            let warning = (plan.checksum == Checksum::None).then(|| format!("no SHA-256 is published for {name}, it can't be verified"));
            Ok(Resolved { plan, latest: clean_version(&release.tag), warning })
        }
        Source::MacUrl { url, .. } => {
            // The redirect to the current build carries its version. Ask with GET and do not
            // follow it: the server answers HEAD on /redirect/ with 404.
            let latest = agent
                .get(url)
                .config()
                .max_redirects(0)
                .max_redirects_will_error(false)
                .http_status_as_error(false)
                .build()
                .call()
                .ok()
                .and_then(|r| {
                    let location = r.headers().get("location").and_then(|v| v.to_str().ok());
                    redirect_version(r.status().as_u16(), location)
                });
            let plan = Plan { url: url.clone(), label: url_file_name(url).to_owned(), kind: Kind::Zip, checksum: Checksum::NextToFinalUrl, host: None };
            Ok(Resolved { plan, latest, warning: None })
        }
        Source::Apple => Ok(Resolved {
            plan: Plan {
                url: ITUNES_URL.to_owned(),
                label: ITUNES_NAME.to_owned(),
                kind: Kind::Installer,
                checksum: Checksum::None,
                host: Some("apple.com"),
            },
            latest: None,
            warning: Some(
                "Apple publishes no checksum for the iTunes installer: it is only checked to come from apple.com over HTTPS".to_owned(),
            ),
        }),
    }
}

// --- what to do ---

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Action {
    Install,
    Update,
    /// Installed, but the latest version is not known: fetched anyway.
    Download,
    UpToDate,
    /// The installed version is newer than the release: never downgraded.
    Newer,
    /// No build for this platform.
    Unavailable,
    Failed,
}

impl Action {
    fn text(self) -> &'static str {
        match self {
            Action::Install | Action::Download => "download",
            Action::Update => "update",
            Action::UpToDate => "up to date",
            Action::Newer => "newer than the release",
            Action::Unavailable => "not available",
            Action::Failed => "failed",
        }
    }

    fn todo(self) -> bool {
        matches!(self, Action::Install | Action::Update | Action::Download)
    }
}

fn decide(current: &Current, latest: Option<&str>, source: &Source) -> Action {
    if matches!(source, Source::Apple) {
        // there is no version to compare: the files are there or not
        return if matches!(current, Current::Found { .. }) { Action::UpToDate } else { Action::Install };
    }
    let have = match current {
        Current::Missing | Current::Elsewhere { .. } => return Action::Install,
        Current::Unknown(_) => None,
        Current::Found { version, .. } => Some(version.as_str()).filter(|v| source.same_scheme(v)),
    };
    let Some(want) = latest else { return Action::Download };
    let Some(have) = have else { return Action::Update };
    if source.nightly() {
        // the git build counts only
        let (Some(have_n), Some(want_n)) = (nightly_count(have), nightly_count(want)) else { return Action::Update };
        return match have_n.cmp(&want_n) {
            Ordering::Greater => Action::Newer,
            Ordering::Equal => Action::UpToDate,
            Ordering::Less => Action::Update,
        };
    }
    let (Some(have_n), Some(want_n)) = (numbers(have), numbers(want)) else { return Action::Update };
    match cmp_numbers(&have_n, &want_n, source.depth()) {
        Ordering::Greater => Action::Newer,
        Ordering::Equal => Action::UpToDate,
        Ordering::Less => Action::Update,
    }
}

/// One tool of the check.
struct ToolInfo {
    /// Index into [`NAMES`].
    id: usize,
    current: Current,
    /// CoreAudioToolbox's version, for qaac.
    toolbox: Option<String>,
    latest: Option<String>,
    action: Action,
    error: Option<String>,
    /// Index into [`Check::jobs`].
    job: usize,
}

impl ToolInfo {
    fn installed_text(&self) -> String {
        match &self.toolbox {
            Some(t) if matches!(self.current, Current::Found { .. }) => format!("{} (CoreAudioToolbox {t})", self.current.text()),
            _ => self.current.text(),
        }
    }
}

/// What one download gets: the tools (indexes into [`Check::tools`]) it fills.
struct Job {
    tools: Vec<usize>,
    /// `None`: no build for the platform.
    resolved: Option<Result<Resolved, String>>,
}

/// What is installed, what is the latest and what a download would do.
struct Check {
    dir: PathBuf,
    platform: Platform,
    tools: Vec<ToolInfo>,
    jobs: Vec<Job>,
}

/// The downloads for the platform: the tools (ids) each one fills and where it comes from.
/// `nightly`: the nightly build of ffmpeg instead of the stable one.
fn jobs_for(platform: Platform, nightly: bool) -> Vec<(Vec<usize>, Option<Source>)> {
    let mac = |tool: &str| macos_url(platform, tool, nightly).map(|url| Source::MacUrl { url, nightly });
    let mut jobs = if platform.os == Os::MacOs {
        vec![(vec![FFMPEG], mac("ffmpeg")), (vec![FFPROBE], mac("ffprobe"))]
    } else {
        vec![(vec![FFMPEG, FFPROBE], btbn_tag(platform).map(|tag| Source::Btbn { tag, nightly }))]
    };
    jobs.push((vec![SOX], sox_asset(platform).map(|asset| Source::Sox { asset })));
    jobs.push((vec![QAAC], platform.runs_qaac().then_some(Source::Qaac)));
    jobs.push((vec![QTFILES], platform.runs_qaac().then_some(Source::Apple)));
    for id in [DOVI, HDR10PLUS] {
        let name = NAMES[id];
        jobs.push((vec![id], quietvoid_target(platform).map(|target| Source::Quietvoid { name, target })));
    }
    jobs
}

fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut s = path.as_os_str().to_owned();
    s.push(suffix);
    PathBuf::from(s)
}

/// The folders [`clean_leftovers`] looks into: the tools folder itself (where pearl 0.2.0 put
/// everything), the folder of every tool and the QTfiles64 folder (`true`).
fn leftover_folders(root: &Path) -> Vec<(PathBuf, bool)> {
    let mut folders = vec![(root.to_path_buf(), false)];
    folders.extend(tools::TOOL_FOLDERS.iter().map(|f| (root.join(f), false)));
    folders.push((tool_dir(root, QTFILES).join(itunes::FOLDER), true));
    folders
}

/// Removes what earlier runs left behind: `.old` files of replaced programs and temp files of
/// interrupted downloads.
fn clean_leftovers(root: &Path) {
    let ours: Vec<String> = (0..NAMES.len()).filter_map(file_name).map(|f| format!("{f}.old")).collect();
    for (folder, in_qt) in leftover_folders(root) {
        for entry in std::fs::read_dir(&folder).into_iter().flatten().flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            let old = if in_qt { name.to_ascii_lowercase().ends_with(".dll.old") } else { ours.contains(&name) };
            let stale_temp = name.starts_with(TEMP_PREFIX)
                && !name.starts_with(&format!("{TEMP_PREFIX}{}-", std::process::id()))
                && entry.metadata().and_then(|m| m.modified()).is_ok_and(|t| t.elapsed().is_ok_and(|e| e > STALE_AFTER));
            if old || stale_temp {
                let _ = std::fs::remove_file(entry.path());
            }
        }
    }
}

/// The name of tool `id` as pearl 0.2.0 put it flat into the tools folder (the QTfiles64 folder
/// included).
fn flat_name(id: usize) -> String {
    file_name(id).unwrap_or_else(|| itunes::FOLDER.to_owned())
}

/// Moves the flat file `flat` to `dest` inside the folder that has the very same name (a 0.2.0
/// `tools/ffmpeg` binary becomes `tools/ffmpeg/ffmpeg`), by way of a temp name next to it.
fn move_into_same_name(flat: &Path, dest: &Path) -> io::Result<()> {
    let root = flat.parent().unwrap_or(Path::new("."));
    let name = flat.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let aside = root.join(format!("{TEMP_PREFIX}{}-migrate-{name}", std::process::id()));
    std::fs::rename(flat, &aside)?;
    let placed = std::fs::create_dir_all(flat).and_then(|()| std::fs::rename(&aside, dest));
    if placed.is_err() {
        let _ = std::fs::remove_dir(flat);
        let _ = std::fs::rename(&aside, flat);
    }
    placed
}

/// Moves the tools of pearl 0.2.0, which lie flat in the tools folder `root`, into the folder of
/// their tool; where the folder has the tool already, the flat copy is removed. Only the exact
/// names of the tools are touched. pearl 0.2.0 never downloaded dovi_tool and hdr10plus_tool, a
/// flat one is the user's own file: it is moved if it is in the way of the folder (or the
/// folder has no copy yet), but never removed. Returns what could not be done, as warnings.
fn migrate_flat(root: &Path) -> Vec<String> {
    let mut warnings = Vec::new();
    for id in 0..NAMES.len() {
        let name = flat_name(id);
        let flat = root.join(&name);
        let Ok(meta) = std::fs::symlink_metadata(&flat) else { continue };
        let folder = tool_dir(root, id);
        let dest = folder.join(&name);
        let result = if flat == folder {
            // `tools/sox` is the binary of 0.2.0 and the folder of 0.3.0 at the same time
            if meta.is_dir() { continue } else { move_into_same_name(&flat, &dest) }
        } else if std::fs::symlink_metadata(&dest).is_ok() {
            if id == DOVI || id == HDR10PLUS {
                // the user's own file, not a copy of pearl's
                continue;
            }
            if meta.is_dir() { std::fs::remove_dir_all(&flat) } else { std::fs::remove_file(&flat) }
        } else {
            std::fs::create_dir_all(&folder).and_then(|()| std::fs::rename(&flat, &dest))
        };
        if let Err(e) = result {
            warnings.push(format!("cannot move {} into {}: {e}", flat.display(), folder.display()));
        }
    }
    warnings
}

/// Looks at what is installed in the tools folder `dir` and asks for the latest versions (all at
/// the same time). `want`: which of [`NAMES`] to look at. `force`: everything that can be
/// downloaded is, up to date or not. `nightly`: the nightly build of ffmpeg is the wanted one.
fn check(platform: Platform, dir: &Path, force: bool, want: &[bool; NAMES.len()], nightly: bool) -> Check {
    clean_leftovers(dir);
    let plans: Vec<(Vec<usize>, Option<Source>)> = jobs_for(platform, nightly).into_iter().filter(|(ids, _)| want[ids[0]]).collect();
    let ids: Vec<usize> = (0..NAMES.len()).filter(|&i| want[i]).collect();
    let (currents, resolved) = std::thread::scope(|scope| {
        let probes: Vec<_> = ids.iter().map(|&id| scope.spawn(move || installed(dir, id))).collect();
        let lookups: Vec<_> = plans
            .iter()
            .map(|(_, source)| {
                let source = source.clone();
                scope.spawn(move || source.map(|s| (resolve(&net::agent(), &s), s)))
            })
            .collect();
        let currents: Vec<(Current, Option<String>)> = probes.into_iter().map(|h| h.join().expect("version probe")).collect();
        let resolved: Vec<_> = lookups.into_iter().map(|h| h.join().expect("release lookup")).collect();
        (currents, resolved)
    });
    let mut tools: Vec<ToolInfo> = ids
        .iter()
        .zip(currents)
        .map(|(&id, (current, toolbox))| ToolInfo { id, current, toolbox, latest: None, action: Action::Unavailable, error: None, job: 0 })
        .collect();
    let position = |id: usize| ids.iter().position(|&i| i == id).expect("a wanted tool");
    let mut jobs = Vec::new();
    for (j, ((job_ids, _), lookup)) in plans.into_iter().zip(resolved).enumerate() {
        let indexes: Vec<usize> = job_ids.iter().map(|&id| position(id)).collect();
        for &i in &indexes {
            tools[i].job = j;
        }
        let Some((result, source)) = lookup else {
            jobs.push(Job { tools: indexes, resolved: None });
            continue;
        };
        for &i in &indexes {
            match &result {
                Err(e) => {
                    tools[i].action = Action::Failed;
                    tools[i].error = Some(e.clone());
                }
                Ok(found) => {
                    tools[i].latest = found.latest.clone();
                    tools[i].action = decide(&tools[i].current, found.latest.as_deref(), &source);
                }
            }
        }
        // an archive that holds several tools is downloaded whole
        if indexes.iter().any(|&i| tools[i].action.todo()) {
            for &i in &indexes {
                if !tools[i].action.todo() && tools[i].action != Action::Failed {
                    tools[i].action = Action::Update;
                }
            }
        }
        if force && result.is_ok() {
            for &i in &indexes {
                tools[i].action = if matches!(tools[i].current, Current::Found { .. } | Current::Unknown(_)) {
                    Action::Update
                } else {
                    Action::Install
                };
            }
        }
        jobs.push(Job { tools: indexes, resolved: Some(result) });
    }
    Check { dir: dir.to_path_buf(), platform, tools, jobs }
}

impl Check {
    /// Whether the job can be run (it has a build and its release could be read).
    fn job_available(&self, job: usize) -> bool {
        matches!(self.jobs[job].resolved, Some(Ok(_)))
    }

    /// Whether some tool of the job is missing or out of date.
    fn job_todo(&self, job: usize) -> bool {
        self.jobs[job].tools.iter().any(|&i| self.tools[i].action.todo())
    }

    /// What the job shows on its progress line when it is over.
    fn job_title(&self, job: usize) -> String {
        let names: Vec<&str> = self.jobs[job].tools.iter().map(|&i| NAMES[self.tools[i].id]).collect();
        names.join(", ")
    }

    /// Downloads the job's tools into their folder of [`Check::dir`], showing the progress on
    /// `bar`. Blocks; the result is per tool of the job, in order.
    fn run_job(&self, job: usize, bar: &Bar) -> Vec<Result<(), String>> {
        let job = &self.jobs[job];
        match &job.resolved {
            Some(Ok(found)) => {
                let files: Vec<Option<String>> = job.tools.iter().map(|&i| file_name(self.tools[i].id)).collect();
                run_job(&tool_dir(&self.dir, self.tools[job.tools[0]].id), found, &files, bar)
            }
            Some(Err(e)) => job.tools.iter().map(|_| Err(e.clone())).collect(),
            None => job.tools.iter().map(|_| Err(format!("not available for {}", self.platform.describe()))).collect(),
        }
    }
}

// --- progress ---

/// The progress line of a job: a download step, then an unpack step.
struct Reporter<'a> {
    bar: &'a Bar,
}

impl Reporter<'_> {
    fn begin_download(&self) {
        self.bar.step("download", COLOR_DOWNLOAD);
        self.bar.indeterminate();
    }

    fn download(&self, done: u64, total: Option<u64>) {
        match total {
            Some(t) if t > 0 => self.bar.percent(done as f64 / t as f64 * 100.0),
            _ => self.bar.indeterminate(),
        }
    }

    fn begin_unpack(&self) {
        self.bar.step("unpack", COLOR_UNPACK);
    }

    /// `fraction` of the unpacking, 0 to 1.
    fn unpack(&self, fraction: f64) {
        self.bar.percent(fraction * 100.0);
    }
}

// --- downloading ---

/// A file that is removed when dropped (a no-op once it was renamed into place).
pub struct TempFile {
    pub path: PathBuf,
}

impl TempFile {
    pub fn new(dir: &Path, tag: &str, ext: &str) -> TempFile {
        TempFile { path: dir.join(format!("{TEMP_PREFIX}{}-{tag}.{ext}", std::process::id())) }
    }
}

impl Drop for TempFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

#[cfg(unix)]
fn make_executable(path: &Path) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755))
}

#[cfg(not(unix))]
fn make_executable(_path: &Path) -> io::Result<()> {
    Ok(())
}

/// Renames `part` over `dest`. On Windows a running or locked program can't be overwritten, but
/// it can be renamed: the old file is moved aside to `<dest>.old` (removed at the next check).
pub fn install_file(part: &Path, dest: &Path) -> Result<(), String> {
    make_executable(part).map_err(|e| format!("cannot set permissions of {}: {e}", part.display()))?;
    let Err(first) = std::fs::rename(part, dest) else { return Ok(()) };
    if !cfg!(windows) || !dest.exists() {
        return Err(format!("cannot replace {}: {first}", dest.display()));
    }
    let old = with_suffix(dest, ".old");
    let _ = std::fs::remove_file(&old);
    std::fs::rename(dest, &old).map_err(|e| format!("cannot replace {} (is it running?): {e}", dest.display()))?;
    if let Err(e) = std::fs::rename(part, dest) {
        let _ = std::fs::rename(&old, dest);
        return Err(format!("cannot replace {}: {e}", dest.display()));
    }
    Ok(())
}

struct Transfer {
    body: ureq::Body,
    total: Option<u64>,
    final_url: String,
}

fn start(agent: &ureq::Agent, plan: &Plan) -> Result<Transfer, String> {
    let response = get(agent, &plan.url)?;
    let final_url = response.get_uri().to_string();
    if let Some(domain) = plan.host
        && !url_on_domain(&final_url, domain)
    {
        return Err(format!("the download was redirected away from {domain} ({}), refusing it", net::excerpt(&final_url, 80)));
    }
    let total = response.body().content_length();
    Ok(Transfer { body: response.into_parts().1, total, final_url })
}

/// Reads the body in a thread so a stalled connection can be given up on.
fn spawn_reader(body: ureq::Body) -> mpsc::Receiver<io::Result<Vec<u8>>> {
    let (tx, rx) = mpsc::sync_channel(8);
    std::thread::spawn(move || {
        let mut reader = body.into_reader();
        loop {
            let mut buf = vec![0u8; CHUNK];
            match reader.read(&mut buf) {
                Ok(0) => return,
                Ok(n) => {
                    buf.truncate(n);
                    if tx.send(Ok(buf)).is_err() {
                        return;
                    }
                }
                Err(e) => {
                    let _ = tx.send(Err(e));
                    return;
                }
            }
        }
    });
    rx
}

/// Downloads the plan's file into `dest` and verifies its SHA-256 (when there is one).
fn fetch(agent: &ureq::Agent, plan: &Plan, dest: &Path, rep: &Reporter) -> Result<(), String> {
    let transfer = start(agent, plan)?;
    let expected = match &plan.checksum {
        Checksum::Known(hash) => Some(hash.clone()),
        Checksum::Url { url, name } => {
            let text = get_text(agent, url).map_err(|e| format!("cannot read the checksum: {e}"))?;
            Some(parse_sha256(&text, name).ok_or("no SHA-256 for the download in the checksum file")?)
        }
        Checksum::NextToFinalUrl => {
            let url = format!("{}.sha256", transfer.final_url);
            let text = get_text(agent, &url).map_err(|e| format!("cannot read the checksum: {e}"))?;
            Some(parse_sha256(&text, url_file_name(&transfer.final_url)).ok_or("the checksum file has no SHA-256")?)
        }
        Checksum::None => None,
    };
    let total = transfer.total;
    rep.download(0, total);
    let rx = spawn_reader(transfer.body);
    let mut out = BufWriter::with_capacity(1 << 20, File::create(dest).map_err(|e| format!("cannot write {}: {e}", dest.display()))?);
    let mut hasher = Sha256::new();
    let mut received = 0u64;
    let mut idle = std::time::Instant::now();
    loop {
        match rx.recv_timeout(Duration::from_millis(200)) {
            Ok(Ok(chunk)) => {
                hasher.update(&chunk);
                out.write_all(&chunk).map_err(|e| format!("cannot write {}: {e}", dest.display()))?;
                received += chunk.len() as u64;
                rep.download(received, total);
                idle = std::time::Instant::now();
            }
            Ok(Err(e)) => return Err(format!("download failed: {e}")),
            Err(RecvTimeoutError::Disconnected) => break,
            Err(RecvTimeoutError::Timeout) => {
                if idle.elapsed() >= IDLE_TIMEOUT {
                    return Err("download stalled (no data for 30 seconds)".to_owned());
                }
            }
        }
    }
    out.flush().map_err(|e| format!("cannot write {}: {e}", dest.display()))?;
    if let Some(total) = total
        && received != total
    {
        return Err(format!("download incomplete ({received} of {total} bytes)"));
    }
    if let Some(expected) = expected
        && hex(&hasher.finalize()) != expected
    {
        return Err("SHA-256 mismatch, the download is corrupt".to_owned());
    }
    Ok(())
}

/// A file to take out of an archive.
struct Target<'a> {
    dir: &'a Path,
    file: &'a str,
    rep: &'a Reporter<'a>,
    /// Position of the target among `count`: they share the unpack step.
    index: usize,
    count: usize,
}

impl Target<'_> {
    fn progress(&self, done: u64, size: u64) {
        let part = if size == 0 { 1.0 } else { (done as f64 / size as f64).clamp(0.0, 1.0) };
        self.rep.unpack((self.index as f64 + part) / self.count as f64);
    }
}

fn base_name(path: &str) -> &str {
    path.rsplit(['/', '\\']).next().unwrap_or(path)
}

/// Copies `size` bytes of `reader` to a temp name next to the destination, then renames it into place.
fn write_entry(reader: &mut dyn Read, size: u64, target: &Target) -> Result<(), String> {
    let dest = target.dir.join(target.file);
    let part = TempFile::new(target.dir, target.file, "part");
    let fail = |e: io::Error| format!("cannot write {}: {e}", part.path.display());
    let mut out = BufWriter::with_capacity(1 << 20, File::create(&part.path).map_err(fail)?);
    let mut buf = vec![0u8; CHUNK];
    let mut written = 0u64;
    target.progress(0, size);
    loop {
        let n = reader.read(&mut buf).map_err(|e| format!("cannot unpack {}: {e}", target.file))?;
        if n == 0 {
            break;
        }
        out.write_all(&buf[..n]).map_err(fail)?;
        written += n as u64;
        target.progress(written, size);
    }
    out.flush().map_err(fail)?;
    drop(out);
    install_file(&part.path, &dest)
}

fn not_found(target: &Target) -> String {
    format!("{} not found in the archive", target.file)
}

fn fail_all(targets: &[Target], message: &str) -> Vec<Result<(), String>> {
    targets.iter().map(|_| Err(message.to_owned())).collect()
}

fn unpack_tar(reader: impl Read, targets: &[Target]) -> Vec<Result<(), String>> {
    let mut results: Vec<Option<Result<(), String>>> = targets.iter().map(|_| None).collect();
    let mut archive = tar::Archive::new(reader);
    let entries = match archive.entries() {
        Ok(entries) => entries,
        Err(e) => return fail_all(targets, &format!("cannot read the archive: {e}")),
    };
    for entry in entries {
        if results.iter().all(Option::is_some) {
            break;
        }
        let mut entry = match entry {
            Ok(entry) => entry,
            Err(e) => {
                let message = format!("cannot read the archive: {e}");
                for r in results.iter_mut().filter(|r| r.is_none()) {
                    *r = Some(Err(message.clone()));
                }
                break;
            }
        };
        if !entry.header().entry_type().is_file() {
            continue;
        }
        let Ok(path) = entry.path() else { continue };
        let name = base_name(&path.to_string_lossy()).to_owned();
        let size = entry.size();
        if let Some(i) = targets.iter().enumerate().position(|(i, t)| results[i].is_none() && t.file == name) {
            results[i] = Some(write_entry(&mut entry, size, &targets[i]));
        }
    }
    results.into_iter().zip(targets).map(|(r, t)| r.unwrap_or_else(|| Err(not_found(t)))).collect()
}

fn unpack_zip(path: &Path, targets: &[Target]) -> Vec<Result<(), String>> {
    let open = || -> Result<zip::ZipArchive<BufReader<File>>, String> {
        let file = File::open(path).map_err(|e| e.to_string())?;
        zip::ZipArchive::new(BufReader::new(file)).map_err(|e| e.to_string())
    };
    let mut archive = match open() {
        Ok(a) => a,
        Err(e) => return fail_all(targets, &format!("cannot read the archive: {e}")),
    };
    let mut names: Vec<(usize, String)> = Vec::new();
    for i in 0..archive.len() {
        if let Ok(entry) = archive.by_index_raw(i)
            && entry.is_file()
            && let Ok(name) = entry.name()
        {
            names.push((i, base_name(&name).to_owned()));
        }
    }
    targets
        .iter()
        .map(|t| {
            let (index, _) = names.iter().find(|(_, n)| n == t.file).ok_or_else(|| not_found(t))?;
            let mut entry = archive.by_index(*index).map_err(|e| e.to_string())?;
            let size = entry.size();
            write_entry(&mut entry, size, t)
        })
        .collect()
}

fn unpack(kind: Kind, path: &Path, targets: &[Target]) -> Vec<Result<(), String>> {
    match kind {
        Kind::Zip => unpack_zip(path, targets),
        Kind::TarGz => match File::open(path) {
            Ok(file) => unpack_tar(flate2::read::GzDecoder::new(BufReader::new(file)), targets),
            Err(e) => fail_all(targets, &format!("cannot read the archive: {e}")),
        },
        Kind::TarXz => {
            let workers = std::thread::available_parallelism().map_or(2, |n| n.get().min(8)) as u32;
            let reader = File::open(path)
                .map_err(|e| e.to_string())
                .and_then(|file| lzma_rust2::XzReaderMt::new(file, false, workers).map_err(|e| e.to_string()));
            match reader {
                Ok(reader) => unpack_tar(reader, targets),
                Err(e) => fail_all(targets, &format!("cannot read the archive: {e}")),
            }
        }
        // the download is the program itself
        Kind::Raw => targets
            .iter()
            .map(|t| {
                t.progress(1, 1);
                install_file(path, &t.dir.join(t.file))
            })
            .collect(),
        Kind::Installer => unreachable!("the installer is unpacked by itunes.rs"),
    }
}

/// Downloads one file and takes the programs of `files` (`None`: the QTfiles64 folder) out of it.
fn run_job(dir: &Path, found: &Resolved, files: &[Option<String>], bar: &Bar) -> Vec<Result<(), String>> {
    let all = |e: String| -> Vec<Result<(), String>> { files.iter().map(|_| Err(e.clone())).collect() };
    let rep = Reporter { bar };
    if let Err(e) = std::fs::create_dir_all(dir) {
        return all(format!("cannot create {}: {e}", dir.display()));
    }
    let download = TempFile::new(dir, &found.plan.label, "download");
    // fail early if the folder is not writable
    if let Err(e) = File::create(&download.path) {
        return all(format!("cannot write to {}: {e}", dir.display()));
    }
    rep.begin_download();
    if let Err(e) = fetch(&net::agent(), &found.plan, &download.path, &rep) {
        return all(e);
    }
    rep.begin_unpack();
    if found.plan.kind == Kind::Installer {
        let result = itunes::extract_portable_set(&download.path, &dir.join(itunes::FOLDER), dir, &|f| rep.unpack(f)).map(|_| ());
        return files.iter().map(|_| result.clone()).collect();
    }
    let targets: Vec<Target> = files
        .iter()
        .flatten()
        .enumerate()
        .map(|(index, file)| Target { dir, file, rep: &rep, index, count: files.len() })
        .collect();
    unpack(found.plan.kind, &download.path, &targets)
}

// --- command line ---

/// Whether the tool of `check` at index `i` is in place after the run: up to date, newer or
/// downloaded (not failed, not unavailable). `failed`: the tools whose download failed.
fn tool_in_place(check: &Check, i: usize, failed: &[usize]) -> bool {
    match check.tools[i].action {
        Action::UpToDate | Action::Newer => true,
        action if action.todo() => !failed.contains(&i),
        _ => false,
    }
}

/// The folders of the tools that were asked for and are in place after the run (every tool of a
/// choice has to be: qaac needs its QTfiles64).
fn folders_in_place(check: &Check, failed: &[usize]) -> Vec<PathBuf> {
    let mut folders = Vec::new();
    for choice in CHOICES {
        let ids = ids_for(choice);
        let indexes: Vec<usize> = ids.iter().filter_map(|&id| check.tools.iter().position(|t| t.id == id)).collect();
        if indexes.len() == ids.len() && indexes.iter().all(|&i| tool_in_place(check, i, failed)) {
            folders.push(tool_dir(&check.dir, ids[0]));
        }
    }
    folders
}

/// `pearl tooldownloader`: downloads the missing and outdated tools (the whole selection with
/// `force`) into their folders of the tools folder with progress lines, adds the folders of the
/// tools that are in place to the PATH with `path`, and returns the exit code (0: all fine, 1:
/// something failed). `choices`: what was asked for (empty: everything). `build`: the ffmpeg
/// build, `stable` or `nightly`.
pub fn run_cli(choices: &[String], force: bool, path: bool, build: &str) -> i32 {
    let (code, folders) = run_tools(choices, force, build == "nightly");
    if !path || folders.is_empty() {
        return code;
    }
    match pathenv::add(&folders) {
        Ok(report) => {
            report.print();
            code
        }
        Err(e) => {
            ui::error(&format!("cannot add the folders to the PATH: {}", escape(&e)));
            1
        }
    }
}

/// Checks and downloads the tools; returns the exit code and the folders of the tools in place.
fn run_tools(choices: &[String], force: bool, nightly: bool) -> (i32, Vec<PathBuf>) {
    let platform = Platform::current();
    let Some(dir) = tools::tools_dir() else {
        ui::error("cannot find the folder of pearl");
        return (1, Vec::new());
    };
    let explicit = !choices.is_empty();
    let mut want = [false; NAMES.len()];
    for choice in CHOICES.iter().filter(|c| !explicit || choices.iter().any(|x| x == *c)) {
        for &id in ids_for(choice) {
            want[id] = true;
        }
    }
    if !explicit && !platform.runs_qaac() {
        want[QAAC] = false;
        want[QTFILES] = false;
        crate::rprintln!(
            "[bold cyan]qaac[/bold cyan] is a Windows program (x64 Windows or WSL): skipped on {}",
            platform.describe()
        );
    }
    if explicit && want[QAAC] && !platform.runs_qaac() {
        ui::error(&format!(
            "[bold yellow]qaac[/bold yellow] is a Windows program, it can only be downloaded on x64 Windows or in WSL, not on {}",
            platform.describe()
        ));
        return (1, Vec::new());
    }
    let names: Vec<String> = CHOICES
        .iter()
        .copied()
        .filter(|c| want[ids_for(c)[0]])
        .map(|c| if c == "ffmpeg" && nightly { "ffmpeg (nightly)".to_owned() } else { c.to_owned() })
        .collect();
    crate::rprintln!("Checking {} for {}...", names.join(", "), escape(&platform.describe()));
    crate::rprintln!("Tools folder: [bold cyan]{}[/bold cyan]", escape(&dir.display().to_string()));
    for warning in migrate_flat(&dir) {
        ui::warn(&escape(&warning));
    }
    let check = check(platform, &dir, force, &want, nightly);
    let installed: Vec<String> = check.tools.iter().map(ToolInfo::installed_text).collect();
    let width_name = check.tools.iter().map(|t| NAMES[t.id].len()).max().unwrap_or(0);
    let width_installed = installed.iter().map(|s| s.chars().count()).max().unwrap_or(0);
    let width_latest = check.tools.iter().map(|t| t.latest.as_deref().map_or(1, |l| l.chars().count())).max().unwrap_or(1);
    for (t, installed) in check.tools.iter().zip(&installed) {
        let color = match t.action {
            Action::UpToDate | Action::Newer => "green",
            Action::Failed => "red",
            Action::Unavailable => "color(245)",
            _ => "yellow",
        };
        crate::rprintln!(
            "  [bold cyan]{:<width_name$}[/bold cyan]  installed: {}  latest: {}  [{color}]{}[/{color}]",
            NAMES[t.id],
            escape(&format!("{installed:<width_installed$}")),
            escape(&format!("{:<width_latest$}", t.latest.as_deref().unwrap_or("-"))),
            t.action.text(),
        );
    }
    let mut failed = false;
    for t in &check.tools {
        match t.action {
            Action::Failed => {
                failed = true;
                ui::error(&format!("{}: {}", escape(NAMES[t.id]), escape(t.error.as_deref().unwrap_or("failed"))));
            }
            Action::Unavailable => {
                crate::rprintln!("note: no {} build for {}", escape(NAMES[t.id]), escape(&platform.describe()));
            }
            _ => {}
        }
    }
    let todo: Vec<usize> = (0..check.jobs.len()).filter(|&j| check.job_todo(j) && check.job_available(j)).collect();
    if todo.is_empty() {
        if !failed {
            crate::rprintln!("[green]Everything is up to date.[/green]");
        }
        return (i32::from(failed), folders_in_place(&check, &[]));
    }
    for &j in &todo {
        if let Some(Ok(found)) = &check.jobs[j].resolved
            && let Some(warning) = &found.warning
        {
            ui::warn(&escape(warning));
        }
    }
    if todo.iter().any(|&j| check.jobs[j].tools.iter().any(|&t| check.tools[t].id == QTFILES)) {
        crate::rprintln!(
            "note: downloading the iTunes installer from apple.com (about 200 MB) to extract QTfiles64, nothing is installed"
        );
    }
    let screen = Ui::new(todo.len());
    let bars: Vec<Bar> = todo
        .iter()
        .enumerate()
        .map(|(n, &j)| {
            let label = match &check.jobs[j].resolved {
                Some(Ok(found)) => found.plan.label.clone(),
                _ => String::new(),
            };
            let tool = folder_name(check.tools[check.jobs[j].tools[0]].id);
            screen.add_bar(n, tool, "download", COLOR_DOWNLOAD, &label)
        })
        .collect();
    let results: Vec<(usize, Vec<Result<(), String>>)> = std::thread::scope(|scope| {
        let (check, screen) = (&check, &screen);
        let handles: Vec<_> = todo
            .iter()
            .zip(bars)
            .map(|(&j, mut bar)| {
                (
                    j,
                    scope.spawn(move || {
                        let results = check.run_job(j, &bar);
                        let error = results.iter().find_map(|r| r.as_ref().err());
                        match error {
                            None => {
                                bar.rename(&check.job_title(j));
                                screen.finish(bar, End::Done);
                            }
                            Some(e) => {
                                bar.rename(&check.job_title(j));
                                screen.finish(bar, End::Failed(e));
                            }
                        }
                        results
                    }),
                )
            })
            .collect();
        handles.into_iter().map(|(j, h)| (j, h.join().expect("download thread"))).collect()
    });
    screen.flush();
    let mut failed_tools: Vec<usize> = Vec::new();
    for (j, outcome) in results {
        for (&i, result) in check.jobs[j].tools.iter().zip(outcome) {
            if let Err(e) = result {
                failed = true;
                failed_tools.push(i);
                ui::error(&format!("failed to get {}: {}", escape(NAMES[check.tools[i].id]), escape(&e)));
            }
        }
    }
    if !failed {
        crate::rprintln!("[green]Done.[/green]");
    }
    (i32::from(failed), folders_in_place(&check, &failed_tools))
}

#[cfg(test)]
mod tests {
    use super::*;

    const LINUX: Platform = Platform { os: Os::Linux, arch: Arch::X86_64, wsl: false };
    const WSL: Platform = Platform { os: Os::Linux, arch: Arch::X86_64, wsl: true };
    const WINDOWS: Platform = Platform { os: Os::Windows, arch: Arch::X86_64, wsl: false };
    const MAC_ARM: Platform = Platform { os: Os::MacOs, arch: Arch::Aarch64, wsl: false };
    const MAC_INTEL: Platform = Platform { os: Os::MacOs, arch: Arch::X86_64, wsl: false };

    fn asset(name: &str, digest: Option<&str>) -> Asset {
        Asset { name: name.to_owned(), url: format!("https://example.com/{name}"), digest: digest.map(str::to_owned) }
    }

    const HASH_A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const HASH_B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

    #[test]
    fn btbn_names() {
        assert_eq!(btbn_version("ffmpeg-n9.0-latest-linux64-gpl-9.0.tar.xz", "linux64"), Some(vec![9, 0]));
        assert_eq!(btbn_version("ffmpeg-n9.0-latest-win64-gpl-9.0.zip", "win64"), Some(vec![9, 0]));
        for bad in [
            "ffmpeg-master-latest-linux64-gpl.tar.xz",
            "ffmpeg-n9.0-latest-linux64-lgpl-9.0.tar.xz",
            "ffmpeg-n9.0-latest-linux64-gpl-shared-9.0.tar.xz",
            "ffmpeg-n9.0-latest-linuxarm64-gpl-9.0.tar.xz",
            "ffmpeg-n9.0-latest-win64-gpl-9.0.tar.xz.sha256",
            "checksums.sha256",
        ] {
            assert_eq!(btbn_version(bad, "linux64"), None, "{bad}");
        }
        let names = [
            "ffmpeg-master-latest-linux64-gpl.tar.xz",
            "ffmpeg-n7.1-latest-linux64-gpl-7.1.tar.xz",
            "ffmpeg-n9.0-latest-linux64-gpl-9.0.tar.xz",
            "ffmpeg-n10.0-latest-linux64-gpl-10.0.tar.xz",
            "ffmpeg-n9.0-latest-win64-gpl-9.0.zip",
        ];
        assert_eq!(pick_btbn(&names, "linux64"), Some("ffmpeg-n10.0-latest-linux64-gpl-10.0.tar.xz"));
        assert_eq!(pick_btbn(&names, "win64"), Some("ffmpeg-n9.0-latest-win64-gpl-9.0.zip"));
        assert_eq!(pick_btbn(&names, "linuxarm64"), None);
    }

    #[test]
    fn sources_per_platform() {
        assert_eq!(btbn_tag(LINUX), Some("linux64"));
        assert_eq!(btbn_tag(WINDOWS), Some("win64"));
        assert_eq!(btbn_tag(MAC_ARM), None);
        assert_eq!(sox_asset(LINUX), Some("sox-linux-x86_64-full"));
        assert_eq!(sox_asset(WINDOWS), Some("sox-windows-x86_64-full.exe"));
        assert_eq!(sox_asset(MAC_ARM), Some("sox-macos-universal-full"));
        assert_eq!(sox_asset(MAC_INTEL), Some("sox-macos-universal-full"));
        assert_eq!(sox_asset(Platform { os: Os::Linux, arch: Arch::Aarch64, wsl: false }), None);
        assert_eq!(
            macos_url(MAC_ARM, "ffprobe", false).as_deref(),
            Some("https://ffmpeg.martin-riedl.de/redirect/latest/macos/arm64/release/ffprobe.zip")
        );
        assert_eq!(
            macos_url(MAC_INTEL, "ffmpeg", false).as_deref(),
            Some("https://ffmpeg.martin-riedl.de/redirect/latest/macos/amd64/release/ffmpeg.zip")
        );
        assert_eq!(
            macos_url(MAC_ARM, "ffmpeg", true).as_deref(),
            Some("https://ffmpeg.martin-riedl.de/redirect/latest/macos/arm64/snapshot/ffmpeg.zip")
        );
        // ffmpeg and ffprobe share one archive except on macOS
        let ids = |p| jobs_for(p, false).iter().map(|j| j.0.clone()).collect::<Vec<_>>();
        assert_eq!(ids(LINUX), vec![vec![0, 1], vec![2], vec![3], vec![4], vec![5], vec![6]]);
        assert_eq!(ids(MAC_ARM), vec![vec![0], vec![1], vec![2], vec![3], vec![4], vec![5], vec![6]]);
        // qaac is a Windows x64 program: Windows and WSL only
        let qaac = |p| jobs_for(p, false).iter().filter(|j| j.0 == [QAAC] || j.0 == [QTFILES]).all(|j| j.1.is_some());
        assert!(qaac(WINDOWS) && qaac(WSL));
        assert!(!qaac(LINUX) && !qaac(MAC_ARM) && !qaac(MAC_INTEL));
        assert!(!Platform { os: Os::Windows, arch: Arch::Aarch64, wsl: false }.runs_qaac());
        assert_eq!(file_name(QAAC).as_deref(), Some("qaac64.exe"));
        assert_eq!(file_name(QTFILES), None);
    }

    #[test]
    fn choices_are_tools() {
        assert_eq!(ids_for("ffmpeg"), [FFMPEG, FFPROBE]);
        assert_eq!(ids_for("sox"), [SOX]);
        assert_eq!(ids_for("qaac"), [QAAC, QTFILES]);
    }

    #[test]
    fn release_json() {
        let json = format!(
            r#"{{"tag_name":"14.9.0.1","assets":[
                {{"name":"sox-linux-x86_64-full","browser_download_url":"https://x/sox-linux-x86_64-full","digest":"sha256:{HASH_A}"}},
                {{"name":"sox-macos-universal-full","browser_download_url":"https://x/sox-macos-universal-full"}},
                {{"name":"SHA256SUMS","browser_download_url":"https://x/SHA256SUMS"}}]}}"#
        );
        let release = parse_release(&json, "r").unwrap();
        assert_eq!(release.tag, "14.9.0.1");
        assert_eq!(release.assets.len(), 3);
        assert_eq!(release.assets[0].digest.as_deref(), Some(format!("sha256:{HASH_A}").as_str()));
        assert_eq!(clean_version(&release.tag).as_deref(), Some("14.9.0.1"));
        // the list of the release wins over the digest GitHub computed
        let plan = plan_for_asset(&release.assets, &release.assets[0], Some("SHA256SUMS"), false).unwrap();
        assert_eq!(plan.kind, Kind::Raw);
        assert_eq!(plan.checksum, Checksum::Url { url: "https://x/SHA256SUMS".into(), name: "sox-linux-x86_64-full".into() });
        // without a list: the digest; with neither: an error (or none, when optional)
        let plan = plan_for_asset(&release.assets, &release.assets[0], None, false).unwrap();
        assert_eq!(plan.checksum, Checksum::Known(HASH_A.into()));
        assert!(plan_for_asset(&release.assets, &release.assets[1], None, false).is_err());
        assert_eq!(plan_for_asset(&release.assets, &release.assets[1], None, true).unwrap().checksum, Checksum::None);
        assert!(parse_release("{}", "r").is_err());
        assert!(parse_release("nonsense", "r").is_err());
    }

    #[test]
    fn qaac_release() {
        let json = format!(
            r#"{{"tag_name":"v3.07","assets":[
                {{"name":"qaac_3.07.zip","browser_download_url":"https://x/qaac_3.07.zip","digest":"sha256:{HASH_B}"}}]}}"#
        );
        let release = parse_release(&json, "r").unwrap();
        let names: Vec<&str> = release.assets.iter().map(|a| a.name.as_str()).collect();
        assert_eq!(pick_qaac(&names), Some("qaac_3.07.zip"));
        assert_eq!(pick_qaac(&["qaac_3.07.zip.sha256", "qaac.zip", "refalac_1.0.zip"]), None);
        assert_eq!(clean_version(&release.tag).as_deref(), Some("3.07"));
        let plan = plan_for_asset(&release.assets, &release.assets[0], None, true).unwrap();
        assert_eq!((plan.kind, plan.checksum), (Kind::Zip, Checksum::Known(HASH_B.into())));
    }

    #[test]
    fn archive_kinds_and_side_checksums() {
        assert_eq!(Kind::of("ffmpeg-n9.0-latest-linux64-gpl-9.0.tar.xz"), Kind::TarXz);
        assert_eq!(Kind::of("ffmpeg-n9.0-latest-win64-gpl-9.0.zip"), Kind::Zip);
        assert_eq!(Kind::of("sox-windows-x86_64-full.exe"), Kind::Raw);
        let archive = asset("a.zip", Some(&format!("sha256:{HASH_A}")));
        let side = asset("a.zip.sha256", None);
        let plan = plan_for_asset(&[archive.clone(), side], &archive, None, false).unwrap();
        assert_eq!(plan.checksum, Checksum::Url { url: "https://example.com/a.zip.sha256".into(), name: "a.zip".into() });
    }

    #[test]
    fn sha256sums_format() {
        let text = format!("{HASH_A}  sox-linux-x86_64-full\n{HASH_B} *sox-windows-x86_64-full.exe\n\nnot a hash  file\n");
        assert_eq!(parse_sha256(&text, "sox-linux-x86_64-full").as_deref(), Some(HASH_A));
        assert_eq!(parse_sha256(&text, "sox-windows-x86_64-full.exe").as_deref(), Some(HASH_B));
        assert_eq!(parse_sha256(&text, "sox-macos-universal-full"), None);
        // a bare hash (a .sha256 file)
        assert_eq!(parse_sha256(&format!("{}\n", HASH_A.to_uppercase()), "anything").as_deref(), Some(HASH_A));
        assert_eq!(url_file_name("https://h/x/1789931890_9.0.2/ffmpeg.zip?a=b"), "ffmpeg.zip");
        assert!(is_sha256(HASH_A) && !is_sha256("abc"));
    }

    #[test]
    fn version_parsing() {
        assert_eq!(parse_ffmpeg_version("ffmpeg version n9.0.2-982-g836df4e858-20260101 Copyright (c)\nbuilt"), Some("n9.0.2-982-g836df4e858-20260101".into()));
        assert_eq!(parse_ffmpeg_version("ffprobe version 9.0.2-https://www.martin-riedl.de Copyright"), Some("9.0.2-https://www.martin-riedl.de".into()));
        assert_eq!(parse_ffmpeg_version("ffmpeg version 7.1-static https://johnvansickle.com/ffmpeg/"), Some("7.1".into()));
        assert_eq!(parse_ffmpeg_version(""), None);
        assert_eq!(parse_sox_version("sox:      SoX v14.4.2\n"), Some("14.4.2".into()));
        assert_eq!(parse_sox_version("sox_ng:   SoX_ng v14.9.0.1\n"), Some("14.9.0.1".into()));
        assert_eq!(parse_sox_version("something else"), None);
    }

    #[test]
    fn qaac_check_output() {
        assert_eq!(
            parse_qaac_check("qaac 3.07, CoreAudioToolbox 7.10.9.0\n"),
            Some(("3.07".into(), Some("7.10.9.0".into())))
        );
        assert_eq!(parse_qaac_check("\r\nqaac 3.07, CoreAudioToolbox 7.10.9.0\r\n"), Some(("3.07".into(), Some("7.10.9.0".into()))));
        // no CoreAudioToolbox next to qaac
        assert_eq!(parse_qaac_check("qaac 3.07\n"), Some(("3.07".into(), None)));
        assert_eq!(parse_qaac_check("qaac 3.07, CoreAudioToolbox unavailable\n"), Some(("3.07".into(), None)));
        assert_eq!(parse_qaac_check("usage: qaac"), None);
        assert_eq!(parse_qaac_check(""), None);
    }

    #[test]
    fn version_comparison() {
        assert_eq!(numbers("n9.0.2-982-gabc"), Some(vec![9, 0, 2]));
        assert_eq!(numbers("v14.9.0.1"), Some(vec![14, 9, 0, 1]));
        assert_eq!(numbers("9.0.2-https://www.martin-riedl.de"), Some(vec![9, 0, 2]));
        assert_eq!(numbers("9"), None);
        assert_eq!(numbers("N-123-gabc"), None);
        // numbers, not text
        assert_eq!(cmp_numbers(&[0, 9], &[0, 10], usize::MAX), Ordering::Less);
        // a missing number is 0; only `depth` numbers count
        assert_eq!(cmp_numbers(&[14, 9], &[14, 9, 0, 0], usize::MAX), Ordering::Equal);
        assert_eq!(cmp_numbers(&[14, 9], &[14, 9, 0, 1], usize::MAX), Ordering::Less);
        assert_eq!(cmp_numbers(&[9, 0, 2], &[9, 0], 2), Ordering::Equal);
        // qaac: 3.09 < 3.10
        let (a, b) = (numbers("3.09").unwrap(), numbers("v3.10").unwrap());
        assert_eq!(cmp_numbers(&a, &b, usize::MAX), Ordering::Less);
    }

    #[test]
    fn what_to_do() {
        let btbn = Source::Btbn { tag: "linux64", nightly: false };
        let sox = Source::Sox { asset: "sox-linux-x86_64-full" };
        let found = |v: &str| Current::Found { path: PathBuf::from("x"), version: v.to_owned() };
        // BtbN: 9.0.x builds are 9.0
        assert_eq!(decide(&found("n9.0.2-982-gabc-2026"), Some("9.0"), &btbn), Action::UpToDate);
        assert_eq!(decide(&found("n7.1-3-gabc-2026"), Some("9.0"), &btbn), Action::Update);
        assert_eq!(decide(&found("n10.0-3-gabc-2026"), Some("9.0"), &btbn), Action::Newer);
        // a distro build is replaced, whatever its number
        assert_eq!(decide(&found("9.0.2"), Some("9.0"), &btbn), Action::Update);
        assert_eq!(decide(&found("7.1.1-1ubuntu1"), Some("9.0"), &btbn), Action::Update);
        // sox: all numbers
        assert_eq!(decide(&found("14.9.0.1"), Some("14.9.0.1"), &sox), Action::UpToDate);
        assert_eq!(decide(&found("14.9.0"), Some("14.9.0.1"), &sox), Action::Update);
        assert_eq!(decide(&found("14.4.2"), Some("14.9.0.1"), &sox), Action::Update);
        // a minimal build of the same version is replaced by the full one
        assert_eq!(decide(&found("14.9.0.1 (minimal)"), Some("14.9.0.1"), &sox), Action::Update);
        // qaac
        assert_eq!(decide(&found("3.07"), Some("3.07"), &Source::Qaac), Action::UpToDate);
        assert_eq!(decide(&found("3.06"), Some("3.07"), &Source::Qaac), Action::Update);
        assert_eq!(decide(&found("3.09"), Some("3.10"), &Source::Qaac), Action::Update);
        assert_eq!(decide(&found("3.10"), Some("3.09"), &Source::Qaac), Action::Newer);
        // Apple's files: there or not
        assert_eq!(decide(&found("present"), None, &Source::Apple), Action::UpToDate);
        assert_eq!(decide(&Current::Missing, None, &Source::Apple), Action::Install);
        // macOS
        let mac = Source::MacUrl { url: "u".into(), nightly: false };
        assert_eq!(decide(&found("9.0.2-https://www.martin-riedl.de"), Some("9.0.2"), &mac), Action::UpToDate);
        assert_eq!(decide(&found("9.0.1-https://www.martin-riedl.de"), Some("9.0.2"), &mac), Action::Update);
        assert_eq!(decide(&found("9.0.2"), Some("9.0.2"), &mac), Action::Update);
        // missing, only elsewhere (PATH): not installed by pearl
        assert_eq!(decide(&Current::Missing, Some("1.0"), &sox), Action::Install);
        let elsewhere = Current::Elsewhere { path: PathBuf::from("/usr/bin/sox"), version: Some("14.4.2".into()) };
        assert_eq!(decide(&elsewhere, Some("14.4.2"), &sox), Action::Install);
        assert_eq!(elsewhere.text(), "not installed (elsewhere: 14.4.2)");
        // unreadable, or latest unknown
        assert_eq!(decide(&Current::Unknown(PathBuf::from("x")), Some("1.0"), &sox), Action::Update);
        assert_eq!(decide(&found("14.9.0.1"), None, &sox), Action::Download);
        assert!(Action::Install.todo() && Action::Update.todo() && !Action::UpToDate.todo() && !Action::Newer.todo());
        assert_eq!(Action::Install.text(), "download");
        assert_eq!(Action::Update.text(), "update");
    }

    #[test]
    fn macos_latest_version_from_the_redirect() {
        let loc = "/redirect/latest/macos/arm64/release/ffmpeg.zip";
        assert_eq!(redirect_version(307, Some(loc)), None);
        let loc = "https://ffmpeg.martin-riedl.de/download/macos/arm64/1789931890_9.0.2/ffmpeg.zip";
        assert_eq!(redirect_version(307, Some(loc)).as_deref(), Some("9.0.2"));
        assert_eq!(redirect_version(200, Some(loc)), None);
        assert_eq!(redirect_version(307, None), None);
    }

    #[test]
    fn apple_host_check() {
        let ok = "https://secure-appldnld.apple.com/itunes12/142-28289/iTunes64Setup.exe";
        assert!(url_on_domain(ok, "apple.com"));
        assert!(url_on_domain("https://apple.com/x", "apple.com"));
        assert!(url_on_domain("https://WWW.Apple.com:443/x", "apple.com"));
        for bad in [
            "http://secure-appldnld.apple.com/x",
            "https://evilapple.com/x",
            "https://apple.com.evil.com/x",
            "https://apple.com@evil.com/x",
            "https://evil.com/apple.com/x",
            "https://evil.com?x=.apple.com",
            "https://evil.com:8x/",
            "ftp://apple.com/x",
        ] {
            assert!(!url_on_domain(bad, "apple.com"), "{bad}");
        }
    }

    #[test]
    fn platform_text() {
        assert_eq!(WSL.describe(), "Linux (WSL) x86_64");
        assert_eq!(LINUX.describe(), "Linux x86_64");
    }

    #[cfg(unix)]
    fn script(path: &Path, output: &str) {
        use std::os::unix::fs::PermissionsExt;
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, format!("#!/bin/sh\necho '{output}'\n")).unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    fn temp_root(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("pearl-tools-test-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[cfg(unix)]
    #[test]
    fn installed_reads_the_version_of_the_tool_folders_only() {
        let root = temp_root("installed");
        let sox = root.join("sox/sox");
        script(&sox, "sox:      SoX v14.9.0.1");
        assert_eq!(installed(&root, SOX).0, Current::Found { path: sox.clone(), version: "14.9.0.1".into() });
        // qaac64.exe is read with --check
        let qaac = root.join("qaac/qaac64.exe");
        script(&qaac, "qaac 3.07, CoreAudioToolbox 7.10.9.0");
        let (current, toolbox) = installed(&root, QAAC);
        assert_eq!(current, Current::Found { path: qaac.clone(), version: "3.07".into() });
        assert_eq!(toolbox.as_deref(), Some("7.10.9.0"));
        // the QTfiles64 folder lies next to qaac64.exe
        assert_eq!(installed(&root, QTFILES).0, Current::Missing);
        std::fs::create_dir_all(root.join("qaac/QTfiles64")).unwrap();
        std::fs::write(root.join("qaac/QTfiles64/CoreAudioToolbox.dll"), "x").unwrap();
        assert!(matches!(installed(&root, QTFILES).0, Current::Found { .. }));
        // ffmpeg and ffprobe share a folder
        script(&root.join("ffmpeg/ffprobe"), "ffprobe version N-130314-g0fdbea2f63-20261219 Copyright");
        assert_eq!(
            installed(&root, FFPROBE).0,
            Current::Found { path: root.join("ffmpeg/ffprobe"), version: "N-130314-g0fdbea2f63-20261219".into() }
        );
        // not there: never `Found`, whatever the PATH holds
        std::fs::remove_file(&sox).unwrap();
        assert!(!matches!(installed(&root, SOX).0, Current::Found { .. } | Current::Unknown(_)));
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn every_tool_has_a_folder() {
        assert_eq!(
            [FFMPEG, FFPROBE, SOX, QAAC, QTFILES, DOVI, HDR10PLUS].map(folder_name),
            ["ffmpeg", "ffmpeg", "sox", "qaac", "qaac", "dovi_tool", "hdr10plus_tool"]
        );
        for id in 0..NAMES.len() {
            assert!(tools::TOOL_FOLDERS.contains(&folder_name(id)));
        }
        let root = Path::new("/t/tools");
        assert_eq!(tool_dir(root, QTFILES).join(itunes::FOLDER), Path::new("/t/tools/qaac/QTfiles64"));
        assert_eq!(tool_dir(root, FFPROBE).join(file_name(FFPROBE).unwrap()), Path::new("/t/tools/ffmpeg").join(exe_name("ffprobe")));
    }

    #[cfg(unix)]
    #[test]
    fn flat_tools_of_0_2_0_move_into_their_folders() {
        let root = temp_root("migrate");
        // the 0.2.0 layout: the binaries named like the folders, QTfiles64 and qaac next to them
        for name in ["ffmpeg", "ffprobe", "sox", "qaac64.exe"] {
            script(&root.join(name), name);
        }
        std::fs::create_dir_all(root.join("QTfiles64")).unwrap();
        std::fs::write(root.join("QTfiles64/CoreAudioToolbox.dll"), "x").unwrap();
        // something else stays where it is
        std::fs::write(root.join("config.txt"), "keep").unwrap();
        script(&root.join("ffmpeg-old"), "keep");
        assert!(migrate_flat(&root).is_empty());
        for file in ["ffmpeg/ffmpeg", "ffmpeg/ffprobe", "sox/sox", "qaac/qaac64.exe", "qaac/QTfiles64/CoreAudioToolbox.dll"] {
            assert!(root.join(file).exists(), "{file}");
        }
        assert!(!root.join("ffprobe").exists() && !root.join("qaac64.exe").exists() && !root.join("QTfiles64").exists());
        assert!(root.join("ffmpeg").is_dir() && root.join("sox").is_dir());
        assert_eq!(std::fs::read_to_string(root.join("config.txt")).unwrap(), "keep");
        assert!(root.join("ffmpeg-old").is_file());
        // nothing left of the temp names
        let temps = std::fs::read_dir(&root).unwrap().flatten().filter(|e| e.file_name().to_string_lossy().starts_with(TEMP_PREFIX)).count();
        assert_eq!(temps, 0);
        // a second run changes nothing
        assert!(migrate_flat(&root).is_empty());
        assert!(root.join("sox/sox").is_file());
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_flat_copy_is_removed_when_the_folder_has_the_tool() {
        let root = temp_root("migrate-dup");
        script(&root.join("ffprobe"), "flat");
        script(&root.join("ffmpeg/ffprobe"), "new");
        std::fs::create_dir_all(root.join("qaac/QTfiles64")).unwrap();
        std::fs::write(root.join("qaac/QTfiles64/CoreAudioToolbox.dll"), "new").unwrap();
        std::fs::create_dir_all(root.join("QTfiles64")).unwrap();
        std::fs::write(root.join("QTfiles64/CoreAudioToolbox.dll"), "flat").unwrap();
        assert!(migrate_flat(&root).is_empty());
        assert!(!root.join("ffprobe").exists() && !root.join("QTfiles64").exists());
        assert!(std::fs::read_to_string(root.join("ffmpeg/ffprobe")).unwrap().contains("new"));
        assert_eq!(std::fs::read_to_string(root.join("qaac/QTfiles64/CoreAudioToolbox.dll")).unwrap(), "new");
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_failed_move_is_a_warning() {
        let root = temp_root("migrate-fail");
        script(&root.join("qaac64.exe"), "flat");
        // a file where the folder of qaac should be: the move fails, the flat file stays
        std::fs::write(root.join("qaac"), "not a folder").unwrap();
        let warnings = migrate_flat(&root);
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        assert!(root.join("qaac64.exe").is_file());
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn leftovers_are_cleaned_in_the_folders() {
        let root = temp_root("leftovers");
        let old = [
            "sox.old",
            "sox/sox.old",
            "ffmpeg/ffprobe.old",
            "qaac/qaac64.exe.old",
            "qaac/QTfiles64/ASL.dll.old",
        ];
        for file in old.iter().chain(&["sox/keep.old", "qaac/QTfiles64/ASL.dll", "notes.old"]) {
            std::fs::create_dir_all(root.join(file).parent().unwrap()).unwrap();
            std::fs::write(root.join(file), "x").unwrap();
        }
        clean_leftovers(&root);
        for file in old {
            assert!(!root.join(file).exists(), "{file}");
        }
        for file in ["sox/keep.old", "qaac/QTfiles64/ASL.dll", "notes.old"] {
            assert!(root.join(file).exists(), "{file}");
        }
        std::fs::remove_dir_all(&root).unwrap();
    }

    const NIGHTLY_NAMES: [&str; 14] = [
        "checksums.sha256",
        "ffmpeg-N-130314-g0fdbea2f63-linux64-gpl-shared.tar.xz",
        "ffmpeg-N-130314-g0fdbea2f63-linux64-gpl.tar.xz",
        "ffmpeg-N-130314-g0fdbea2f63-linux64-lgpl.tar.xz",
        "ffmpeg-N-130314-g0fdbea2f63-linuxarm64-gpl.tar.xz",
        "ffmpeg-N-130314-g0fdbea2f63-win64-gpl.zip",
        "ffmpeg-N-130314-g0fdbea2f63-win64-gpl-shared.zip",
        "ffmpeg-N-130314-g0fdbea2f63-win64-lgpl.zip",
        "ffmpeg-n9.1-55-g7b14643730-linux64-gpl-9.1.tar.xz",
        "ffmpeg-n9.1-55-g7b14643730-win64-gpl-9.1.zip",
        "ffmpeg-master-latest-linux64-gpl.tar.xz",
        "ffmpeg-master-latest-win64-gpl.zip",
        "ffmpeg-N-130314-g0fdbea2f63-linux64-gpl.tar.xz.sha256",
        "ffmpeg-N-9-g1-linux64-gpl.tar.xz",
    ];

    #[test]
    fn nightly_asset_picking() {
        assert_eq!(
            pick_btbn_nightly(&NIGHTLY_NAMES, "linux64"),
            Some(("ffmpeg-N-130314-g0fdbea2f63-linux64-gpl.tar.xz", "N-130314-g0fdbea2f63".to_owned()))
        );
        assert_eq!(
            pick_btbn_nightly(&NIGHTLY_NAMES, "win64"),
            Some(("ffmpeg-N-130314-g0fdbea2f63-win64-gpl.zip", "N-130314-g0fdbea2f63".to_owned()))
        );
        assert_eq!(pick_btbn_nightly(&NIGHTLY_NAMES, "macos64"), None);
        for bad in [
            "ffmpeg-N-130314-g0fdbea2f63-linux64-gpl-shared.tar.xz",
            "ffmpeg-N-130314-g0fdbea2f63-linux64-lgpl.tar.xz",
            "ffmpeg-N-130314-g0fdbea2f63-linux64-gpl.tar.xz.sha256",
            "ffmpeg-N-130314-linux64-gpl.tar.xz",
            "ffmpeg-N-x-g0fdbea2f63-linux64-gpl.tar.xz",
            "ffmpeg-N-130314-gxyz-linux64-gpl.tar.xz",
            "ffmpeg-N-130314-g0fdbea2f63-extra-linux64-gpl.tar.xz",
            "ffmpeg-n9.1-55-g7b14643730-linux64-gpl-9.1.tar.xz",
            "ffmpeg-master-latest-linux64-gpl.tar.xz",
        ] {
            assert_eq!(btbn_nightly(bad, "linux64"), None, "{bad}");
        }
        // the highest count wins
        let names = ["ffmpeg-N-99-gabc-linux64-gpl.tar.xz", "ffmpeg-N-1000-gdef-linux64-gpl.tar.xz"];
        assert_eq!(pick_btbn_nightly(&names, "linux64").map(|p| p.1), Some("N-1000-gdef".to_owned()));
        // the stable picker never takes a nightly name
        assert_eq!(pick_btbn(&NIGHTLY_NAMES, "linux64"), None);
    }

    fn release_with(tag: &str, names: &[&str]) -> Release {
        Release { tag: tag.to_owned(), assets: names.iter().map(|n| asset(n, None)).collect() }
    }

    #[test]
    fn the_nightly_release_is_the_first_one_with_a_nightly_build() {
        // the release tagged `latest` comes first and has no nightly names
        let latest = release_with("latest", &["ffmpeg-master-latest-linux64-gpl.tar.xz", "ffmpeg-n9.1-latest-linux64-gpl-9.1.tar.xz"]);
        let dated = release_with("autobuild-2026-12-19-13-21", &NIGHTLY_NAMES);
        let older = release_with("autobuild-2026-12-18-12-47", &["ffmpeg-N-130238-gbd505dec27-linux64-gpl.tar.xz"]);
        let (release, name, version) = pick_nightly_release(vec![latest, dated, older], "linux64").unwrap();
        assert_eq!(release.tag, "autobuild-2026-12-19-13-21");
        assert_eq!((name.as_str(), version.as_str()), ("ffmpeg-N-130314-g0fdbea2f63-linux64-gpl.tar.xz", "N-130314-g0fdbea2f63"));
        assert!(pick_nightly_release(vec![release_with("latest", &["a.zip"])], "linux64").is_none());
        let list = r#"[{"tag_name":"latest","assets":[]},{"tag_name":"autobuild-1","assets":[{"name":"a","browser_download_url":"https://x/a"}]},{"nonsense":1}]"#;
        let releases = parse_releases(list, "r").unwrap();
        assert_eq!(releases.iter().map(|r| r.tag.as_str()).collect::<Vec<_>>(), ["latest", "autobuild-1"]);
        assert!(parse_releases("{}", "r").is_err());
    }

    #[test]
    fn nightly_versions() {
        assert_eq!(nightly_count("N-128227-g4811625b5f-20261031"), Some(128227));
        assert_eq!(nightly_count("N-129895-g2e35c08f41-https://www.martin-riedl.de"), Some(129895));
        assert_eq!(nightly_count("N-129895-g2e35c08f41"), Some(129895));
        for bad in ["n9.1-55-g7b14643730-2026", "9.1", "N-12", "N--g1", "N-12-1", "N-1x-gab", "master", ""] {
            assert_eq!(nightly_count(bad), None, "{bad}");
        }
        // a nightly is not a number of the stable scheme
        assert_eq!(numbers("N-128227-g4811625b5f-20261031"), None);
    }

    #[test]
    fn nightly_and_stable_replace_each_other() {
        let stable = Source::Btbn { tag: "linux64", nightly: false };
        let nightly = Source::Btbn { tag: "linux64", nightly: true };
        let found = |v: &str| Current::Found { path: PathBuf::from("x"), version: v.to_owned() };
        let latest = Some("N-130314-g0fdbea2f63");
        assert_eq!(decide(&found("N-130314-g0fdbea2f63-20261219"), latest, &nightly), Action::UpToDate);
        assert_eq!(decide(&found("N-128227-g4811625b5f-20261031"), latest, &nightly), Action::Update);
        assert_eq!(decide(&found("N-999999-g4811625b5f-20271031"), latest, &nightly), Action::Newer);
        // 9 < 10 as numbers, not text
        assert_eq!(decide(&found("N-99999-gabc-2026"), Some("N-100000-gdef"), &nightly), Action::Update);
        // stable installed, nightly asked for, and the reverse, whatever the numbers
        assert_eq!(decide(&found("n9.1-55-g7b14643730-20261219"), latest, &nightly), Action::Update);
        assert_eq!(decide(&found("n99.0-1-gabc-2030"), latest, &nightly), Action::Update);
        assert_eq!(decide(&found("N-130314-g0fdbea2f63-20261219"), Some("9.1"), &stable), Action::Update);
        assert_eq!(decide(&found("N-999999-gabc-2030"), Some("9.1"), &stable), Action::Update);
        assert_eq!(decide(&found("n9.1-55-g7b14643730-20261219"), Some("9.1"), &stable), Action::UpToDate);
        // a distro build and an unreadable one
        assert_eq!(decide(&found("7.1.1-1ubuntu1"), latest, &nightly), Action::Update);
        assert_eq!(decide(&Current::Unknown(PathBuf::from("x")), latest, &nightly), Action::Update);
        assert_eq!(decide(&Current::Missing, latest, &nightly), Action::Install);
        assert!(nightly.nightly() && !stable.nightly());
    }

    #[test]
    fn macos_nightly_is_the_snapshot_channel() {
        let release = Source::MacUrl { url: "u".into(), nightly: false };
        let snapshot = Source::MacUrl { url: "u".into(), nightly: true };
        let found = |v: &str| Current::Found { path: PathBuf::from("x"), version: v.to_owned() };
        let loc = "/download/macos/arm64/1797088830_N-129895-g2e35c08f41/ffmpeg.zip";
        assert_eq!(redirect_version(307, Some(loc)).as_deref(), Some("N-129895-g2e35c08f41"));
        assert_eq!(redirect_version(307, Some("/download/macos/arm64/1795207104_9.1/ffmpeg.zip")).as_deref(), Some("9.1"));
        let mac_nightly = "N-129895-g2e35c08f41-https://www.martin-riedl.de";
        assert_eq!(decide(&found(mac_nightly), Some("N-129895-g2e35c08f41"), &snapshot), Action::UpToDate);
        assert_eq!(decide(&found("N-129000-g2e35c08f41-https://www.martin-riedl.de"), Some("N-129895-g2e35c08f41"), &snapshot), Action::Update);
        // switching channels both ways
        assert_eq!(decide(&found("9.1-https://www.martin-riedl.de"), Some("N-129895-g2e35c08f41"), &snapshot), Action::Update);
        assert_eq!(decide(&found(mac_nightly), Some("9.1"), &release), Action::Update);
        // a nightly of another origin is replaced too
        assert_eq!(decide(&found("N-129895-g2e35c08f41-20261219"), Some("N-129895-g2e35c08f41"), &snapshot), Action::Update);
    }

    #[test]
    fn the_paths_asked_for_are_the_ones_in_place() {
        let tool = |id: usize, action: Action| ToolInfo { id, current: Current::Missing, toolbox: None, latest: None, action, error: None, job: 0 };
        let check = Check {
            dir: PathBuf::from("/t/tools"),
            platform: LINUX,
            tools: vec![
                tool(FFMPEG, Action::UpToDate),
                tool(FFPROBE, Action::Update),
                tool(SOX, Action::Install),
                tool(QAAC, Action::Failed),
                tool(QTFILES, Action::UpToDate),
            ],
            jobs: Vec::new(),
        };
        // sox failed its download: only ffmpeg (up to date, ffprobe downloaded) is in place
        assert_eq!(folders_in_place(&check, &[2]), [PathBuf::from("/t/tools/ffmpeg")]);
        assert_eq!(folders_in_place(&check, &[1, 2]), Vec::<PathBuf>::new());
        assert_eq!(folders_in_place(&check, &[]), [PathBuf::from("/t/tools/ffmpeg"), PathBuf::from("/t/tools/sox")]);
        // only what was selected is looked at
        let only_sox = Check { tools: vec![tool(SOX, Action::UpToDate)], ..check };
        assert_eq!(folders_in_place(&only_sox, &[]), [PathBuf::from("/t/tools/sox")]);
    }
}
