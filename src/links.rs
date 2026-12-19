//! URL and HTML helpers of `fastgrab`: parsing and joining http(s) URLs, the links of a directory
//! listing, and the (untrusted) names of the files to write.

use std::collections::HashSet;
use std::fmt;

/// An http(s) URL without credentials or fragment. The path and query are percent-encoded.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Url {
    pub https: bool,
    /// Lower case; an IPv6 address keeps its brackets.
    pub host: String,
    pub port: u16,
    /// Starts with `/`.
    pub path: String,
    pub query: Option<String>,
}

impl Url {
    fn default_port(https: bool) -> u16 {
        if https { 443 } else { 80 }
    }

    /// `scheme://host:port`, the port always there: what credentials are tied to.
    pub fn origin(&self) -> String {
        format!("{}://{}:{}", if self.https { "https" } else { "http" }, self.host, self.port)
    }

    /// The host, with the port if it is not the default one.
    pub fn host_label(&self) -> String {
        if self.port == Url::default_port(self.https) {
            self.host.clone()
        } else {
            format!("{}:{}", self.host, self.port)
        }
    }

    /// The URL with `reference` (an `href` or a `Location`) resolved against it; `None` if that
    /// is not an http(s) URL.
    pub fn join(&self, reference: &str) -> Option<Url> {
        let reference = reference.trim();
        let reference = reference.split('#').next().unwrap_or("");
        if reference.is_empty() {
            return Some(self.clone());
        }
        if let Some(scheme_end) = scheme_end(reference) {
            let scheme = &reference[..scheme_end];
            let rest = &reference[scheme_end + 1..];
            if !(scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https")) || !rest.starts_with("//") {
                return None;
            }
            return parse(reference).ok().map(|p| p.url);
        }
        if reference.starts_with("//") {
            return parse(&format!("{}:{reference}", if self.https { "https" } else { "http" })).ok().map(|p| p.url);
        }
        let (path_part, query) = match reference.split_once('?') {
            Some((p, q)) => (p, Some(q)),
            None => (reference, None),
        };
        let (path, query) = if path_part.is_empty() {
            (self.path.clone(), query.map(encode_unsafe))
        } else if path_part.starts_with('/') {
            (path_part.to_owned(), query.map(encode_unsafe))
        } else {
            let dir_end = self.path.rfind('/').map_or(0, |i| i + 1);
            (format!("{}{path_part}", &self.path[..dir_end]), query.map(encode_unsafe))
        };
        Some(Url { path: remove_dot_segments(&encode_unsafe(&path)), query, ..self.clone() })
    }
}

impl fmt::Display for Url {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}://{}", if self.https { "https" } else { "http" }, self.host)?;
        if self.port != Url::default_port(self.https) {
            write!(f, ":{}", self.port)?;
        }
        write!(f, "{}", self.path)?;
        if let Some(q) = &self.query {
            write!(f, "?{q}")?;
        }
        Ok(())
    }
}

/// The index of the `:` of a leading `scheme:`.
fn scheme_end(s: &str) -> Option<usize> {
    let mut chars = s.char_indices();
    let (_, first) = chars.next()?;
    if !first.is_ascii_alphabetic() {
        return None;
    }
    for (i, c) in chars {
        match c {
            ':' => return Some(i),
            c if c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.') => {}
            _ => return None,
        }
    }
    None
}

/// A URL with the `user:password@` of it, percent-decoded.
pub struct Parsed {
    pub url: Url,
    pub login: Option<(String, String)>,
}

/// `input` with the part before the last `@` of its authority hidden: safe to print.
pub fn redact(input: &str) -> String {
    let Some(i) = input.find("://") else { return input.to_owned() };
    let rest = &input[i + 3..];
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    match rest[..end].rfind('@') {
        Some(at) => format!("{}://***@{}", &input[..i], &rest[at + 1..]),
        None => input.to_owned(),
    }
}

