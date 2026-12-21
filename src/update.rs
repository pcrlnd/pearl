//! Self update (`pearl --update`): replaces the running executable with the
//! asset of the latest GitHub release.

use crate::{markup::escape, net, reprint, reprintln, rprintln, term, ui};
use chrono::NaiveDate;
use sha2::{Digest, Sha256};
use std::cmp::Ordering;
use std::fmt::Write as _;
use std::io::{BufRead, IsTerminal, Read, Write};
use std::path::{Path, PathBuf};
use unicode_width::UnicodeWidthChar;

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
        ("macos", "x86_64" | "aarch64") => Some("pearl-macos.tar.gz"),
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

/// `2026.11.29.` as a date.
fn parse_heading_date(text: &str) -> Option<NaiveDate> {
    let mut it = text.strip_suffix('.')?.split('.');
    let y = it.next()?.parse::<i32>().ok()?;
    let m = it.next()?.parse::<u32>().ok()?;
    let d = it.next()?.parse::<u32>().ok()?;
    if it.next().is_some() {
        return None;
    }
    NaiveDate::from_ymd_opt(y, m, d)
}

/// `today`, `yesterday`, `N days ago`, ... for a date `today` is after;
/// None for today's future.
fn age_text(date: NaiveDate, today: NaiveDate) -> Option<String> {
    let days = today.signed_duration_since(date).num_days();
    Some(match days {
        i64::MIN..=-1 => return None,
        0 => "today".to_string(),
        1 => "yesterday".to_string(),
        2..=13 => format!("{days} days ago"),
        14..=59 => format!("{} weeks ago", days / 7),
        60..=729 => format!("{} months ago", days / 30),
        _ => format!("{} years ago", days / 365),
    })
}

/// Markup of a `# pearl X - date:` heading (None for any other heading):
/// name and version bold cyan, the date and its age dim grey.
fn heading_markup(line: &str, today: Option<NaiveDate>) -> Option<String> {
    let text = line.strip_prefix("# ")?.trim_end();
    let text = text.strip_suffix(':').unwrap_or(text);
    let (head, date) = match text.split_once(" - ") {
        Some((head, date)) => (head, Some(date)),
        None => (text, None),
    };
    if !head.starts_with("pearl ") {
        return None;
    }
    let mut out = format!("[bold cyan]{}[/bold cyan]", escape(head));
    if let Some(date) = date {
        let mut grey = format!(" - {}", escape(date));
        let age = today
            .zip(parse_heading_date(date))
            .and_then(|(today, date)| age_text(date, today));
        if let Some(age) = age {
            grey.push_str(&format!(" ({age})"));
        }
        out.push_str(&format!("[color(240)]{grey}[/color(240)]"));
    }
    Some(out)
}

/// Markup of a changelog line: headings as in `heading_markup`, text in
/// backticks bold yellow (the backticks are not printed).
fn markup_raw(line: &str, today: Option<NaiveDate>) -> String {
    let line = heading_markup(line, today).unwrap_or_else(|| escape(line));
    let mut out = String::with_capacity(line.len());
    let mut open = false;
    for c in line.chars() {
        if c == '`' {
            out.push_str(if open { "[/bold yellow]" } else { "[bold yellow]" });
            open = !open;
        } else {
            out.push(c);
        }
    }
    format!("[not bold white]{out}[/not bold white]")
}

/// Columns the text of a line starts at (after the indent and a `- ` marker).
fn hanging_indent(line: &str) -> usize {
    let rest = line.trim_start_matches(' ');
    let lead = line.len() - rest.len();
    lead + if rest.starts_with("- ") { 2 } else { 0 }
}

/// Display width of raw text, not counting the backticks (never printed).
fn raw_width(s: &str) -> usize {
    s.chars().filter(|&c| c != '`').map(|c| c.width().unwrap_or(0)).sum()
}

/// Wraps one raw line at spaces to `width` columns, continuation lines
/// indented by the hanging indent. A word wider than `width` stays whole.
fn wrap_raw(line: &str, width: usize) -> Vec<String> {
    if raw_width(line) <= width {
        return vec![line.to_string()];
    }
    let hang = hanging_indent(line);
    let indent = " ".repeat(hang);
    let mut words = line[hang..].split(' ');
    let mut cur = line[..hang].to_string();
    let mut cur_width = hang;
    let mut has_word = false;
    let mut lines = Vec::new();
    // the leading indent and marker belong to the first word
    if let Some(first) = words.next() {
        cur.push_str(first);
        cur_width += raw_width(first);
        has_word = true;
    }
    for word in words {
        let w = raw_width(word);
        if cur_width + 1 + w > width && has_word {
            lines.push(std::mem::replace(&mut cur, indent.clone()));
            cur_width = hang;
            cur.push_str(word);
            cur_width += w;
        } else {
            cur.push(' ');
            cur.push_str(word);
            cur_width += 1 + w;
        }
    }
    lines.push(cur);
    lines
}

