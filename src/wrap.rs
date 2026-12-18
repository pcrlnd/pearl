//! Wrapping of the help markup to the terminal width (ported from deew).

/// Column where option descriptions start in the FLAGS section.
const DESC_COL: usize = 28;
/// Continuation indent of the USAGE block.
const USAGE_INDENT: usize = 12;
/// Below this width option rows are split and descriptions indented less.
const NARROW: usize = 80;
/// Maximum width of the USAGE block.
const USAGE_MAX: usize = 80;
/// Indent used in narrow mode.
const NARROW_INDENT: usize = 4;

/// One character of a markup line: its source text and visible width.
struct Atom {
    raw: String,
    width: usize,
}

fn atoms(line: &str) -> Vec<Atom> {
    use crate::markup::{Token, tokens};
    use unicode_width::UnicodeWidthChar;
    let mut out = Vec::new();
    for token in tokens(line) {
        match token {
            Token::Text(text) => out.extend(text.chars().map(|c| Atom {
                raw: c.to_string(),
                width: c.width().unwrap_or(0),
            })),
            Token::Open(tag, _) => out.push(Atom {
                raw: format!("[{tag}]"),
                width: 0,
            }),
            Token::Close(tag) => out.push(Atom {
                raw: format!("[/{tag}]"),
                width: 0,
            }),
        }
    }
    out
}

/// Greedy wrap of `prefix` (already visible `prefix_width` wide) followed by
/// the words of `body`, breaking at spaces and indenting with `indent`.
fn wrap_line(
    prefix: &str,
    prefix_width: usize,
    body: &[Atom],
    indent: usize,
    width: usize,
    groups: bool,
) -> String {
    // words: source text and visible width; tags stay with their word
    let mut words: Vec<(String, usize)> = Vec::new();
    let mut cur = (String::new(), 0usize);
    let mut started = false;
    let mut depth = 0usize;
    for a in body {
        if groups {
            match a.raw.as_str() {
                "[" => depth += 1,
                "]" => depth = depth.saturating_sub(1),
                _ => {}
            }
        }
        // a no-break space keeps its word together (shown as a plain space)
        if a.raw == "\u{a0}" {
            cur.0.push(' ');
            cur.1 += 1;
            started = true;
            continue;
        }
        if a.raw == " " && depth > 0 {
            cur.0.push(' ');
            cur.1 += 1;
            continue;
        }
        if a.raw == " " {
            if started {
                words.push(std::mem::take(&mut cur));
                cur = (String::new(), 0);
                started = false;
            }
            continue;
        }
        cur.0.push_str(&a.raw);
        cur.1 += a.width;
        started |= a.width > 0;
    }
    if started || !cur.0.is_empty() {
        words.push(cur);
    }
    let pad = " ".repeat(indent);
    let mut out = String::from(prefix);
    let mut line_width = prefix_width;
    let mut has_word = false;
    for (text, w) in words {
        if has_word && line_width + 1 + w > width {
            out.push('\n');
            out.push_str(&pad);
            line_width = indent;
            has_word = false;
        }
        if has_word {
            out.push(' ');
            line_width += 1;
        }
        out.push_str(&text);
        line_width += w;
        has_word = true;
    }
    out
}

#[derive(Clone, Copy, PartialEq)]
enum Section {
    Other,
    Usage,
    Flags,
}

/// Wrap the help markup to `width` columns. Existing line breaks are kept;
/// only lines wider than `width` get more. Below 80 columns each option row
/// is split into its flags and an indented description.
pub(crate) fn wrap_help(text: &str, width: usize) -> String {
    let narrow = width < NARROW;
    let mut section = Section::Other;
    let mut lines: Vec<String> = Vec::new();
    for line in text.split('\n') {
        let lead = line.len() - line.trim_start_matches(' ').len();
        if line.is_empty() {
            section = Section::Other;
        } else if line.starts_with("[yellow]USAGE") {
            section = Section::Usage;
        } else if line.starts_with("[yellow]") && line.ends_with("[/yellow]:") {
            section = Section::Flags;
        }
        let full = width;
        let width = if section == Section::Usage {
            full.min(USAGE_MAX)
        } else {
            full
        };
        let at = atoms(line);
        let total: usize = at.iter().map(|a| a.width).sum();
        let (indent, option_row) = match section {
            Section::Usage => (if narrow { NARROW_INDENT } else { USAGE_INDENT }, false),
            Section::Flags if lead == 2 => (if narrow { NARROW_INDENT } else { DESC_COL }, true),
            Section::Flags if lead >= DESC_COL => {
                (if narrow { NARROW_INDENT } else { DESC_COL }, false)
            }
            _ => (lead, false),
        };
        // the flags are wider than the description column: no description on this row (no gap)
        let flags_only = option_row && {
            let visible: Vec<char> = at
                .iter()
                .filter(|a| a.width > 0)
                .flat_map(|a| a.raw.chars())
                .collect();
            !visible[lead..].windows(2).any(|w| w == [' ', ' '])
        };
        if flags_only {
            if total <= width {
                lines.push(line.to_string());
            } else {
                lines.push(wrap_line("  ", 2, &at[lead..], NARROW_INDENT, width, false));
            }
        } else if option_row && narrow {
            // split flags and description at the description column
            let mut w = 0;
            let mut split = at.len();
            for (i, a) in at.iter().enumerate() {
                if w >= DESC_COL {
                    split = i;
                    break;
                }
                w += a.width;
            }
            let flags: String = at[..split].iter().map(|a| a.raw.as_str()).collect();
            lines.push(flags.trim_end().to_string());
            lines.push(wrap_line(
                &" ".repeat(NARROW_INDENT),
                NARROW_INDENT,
                &at[split..],
                NARROW_INDENT,
                width,
                false,
            ));
        } else if option_row {
            if total <= width {
                lines.push(line.to_string());
                continue;
            }
            let mut w = 0;
            let mut split = at.len();
            for (i, a) in at.iter().enumerate() {
                if w >= DESC_COL {
                    split = i;
                    break;
                }
                w += a.width;
            }
            let prefix: String = at[..split].iter().map(|a| a.raw.as_str()).collect();
            lines.push(wrap_line(
                &prefix,
                DESC_COL,
                &at[split..],
                indent,
                width,
                false,
            ));
        } else if narrow && lead > 0 && indent != lead && section != Section::Other {
            // re-indent an existing continuation line
            let body = &at[lead..];
            lines.push(wrap_line(
                &" ".repeat(indent),
                indent,
                body,
                indent,
                width,
                section == Section::Usage,
            ));
        } else if total <= width {
            lines.push(line.to_string());
        } else {
            let body = &at[lead..];
            lines.push(wrap_line(
                &" ".repeat(lead),
                lead,
                body,
                indent,
                width,
                section == Section::Usage,
            ));
        }
    }
    lines.join("\n").replace('\u{a0}', " ")
}
