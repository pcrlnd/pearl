//! Tolerant SRT parsing and composing (behaves like Python's `srt` library).

use crate::{markup, ui};
use std::path::Path;

#[derive(Clone, Debug)]
pub struct Cue {
    pub start: i64,
    pub end: i64,
    pub content: String,
}

/// Python's `str.isupper`: at least one cased char and no lowercase chars.
pub fn is_upper(s: &str) -> bool {
    let mut cased = false;
    for c in s.chars() {
        if c.is_lowercase() {
            return false;
        }
        if c.is_uppercase() {
            cased = true;
        }
    }
    cased
}

fn parse_ts(s: &str) -> Option<i64> {
    let s = s.trim();
    let mut parts = s.split(':');
    let h = parts.next()?;
    let m = parts.next()?;
    let rest = parts.next()?;
    if parts.next().is_some() {
        return None;
    }
    let (sec, ms) = rest.split_once([',', '.'])?;
    let num = |x: &str| -> Option<i64> {
        if x.is_empty() || x.len() > 9 || !x.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        x.parse().ok()
    };
    Some(((num(h)? * 60 + num(m)?) * 60 + num(sec)?) * 1000 + num(ms)?)
}

fn parse_time_line(line: &str) -> Option<(i64, i64)> {
    let (a, b) = line.split_once("-->")?;
    // allow trailing junk (e.g. positions) after the end timestamp
    let b = b.trim().split_whitespace().next()?;
    Some((parse_ts(a)?, parse_ts(b)?))
}

pub fn parse(text: &str) -> Vec<Cue> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let text = text.replace("\r\n", "\n").replace('\r', "\n");
    let lines: Vec<&str> = text.split('\n').collect();
    let times: Vec<(usize, i64, i64)> = lines
        .iter()
        .enumerate()
        .filter_map(|(i, l)| parse_time_line(l).map(|(a, b)| (i, a, b)))
        .collect();
    let mut cues = Vec::new();
    for (k, &(t, start, end)) in times.iter().enumerate() {
        let mut stop = match times.get(k + 1) {
            Some(&(n, _, _)) => {
                let prev = lines[n - 1].trim();
                if n - 1 > t && !prev.is_empty() && prev.bytes().all(|b| b.is_ascii_digit()) {
                    n - 1
                } else {
                    n
                }
            }
            None => lines.len(),
        };
        let mut from = t + 1;
        while from < stop && lines[from].trim().is_empty() {
            from += 1;
        }
        while stop > from && lines[stop - 1].trim().is_empty() {
            stop -= 1;
        }
        cues.push(Cue { start, end, content: lines[from..stop].join("\n") });
    }
    cues
}

fn fmt_ts(ms: i64) -> String {
    let ms = ms.max(0);
    format!("{:02}:{:02}:{:02},{:03}", ms / 3_600_000, ms / 60_000 % 60, ms / 1000 % 60, ms % 1000)
}

pub fn compose(cues: &[Cue]) -> String {
    let mut out = String::new();
    for (i, c) in cues.iter().enumerate() {
        let content: Vec<&str> = c.content.lines().filter(|l| !l.trim().is_empty()).collect();
        out.push_str(&format!(
            "{}\n{} --> {}\n{}\n\n",
            i + 1,
            fmt_ts(c.start),
            fmt_ts(c.end),
            content.join("\n")
        ));
    }
    out
}

/// Reads and parses an SRT file; warns if it is not UTF-8 (decoded as Windows-1250).
pub fn read(path: &Path) -> Result<Vec<Cue>, String> {
    let bytes = std::fs::read(path)
        .map_err(|e| format!("couldn't read {}: {}", ui::name(path), markup::escape(&e.to_string())))?;
    let text = match String::from_utf8(bytes) {
        Ok(s) => s,
        Err(e) => {
            ui::warn(&format!(
                "{} is not valid UTF-8, decoding it as Windows-1250.",
                ui::name(path)
            ));
            encoding_rs::WINDOWS_1250.decode(e.as_bytes()).0.into_owned()
        }
    };
    Ok(parse(&text))
}

/// Writes UTF-8 without BOM.
pub fn write(path: &Path, cues: &[Cue]) -> Result<(), String> {
    std::fs::write(path, compose(cues))
        .map_err(|e| format!("couldn't write {}: {}", ui::name(path), markup::escape(&e.to_string())))
}
