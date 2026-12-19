//! Adds folders to the PATH of new terminals, the way pearl's installers add pearl's own folder
//! (`install/install`, `install/install.ps1`).
//!
//! Linux, WSL and macOS: a marked block `# >>> pearl tools >>>` ... `# <<< pearl tools <<<` with
//! one line per folder in the startup file of `$SHELL` (zsh: `~/.zshrc`, bash: `~/.bashrc`,
//! `~/.bash_profile` on macOS, fish: `~/.config/fish/conf.d/pearl-tools.fish`, anything else:
//! `~/.profile`). The block of the installer (`# >>> pearl >>>`) is never touched, the rest of the
//! file is kept byte for byte and the file is replaced atomically.
//!
//! Windows: the user PATH in `HKCU\Environment`, set through `powershell.exe` (no registry crate
//! is needed), keeping its type and its `%VARS%`.
//!
//! The code of both is built (and tested) on every platform, only one of them runs.
#![allow(dead_code)]

use crate::markup::escape;
use std::ffi::OsString;
use std::path::{Path, PathBuf};

const BEGIN: &[u8] = b"# >>> pearl tools >>>";
const END: &[u8] = b"# <<< pearl tools <<<";

/// Where the folders were added.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Place {
    /// A startup file of the shell.
    File(PathBuf),
    /// The user PATH of Windows.
    UserPath,
}

/// What [`add`] did: per folder whether it was added (`false`: it was on the PATH setup already).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Report {
    pub place: Place,
    pub folders: Vec<(PathBuf, bool)>,
}

impl Report {
    /// Prints one line per folder, and how to use the change.
    pub fn print(&self) {
        for (dir, added) in &self.folders {
            let dir = escape(&dir.display().to_string());
            match (&self.place, added) {
                (Place::File(file), true) => crate::rprintln!(
                    "Added [bold yellow]{dir}[/bold yellow] to PATH in [bold yellow]{}[/bold yellow].",
                    escape(&file.display().to_string())
                ),
                (Place::UserPath, true) => {
                    crate::rprintln!("Added [bold yellow]{dir}[/bold yellow] to the user PATH.")
                }
                (_, false) => crate::rprintln!("[bold yellow]{dir}[/bold yellow] is already on PATH."),
            }
        }
        if self.folders.iter().any(|f| f.1) {
            crate::rprintln!("Open a new terminal to use it.");
        }
    }
}

/// Adds the folders to the PATH of new terminals (what is there already is left alone).
pub fn add(dirs: &[PathBuf]) -> Result<Report, String> {
    if cfg!(windows) { add_windows(dirs) } else { add_unix(dirs) }
}

// --- the block of the startup file ---

/// What editing a startup file gives: the new content, and per folder whether it was added.
#[derive(Debug, PartialEq, Eq)]
struct RcEdit {
    content: Vec<u8>,
    added: Vec<bool>,
}

/// `'a'\''b'`: the folder quoted for a POSIX shell, like `sq` of the installer.
fn sh_quote(dir: &[u8]) -> Vec<u8> {
    let mut out = vec![b'\''];
    for &b in dir {
        if b == b'\'' {
            out.extend_from_slice(b"'\\''");
        } else {
            out.push(b);
        }
    }
    out.push(b'\'');
    out
}

/// The folder in fish's single quotes, where only `\\` and `\'` are escapes.
fn fish_quote(dir: &[u8]) -> Vec<u8> {
    let mut out = vec![b'\''];
    for &b in dir {
        if b == b'\'' || b == b'\\' {
            out.push(b'\\');
        }
        out.push(b);
    }
    out.push(b'\'');
    out
}

const SH_HEAD: &[u8] = b"case \":$PATH:\" in *\":\"";
const SH_MID: &[u8] = b"\":\"*) ;; *) export PATH=";
const SH_TAIL: &[u8] = b":\"$PATH\" ;; esac";
const FISH_HEAD: &[u8] = b"contains -- ";
const FISH_MID: &[u8] = b" $PATH; or set -gx PATH ";
const FISH_TAIL: &[u8] = b" $PATH";

