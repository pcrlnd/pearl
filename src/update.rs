//! Self update (`pearl --update`): replaces the running executable with the
//! asset of the latest GitHub release.

use crate::{markup::escape, net, reprint, reprintln, rprintln, term, ui};
use sha2::{Digest, Sha256};
use std::cmp::Ordering;
use std::fmt::Write as _;
use std::io::{BufRead, IsTerminal, Read, Write};
use std::path::{Path, PathBuf};

const REPO: &str = "pcrlnd/pearl";
const RELEASES_URL: &str = "https://github.com/pcrlnd/pearl/releases/latest";
const VERSION: &str = env!("CARGO_PKG_VERSION");
/// How many of the newest changelog sections are shown.
const CHANGES_CAP: usize = 5;

/// The file the swap leaves next to the executable.
fn old_name() -> &'static str {
    if cfg!(windows) { "pearl.exe.old" } else { ".pearl-old" }
}

/// The temp file the new version is downloaded to.
fn new_name() -> &'static str {
    if cfg!(windows) { ".pearl-new.exe" } else { ".pearl-new" }
}

/// The release asset of this platform.
fn asset_name() -> Option<&'static str> {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("linux", "x86_64") => Some("pearl"),
        ("windows", "x86_64") => Some("pearl.exe"),
        ("macos", "x86_64" | "aarch64") => Some("pearl-macos"),
        _ => None,
    }
}

/// Removes the file a previous update left behind. Silent and cheap.
pub fn cleanup_leftovers() {
    if let Some(dir) = std::env::current_exe().ok().and_then(|e| e.parent().map(Path::to_path_buf)) {
        let _ = std::fs::remove_file(dir.join(old_name()));
    }
}

// --- versions ---

/// A dotted numeric version (`0.2.0`, `v1.0`) as numbers.
fn parse_version(text: &str) -> Option<Vec<u64>> {
    text.trim()
        .trim_start_matches('v')
        .split('.')
        .map(|p| p.parse::<u64>().ok())
        .collect()
}

fn compare_versions(a: &str, b: &str) -> Option<Ordering> {
    let (mut a, mut b) = (parse_version(a)?, parse_version(b)?);
    let len = a.len().max(b.len());
    a.resize(len, 0);
    b.resize(len, 0);
    Some(a.cmp(&b))
}

// --- release ---

struct Asset {
    name: String,
    url: String,
    digest: Option<String>,
}

struct Release {
    tag: String,
    assets: Vec<Asset>,
}

fn get(agent: &ureq::Agent, url: &str) -> Result<(u16, ureq::Body), String> {
    let resp = agent
        .get(url)
        .header("Accept", "application/vnd.github+json, */*")
        .call()
        .map_err(|e| e.to_string())?;
    let status = resp.status().as_u16();
    Ok((status, resp.into_body()))
}

