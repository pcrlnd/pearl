//! Shared HTTP helpers: the agent and a throttled byte progress line.

use std::io::{Read, Write};
use std::time::{Duration, Instant};

pub const USER_AGENT: &str = concat!("pearl/", env!("CARGO_PKG_VERSION"));

/// Agent config using rustls with ring (ureq's default provider, aws-lc, is much bigger).
fn config() -> ureq::config::ConfigBuilder<ureq::typestate::AgentScope> {
    // Deprecated only for lacking post-quantum key exchange, which ring cannot offer.
    #[allow(deprecated)]
    let provider = std::sync::Arc::new(rustls::crypto::ring::default_provider());
    ureq::Agent::config_builder()
        .tls_config(
            ureq::tls::TlsConfig::builder()
                .unversioned_rustls_crypto_provider(provider)
                .build(),
        )
        .user_agent(USER_AGENT)
        .http_status_as_error(false)
}

/// Agent for short API calls.
pub fn agent() -> ureq::Agent {
    config()
        .timeout_connect(Some(Duration::from_secs(15)))
        .timeout_recv_response(Some(Duration::from_secs(30)))
        .accept_encoding("identity")
        .build()
        .into()
}

/// Agent for big transfers: a long wait for the response is normal after an upload.
pub fn agent_long() -> ureq::Agent {
    config()
        .timeout_connect(Some(Duration::from_secs(15)))
        .timeout_recv_response(Some(Duration::from_secs(600)))
        .accept_encoding("identity")
        .build()
        .into()
}

/// Agent for `fastgrab`: it does not follow redirects (the caller does, so credentials stay
/// with their host).
pub fn agent_grab() -> ureq::Agent {
    config()
        .timeout_connect(Some(Duration::from_secs(15)))
        .timeout_recv_response(Some(Duration::from_secs(30)))
        .accept_encoding("identity")
        .max_redirects(0)
        .max_redirects_will_error(false)
        .build()
        .into()
}

/// First `max` characters of `s`, single line.
pub fn excerpt(s: &str, max: usize) -> String {
    let one: String = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if one.chars().count() > max {
        let cut: String = one.chars().take(max).collect();
        format!("{cut}...")
    } else {
        one
    }
}

pub fn format_bytes(n: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    let mut v = n as f64;
    let mut i = 0;
    while v >= 1024.0 && i < UNITS.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    if i == 0 { format!("{n} B") } else { format!("{v:.2} {}", UNITS[i]) }
}

/// A reader that prints `\r<label>: 42% 1.23 GiB / 2.92 GiB 12.3 MiB/s` to stderr
/// (about 10 updates per second) and clears the line when dropped.
pub struct Progress<R> {
    inner: R,
    label: String,
    total: u64,
    done: u64,
    start: Instant,
    last: Option<Instant>,
    shown: bool,
}

impl<R> Progress<R> {
    pub fn new(inner: R, label: &str, total: u64) -> Progress<R> {
        Progress {
            inner,
            label: label.to_string(),
            total,
            done: 0,
            start: Instant::now(),
            last: None,
            shown: false,
        }
    }

    fn draw(&mut self) {
        let secs = self.start.elapsed().as_secs_f64().max(0.001);
        let rate = self.done as f64 / secs;
        let pct = if self.total > 0 { self.done * 100 / self.total } else { 100 };
        let line = format!(
            "\r\x1b[2K{}: {pct}% {} / {} {}/s",
            self.label,
            format_bytes(self.done),
            format_bytes(self.total),
            format_bytes(rate as u64)
        );
        let mut err = std::io::stderr().lock();
        let _ = err.write_all(line.as_bytes());
        let _ = err.flush();
        self.shown = true;
    }

    /// Clears the progress line.
    pub fn clear(&mut self) {
        if self.shown {
            let mut err = std::io::stderr().lock();
            let _ = err.write_all(b"\r\x1b[2K");
            let _ = err.flush();
            self.shown = false;
        }
    }
}

impl<R: Read> Read for Progress<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = self.inner.read(buf)?;
        self.done += n as u64;
        let due = self
            .last
            .is_none_or(|t| t.elapsed() >= Duration::from_millis(100));
        if due {
            self.last = Some(Instant::now());
            self.draw();
        }
        Ok(n)
    }
}

impl<R> Drop for Progress<R> {
    fn drop(&mut self) {
        self.clear();
    }
}
