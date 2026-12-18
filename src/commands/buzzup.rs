use crate::{cli, markup, net, rprintln, ui};
use std::path::Path;

pub static SPEC: cli::Spec = cli::Spec {
    name: "buzzup",
    about: "upload files to buzzheavier",
    args: &[cli::Arg::new("FILE", &["file(s) to upload"]).multiple()],
    opts: &[cli::Opt::flag(
        "-v",
        "--verbose",
        &["also print the response json"],
    )],
    notes: &[],
};

/// Percent-encodes everything except unreserved characters.
fn encode(name: &str) -> String {
    let mut out = String::new();
    for b in name.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// Uploads the file; returns the response JSON text and the status.
fn upload(agent: &ureq::Agent, path: &Path, name: &str) -> Result<(u16, String), String> {
    let file = std::fs::File::open(path).map_err(|e| format!("cannot open file: {e}"))?;
    let meta = file.metadata().map_err(|e| format!("cannot read file: {e}"))?;
    if !meta.is_file() {
        return Err("not a file".to_string());
    }
    let size = meta.len();
    let mut reader = net::Progress::new(file, name, size);
    let url = format!("https://w.buzzheavier.com/{}", encode(name));
    // an explicit Content-Length makes ureq send the body as is, not chunked
    let result = agent
        .put(&url)
        .header("Content-Length", size.to_string())
        .send(ureq::SendBody::from_reader(&mut reader));
    reader.clear();
    let mut resp = result.map_err(|e| format!("request failed: {e}"))?;
    let status = resp.status().as_u16();
    let text = resp
        .body_mut()
        .read_to_string()
        .map_err(|e| format!("cannot read response: {e}"))?;
    Ok((status, text))
}

fn pretty(text: &str) -> String {
    serde_json::from_str::<serde_json::Value>(text)
        .ok()
        .and_then(|v| serde_json::to_string_pretty(&v).ok())
        .unwrap_or_else(|| text.trim().to_string())
}

pub fn run(m: &cli::Matches) -> i32 {
    let agent = net::agent_long();
    let verbose = m.flag("--verbose");
    let mut failed = false;
    for path in m.paths() {
        let name = path
            .file_name()
            .map_or_else(String::new, |n| n.to_string_lossy().into_owned());
        let (status, text) = match upload(&agent, &path, &name) {
            Ok(r) => r,
            Err(e) => {
                ui::error(&format!("{}: {}", ui::name(&path), markup::escape(&e)));
                failed = true;
                continue;
            }
        };
        let json: Option<serde_json::Value> = serde_json::from_str(&text).ok();
        let code = json
            .as_ref()
            .and_then(|j| j.get("code"))
            .and_then(|c| c.as_u64())
            .unwrap_or_else(|| u64::from(status));
        let id = json
            .as_ref()
            .and_then(|j| j.pointer("/data/id"))
            .and_then(|i| i.as_str());
        match (code, id) {
            (201, Some(id)) => {
                rprintln!(
                    "[bold cyan]{}[/bold cyan]: {}",
                    markup::escape(&name),
                    markup::escape(&format!("https://buzzheavier.com/{id}"))
                );
                if verbose {
                    eprintln!("{}", pretty(&text));
                }
            }
            _ => {
                let msg = json
                    .as_ref()
                    .and_then(|j| j.get("text").or_else(|| j.get("message")))
                    .and_then(|t| t.as_str())
                    .unwrap_or("");
                ui::error(&format!(
                    "{}: upload failed (code {code}{}{}): {}",
                    ui::name(&path),
                    if msg.is_empty() { "" } else { ", " },
                    markup::escape(msg),
                    markup::escape(&net::excerpt(&pretty(&text), 400))
                ));
                failed = true;
            }
        }
    }
    i32::from(failed)
}