fn latest_release(agent: &ureq::Agent) -> Result<Release, String> {
    let url = format!("https://api.github.com/repos/{REPO}/releases/latest");
    let (status, mut body) = get(agent, &url).map_err(|e| format!("cannot read {url}: {e}"))?;
    if status == 404 {
        return Err(format!("no release found at {url}"));
    }
    let text = body.read_to_string().map_err(|e| e.to_string())?;
    if !(200..300).contains(&status) {
        return Err(format!("cannot read {url}: HTTP {status}: {}", net::excerpt(&text, 200)));
    }
    let json: serde_json::Value =
        serde_json::from_str(&text).map_err(|e| format!("invalid response from {url}: {e}"))?;
    let field = |v: &serde_json::Value, k: &str| v.get(k).and_then(|x| x.as_str()).map(str::to_string);
    let assets = json
        .get("assets")
        .and_then(|a| a.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|a| {
                    Some(Asset {
                        name: field(a, "name")?,
                        url: field(a, "browser_download_url")?,
                        digest: field(a, "digest"),
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    Ok(Release { tag: field(&json, "tag_name").unwrap_or_default(), assets })
}

/// The SHA256 GitHub computed for an asset.
fn asset_digest(asset: &Asset) -> Option<String> {
    asset
        .digest
        .as_deref()
        .and_then(|d| d.strip_prefix("sha256:"))
        .filter(|h| h.len() == 64 && h.bytes().all(|b| b.is_ascii_hexdigit()))
        .map(str::to_ascii_lowercase)
}

// --- changelog ---

/// The sections (`# pearl X.Y.Z - date:` plus bullets) with `from < version <= to`,
/// at most `cap` of the newest, oldest first, and how many older ones were left out.
fn changes_between<'a>(content: &'a str, from: &str, to: &str, cap: usize) -> (Vec<&'a str>, usize) {
    // the file is newest first
    let mut starts: Vec<usize> = content
        .match_indices("# pearl ")
        .map(|(i, _)| i)
        .filter(|&i| i == 0 || content.as_bytes()[i - 1] == b'\n')
        .collect();
    starts.push(content.len());
    let mut found: Vec<&str> = starts
        .windows(2)
        .map(|w| content[w[0]..w[1]].trim())
        .filter(|s| {
            let version = s["# pearl ".len()..]
                .split_whitespace()
                .next()
                .map(|v| v.trim_end_matches(':'))
                .unwrap_or("");
            compare_versions(version, to).is_some_and(|o| o != Ordering::Greater)
                && compare_versions(version, from) == Some(Ordering::Greater)
        })
        .collect();
    let omitted = found.len().saturating_sub(cap);
    found.truncate(cap);
    found.reverse();
    (found, omitted)
}

/// Greedy word wrap of markup-free text.
fn wrap_text(text: &str, width: usize) -> Vec<String> {
    let mut lines = Vec::new();
    let mut cur = String::new();
    for word in text.split_whitespace() {
        if !cur.is_empty() && cur.chars().count() + 1 + word.chars().count() > width {
            lines.push(std::mem::take(&mut cur));
        }
        if !cur.is_empty() {
            cur.push(' ');
        }
        cur.push_str(word);
    }
    if !cur.is_empty() {
        lines.push(cur);
    }
    lines
}

/// Markup lines of the changes (empty when there is nothing to show).
fn changes_block(content: &str, from: &str, to: &str, width: usize) -> Vec<String> {
    let (sections, omitted) = changes_between(content, from, to, CHANGES_CAP);
    if sections.is_empty() {
        return Vec::new();
    }
    let mut lines = vec![format!(
        "[bold]Changes in [/bold][bold cyan]pearl[/bold cyan][bold] {from} -> {to}:[/bold]"
    )];
    for (i, section) in sections.iter().enumerate() {
        if i > 0 {
            lines.push(String::new());
        }
        for (j, line) in section.lines().enumerate() {
            let line = line.trim_end();
            if j == 0 {
                let head = line.trim_start_matches('#').trim();
                lines.push(format!("[bold]{}[/bold]", escape(head)));
            } else if let Some(item) = line.strip_prefix("- ") {
                for (k, piece) in wrap_text(item, width.saturating_sub(4).max(20)).iter().enumerate() {
                    let lead = if k == 0 { "- " } else { "  " };
                    lines.push(format!("{lead}{}", escape(piece)));
                }
            } else if !line.trim().is_empty() {
                lines.push(escape(line));
            }
        }
    }
    if omitted > 0 {
        lines.push(String::new());
        lines.push(format!("[color(240)]... and {omitted} older pearl versions[/color(240)]"));
    }
    lines
}

fn fetch_changelog(tag: &str) -> Option<String> {
    let agent = net::agent();
    let url = format!("https://raw.githubusercontent.com/{REPO}/{tag}/changelog.md");
    match get(&agent, &url) {
        Ok((200, mut body)) => body.read_to_string().ok(),
        _ => None,
    }
}

// --- prompt ---

/// `question [Y/n]`: enter or `y` is yes.
pub(crate) fn confirm(question: &str) -> bool {
    loop {
        reprint!("{question} [bold magenta]\\[Y/n][/bold magenta]: ");
        let mut line = String::new();
        match std::io::stdin().lock().read_line(&mut line) {
            Ok(0) | Err(_) => {
                reprintln!("");
                return false;
            }
            Ok(_) => {}
        }
        match line.trim().to_lowercase().as_str() {
            "" | "y" | "yes" => return true,
            "n" | "no" => return false,
            _ => reprintln!("[red]Please enter Y or N"),
        }
    }
}

// --- install ---

fn hex(bytes: &[u8]) -> String {
    bytes.iter().fold(String::new(), |mut s, b| {
        let _ = write!(s, "{b:02x}");
        s
    })
}

/// Removes the file on drop unless disarmed.
struct TempFile(PathBuf);

impl Drop for TempFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

fn check_writable(dir: &Path) -> Result<(), String> {
    let probe = dir.join(format!(".pearl-update-probe-{}", std::process::id()));
    match std::fs::File::create(&probe) {
        Ok(f) => {
            drop(f);
            let _ = std::fs::remove_file(&probe);
            Ok(())
        }
        Err(e) => Err(format!(
            "cannot write to {}: {e}. Run pearl as administrator (sudo), or download the new version from {RELEASES_URL}",
            dir.display()
        )),
    }
}

#[cfg(unix)]
fn make_executable(path: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755))
}

#[cfg(not(unix))]
fn make_executable(_path: &Path) -> std::io::Result<()> {
    Ok(())
}

/// Downloads the asset to `dest` with progress and checks its digest.
fn download(agent: &ureq::Agent, asset: &Asset, dest: &Path) -> Result<(), String> {
    let resp = agent.get(&asset.url).call().map_err(|e| format!("download failed: {e}"))?;
    let status = resp.status().as_u16();
    if status != 200 {
        return Err(format!("download failed: HTTP {status}"));
    }
    let total = resp
        .headers()
        .get("content-length")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(0);
    let mut body = resp.into_body();
    let mut reader = net::Progress::new(body.as_reader(), "pearl", total);
    let mut file = std::fs::File::create(dest)
        .map_err(|e| format!("cannot write {}: {e}", dest.display()))?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let n = reader.read(&mut buf).map_err(|e| format!("download failed: {e}"))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        file.write_all(&buf[..n])
            .map_err(|e| format!("cannot write {}: {e}", dest.display()))?;
    }
    reader.clear();
    file.flush().map_err(|e| format!("cannot write {}: {e}", dest.display()))?;
    drop(file);
    match asset_digest(asset) {
        Some(expected) => {
            let got = hex(&hasher.finalize());
            if got != expected {
                return Err(format!("checksum mismatch: expected {expected}, got {got}"));
            }
        }
        None => ui::warn("no checksum published for this release asset, skipping verification"),
    }
    make_executable(dest).map_err(|e| format!("cannot write {}: {e}", dest.display()))
}