/// The printable markup lines of the changelog lines, long ones wrapped to
/// `width` columns. A code span split over lines is closed at the end of
/// each piece and reopened at the start of the next.
fn wrap_lines(lines: &[&str], width: usize, today: NaiveDate) -> Vec<String> {
    let mut out = Vec::new();
    for &line in lines {
        if line.starts_with("# ") {
            out.push(markup_raw(line, Some(today)));
            continue;
        }
        let mut open = false;
        for piece in wrap_raw(line, width) {
            let mut text = String::new();
            let body = piece.trim_start_matches(' ');
            text.push_str(&piece[..piece.len() - body.len()]);
            if open {
                text.push('`');
            }
            text.push_str(body);
            if piece.chars().filter(|&c| c == '`').count() % 2 == 1 {
                open = !open;
            }
            if open {
                text.push('`');
            }
            out.push(markup_raw(&text, None));
        }
    }
    out
}

/// Wrap width for a terminal of `term` columns: the terminal width, at most
/// 120 and at least 20 so the hanging indent always leaves room for text.
fn changelog_width(term: usize) -> usize {
    term.clamp(20, 120)
}

/// Markup lines of the changes (empty when there is nothing to show).
fn changes_block(content: &str, from: &str, to: &str, width: usize, today: NaiveDate) -> Vec<String> {
    let (sections, omitted) = changes_between(content, from, to, CHANGES_CAP);
    if sections.is_empty() {
        return Vec::new();
    }
    let mut lines = vec![format!(
        "[bold]Changes in [/bold][bold cyan]pearl[/bold cyan][bold] {from} \u{2192} {to}:[/bold]"
    )];
    let mut raw = Vec::new();
    for (i, section) in sections.iter().enumerate() {
        if i > 0 {
            raw.push("");
        }
        raw.extend(section.lines().map(str::trim_end).filter(|l| !l.trim().is_empty()));
    }
    lines.extend(wrap_lines(&raw, width, today));
    if omitted > 0 {
        lines.push(String::new());
        lines.push(format!("[color(240)]\u{2026} and {omitted} older pearl versions[/color(240)]"));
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

/// `question [y/n]`: asks again until the answer is `y`/`yes` or `n`/`no`;
/// end of input is no.
pub(crate) fn confirm(question: &str) -> bool {
    loop {
        reprint!("{question} [bold magenta]\\[y/n][/bold magenta]: ");
        let mut line = String::new();
        match std::io::stdin().lock().read_line(&mut line) {
            Ok(0) | Err(_) => {
                reprintln!("");
                return false;
            }
            Ok(_) => {}
        }
        match line.trim().to_lowercase().as_str() {
            "y" | "yes" => return true,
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

/// Biggest `pearl` accepted from an archive.
const MAX_UNPACKED: u64 = 256 * 1024 * 1024;

/// Unpacks the entry `pearl` (a regular file named `pearl` or `./pearl`) of the
/// tar.gz `archive` to `dest`.
fn unpack_pearl(archive: &Path, dest: &Path) -> Result<(), String> {
    let file = std::fs::File::open(archive)
        .map_err(|e| format!("cannot read {}: {e}", archive.display()))?;
    let mut tar = tar::Archive::new(flate2::read::GzDecoder::new(file));
    let bad = |e: std::io::Error| format!("cannot unpack the archive: {e}");
    for entry in tar.entries().map_err(bad)? {
        let mut entry = entry.map_err(bad)?;
        if !entry.header().entry_type().is_file() {
            continue;
        }
        let path = entry.path().map_err(bad)?;
        if path != Path::new("pearl") && path != Path::new("./pearl") {
            continue;
        }
        if entry.size() > MAX_UNPACKED {
            return Err("the pearl in the archive is too big".into());
        }
        let write = |e: std::io::Error| format!("cannot write {}: {e}", dest.display());
        let mut out = std::fs::File::create(dest).map_err(write)?;
        // the declared size is checked above; the cap also bounds the copy itself
        let copied = std::io::copy(&mut (&mut entry).take(MAX_UNPACKED + 1), &mut out).map_err(bad)?;
        if copied > MAX_UNPACKED {
            return Err("the pearl in the archive is too big".into());
        }
        out.flush().map_err(write)?;
        return Ok(());
    }
    Err("the archive has no pearl".into())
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
        let today = chrono::Utc::now().date_naive();
        let lines = changes_block(&content, VERSION, &latest, changelog_width(term::console_width()), today);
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
    if name.ends_with(".tar.gz") {
        let archive = dir.join(".pearl-new.tar.gz");
        let _archive_guard = TempFile(archive.clone());
        download(&net::agent_long(), asset, &archive)?;
        unpack_pearl(&archive, &new)?;
        make_executable(&new).map_err(|e| format!("cannot write {}: {e}", new.display()))?;
    } else {
        download(&net::agent_long(), asset, &new)?;
    }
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

#[cfg(test)]
mod tests {
    use super::*;

    const LOG: &str = "# pearl 0.2.0 - 2026.12.19.:\n- first `code` item\n- nested:\n  - a `long nested code span that has to wrap` over lines\n\n# pearl 0.1.0 - 2026.12.18.:\n- old\n";

    fn day(y: i32, m: u32, d: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(y, m, d).unwrap()
    }

    /// A tar.gz in a fresh folder; entries are (path, content, is_dir).
    fn make_archive(tag: &str, entries: &[(&str, &[u8], bool)]) -> (PathBuf, PathBuf) {
        let dir = std::env::temp_dir().join(format!("pearl-update-test-{}-{tag}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let archive = dir.join("a.tar.gz");
        let gz = flate2::write::GzEncoder::new(
            std::fs::File::create(&archive).unwrap(),
            flate2::Compression::fast(),
        );
        let mut builder = tar::Builder::new(gz);
        for (path, data, is_dir) in entries {
            let mut h = tar::Header::new_gnu();
            h.set_size(data.len() as u64);
            h.set_mode(0o755);
            h.set_entry_type(if *is_dir { tar::EntryType::Directory } else { tar::EntryType::Regular });
            // set_path rejects nothing here, but writes `./pearl` as given
            h.as_old_mut().name[..path.len()].copy_from_slice(path.as_bytes());
            h.set_cksum();
            builder.append(&h, *data).unwrap();
        }
        builder.into_inner().unwrap().finish().unwrap();
        (dir.clone(), archive)
    }

    #[test]
    fn unpacks_pearl() {
        for (tag, name) in [("plain", "pearl"), ("dot", "./pearl")] {
            let (dir, archive) = make_archive(tag, &[("other", b"x", false), (name, b"binary", false)]);
            let dest = dir.join("out");
            unpack_pearl(&archive, &dest).unwrap();
            assert_eq!(std::fs::read(&dest).unwrap(), b"binary");
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    #[test]
    fn unpack_rejects_missing_pearl() {
        let (dir, archive) = make_archive("none", &[("other", b"x", false), ("sub/pearl", b"x", false)]);
        let err = unpack_pearl(&archive, &dir.join("out")).unwrap_err();
        assert_eq!(err, "the archive has no pearl");
        assert!(!dir.join("out").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn unpack_rejects_directory_named_pearl() {
        let (dir, archive) = make_archive("dir", &[("pearl/", b"", true)]);
        let err = unpack_pearl(&archive, &dir.join("out")).unwrap_err();
        assert_eq!(err, "the archive has no pearl");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn heading_with_age() {
        let h = heading_markup("# pearl 0.2.0 - 2026.12.19.:", Some(day(2026, 12, 21))).unwrap();
        assert_eq!(h, "[bold cyan]pearl 0.2.0[/bold cyan][color(240)] - 2026.12.19. (2 days ago)[/color(240)]");
        assert!(heading_markup("# other 1.0", None).is_none());
        assert_eq!(age_text(day(2026, 12, 18), day(2026, 12, 19)).as_deref(), Some("yesterday"));
        assert_eq!(age_text(day(2026, 12, 19), day(2026, 12, 19)).as_deref(), Some("today"));
        assert!(age_text(day(2026, 12, 20), day(2026, 12, 19)).is_none());
    }

    #[test]
    fn backticks_are_bold_yellow() {
        assert_eq!(
            markup_raw("- a `b` c", None),
            "[not bold white]- a [bold yellow]b[/bold yellow] c[/not bold white]"
        );
    }

    #[test]
    fn nested_bullet_wraps_with_hanging_indent() {
        let lines = wrap_lines(&["  - a `long nested code span` over lines"], 24, day(2026, 12, 19));
        assert_eq!(
            lines,
            [
                "[not bold white]  - a [bold yellow]long nested code[/bold yellow][/not bold white]",
                "[not bold white]    [bold yellow]span[/bold yellow] over lines[/not bold white]",
            ]
        );
    }

    #[test]
    fn block_with_omitted_line() {
        let today = day(2026, 12, 19);
        let lines = changes_block(LOG, "0.1.0", "0.2.0", 100, today);
        assert_eq!(lines[0], "[bold]Changes in [/bold][bold cyan]pearl[/bold cyan][bold] 0.1.0 \u{2192} 0.2.0:[/bold]");
        assert!(lines[1].contains("(today)"));
        assert_eq!(lines.len(), 5);
        let lines = changes_block(LOG, "0.0.1", "0.2.0", 100, today);
        assert!(!lines.last().unwrap().contains("older"));
        assert!(changes_block(LOG, "0.2.0", "0.2.0", 100, today).is_empty());
        let many: String = (1..=7).rev().map(|n| format!("# pearl 0.{n}.0 - 2026.12.1.:\n- x\n\n")).collect();
        let lines = changes_block(&many, "0.0.1", "0.7.0", 100, today);
        assert_eq!(lines[lines.len() - 2], "");
        assert_eq!(
            lines[lines.len() - 1],
            "[color(240)]\u{2026} and 2 older pearl versions[/color(240)]"
        );
    }
}