/// Parses an http(s) URL: the fragment is dropped, the `user:password@` is split off and
/// decoded, the path and query are normalised (dot segments removed, unsafe characters encoded).
pub fn parse(input: &str) -> Result<Parsed, String> {
    let input = input.trim();
    let safe = redact(input);
    let Some(i) = input.find("://") else {
        return Err(format!("not an http or https URL: {safe}"));
    };
    let scheme = input[..i].to_ascii_lowercase();
    let https = match scheme.as_str() {
        "http" => false,
        "https" => true,
        _ => return Err(format!("only http and https URLs are supported, not {scheme}: {safe}")),
    };
    let rest = input[i + 3..].split('#').next().unwrap_or("");
    let auth_end = rest.find(['/', '?']).unwrap_or(rest.len());
    let (authority, tail) = rest.split_at(auth_end);
    let (userinfo, hostport) = match authority.rfind('@') {
        Some(at) => (Some(&authority[..at]), &authority[at + 1..]),
        None => (None, authority),
    };
    let (host, port) = if let Some(inner) = hostport.strip_prefix('[') {
        let close = inner.find(']').ok_or_else(|| format!("bad host in {safe}"))?;
        let host = &inner[..close];
        if host.is_empty() || !host.bytes().all(|b| b.is_ascii_hexdigit() || b == b':' || b == b'.') {
            return Err(format!("bad host in {safe}"));
        }
        let port = inner[close + 1..].strip_prefix(':');
        if !inner[close + 1..].is_empty() && port.is_none() {
            return Err(format!("bad host in {safe}"));
        }
        (format!("[{}]", host.to_ascii_lowercase()), port)
    } else {
        let (host, port) = match hostport.rsplit_once(':') {
            Some((h, p)) => (h, Some(p)),
            None => (hostport, None),
        };
        if host.is_empty() {
            return Err(format!("no host in {safe}"));
        }
        if !host.is_ascii() {
            return Err(format!("internationalized host names are not supported, use the punycode form: {safe}"));
        }
        if !host.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_')) {
            return Err(format!("bad host in {safe}"));
        }
        (host.to_ascii_lowercase(), port)
    };
    let port = match port {
        None | Some("") => Url::default_port(https),
        Some(p) => match p.parse::<u16>() {
            Ok(n) if n > 0 && p.bytes().all(|b| b.is_ascii_digit()) => n,
            _ => return Err(format!("bad port in {safe}")),
        },
    };
    let login = userinfo.map(|u| match u.split_once(':') {
        Some((user, pass)) => (decode_lossy(user), decode_lossy(pass)),
        None => (decode_lossy(u), String::new()),
    });
    let (path, query) = match tail.split_once('?') {
        Some((p, q)) => (p, Some(q)),
        None => (tail, None),
    };
    let path = if path.is_empty() { "/".to_owned() } else { path.to_owned() };
    let url = Url {
        https,
        host,
        port,
        path: remove_dot_segments(&encode_unsafe(&path)),
        query: query.map(encode_unsafe),
    };
    Ok(Parsed { url, login })
}