/// Puts `new` in place of the running `exe`: the old one is renamed to `old`
/// first and renamed back when the second rename fails.
fn swap(exe: &Path, new: &Path, old: &Path) -> Result<(), String> {
    let fail = |e: std::io::Error| format!("cannot replace {}: {e}", exe.display());
    let _ = std::fs::remove_file(old);
    std::fs::rename(exe, old).map_err(fail)?;
    if let Err(e) = std::fs::rename(new, exe) {
        // never leave pearl missing
        let _ = std::fs::rename(old, exe);
        return Err(fail(e));
    }
    Ok(())
}

fn update() -> Result<(), String> {
    let name = asset_name().ok_or("no pearl build for this platform")?;
    let exe = std::env::current_exe().map_err(|e| format!("cannot find the executable: {e}"))?;
    let dir = exe.parent().ok_or("cannot find the executable's folder")?.to_path_buf();
    let agent = net::agent();
    let release = latest_release(&agent)?;
    let latest = release.tag.trim_start_matches('v').to_string();
    let Some(order) = compare_versions(VERSION, &latest) else {
        return Err(format!("cannot read the release version '{}'", release.tag));
    };
    if order != Ordering::Less {
        rprintln!("[bold green]pearl {VERSION} is up to date.[/bold green]");
        return Ok(());
    }
    let asset = release
        .assets
        .iter()
        .find(|a| a.name == name)
        .ok_or_else(|| format!("release {} has no {name} asset", release.tag))?;

    rprintln!("[bold cyan]pearl[/bold cyan] {VERSION} -> [bold green]{latest}[/bold green]");
    if let Some(content) = fetch_changelog(&release.tag) {
        let lines = changes_block(&content, VERSION, &latest, term::console_width().min(100));
        if !lines.is_empty() {
            rprintln!("");
            for line in lines {
                rprintln!("{line}");
            }
            rprintln!("");
        }
    }
    check_writable(&dir)?;
    if !std::io::stdin().is_terminal() {
        return Err("cannot ask for confirmation: stdin is not a terminal. Run pearl --update in a terminal".into());
    }
    if !confirm("Update now?") {
        return Ok(());
    }
    let new = dir.join(new_name());
    let guard = TempFile(new.clone());
    download(&net::agent_long(), asset, &new)?;
    swap(&exe, &new, &dir.join(old_name()))?;
    std::mem::forget(guard);
    rprintln!("[bold green]updated pearl to {latest}[/bold green]");
    Ok(())
}

/// Runs the update and exits.
pub fn run() -> ! {
    match update() {
        Ok(()) => std::process::exit(0),
        Err(e) => ui::fail(&escape(&e)),
    }
}
