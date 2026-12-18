use crate::cli;

pub static SPEC: cli::Spec = cli::Spec {
    name: "wslremount",
    about: "remount Windows drive letters under /mnt in WSL",
    args: &[cli::Arg::new(
        "DRIVE",
        &["drive letter(s), like [bold color(231)]x[/bold color(231)] or [bold color(231)]X:[/bold color(231)]"],
    )
    .multiple()],
    opts: &[cli::Opt::flag(
        "-f",
        "--force",
        &["remount even if the drive works"],
    )
    .no_config()],
    notes: &[],
};

/// `x`, `X` or `x:` -> lowercase letter.
fn parse_drive(s: &str) -> Option<char> {
    let s = s.strip_suffix(':').unwrap_or(s);
    let mut chars = s.chars();
    match (chars.next(), chars.next()) {
        (Some(c), None) if c.is_ascii_alphabetic() => Some(c.to_ascii_lowercase()),
        _ => None,
    }
}

#[cfg(not(target_os = "linux"))]
pub fn run(m: &cli::Matches) -> i32 {
    for p in m.positionals() {
        if parse_drive(&p.to_string_lossy()).is_none() {
            cli::usage_error(m.spec(), &format!("invalid drive: {}", crate::markup::escape(&p.to_string_lossy())));
        }
    }
    crate::ui::error("wslremount only works in WSL");
    1
}

#[cfg(target_os = "linux")]
pub use linux::run;

#[cfg(target_os = "linux")]
mod linux {
    use super::parse_drive;
    use crate::{cli, markup, reprintln, ui};
    use std::process::Command;

    fn is_root() -> bool {
        std::fs::read_to_string("/proc/self/status")
            .ok()
            .and_then(|s| {
                s.lines()
                    .find_map(|l| l.strip_prefix("Uid:"))
                    .and_then(|r| r.split_whitespace().nth(1).map(str::to_string))
            })
            .is_some_and(|euid| euid == "0")
    }

    /// Whether `path` is a mount point, per `/proc/self/mountinfo`.
    fn is_mounted(path: &str) -> bool {
        let Ok(info) = std::fs::read_to_string("/proc/self/mountinfo") else {
            return false;
        };
        info.lines().any(|l| {
            l.split(' ')
                .nth(4)
                .is_some_and(|mp| mp.replace("\\040", " ") == path)
        })
    }

    fn run_cmd(root: bool, args: &[&str]) -> bool {
        let mut shown = Vec::new();
        let mut cmd;
        if root {
            cmd = Command::new(args[0]);
            cmd.args(&args[1..]);
        } else {
            shown.push("sudo");
            cmd = Command::new("sudo");
            cmd.args(args);
        }
        shown.extend_from_slice(args);
        reprintln!("[color(240)]{}[/color(240)]", markup::escape(&shown.join(" ")));
        match cmd.status() {
            Ok(s) if s.success() => true,
            Ok(s) => {
                ui::error(&format!("`{}` failed ({s})", markup::escape(args[0])));
                false
            }
            Err(e) => {
                ui::error(&format!("cannot run `{}`: {e}", markup::escape(&shown[0])));
                false
            }
        }
    }

    fn remount(root: bool, letter: char, force: bool) -> bool {
        let upper = letter.to_ascii_uppercase();
        let dir = format!("/mnt/{letter}");
        let mounted = is_mounted(&dir);
        if mounted {
            if !force && std::fs::read_dir(&dir).is_ok() {
                reprintln!("drive [bold cyan]{upper}:[/bold cyan] is already mounted at {dir}");
                return true;
            }
            if !run_cmd(root, &["umount", &dir]) {
                return false;
            }
        }
        if !run_cmd(root, &["mkdir", "-p", &dir])
            || !run_cmd(root, &["mount", "-t", "drvfs", &format!("{upper}:"), &dir])
        {
            return false;
        }
        match std::fs::read_dir(&dir) {
            Ok(_) => {
                reprintln!("[bold green]mounted[/bold green] drive [bold cyan]{upper}:[/bold cyan] at {dir}");
                true
            }
            Err(e) => {
                ui::error(&format!("{dir} is not readable after mounting: {e}"));
                false
            }
        }
    }

    pub fn run(m: &cli::Matches) -> i32 {
        let mut letters = Vec::new();
        for p in m.positionals() {
            let s = p.to_string_lossy();
            match parse_drive(&s) {
                Some(c) => letters.push(c),
                None => cli::usage_error(m.spec(), &format!("invalid drive: {}", markup::escape(&s))),
            }
        }
        if !crate::util::is_wsl() {
            ui::error("wslremount only works in WSL");
            return 1;
        }
        let root = is_root();
        let force = m.flag("--force");
        let mut failed = false;
        for c in letters {
            failed |= !remount(root, c, force);
        }
        i32::from(failed)
    }
}