fn hex_value(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Percent-decodes `s` to bytes (a bad `%` stays as it is).
pub fn decode(s: &str) -> Vec<u8> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%'
            && i + 2 < b.len()
            && let (Some(h), Some(l)) = (hex_value(b[i + 1]), hex_value(b[i + 2]))
        {
            out.push(h * 16 + l);
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    out
}

pub fn decode_lossy(s: &str) -> String {
    String::from_utf8_lossy(&decode(s)).into_owned()
}

/// Encodes what must not stand in a URL (controls, space, non-ASCII, `"<>\^`{|}`) as `%XX`
/// and keeps the `%XX` that is there already, so nothing is encoded twice.
pub fn encode_unsafe(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = String::with_capacity(b.len());
    for (i, &c) in b.iter().enumerate() {
        let valid_escape = c == b'%' && i + 2 < b.len() && hex_value(b[i + 1]).is_some() && hex_value(b[i + 2]).is_some();
        let unsafe_byte = c <= 0x20 || c >= 0x7f || matches!(c, b'"' | b'<' | b'>' | b'\\' | b'^' | b'`' | b'{' | b'|' | b'}');
        if unsafe_byte || (c == b'%' && !valid_escape) {
            out.push_str(&format!("%{c:02X}"));
        } else {
            out.push(c as char);
        }
    }
    out
}

/// Whether a path segment is `.` or `..` (also written with `%2e`): `Some(false)` is `.`.
fn dot_kind(seg: &str) -> Option<bool> {
    match seg.to_ascii_lowercase().as_str() {
        "." | "%2e" => Some(false),
        ".." | ".%2e" | "%2e." | "%2e%2e" => Some(true),
        _ => None,
    }
}

/// RFC 3986 dot segment removal of a path that starts with `/`.
fn remove_dot_segments(path: &str) -> String {
    let segs: Vec<&str> = path.split('/').collect();
    let last = segs.len() - 1;
    let mut out: Vec<&str> = Vec::new();
    for (i, seg) in segs.iter().enumerate().skip(1) {
        match dot_kind(seg) {
            Some(false) => {
                if i == last {
                    out.push("");
                }
            }
            Some(true) => {
                out.pop();
                if i == last {
                    out.push("");
                }
            }
            None => out.push(seg),
        }
    }
    format!("/{}", out.join("/"))
}

/// Whether `path` is inside the directory `dir` (ends in `/`), compared percent-decoded: not the
/// directory itself, no `.` or `..` in what follows (`%2e%2e%2f` included).
pub fn below(dir: &str, path: &str) -> bool {
    let (dir, path) = (decode(dir), decode(path));
    if !dir.ends_with(b"/") || !path.starts_with(&dir) {
        return false;
    }
    let rest = &path[dir.len()..];
    !rest.is_empty() && rest.split(|&c| c == b'/' || c == b'\\').all(|seg| seg != b"." && seg != b"..")
}

// --- HTML ---

fn decode_entities(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        rest = &rest[i..];
        let decoded = rest[1..].find(';').filter(|&n| n <= 10).and_then(|n| {
            let name = &rest[1..1 + n];
            let c = match name {
                "amp" => Some('&'),
                "lt" => Some('<'),
                "gt" => Some('>'),
                "quot" => Some('"'),
                "apos" => Some('\''),
                "nbsp" => Some('\u{a0}'),
                _ => {
                    let num = name.strip_prefix('#')?;
                    let code = match num.strip_prefix(['x', 'X']) {
                        Some(h) => u32::from_str_radix(h, 16).ok()?,
                        None => num.parse().ok()?,
                    };
                    char::from_u32(code).filter(|&c| c != '\0')
                }
            }?;
            Some((c, n + 2))
        });
        match decoded {
            Some((c, len)) => {
                out.push(c);
                rest = &rest[len..];
            }
            None => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

/// The position after the first `needle` (lower case) at or after `from`, ignoring case.
fn find_ci(b: &[u8], from: usize, needle: &[u8]) -> Option<usize> {
    (from..b.len().saturating_sub(needle.len() - 1)).find(|&i| b[i..i + needle.len()].eq_ignore_ascii_case(needle))
}

/// The attributes of the tag whose name ended at `j`: its `href` and the position after `>`.
fn tag_attributes(html: &str, mut j: usize) -> (Option<String>, usize) {
    let b = html.as_bytes();
    let mut href = None;
    loop {
        while j < b.len() && (b[j].is_ascii_whitespace() || b[j] == b'/') {
            j += 1;
        }
        if j >= b.len() {
            // a tag cut off by the end of the page is dropped
            return (None, b.len());
        }
        if b[j] == b'>' {
            return (href, j + 1);
        }
        let start = j;
        if b[j] == b'=' {
            j += 1;
        }
        while j < b.len() && !b[j].is_ascii_whitespace() && !matches!(b[j], b'=' | b'>' | b'/') {
            j += 1;
        }
        let name = &html[start..j];
        while j < b.len() && b[j].is_ascii_whitespace() {
            j += 1;
        }
        let mut value = "";
        if j < b.len() && b[j] == b'=' {
            j += 1;
            while j < b.len() && b[j].is_ascii_whitespace() {
                j += 1;
            }
            if j < b.len() && (b[j] == b'"' || b[j] == b'\'') {
                let quote = b[j];
                let from = j + 1;
                let to = b[from..].iter().position(|&c| c == quote).map_or(b.len(), |p| from + p);
                value = &html[from..to];
                j = (to + 1).min(b.len());
            } else {
                let from = j;
                while j < b.len() && !b[j].is_ascii_whitespace() && b[j] != b'>' {
                    j += 1;
                }
                value = &html[from..j];
            }
        }
        if href.is_none() && name.eq_ignore_ascii_case("href") {
            href = Some(decode_entities(value));
        }
    }
}

/// The `href` of every `<a>` tag, in order. Comments, `<script>` and `<style>` are skipped.
pub fn hrefs(html: &str) -> Vec<String> {
    let b = html.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while let Some(p) = b[i..].iter().position(|&c| c == b'<') {
        i += p;
        if b[i..].starts_with(b"<!--") {
            i = find_ci(b, i + 4, b"-->").map_or(b.len(), |e| e + 3);
            continue;
        }
        match b.get(i + 1) {
            Some(b'/' | b'!' | b'?') => {
                i = b[i..].iter().position(|&c| c == b'>').map_or(b.len(), |e| i + e + 1);
                continue;
            }
            Some(c) if c.is_ascii_alphabetic() => {}
            _ => {
                i += 1;
                continue;
            }
        }
        let start = i + 1;
        let mut j = start;
        while j < b.len() && !b[j].is_ascii_whitespace() && !matches!(b[j], b'/' | b'>') {
            j += 1;
        }
        let name = html[start..j].to_ascii_lowercase();
        let (href, end) = tag_attributes(html, j);
        i = end;
        match name.as_str() {
            "a" => out.extend(href),
            "script" | "style" => {
                let close = format!("</{name}");
                i = find_ci(b, i, close.as_bytes()).unwrap_or(b.len());
            }
            _ => {}
        }
        if i >= b.len() {
            break;
        }
    }
    out
}

/// What a directory listing links to.
pub struct Listing {
    /// The files, without duplicates, in the order of the page.
    pub files: Vec<Url>,
    /// How many different subfolders it links to (they are not followed).
    pub folders: usize,
}

/// The files `html` (the listing at `base`, whose path ends in `/`) links to: same origin, below
/// the directory, no `?` links, no fragments.
pub fn listing_files(base: &Url, html: &str) -> Listing {
    let mut files = Vec::new();
    let mut seen = HashSet::new();
    let mut folders = HashSet::new();
    for href in hrefs(html) {
        let href = href.trim();
        let href = href.split('#').next().unwrap_or("");
        if href.is_empty() || href.contains('?') {
            continue;
        }
        let Some(url) = base.join(href) else { continue };
        if url.origin() != base.origin() || url.query.is_some() || !below(&base.path, &url.path) {
            continue;
        }
        if decode(&url.path).ends_with(b"/") {
            folders.insert(url.to_string());
        } else if seen.insert(url.to_string()) {
            files.push(url);
        }
    }
    Listing { files, folders: folders.len() }
}

// --- names ---

/// Whether `content_type` is `text/html` (parameters ignored).
pub fn is_html(content_type: &str) -> bool {
    content_type.split(';').next().is_some_and(|t| t.trim().eq_ignore_ascii_case("text/html"))
}

/// What `Content-Disposition` says.
#[derive(Debug, PartialEq, Eq)]
pub struct Disposition {
    pub attachment: bool,
    pub filename: Option<String>,
}

fn split_params(value: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let (mut start, mut quoted, mut escaped) = (0, false, false);
    for (i, c) in value.char_indices() {
        match c {
            _ if escaped => escaped = false,
            '\\' if quoted => escaped = true,
            '"' => quoted = !quoted,
            ';' if !quoted => {
                parts.push(&value[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    parts.push(&value[start..]);
    parts
}

fn unquote(value: &str) -> String {
    let value = value.trim();
    let Some(inner) = value.strip_prefix('"') else { return value.to_owned() };
    let mut out = String::new();
    let mut chars = inner.chars();
    while let Some(c) = chars.next() {
        match c {
            // only `\"` and `\\` are escapes: a Windows path keeps its backslashes (cut later)
            '\\' => match chars.clone().next() {
                Some(n @ ('"' | '\\')) => {
                    out.push(n);
                    chars.next();
                }
                _ => out.push('\\'),
            },
            '"' => break,
            c => out.push(c),
        }
    }
    out
}

/// `UTF-8''%E2%82%AC%20rates` (RFC 8187); only UTF-8 and ISO-8859-1.
fn ext_value(value: &str) -> Option<String> {
    let mut parts = value.trim().splitn(3, '\'');
    let charset = parts.next()?;
    parts.next()?;
    let bytes = decode(parts.next()?);
    if charset.eq_ignore_ascii_case("utf-8") {
        String::from_utf8(bytes).ok()
    } else if charset.eq_ignore_ascii_case("iso-8859-1") {
        Some(bytes.iter().map(|&b| b as char).collect())
    } else {
        None
    }
}

/// Parses a `Content-Disposition` header: `filename*` (UTF-8) wins over `filename`.
pub fn parse_disposition(value: &str) -> Disposition {
    let parts = split_params(value);
    let attachment = parts.first().is_some_and(|t| t.trim().eq_ignore_ascii_case("attachment"));
    let (mut star, mut plain) = (None, None);
    for part in parts.iter().skip(1) {
        let Some((name, v)) = part.split_once('=') else { continue };
        match name.trim().to_ascii_lowercase().as_str() {
            "filename*" if star.is_none() => star = ext_value(&unquote(v)),
            "filename" if plain.is_none() => plain = Some(unquote(v)),
            _ => {}
        }
    }
    Disposition { attachment, filename: star.or(plain) }
}

/// A `Content-Range` header.
#[derive(Debug, PartialEq, Eq)]
pub struct ContentRange {
    pub range: Option<(u64, u64)>,
    pub total: Option<u64>,
}

/// `bytes 0-0/1234`, `bytes */0`, `bytes 5-9/*`.
pub fn parse_content_range(value: &str) -> Option<ContentRange> {
    let rest = value.trim();
    let (unit, rest) = rest.split_once(char::is_whitespace)?;
    if !unit.eq_ignore_ascii_case("bytes") {
        return None;
    }
    let (range, total) = rest.trim().split_once('/')?;
    let total = match total.trim() {
        "*" => None,
        t => Some(t.parse().ok()?),
    };
    let range = match range.trim() {
        "*" => None,
        r => {
            let (a, b) = r.split_once('-')?;
            let (a, b): (u64, u64) = (a.trim().parse().ok()?, b.trim().parse().ok()?);
            if a > b {
                return None;
            }
            Some((a, b))
        }
    };
    Some(ContentRange { range, total })
}

/// Suffixes of the files the downloaders write next to the download (curl's part file, aria2's
/// control file): a download can't be named so.
const PART_SUFFIX: &str = ".pearl-part";
const CONTROL_SUFFIX: &str = ".aria2";

/// The longest file name kept, in bytes (file systems allow 255, the part and state suffixes come on top).
const NAME_MAX: usize = 200;

/// A file name that is safe to create in the output folder, out of what a server or a URL
/// says: only the last component of a path, no control characters, and on Windows no
/// `<>:"|?*`, trailing dots or spaces or device names.
pub fn sanitize_name(raw: &str, windows: bool) -> Result<String, String> {
    let last = raw.split(['/', '\\']).rfind(|c| !c.is_empty()).unwrap_or("");
    let mut name: String = last
        .chars()
        .map(|c| if c.is_control() || (windows && "<>:\"|?*".contains(c)) { '_' } else { c })
        .collect();
    if windows {
        name = name.trim_end_matches(['.', ' ']).to_owned();
    }
    if name.is_empty() || name == "." || name == ".." {
        return Err("the server and the URL give no usable file name".to_owned());
    }
    if name.ends_with(PART_SUFFIX) || name.ends_with(CONTROL_SUFFIX) {
        return Err(format!("the file name {name} is reserved for the downloaders"));
    }
    if windows {
        let stem = name.split('.').next().unwrap_or("").trim_end().to_ascii_uppercase();
        let reserved = matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$")
            || ((stem.starts_with("COM") || stem.starts_with("LPT")) && stem.len() == 4 && stem.as_bytes()[3].is_ascii_digit());
        if reserved {
            name.insert(0, '_');
        }
    }
    if name.len() > NAME_MAX {
        let ext = name.rfind('.').filter(|&i| i > 0 && name.len() - i <= 20).map_or("", |i| &name[i..]).to_owned();
        let mut cut = NAME_MAX - ext.len();
        while !name.is_char_boundary(cut) {
            cut -= 1;
        }
        name = format!("{}{ext}", &name[..cut]);
    }
    Ok(name)
}

/// The name of the last non-empty path segment of `path`, percent-decoded.
pub fn path_name(path: &str) -> String {
    let segment = path.rsplit('/').find(|s| !s.is_empty()).unwrap_or("");
    decode_lossy(segment)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn url(s: &str) -> Url {
        parse(s).unwrap().url
    }

    fn join(base: &str, r: &str) -> String {
        url(base).join(r).map_or_else(|| "none".to_owned(), |u| u.to_string())
    }

    #[test]
    fn parsing_and_normalising() {
        assert_eq!(url("HTTP://Example.COM/a/./b/../c?x=1#frag").to_string(), "http://example.com/a/c?x=1");
        assert_eq!(url("https://example.com").to_string(), "https://example.com/");
        assert_eq!(url("https://example.com:443/x").to_string(), "https://example.com/x");
        assert_eq!(url("http://example.com:8080/x").to_string(), "http://example.com:8080/x");
        assert_eq!(url("http://example.com:8080/x").origin(), "http://example.com:8080");
        assert_eq!(url("http://example.com/x").origin(), "http://example.com:80");
        assert_eq!(url("http://[::1]:81/x").to_string(), "http://[::1]:81/x");
        assert_eq!(url("http://h/a b/é?q=a b").to_string(), "http://h/a%20b/%C3%A9?q=a%20b");
        // no double encoding, a lone % is encoded
        assert_eq!(url("http://h/a%20b%zz/100%").to_string(), "http://h/a%20b%25zz/100%25");
        assert_eq!(url("http://h/a/../../b").path, "/b");
        assert_eq!(url("http://h/a/%2E%2e/b").path, "/b");
        assert_eq!(url("http://h/dir/..").path, "/");
        assert_eq!(url("http://h/dir/.").path, "/dir/");
        assert_eq!(url("http://h/a//b").path, "/a//b");
        for bad in ["ftp://h/x", "h/x", "file:///x", "http:///x", "http://h:0/", "http://h:99999/", "http://h ost/", "http://hé/"] {
            assert!(parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn credentials_are_split_off_and_never_echoed() {
        let p = parse("https://us%40er:p%3Ass%2Fw@Host.example:8443/dir/f.bin").unwrap();
        assert_eq!(p.login, Some(("us@er".to_owned(), "p:ss/w".to_owned())));
        assert_eq!(p.url.to_string(), "https://host.example:8443/dir/f.bin");
        assert_eq!(parse("http://user@h/x").unwrap().login, Some(("user".to_owned(), String::new())));
        assert_eq!(parse("http://u:p@w@h/x").unwrap().login, Some(("u".to_owned(), "p@w".to_owned())));
        assert!(parse("http://h/x").unwrap().login.is_none());
        let err = parse("ftp://user:secret@h/x").err().unwrap();
        assert!(!err.contains("secret") && !err.contains("user"), "{err}");
        let err = parse("http://user:secret@h:99999/x").err().unwrap();
        assert!(!err.contains("secret"), "{err}");
        assert_eq!(redact("http://user:secret@h/x@y"), "http://***@h/x@y");
        assert_eq!(redact("http://h/x@y"), "http://h/x@y");
        // credentials in a redirect or a link are dropped
        let joined = url("http://h/x").join("http://u:p@other/y").unwrap();
        assert_eq!(joined.to_string(), "http://other/y");
    }

    #[test]
    fn joining() {
        let base = "http://h/dir/sub/page.html?a=1";
        assert_eq!(join(base, "file.txt"), "http://h/dir/sub/file.txt");
        assert_eq!(join(base, "./file.txt"), "http://h/dir/sub/file.txt");
        assert_eq!(join(base, "../file.txt"), "http://h/dir/file.txt");
        assert_eq!(join(base, "../../../../file.txt"), "http://h/file.txt");
        assert_eq!(join(base, "/root.txt"), "http://h/root.txt");
        assert_eq!(join(base, "//other/x.txt"), "http://other/x.txt");
        assert_eq!(join("https://h/a/", "//other/x"), "https://other/x");
        assert_eq!(join(base, "https://o.example/x#f"), "https://o.example/x");
        assert_eq!(join(base, "x.txt#frag"), "http://h/dir/sub/x.txt");
        assert_eq!(join(base, "?C=N;O=D"), "http://h/dir/sub/page.html?C=N;O=D");
        assert_eq!(join(base, "#top"), "http://h/dir/sub/page.html?a=1");
        assert_eq!(join(base, "sub dir/a b.txt"), "http://h/dir/sub/sub%20dir/a%20b.txt");
        assert_eq!(join(base, "a%20b.txt"), "http://h/dir/sub/a%20b.txt");
        assert_eq!(join(base, "mailto:x@y"), "none");
        assert_eq!(join(base, "javascript:void(0)"), "none");
        assert_eq!(join(base, "ftp://h/x"), "none");
        assert_eq!(join("http://h/dir/", "sub/"), "http://h/dir/sub/");
        assert_eq!(join("http://h/dir/", "."), "http://h/dir/");
        assert_eq!(join("http://h/dir/", ".."), "http://h/");
        assert_eq!(join("http://h/dir", "x"), "http://h/x");
    }

    #[test]
    fn entities_and_attributes() {
        let html = r#"<A HREF="a&amp;b.txt">1</A> <a class=x href='it&#39;s.txt'>2</a>
            <a href=plain.txt>3</a> <a
            href = "&#x41;&#66;.txt" >4</a> <a href="&bogus; &amp.txt">5</a> <a name=x>6</a>"#;
        assert_eq!(hrefs(html), ["a&b.txt", "it's.txt", "plain.txt", "AB.txt", "&bogus; &amp.txt"]);
    }

    #[test]
    fn comments_scripts_and_styles_are_ignored() {
        let html = r#"<!-- <a href="no1.txt">x</a> --><a href="yes1.txt">y</a>
            <script>var s = '<a href="no2.txt">'; if (a < b) {}</script>
            <STYLE>a::after { content: '<a href="no3.txt">' }</STYLE>
            <a href="yes2.txt">z</a><p>1 < 2 and <3</p><a href="yes3.txt"
            "#;
        assert_eq!(hrefs(html), ["yes1.txt", "yes2.txt"]);
        assert_eq!(hrefs("<a href=\"unterminated"), Vec::<String>::new());
        assert!(hrefs("").is_empty());
        assert!(hrefs("<").is_empty() && hrefs("<a").is_empty() && hrefs("<a href=").is_empty());
    }

    const NGINX: &str = r#"<html>
<head><title>Index of /files/</title></head>
<body>
<h1>Index of /files/</h1><hr><pre><a href="../">../</a>
<a href="Some%20Folder/">Some Folder/</a>                                       01-Jan-2025 10:00                   -
<a href="a%20file%20%26%20more.mkv">a file &amp; more.mkv</a>                       01-Jan-2025 10:00           123456
<a href="caf%C3%A9.txt">caf&#233;.txt</a>                                          01-Jan-2025 10:00               12
<a href="hash%23tag.bin">hash#tag.bin</a>                                          01-Jan-2025 10:00               12
</pre><hr></body>
</html>"#;

    const APACHE: &str = r#"<!DOCTYPE HTML PUBLIC "-//W3C//DTD HTML 3.2 Final//EN">
<html>
 <head><title>Index of /files</title></head>
 <body>
<h1>Index of /files</h1>
  <table>
   <tr><th valign="top"><img src="/icons/blank.gif" alt="[ICO]"></th><th><a href="?C=N;O=D">Name</a></th><th><a href="?C=M;O=A">Last modified</a></th><th><a href="?C=S;O=A">Size</a></th><th><a href="?C=D;O=A">Description</a></th></tr>
   <tr><th colspan="5"><hr></th></tr>
<tr><td valign="top"><img src="/icons/back.gif" alt="[PARENTDIR]"></td><td><a href="/">Parent Directory</a></td><td>&nbsp;</td><td align="right">  - </td><td>&nbsp;</td></tr>
<tr><td valign="top"><img src="/icons/folder.gif" alt="[DIR]"></td><td><a href="sub/">sub/</a></td><td align="right">2025-01-01 10:00  </td><td align="right">  - </td><td>&nbsp;</td></tr>
<tr><td valign="top"><img src="/icons/movie.gif" alt="[VID]"></td><td><a href="movie.mkv">movie.mkv</a></td><td align="right">2025-01-01 10:00  </td><td align="right">1.0G</td><td>&nbsp;</td></tr>
<tr><td valign="top"><img src="/icons/text.gif" alt="[TXT]"></td><td><a href="notes.txt">notes.txt</a></td><td align="right">2025-01-01 10:00  </td><td align="right">1.2K</td><td>&nbsp;</td></tr>
   <tr><th colspan="5"><hr></th></tr>
</table>
<address>Apache/2.4.58 (Ubuntu) Server at example.com Port 80</address>
<a href="http://other.example/ad.html">ad</a>
</body></html>"#;

    const CADDY: &str = r#"<!DOCTYPE html><html><body>
<header><h1><a href="/">host</a>/<a href="/files/">files</a>/</h1></header>
<table><tr><th><a href="?sort=namedirfirst&order=desc">Name</a></th></tr>
<tr><td><a href=".."><span>Up</span></a></td></tr>
<tr><td><a href="./folder/"><span class="name">folder</span></a></td></tr>
<tr><td><a href="./report%202025.pdf"><span class="name">report 2025.pdf</span></a></td></tr>
<tr><td><a href="./data.bin"><span class="name">data.bin</span></a></td></tr>
<tr><td><a href="./data.bin"><span class="name">dup</span></a></td></tr>
</table><footer><a href="https://caddyserver.com">Caddy</a></footer></body></html>"#;

    fn names(l: &Listing) -> Vec<String> {
        l.files.iter().map(|u| u.to_string()).collect()
    }

    #[test]
    fn nginx_listing() {
        let l = listing_files(&url("http://h/files/"), NGINX);
        assert_eq!(
            names(&l),
            [
                "http://h/files/a%20file%20%26%20more.mkv",
                "http://h/files/caf%C3%A9.txt",
                "http://h/files/hash%23tag.bin"
            ]
        );
        assert_eq!(l.folders, 1);
        assert_eq!(path_name(&l.files[0].path), "a file & more.mkv");
        assert_eq!(path_name(&l.files[2].path), "hash#tag.bin");
    }

    #[test]
    fn apache_listing() {
        let l = listing_files(&url("http://h/files/"), APACHE);
        assert_eq!(names(&l), ["http://h/files/movie.mkv", "http://h/files/notes.txt"]);
        assert_eq!(l.folders, 1);
        // no trailing slash in the base path of the directory: not a listing, nothing below it
        assert!(listing_files(&url("http://h/files"), APACHE).files.is_empty());
    }

    #[test]
    fn caddy_listing() {
        let l = listing_files(&url("http://h/files/"), CADDY);
        assert_eq!(names(&l), ["http://h/files/report%202025.pdf", "http://h/files/data.bin"]);
        assert_eq!(l.folders, 1);
    }

    #[test]
    fn listing_scope() {
        let html = r##"
            <a href="/dirx/file1">a</a> <a href="/dir/file2">b</a> <a href="/dir/">c</a> <a href="/dir">d</a>
            <a href="/dir/../etc/passwd">e</a> <a href="/dir/%2e%2e/etc/passwd">f</a>
            <a href="/dir/..%2fetc%2fpasswd">g</a> <a href="/dir/%2e%2e%2fetc">h</a>
            <a href="/dir/sub/%2E%2E/%2e%2e/x">i</a> <a href="/dir/a/..\..\x">j</a>
            <a href="/dir/deep/file3">k</a> <a href="http://other/dir/file4">l</a>
            <a href="https://h/dir/file5">m</a> <a href="http://h:81/dir/file6">n</a>
            <a href="http://H/dir/file7#x">o</a> <a href="//h/dir/file8">p</a>
            <a href="file9?x=1">q</a> <a href="mailto:a@b">r</a> <a href="#top">s</a> <a href="">t</a>
            <a href="/dir/folder%2f">u</a> <a href="file2">dup</a>
        "##;
        let l = listing_files(&url("http://h/dir/"), html);
        assert_eq!(
            names(&l),
            [
                "http://h/dir/file2",
                "http://h/dir/deep/file3",
                "http://h/dir/file7",
                "http://h/dir/file8"
            ]
        );
        // the folder `/dir/folder%2f` (the page itself and `/dir/` are not below the directory)
        assert_eq!(l.folders, 1);
        assert!(below("/dir/", "/dir/a"));
        assert!(!below("/dir/", "/dir/"));
        assert!(!below("/dir/", "/dirx/a"));
        assert!(!below("/dir/", "/dir/%2e%2e%2fa"));
        assert!(!below("/dir/", "/dir/a%5c..%5cb"));
        assert!(!below("/dir", "/dir/a"));
        assert!(below("/di%72/", "/dir/a"));
    }

    #[test]
    fn sanitising_names() {
        let ok = |s: &str| sanitize_name(s, false).unwrap();
        assert_eq!(ok("file.bin"), "file.bin");
        assert_eq!(ok("../../x"), "x");
        assert_eq!(ok("..\\..\\x.txt"), "x.txt");
        assert_eq!(ok("/etc/passwd"), "passwd");
        assert_eq!(ok("dir/"), "dir");
        assert_eq!(ok("a\u{0}b\nc"), "a_b_c");
        assert_eq!(ok(" lead and trail "), " lead and trail ");
        for bad in ["", ".", "..", "../", "a/..", "/", "x.pearl-part", "y.aria2"] {
            assert!(sanitize_name(bad, false).is_err(), "{bad:?}");
        }
        assert!(sanitize_name("../..", true).is_err());
        let w = |s: &str| sanitize_name(s, true).unwrap();
        assert_eq!(w("a<b>c:d\"e|f?g*h"), "a_b_c_d_e_f_g_h");
        assert_eq!(w("name. . "), "name");
        assert_eq!(w("con"), "_con");
        assert_eq!(w("NUL.txt"), "_NUL.txt");
        assert_eq!(w("com1.tar.gz"), "_com1.tar.gz");
        assert_eq!(w("lpt9"), "_lpt9");
        assert_eq!(w("com10"), "com10");
        assert_eq!(w("console.txt"), "console.txt");
        assert!(sanitize_name("...", true).is_err());
        // long names keep the extension
        let long = format!("{}.mkv", "é".repeat(300));
        let cut = ok(&long);
        assert!(cut.len() <= NAME_MAX && cut.ends_with(".mkv"), "{}", cut.len());
        assert_eq!(path_name("/a/b%20c/"), "b c");
        assert_eq!(path_name("/"), "");
        assert_eq!(path_name("/x/%2e%2e%2f"), "../");
    }

    #[test]
    fn content_disposition() {
        let d = parse_disposition("attachment; filename=\"a b.txt\"");
        assert_eq!(d, Disposition { attachment: true, filename: Some("a b.txt".to_owned()) });
        let d = parse_disposition("inline; filename=plain.txt");
        assert_eq!(d, Disposition { attachment: false, filename: Some("plain.txt".to_owned()) });
        // filename* wins, whatever the order
        let d = parse_disposition("attachment; filename=\"fallback.txt\"; filename*=UTF-8''%E2%82%AC%20rates.txt");
        assert_eq!(d.filename.as_deref(), Some("\u{20ac} rates.txt"));
        let d = parse_disposition("attachment; filename*=UTF-8''r%C3%A9sum%C3%A9.pdf; filename=\"resume.pdf\"");
        assert_eq!(d.filename.as_deref(), Some("r\u{e9}sum\u{e9}.pdf"));
        let d = parse_disposition("attachment; filename*=iso-8859-1'en'caf%E9.txt");
        assert_eq!(d.filename.as_deref(), Some("caf\u{e9}.txt"));
        // an unknown charset falls back to filename
        let d = parse_disposition("attachment; filename*=koi8-r''x; filename=\"y.txt\"");
        assert_eq!(d.filename.as_deref(), Some("y.txt"));
        // quotes, escapes and semicolons inside quotes
        let d = parse_disposition(r#"attachment; filename="a;b \"c\".txt"; size=3"#);
        assert_eq!(d.filename.as_deref(), Some("a;b \"c\".txt"));
        let d = parse_disposition("ATTACHMENT;FILENAME=\"../../x\"");
        assert!(d.attachment);
        assert_eq!(sanitize_name(&d.filename.unwrap(), false).unwrap(), "x");
        let d = parse_disposition(r#"attachment; filename="..\..\evil.txt""#);
        assert_eq!(d.filename.as_deref(), Some(r"..\..\evil.txt"));
        assert_eq!(sanitize_name(&d.filename.unwrap(), false).unwrap(), "evil.txt");
        let d = parse_disposition(r#"attachment; filename="C:\dir\a\\b.txt""#);
        assert_eq!(d.filename.as_deref(), Some(r"C:\dir\a\b.txt"));
        let d = parse_disposition("attachment");
        assert_eq!(d, Disposition { attachment: true, filename: None });
        assert!(is_html("text/html; charset=utf-8") && is_html("TEXT/HTML") && !is_html("text/plain") && !is_html("application/octet-stream"));
    }

    #[test]
    fn content_range() {
        assert_eq!(parse_content_range("bytes 0-0/1234"), Some(ContentRange { range: Some((0, 0)), total: Some(1234) }));
        assert_eq!(parse_content_range("bytes 5-9/*"), Some(ContentRange { range: Some((5, 9)), total: None }));
        assert_eq!(parse_content_range("bytes */0"), Some(ContentRange { range: None, total: Some(0) }));
        assert_eq!(parse_content_range("Bytes  10-20 / 30"), Some(ContentRange { range: Some((10, 20)), total: Some(30) }));
        for bad in ["", "bytes", "bytes 5-3/10", "items 0-1/2", "bytes 0-1", "bytes a-b/c", "bytes 0-1/x", "0-1/2"] {
            assert_eq!(parse_content_range(bad), None, "{bad}");
        }
    }
}