/// The line of the block for a folder: it prepends the folder unless it is on the PATH already.
fn block_line(dir: &[u8], fish: bool) -> Vec<u8> {
    let mut line = Vec::new();
    if fish {
        let q = fish_quote(dir);
        for part in [FISH_HEAD, &q, FISH_MID, &q, FISH_TAIL] {
            line.extend_from_slice(part);
        }
    } else {
        let q = sh_quote(dir);
        for part in [SH_HEAD, &q, SH_MID, &q, SH_TAIL] {
            line.extend_from_slice(part);
        }
    }
    line
}

/// The text of a `'...'` run of a POSIX shell, with `\'` between runs: the folder of a block line.
fn unquote_sh(text: &[u8]) -> Option<Vec<u8>> {
    let (mut out, mut i, mut first) = (Vec::new(), 0, true);
    while text.get(i) == Some(&b'\'') {
        let close = i + 1 + text[i + 1..].iter().position(|&b| b == b'\'')?;
        out.extend_from_slice(&text[i + 1..close]);
        i = close + 1;
        first = false;
        if text[i..].starts_with(b"\\'") {
            out.push(b'\'');
            i += 2;
        } else {
            break;
        }
    }
    (!first).then_some(out)
}

/// The text of a fish single-quoted string at the start of `text`.
fn unquote_fish(text: &[u8]) -> Option<Vec<u8>> {
    let rest = text.strip_prefix(b"'")?;
    let (mut out, mut i) = (Vec::new(), 0);
    while i < rest.len() {
        match rest[i] {
            b'\'' => return Some(out),
            b'\\' if matches!(rest.get(i + 1), Some(b'\\' | b'\'')) => {
                out.push(rest[i + 1]);
                i += 2;
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    None
}

/// The folder a line of the block names (`None` for a line that is not ours).
fn line_dir(line: &[u8], fish: bool) -> Option<Vec<u8>> {
    if fish { unquote_fish(line.strip_prefix(FISH_HEAD)?) } else { unquote_sh(line.strip_prefix(SH_HEAD)?) }
}

/// The line without its `\n` or `\r\n`.
fn trim_eol(line: &[u8]) -> &[u8] {
    let line = line.strip_suffix(b"\n").unwrap_or(line);
    line.strip_suffix(b"\r").unwrap_or(line)
}

/// The byte range of the block of pearl tools (its marker lines included), if there is one.
fn find_block(content: &[u8]) -> Result<Option<(usize, usize)>, String> {
    let mut offset = 0;
    let mut begin = None;
    for line in content.split_inclusive(|&b| b == b'\n') {
        let text = trim_eol(line);
        offset += line.len();
        match begin {
            None if text == BEGIN => begin = Some(offset - line.len()),
            Some(start) if text == END => return Ok(Some((start, offset))),
            _ => {}
        }
    }
    match begin {
        Some(_) => Err("the block of pearl tools has no end line, fix it by hand".to_owned()),
        None => Ok(None),
    }
}

fn is_name_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.')
}

/// Whether `dir` is named in a line of `text` that is not a comment, as a whole folder (not the
/// start or end of a longer name: `/x/ffmpeg-old` is not `/x/ffmpeg`).
fn names_dir(text: &[u8], dir: &[u8]) -> bool {
    if dir.is_empty() {
        return false;
    }
    text.split(|&b| b == b'\n').any(|line| {
        let line = trim_eol(line);
        let start = line.iter().position(|b| !b.is_ascii_whitespace()).unwrap_or(line.len());
        let line = &line[start..];
        if line.is_empty() || line[0] == b'#' || line.len() < dir.len() {
            return false;
        }
        (0..=line.len() - dir.len()).any(|at| {
            let end = at + dir.len();
            let before = at.checked_sub(1).map(|i| line[i]);
            let after = line.get(end).copied();
            let after2 = line.get(end + 1).copied();
            &line[at..end] == dir
                && !before.is_some_and(is_name_byte)
                && !after.is_some_and(is_name_byte)
                && !(after == Some(b'/') && after2.is_some_and(|b| is_name_byte(b) || b == b'/'))
        })
    })
}

/// Adds the folders `dirs` to the block of pearl tools of the startup file `old` (`fish`: it is a
/// fish file). The folders the block has already are kept as long as they exist (or are in `dirs`),
/// a folder that the rest of the file names is not added again. Everything outside the block stays
/// byte for byte, the installer's block included. `exists` tells whether a folder still exists.
fn edit_rc(old: &[u8], dirs: &[Vec<u8>], fish: bool, exists: &dyn Fn(&[u8]) -> bool) -> Result<RcEdit, String> {
    if dirs.iter().any(|d| d.iter().any(|&b| b == b'\n' || b == b'\r')) {
        return Err("a folder with a line break in its name cannot be added to a startup file".to_owned());
    }
    let block = find_block(old)?;
    let (before, inside, after): (&[u8], &[u8], &[u8]) = match block {
        Some((start, end)) => (&old[..start], &old[start..end], &old[end..]),
        None => (old, &[], &[]),
    };
    // the lines of the old block between the markers: ours (with their folder) and others kept
    let mut entries: Vec<(Option<Vec<u8>>, Vec<u8>)> = Vec::new();
    let lines: Vec<&[u8]> = inside.split_inclusive(|&b| b == b'\n').collect();
    for line in lines.iter().skip(1).take(lines.len().saturating_sub(2)) {
        let line = trim_eol(line);
        let dir = line_dir(line, fish);
        let stale = dir.as_ref().is_some_and(|d| !exists(d) && !dirs.contains(d));
        let duplicate = dir.as_ref().is_some_and(|d| entries.iter().any(|e| e.0.as_ref() == Some(d)));
        if !stale && !duplicate {
            entries.push((dir, line.to_vec()));
        }
    }
    let elsewhere: Vec<u8> = [before, after].concat();
    let mut added = Vec::new();
    for dir in dirs {
        let there = entries.iter().any(|e| e.0.as_ref() == Some(dir)) || names_dir(&elsewhere, dir);
        if !there {
            entries.push((Some(dir.clone()), block_line(dir, fish)));
        }
        added.push(!there);
    }
    let mut text = Vec::new();
    if !entries.is_empty() {
        for part in [BEGIN, b"\n"] {
            text.extend_from_slice(part);
        }
        for (_, line) in &entries {
            text.extend_from_slice(line);
            text.push(b'\n');
        }
        text.extend_from_slice(END);
        text.push(b'\n');
    }
    let content = match block {
        Some(_) => [before, &text, after].concat(),
        None if text.is_empty() => old.to_vec(),
        None => {
            // a blank line before the block, like the installer's
            let mut content = old.to_vec();
            if !content.is_empty() {
                if !content.ends_with(b"\n") {
                    content.push(b'\n');
                }
                content.push(b'\n');
            }
            content.extend_from_slice(&text);
            content
        }
    };
    Ok(RcEdit { content, added })
}

/// The startup file of the shell and whether it is a fish one.
fn rc_file(shell: Option<&str>, home: &Path, macos: bool) -> (PathBuf, bool) {
    match shell.and_then(|s| s.rsplit('/').next()).unwrap_or("") {
        "zsh" => (home.join(".zshrc"), false),
        "bash" => (home.join(if macos { ".bash_profile" } else { ".bashrc" }), false),
        "fish" => (home.join(".config/fish/conf.d/pearl-tools.fish"), true),
        _ => (home.join(".profile"), false),
    }
}

/// Follows symbolic links, so a linked startup file is edited where it really is.
fn resolve_link(path: &Path) -> PathBuf {
    let mut path = path.to_path_buf();
    for _ in 0..16 {
        let Ok(meta) = std::fs::symlink_metadata(&path) else { break };
        let Ok(target) = std::fs::read_link(&path).map_err(|_| ()).and_then(|t| meta.file_type().is_symlink().then_some(t).ok_or(()))
        else {
            break;
        };
        path = if target.is_absolute() { target } else { path.parent().unwrap_or(Path::new("")).join(target) };
    }
    path
}

/// Writes `content` to `target` through a temp file next to it, so a failure can't leave it cut
/// short; the permissions of the old file stay.
fn write_atomic(target: &Path, content: &[u8]) -> Result<(), String> {
    use std::io::Write;
    let parent = target.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
    std::fs::create_dir_all(parent).map_err(|e| format!("cannot create {}: {e}", parent.display()))?;
    let name = target.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let temp = parent.join(format!(".{name}.pearl-tmp-{}", std::process::id()));
    let result = (|| -> std::io::Result<()> {
        let mut file = std::fs::OpenOptions::new().write(true).create_new(true).open(&temp)?;
        file.write_all(content)?;
        if let Ok(meta) = std::fs::metadata(target) {
            let _ = file.set_permissions(meta.permissions());
        }
        file.sync_all()?;
        drop(file);
        std::fs::rename(&temp, target)
    })();
    if let Err(e) = result {
        let _ = std::fs::remove_file(&temp);
        return Err(format!("cannot write {}: {e}", target.display()));
    }
    Ok(())
}

#[cfg(unix)]
fn add_unix(dirs: &[PathBuf]) -> Result<Report, String> {
    use std::os::unix::ffi::{OsStrExt, OsStringExt};
    let home = std::env::var_os("HOME").filter(|h| !h.is_empty()).ok_or("HOME is not set")?;
    let shell = std::env::var("SHELL").ok();
    let (rc, fish) = rc_file(shell.as_deref(), Path::new(&home), cfg!(target_os = "macos"));
    let target = resolve_link(&rc);
    let old = match std::fs::read(&target) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(e) => return Err(format!("cannot read {}: {e}", target.display())),
    };
    let wanted: Vec<Vec<u8>> = dirs.iter().map(|d| d.as_os_str().as_bytes().to_vec()).collect();
    let exists = |d: &[u8]| Path::new(&OsString::from_vec(d.to_vec())).is_dir();
    let edit = edit_rc(&old, &wanted, fish, &exists).map_err(|e| format!("{}: {e}", rc.display()))?;
    if edit.content != old {
        write_atomic(&target, &edit.content)?;
    }
    Ok(Report { place: Place::File(rc), folders: dirs.iter().cloned().zip(edit.added).collect() })
}

#[cfg(not(unix))]
fn add_unix(_dirs: &[PathBuf]) -> Result<Report, String> {
    Err("this is not a Unix system".to_owned())
}

// --- the user PATH of Windows ---

/// The environment variable that carries the folders to the script, separated by `|` (which no
/// Windows path can hold): they are never written into the script.
const PS_ENV: &str = "PEARL_TOOLS_DIRS";

/// The script: the logic of `Add-DirToRegistryPath` of `install/install.ps1` for every folder. It
/// prints `added N` or `present N` for the folder at index N.
const PS_SCRIPT: &str = r#"$ErrorActionPreference = 'Stop'
$KeyPath = 'HKCU:\Environment'
$dirs = @($env:PEARL_TOOLS_DIRS -split '\|' | Where-Object { $_ -ne '' })

function Format-PathEntry([string]$Entry) {
    $e = [Environment]::ExpandEnvironmentVariables($Entry.Trim()).Trim('"')
    return $e.TrimEnd('\')
}

function Get-PathWithDir([string]$CurrentPath, [string]$InstallDir) {
    $want = Format-PathEntry $InstallDir
    $entries = @()
    if ($CurrentPath) { $entries = @($CurrentPath.Split(';') | Where-Object { $_.Trim() -ne '' }) }
    foreach ($e in $entries) {
        if ((Format-PathEntry $e) -ieq $want) { return $null }
    }
    $base = ''
    if ($CurrentPath) { $base = $CurrentPath.TrimEnd(';') }
    if ($base) { return $base + ';' + $InstallDir.TrimEnd('\') }
    return $InstallDir.TrimEnd('\')
}

function Send-EnvironmentChange {
    [Environment]::SetEnvironmentVariable('PEARL_INSTALL_REFRESH', '1', 'User')
    [Environment]::SetEnvironmentVariable('PEARL_INSTALL_REFRESH', $null, 'User')
}

try {
    $raw = ''
    $kind = $null
    if (Test-Path -LiteralPath $KeyPath) {
        $key = Get-Item -LiteralPath $KeyPath
        $raw = [string]$key.GetValue('Path', '', [Microsoft.Win32.RegistryValueOptions]::DoNotExpandEnvironmentNames)
        try { $kind = $key.GetValueKind('Path') } catch { $kind = $null }
    } else {
        New-Item -Path $KeyPath -Force | Out-Null
    }
    $new = $raw
    $changed = $false
    for ($i = 0; $i -lt $dirs.Count; $i++) {
        $next = Get-PathWithDir $new $dirs[$i]
        if ($null -eq $next) {
            Write-Output "present $i"
        } else {
            $new = $next
            $changed = $true
            Write-Output "added $i"
        }
    }
    if ($changed) {
        $type = 'ExpandString'
        if ($kind -eq [Microsoft.Win32.RegistryValueKind]::String -and $new -notmatch '%') { $type = 'String' }
        Set-ItemProperty -LiteralPath $KeyPath -Name 'Path' -Value $new -Type $type
        Send-EnvironmentChange
    }
} catch {
    [Console]::Error.WriteLine($_.Exception.Message)
    exit 1
}
"#;

/// The arguments of powershell for the script file.
fn ps_args(script: &Path) -> Vec<OsString> {
    let mut args: Vec<OsString> = ["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-File"]
        .iter()
        .map(OsString::from)
        .collect();
    args.push(script.as_os_str().to_owned());
    args
}

/// Per folder whether the script added it, out of its `added N` / `present N` lines.
fn parse_ps_output(text: &str, count: usize) -> Result<Vec<bool>, String> {
    let mut added: Vec<Option<bool>> = vec![None; count];
    for line in text.lines() {
        let Some((word, index)) = line.trim().split_once(' ') else { continue };
        let (Ok(i), true) = (index.trim().parse::<usize>(), matches!(word, "added" | "present")) else { continue };
        if i < count {
            added[i] = Some(word == "added");
        }
    }
    added.into_iter().collect::<Option<Vec<bool>>>().ok_or_else(|| "powershell gave no answer for some folders".to_owned())
}

fn add_windows(dirs: &[PathBuf]) -> Result<Report, String> {
    if dirs.iter().any(|d| d.to_string_lossy().contains('|')) {
        return Err("a folder with | in its name cannot be added to the PATH".to_owned());
    }
    let joined = dirs.iter().map(|d| d.as_os_str().to_owned()).collect::<Vec<_>>().join(&OsString::from("|"));
    let script = std::env::temp_dir().join(format!("pearl-tools-path-{}.ps1", std::process::id()));
    std::fs::write(&script, PS_SCRIPT).map_err(|e| format!("cannot write {}: {e}", script.display()))?;
    let run = |program: &str| std::process::Command::new(program).args(ps_args(&script)).env(PS_ENV, &joined).output();
    let output = run("powershell.exe").or_else(|_| run("pwsh"));
    let _ = std::fs::remove_file(&script);
    let output = output.map_err(|e| format!("cannot run powershell: {e}"))?;
    if !output.status.success() {
        let error = String::from_utf8_lossy(&output.stderr);
        return Err(format!("cannot change the user PATH: {}", error.trim()));
    }
    let added = parse_ps_output(&String::from_utf8_lossy(&output.stdout), dirs.len())?;
    Ok(Report { place: Place::UserPath, folders: dirs.iter().cloned().zip(added).collect() })
}

#[cfg(test)]
mod tests {
    use super::*;

    const INSTALLER: &str = "export A=1\n\n# >>> pearl >>>\ncase \":$PATH:\" in *\":\"'/home/u/.local/share/pearl'\":\"*) ;; *) export PATH='/home/u/.local/share/pearl':\"$PATH\" ;; esac\n# <<< pearl <<<\n";

    fn edit(old: &[u8], dirs: &[&str], fish: bool) -> RcEdit {
        let dirs: Vec<Vec<u8>> = dirs.iter().map(|d| d.as_bytes().to_vec()).collect();
        edit_rc(old, &dirs, fish, &|_| true).unwrap()
    }

    fn text(edit: &RcEdit) -> String {
        String::from_utf8(edit.content.clone()).unwrap()
    }

    #[test]
    fn a_new_file_gets_the_block() {
        let e = edit(b"", &["/t/tools/ffmpeg"], false);
        assert_eq!(
            text(&e),
            "# >>> pearl tools >>>\ncase \":$PATH:\" in *\":\"'/t/tools/ffmpeg'\":\"*) ;; *) export PATH='/t/tools/ffmpeg':\"$PATH\" ;; esac\n# <<< pearl tools <<<\n"
        );
        assert_eq!(e.added, [true]);
    }

    #[test]
    fn the_block_goes_after_the_content_with_a_blank_line() {
        let e = edit(b"alias a=b", &["/t/x"], false);
        assert!(text(&e).starts_with("alias a=b\n\n# >>> pearl tools >>>\n"));
        let e = edit(b"alias a=b\n", &["/t/x"], false);
        assert!(text(&e).starts_with("alias a=b\n\n# >>> pearl tools >>>\n"));
    }

    #[test]
    fn a_later_run_keeps_the_other_folder() {
        let first = edit(INSTALLER.as_bytes(), &["/t/tools/ffmpeg"], false);
        let second = edit(&first.content, &["/t/tools/sox"], false);
        let t = text(&second);
        assert_eq!(second.added, [true]);
        assert_eq!(t.matches("# >>> pearl tools >>>").count(), 1);
        assert!(t.contains("'/t/tools/ffmpeg'") && t.contains("'/t/tools/sox'"));
        // the same folder again: nothing changes
        let third = edit(&second.content, &["/t/tools/sox", "/t/tools/ffmpeg"], false);
        assert_eq!(third.content, second.content);
        assert_eq!(third.added, [false, false]);
    }

    #[test]
    fn the_installer_block_and_the_rest_stay_untouched() {
        let first = edit(INSTALLER.as_bytes(), &["/t/tools/ffmpeg"], false);
        assert!(text(&first).starts_with(INSTALLER));
        // after the block too
        let mut old = first.content.clone();
        old.extend_from_slice(b"export B=2\n");
        let again = edit(&old, &["/t/tools/sox"], false);
        let t = text(&again);
        assert!(t.starts_with(INSTALLER));
        assert!(t.ends_with("# <<< pearl tools <<<\nexport B=2\n"));
        assert!(t.contains("export A=1\n\n# >>> pearl >>>"));
    }

    #[test]
    fn a_folder_that_is_gone_leaves_the_block() {
        let first = edit(b"", &["/t/tools/ffmpeg", "/t/tools/sox"], false);
        let dirs = vec![b"/t/tools/sox".to_vec()];
        let e = edit_rc(&first.content, &dirs, false, &|d| d == b"/t/tools/sox").unwrap();
        let t = text(&e);
        assert!(!t.contains("ffmpeg") && t.contains("'/t/tools/sox'"));
        // nothing is left: the block goes
        let e = edit_rc(&first.content, &[], false, &|_| false).unwrap();
        assert_eq!(e.content, b"");
    }

    #[test]
    fn a_folder_named_elsewhere_is_not_added_again() {
        let old = b"export PATH=\"/t/tools/sox:$PATH\"\n# /t/tools/ffmpeg\nexport PATH=/t/tools/ffmpeg-old:$PATH\n";
        let e = edit(old, &["/t/tools/sox", "/t/tools/ffmpeg"], false);
        // sox is named, ffmpeg only in a comment and as a longer name
        assert_eq!(e.added, [false, true]);
        assert!(text(&e).contains("'/t/tools/ffmpeg'"));
        assert!(!text(&e).contains("'/t/tools/sox'"));
        assert!(names_dir(b"PATH=/t/tools/ffmpeg/:$PATH", b"/t/tools/ffmpeg"));
        assert!(!names_dir(b"PATH=/y/t/tools/ffmpeg:$PATH", b"/t/tools/ffmpeg"));
        assert!(!names_dir(b"PATH=/t/tools/ffmpeg/bin:$PATH", b"/t/tools/ffmpeg"));
    }

    #[test]
    fn content_that_is_not_utf8_is_kept() {
        let mut old = b"# caf\xe9 \xff\xfe\n".to_vec();
        old.extend_from_slice(b"export X=1");
        let e = edit(&old, &["/t/x"], false);
        assert!(e.content.starts_with(&old));
        let again = edit(&e.content, &["/t/y"], false);
        assert!(again.content.starts_with(&old));
        assert!(again.content.windows(5).any(|w| w == b"'/t/x"));
    }

    #[test]
    fn paths_are_quoted() {
        let dir = "/t/my 'tools'/ffmpeg";
        assert_eq!(sh_quote(dir.as_bytes()), b"'/t/my '\\''tools'\\''/ffmpeg'");
        assert_eq!(fish_quote(b"/a'b\\c"), b"'/a\\'b\\\\c'");
        for fish in [false, true] {
            let e = edit(b"", &[dir, "/t/o'k"], fish);
            // the folders come back out of the block, and a second run changes nothing
            let again = edit(&e.content, &[dir, "/t/o'k"], fish);
            assert_eq!(again.content, e.content, "fish: {fish}");
            assert_eq!(again.added, [false, false]);
            let line = block_line(dir.as_bytes(), fish);
            assert_eq!(line_dir(&line, fish).as_deref(), Some(dir.as_bytes()));
        }
        assert_eq!(
            block_line(b"/t/a b", true),
            b"contains -- '/t/a b' $PATH; or set -gx PATH '/t/a b' $PATH".to_vec()
        );
    }

    #[test]
    fn a_block_without_an_end_is_refused() {
        let err = edit_rc(b"# >>> pearl tools >>>\nsomething\n", &[b"/x".to_vec()], false, &|_| true);
        assert!(err.is_err());
        assert!(edit_rc(b"", &[b"/x\ny".to_vec()], false, &|_| true).is_err());
    }

    #[test]
    fn lines_of_the_block_that_are_not_ours_are_kept() {
        let old = b"# >>> pearl tools >>>\n# my note\nexport KEEP=1\n# <<< pearl tools <<<\n";
        let e = edit(old, &["/t/x"], false);
        let t = text(&e);
        assert!(t.contains("# my note\nexport KEEP=1\ncase"));
        assert_eq!(t.matches("# <<< pearl tools <<<").count(), 1);
    }

    #[test]
    fn the_startup_file_follows_the_shell() {
        let home = Path::new("/h");
        assert_eq!(rc_file(Some("/usr/bin/zsh"), home, false), (PathBuf::from("/h/.zshrc"), false));
        assert_eq!(rc_file(Some("/bin/bash"), home, false), (PathBuf::from("/h/.bashrc"), false));
        assert_eq!(rc_file(Some("/bin/bash"), home, true), (PathBuf::from("/h/.bash_profile"), false));
        assert_eq!(
            rc_file(Some("/usr/bin/fish"), home, true),
            (PathBuf::from("/h/.config/fish/conf.d/pearl-tools.fish"), true)
        );
        assert_eq!(rc_file(Some("/bin/dash"), home, false), (PathBuf::from("/h/.profile"), false));
        assert_eq!(rc_file(None, home, false), (PathBuf::from("/h/.profile"), false));
    }

    #[cfg(unix)]
    #[test]
    fn a_linked_startup_file_is_edited_in_place() {
        let dir = std::env::temp_dir().join(format!("pearl-pathenv-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("dots")).unwrap();
        std::fs::write(dir.join("dots/zshrc"), "export A=1\n").unwrap();
        std::os::unix::fs::symlink("dots/zshrc", dir.join(".zshrc")).unwrap();
        let target = resolve_link(&dir.join(".zshrc"));
        assert_eq!(target, dir.join("dots/zshrc"));
        write_atomic(&target, b"export A=2\n").unwrap();
        assert!(std::fs::symlink_metadata(dir.join(".zshrc")).unwrap().file_type().is_symlink());
        assert_eq!(std::fs::read(dir.join(".zshrc")).unwrap(), b"export A=2\n");
        // a file that does not exist yet gets its folder
        write_atomic(&dir.join("new/conf.d/p.fish"), b"x\n").unwrap();
        assert_eq!(std::fs::read(dir.join("new/conf.d/p.fish")).unwrap(), b"x\n");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_powershell_script_takes_the_folders_from_the_environment() {
        // the folders are never part of the script text
        assert!(PS_SCRIPT.contains("$env:PEARL_TOOLS_DIRS"));
        assert!(PS_SCRIPT.contains(PS_ENV));
        assert!(PS_SCRIPT.contains("DoNotExpandEnvironmentNames"));
        assert!(PS_SCRIPT.contains("-ieq"));
        assert!(PS_SCRIPT.contains("'ExpandString'"));
        assert!(PS_SCRIPT.contains("Send-EnvironmentChange"));
        assert!(PS_SCRIPT.is_ascii());
        let args = ps_args(Path::new("C:\\t\\a b.ps1"));
        assert_eq!(args.last().unwrap(), "C:\\t\\a b.ps1");
        assert!(args.iter().any(|a| a == "-File") && args.iter().any(|a| a == "-NoProfile"));
        assert!(!args.iter().any(|a| a == "-Command"));
    }

    #[test]
    fn the_powershell_answer() {
        assert_eq!(parse_ps_output("added 0\r\npresent 1\r\n", 2), Ok(vec![true, false]));
        assert!(parse_ps_output("added 0\n", 2).is_err());
        assert!(parse_ps_output("", 1).is_err());
        assert_eq!(parse_ps_output("noise\nadded 1\npresent 0\nadded 9\n", 2), Ok(vec![false, true]));
    }
}
