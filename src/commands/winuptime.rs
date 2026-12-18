use crate::{cli, rprintln, ui};

pub static SPEC: cli::Spec = cli::Spec {
    name: "winuptime",
    about: "show how long Windows has been running (works in WSL)",
    args: &[],
    opts: &[],
    notes: &[],
};

fn plural(n: u64, unit: &str) -> String {
    format!("{n} {unit}{}", if n == 1 { "" } else { "s" })
}

/// `3 days, 4 hours, 12 minutes, 5 seconds`; zero units are omitted.
fn format_uptime(ms: u64) -> String {
    let total = ms / 1000;
    let (d, h, mi, s) = (total / 86400, total / 3600 % 24, total / 60 % 60, total % 60);
    let mut parts = Vec::new();
    if d > 0 {
        parts.push(plural(d, "day"));
    }
    if h > 0 {
        parts.push(plural(h, "hour"));
    }
    if mi > 0 {
        parts.push(plural(mi, "minute"));
    }
    if s > 0 || parts.is_empty() {
        parts.push(plural(s, "second"));
    }
    parts.join(", ")
}

fn report(ms: u64, since: &str) -> i32 {
    rprintln!(
        "up [bold cyan]{}[/bold cyan] [dim](since {since})[/dim]",
        format_uptime(ms)
    );
    0
}

#[cfg(windows)]
pub fn run(_m: &cli::Matches) -> i32 {
    #[repr(C)]
    #[derive(Default, Clone, Copy)]
    struct FileTime {
        low: u32,
        high: u32,
    }
    #[repr(C)]
    #[derive(Default)]
    struct SystemTime {
        year: u16,
        month: u16,
        day_of_week: u16,
        day: u16,
        hour: u16,
        minute: u16,
        second: u16,
        millis: u16,
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetTickCount64() -> u64;
        fn GetSystemTimeAsFileTime(ft: *mut FileTime);
        fn FileTimeToLocalFileTime(ft: *const FileTime, local: *mut FileTime) -> i32;
        fn FileTimeToSystemTime(ft: *const FileTime, st: *mut SystemTime) -> i32;
    }
    let ms = unsafe { GetTickCount64() };
    let mut now = FileTime::default();
    unsafe { GetSystemTimeAsFileTime(&mut now) };
    let now = (u64::from(now.high) << 32) | u64::from(now.low);
    let boot = now.saturating_sub(ms.saturating_mul(10_000));
    let boot = FileTime { low: boot as u32, high: (boot >> 32) as u32 };
    let mut local = FileTime::default();
    let mut st = SystemTime::default();
    let ok = unsafe {
        FileTimeToLocalFileTime(&boot, &mut local) != 0 && FileTimeToSystemTime(&local, &mut st) != 0
    };
    if !ok {
        ui::error("cannot determine the boot time");
        return 1;
    }
    let since = format!("{:04}-{:02}-{:02} {:02}:{:02}:{:02}", st.year, st.month, st.day, st.hour, st.minute, st.second);
    report(ms, &since)
}

#[cfg(target_os = "linux")]
pub fn run(_m: &cli::Matches) -> i32 {
    use std::io::ErrorKind;
    use std::process::{Command, Stdio};

    if !crate::util::is_wsl() {
        ui::error("winuptime only works on Windows or in WSL");
        return 1;
    }
    const HINT: &str = "WSL interop must be enabled to run Windows programs";
    const FALLBACK: &str = "/mnt/c/Windows/System32/WindowsPowerShell/v1.0/powershell.exe";
    // [Environment]::TickCount64 does not exist in Windows PowerShell 5.1 (.NET Framework)
    let script = "$b = (Get-CimInstance Win32_OperatingSystem).LastBootUpTime; \
                  [int64]((Get-Date) - $b).TotalMilliseconds; $b.ToString('yyyy-MM-dd HH:mm:ss')";
    let try_run = |exe: &str| {
        Command::new(exe)
            .args(["-NoProfile", "-NonInteractive", "-Command", script])
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
    };
    let out = match try_run("powershell.exe") {
        Err(e) if e.kind() == ErrorKind::NotFound => try_run(FALLBACK),
        r => r,
    };
    let out = match out {
        Ok(o) if o.status.success() => o,
        Ok(o) => {
            ui::error(&format!("powershell.exe failed ({}); {HINT}", o.status));
            return 1;
        }
        Err(e) => {
            ui::error(&format!("cannot run powershell.exe: {e}; {HINT}"));
            return 1;
        }
    };
    let text = String::from_utf8_lossy(&out.stdout).replace('\r', "");
    let mut lines = text.lines().map(str::trim).filter(|l| !l.is_empty());
    let parsed = lines.next().and_then(|l| l.parse::<u64>().ok()).zip(lines.next());
    let Some((ms, since)) = parsed else {
        ui::error(&format!("cannot parse the output of powershell.exe; {HINT}"));
        return 1;
    };
    report(ms, since)
}

#[cfg(not(any(windows, target_os = "linux")))]
pub fn run(_m: &cli::Matches) -> i32 {
    ui::error("winuptime only works on Windows or in WSL");
    1
}
