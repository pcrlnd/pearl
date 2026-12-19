//! Talking to the server for `pearl fastgrab`: requests that follow redirects by hand (so a login
//! never goes to another host), the logins (asked for once per origin), and probing a URL to find
//! out whether it is a file or a directory listing and what the file is like. The downloading
//! itself is done by aria2c or curl (see `runners.rs`).

use crate::links::{self, Url};
use crate::markup::escape;
use crate::{net, reprint, reprintln};
use std::collections::HashMap;
use std::io::{self, BufRead, IsTerminal, Read};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const MAX_REDIRECTS: u32 = 10;
/// Retry-After is waited for at most this long.
const RETRY_AFTER_MAX: Duration = Duration::from_secs(60);
/// The biggest directory listing read.
const PAGE_CAP: u64 = 32 << 20;

// --- logins ---

/// A user name and password: never printed.
pub struct Login {
    user: String,
    pass: String,
}

impl std::fmt::Debug for Login {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Login(..)")
    }
}

impl Login {
    pub fn new(user: String, pass: String) -> Login {
        Login { user, pass }
    }

    fn header(&self) -> String {
        format!("Basic {}", base64(format!("{}:{}", self.user, self.pass).as_bytes()))
    }
}

fn base64(data: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let n = chunk.iter().enumerate().fold(0u32, |n, (i, &b)| n | u32::from(b) << (16 - 8 * i));
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(TABLE[(n >> (18 - 6 * i) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// The logins, tied to the origin (scheme, host and port) they are for.
pub struct Creds {
    logins: Mutex<HashMap<String, Arc<Login>>>,
    /// One question at a time.
    prompt: Mutex<()>,
}

impl Creds {
    pub fn new() -> Creds {
        Creds { logins: Mutex::new(HashMap::new()), prompt: Mutex::new(()) }
    }

    /// Uses `login` for everything on the origin of `url`.
    pub fn set(&self, url: &Url, login: Login) {
        self.logins.lock().expect("logins").insert(url.origin(), Arc::new(login));
    }

    fn get(&self, origin: &str) -> Option<Arc<Login>> {
        self.logins.lock().expect("logins").get(origin).cloned()
    }

    /// The user name and password to use for `url`: only what is tied to its origin.
    pub fn login_for(&self, url: &Url) -> Option<(String, String)> {
        self.get(&url.origin()).map(|l| (l.user.clone(), l.pass.clone()))
    }

    /// The server answered 401 for `url`. `tried` is the login that was sent (if any). Makes
    /// sure there is a new login for the origin, asking for it (once) in a terminal.
    fn ask(&self, url: &Url, tried: Option<&Arc<Login>>) -> Result<(), String> {
        let _one_at_a_time = self.prompt.lock().expect("prompt");
        let host = url.host_label();
        match (self.get(&url.origin()), tried) {
            (Some(now), Some(tried)) if Arc::ptr_eq(&now, tried) => {
                return Err(format!("the login for {host} was refused (HTTP 401)"));
            }
            (Some(_), _) => return Ok(()),
            (None, Some(_)) => return Err(format!("the login for {host} was refused (HTTP 401)")),
            (None, None) => {}
        }
        if !io::stdin().is_terminal() {
            return Err(format!(
                "{host} asks for a login (HTTP 401): put it in the URL, {}://user:password@{host}/",
                if url.https { "https" } else { "http" }
            ));
        }
        reprint!("Username for {}: ", escape(&host));
        let mut user = String::new();
        io::stdin().lock().read_line(&mut user).map_err(|e| format!("cannot read the user name: {e}"))?;
        let user = user.trim_end_matches(['\r', '\n']).to_owned();
        if user.is_empty() {
            return Err(format!("no user name given for {host}"));
        }
        reprint!("Password for {}: ", escape(&host));
        let pass = rpassword::read_password();
        reprintln!("");
        let pass = pass.map_err(|e| format!("cannot read the password: {e}"))?;
        self.set(url, Login::new(user, pass));
        Ok(())
    }
}

// --- requests ---

/// Why a request failed, and what to do about it.
#[derive(Debug)]
pub enum ReqErr {
    /// The server is busy (429, 503) or refuses connections: back off, use fewer connections.
    Busy { wait: Option<Duration>, why: String },
    /// A network error or a server error that may pass: try again.
    Retry(String),
    /// Another answer than the one needed (4xx).
    Status(u16),
    /// Will not get better.
    Fatal(String),
}

fn status_text(code: u16) -> String {
    match ureq::http::StatusCode::from_u16(code).ok().and_then(|s| s.canonical_reason()) {
        Some(reason) => format!("HTTP {code} {reason}"),
        None => format!("HTTP {code}"),
    }
}

impl ReqErr {
    pub fn text(&self) -> String {
        match self {
            ReqErr::Busy { why, .. } => why.clone(),
            ReqErr::Retry(s) | ReqErr::Fatal(s) => s.clone(),
            ReqErr::Status(code) => status_text(*code),
        }
    }
}

fn map_error(e: ureq::Error) -> ReqErr {
    match e {
        ureq::Error::Io(e) if e.kind() == io::ErrorKind::ConnectionRefused => {
            ReqErr::Busy { wait: None, why: "connection refused".to_owned() }
        }
        ureq::Error::Io(_) | ureq::Error::Timeout(_) | ureq::Error::ConnectionFailed => ReqErr::Retry(e.to_string()),
        e => ReqErr::Fatal(e.to_string()),
    }
}

/// `Retry-After` in seconds, at most a minute.
fn retry_after(value: Option<&str>) -> Option<Duration> {
    let secs: u64 = value?.trim().parse().ok()?;
    Some(Duration::from_secs(secs).min(RETRY_AFTER_MAX))
}

/// An answer to a request.
pub struct Reply {
    pub status: u16,
    /// Where it came from, after the redirects.
    pub url: Url,
    resp: ureq::http::Response<ureq::Body>,
}

impl Reply {
    pub fn header(&self, name: &str) -> Option<String> {
        self.resp.headers().get(name).map(|v| String::from_utf8_lossy(v.as_bytes()).trim().to_owned())
    }

    fn content_length(&self) -> Option<u64> {
        self.header("content-length")?.parse().ok()
    }

    pub fn into_body(self) -> ureq::Body {
        self.resp.into_body()
    }

    /// The error of an answer that is not the one wanted.
    pub fn fail(&self) -> ReqErr {
        match self.status {
            429 | 503 => ReqErr::Busy { wait: retry_after(self.header("retry-after").as_deref()), why: status_text(self.status) },
            408 | 500..=599 => ReqErr::Retry(status_text(self.status)),
            code => ReqErr::Status(code),
        }
    }
}

pub struct Client {
    agent: ureq::Agent,
    pub creds: Creds,
}

impl Client {
    pub fn new() -> Client {
        Client { agent: net::agent_grab(), creds: Creds::new() }
    }

    /// GET `url` (with a `Range` and an `If-Range` if given), following up to 10 redirects. The
    /// login of an origin is sent only to that origin, so it never goes to another host, port or
    /// scheme (not from https to http either). A 401 asks for a login (once per origin).
    pub fn get(&self, url: &Url, range: Option<(u64, u64)>, if_range: Option<&str>) -> Result<Reply, ReqErr> {
        let mut cur = url.clone();
        let mut redirects = 0;
        loop {
            let resp = loop {
                let login = self.creds.get(&cur.origin());
                let mut req = self.agent.get(cur.to_string());
                if let Some(login) = &login {
                    req = req.header("Authorization", login.header());
                }
                if let Some((a, b)) = range {
                    req = req.header("Range", format!("bytes={a}-{b}"));
                }
                if let Some(v) = if_range {
                    req = req.header("If-Range", v);
                }
                let resp = req.call().map_err(map_error)?;
                if resp.status().as_u16() == 401 {
                    self.creds.ask(&cur, login.as_ref()).map_err(ReqErr::Fatal)?;
                    continue;
                }
                break resp;
            };
            let status = resp.status().as_u16();
            if matches!(status, 301 | 302 | 303 | 307 | 308) {
                redirects += 1;
                if redirects > MAX_REDIRECTS {
                    return Err(ReqErr::Fatal("too many redirects".to_owned()));
                }
                let location = resp.headers().get("location").map(|v| String::from_utf8_lossy(v.as_bytes()).into_owned());
                let next = location.as_deref().and_then(|l| cur.join(l));
                cur = next.ok_or_else(|| ReqErr::Fatal("the server redirects to something that is not an http(s) URL".to_owned()))?;
                continue;
            }
            let reply = Reply { status, url: cur, resp };
            if (200..300).contains(&status)
                && let Some(enc) = reply.header("content-encoding")
                && !enc.eq_ignore_ascii_case("identity")
            {
                return Err(ReqErr::Fatal(format!("the server compressed the data ({enc}) although it was asked not to")));
            }
            return Ok(reply);
        }
    }
}

// --- probing ---

/// What a file is like on the server.
#[derive(Clone, Debug)]
pub struct FileInfo {
    /// Where the probe ended up, after the redirects.
    pub final_url: Url,
    /// The name to save it as, already safe to use.
    pub name: String,
    /// `None`: not known.
    pub size: Option<u64>,
    /// Whether the server answers range requests (and said the size).
    pub ranged: bool,
    pub etag: Option<String>,
    pub last_modified: Option<String>,
}

pub enum Probed {
    Listing { url: Url, html: String },
    File(FileInfo),
}

fn read_page(reply: Reply) -> Result<String, ReqErr> {
    if reply.content_length().is_some_and(|n| n > PAGE_CAP) {
        return Err(ReqErr::Fatal("the page is bigger than 32 MiB".to_owned()));
    }
    let mut bytes = Vec::new();
    reply
        .into_body()
        .into_reader()
        .take(PAGE_CAP + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| ReqErr::Retry(e.to_string()))?;
    if bytes.len() as u64 > PAGE_CAP {
        return Err(ReqErr::Fatal("the page is bigger than 32 MiB".to_owned()));
    }
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

/// Reads and drops the (tiny) body so the connection can be used again.
fn drain(reply: Reply) {
    let _ = io::copy(&mut reply.into_body().into_reader().take(1 << 16), &mut io::sink());
}

fn probe_once(client: &Client, url: &Url) -> Result<Probed, ReqErr> {
    let plain = url.path.ends_with('/');
    let reply = client.get(url, (!plain).then_some((0, 0)), None)?;
    let final_url = reply.url.clone();
    let content_type = reply.header("content-type").unwrap_or_default();
    let disposition = reply.header("content-disposition").map(|v| links::parse_disposition(&v));
    let attachment = disposition.as_ref().is_some_and(|d| d.attachment);
    let listing = final_url.path.ends_with('/') && links::is_html(&content_type) && !attachment;
    let etag = reply.header("etag");
    let last_modified = reply.header("last-modified");
    let (size, ranged) = match reply.status {
        200 | 206 if listing => {
            let reply = if reply.status == 206 {
                // only the first byte of the page came: get all of it
                drop(reply);
                let all = client.get(&final_url, None, None)?;
                if all.status != 200 {
                    return Err(all.fail());
                }
                all
            } else {
                reply
            };
            return Ok(Probed::Listing { url: final_url, html: read_page(reply)? });
        }
        206 => {
            let range = reply.header("content-range").and_then(|v| links::parse_content_range(&v));
            let total = match range {
                Some(links::ContentRange { range: Some((0, 0)), total }) => total,
                _ => return Err(ReqErr::Fatal("the server sent an unexpected Content-Range".to_owned())),
            };
            drain(reply);
            (total, total.is_some())
        }
        200 => (reply.content_length(), false),
        416 => {
            let total = reply.header("content-range").and_then(|v| links::parse_content_range(&v)).and_then(|r| r.total);
            if total != Some(0) {
                return Err(ReqErr::Fatal("the server says the range is not satisfiable".to_owned()));
            }
            (Some(0), false)
        }
        _ => return Err(reply.fail()),
    };
    // Content-Disposition, else the name in the URL it ended up at, else the one asked for
    let from_path = |u: &Url| Some(links::path_name(&u.path)).filter(|n| !n.is_empty() && !u.path.ends_with('/'));
    let raw = disposition
        .and_then(|d| d.filename)
        .filter(|n| !n.trim().is_empty())
        .or_else(|| from_path(&final_url))
        .or_else(|| from_path(url))
        .unwrap_or_default();
    let name = links::sanitize_name(&raw, cfg!(windows)).map_err(ReqErr::Fatal)?;
    Ok(Probed::File(FileInfo { final_url, name, size, ranged, etag, last_modified }))
}

/// Asks the server what `url` is: a directory listing or a file (and what the file is like).
/// Busy servers and network errors are tried again a few times.
pub fn probe(client: &Client, url: &Url) -> Result<Probed, String> {
    let mut tries = 0;
    loop {
        match probe_once(client, url) {
            Ok(p) => return Ok(p),
            Err(e @ (ReqErr::Busy { .. } | ReqErr::Retry(_))) => {
                tries += 1;
                if tries >= 4 {
                    return Err(e.text());
                }
                let wait = match &e {
                    ReqErr::Busy { wait: Some(w), .. } => *w,
                    _ => Duration::from_secs(1 << (tries - 1)),
                };
                std::thread::sleep(wait);
            }
            Err(e) => return Err(e.text()),
        }
    }
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn basic_auth_header() {
        assert_eq!(Login::new("user".into(), "pass".into()).header(), "Basic dXNlcjpwYXNz");
        assert_eq!(base64(b""), "");
        assert_eq!(base64(b"f"), "Zg==");
        assert_eq!(base64(b"fo"), "Zm8=");
        assert_eq!(base64(b"foo"), "Zm9v");
        assert_eq!(base64(b"foob"), "Zm9vYg==");
        assert_eq!(base64("a:\u{e9}".as_bytes()), "YTrDqQ==");
        assert_eq!(format!("{:?}", Login::new("u".into(), "secret".into())), "Login(..)");
    }

    #[test]
    fn a_login_is_asked_for_once_and_never_leaks() {
        let creds = Creds::new();
        let url = links::parse("https://files.example:8443/x").unwrap().url;
        // stdin is not a terminal under `cargo test`
        if !io::stdin().is_terminal() {
            let err = creds.ask(&url, None).unwrap_err();
            assert!(err.contains("https://user:password@files.example:8443/"), "{err}");
        }
        creds.set(&url, Login::new("u".into(), "secret".into()));
        let tried = creds.get(&url.origin()).unwrap();
        let err = creds.ask(&url, Some(&tried)).unwrap_err();
        assert!(err.contains("refused") && !err.contains("secret"), "{err}");
        // someone else set a new one meanwhile: use that
        let old = tried;
        creds.set(&url, Login::new("u".into(), "other".into()));
        assert!(creds.ask(&url, Some(&old)).is_ok());
        assert_eq!(creds.login_for(&url), Some(("u".to_owned(), "other".to_owned())));
        // tied to the origin: not another port, scheme or host
        for other in ["https://files.example/x", "http://files.example:8443/x", "https://evil.example:8443/x"] {
            let other = links::parse(other).unwrap().url;
            assert!(creds.login_for(&other).is_none(), "{other}");
        }
    }

    #[test]
    fn retry_after_and_status_text() {
        assert_eq!(retry_after(Some("5")), Some(Duration::from_secs(5)));
        assert_eq!(retry_after(Some(" 3600 ")), Some(Duration::from_secs(60)));
        assert_eq!(retry_after(Some("Wed, 21 Oct 2015 07:28:00 GMT")), None);
        assert_eq!(retry_after(None), None);
        assert_eq!(status_text(404), "HTTP 404 Not Found");
        assert_eq!(status_text(599), "HTTP 599");
    }
}
