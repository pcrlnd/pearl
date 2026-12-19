use crate::{cli, markup, net, rprintln, ui};
use std::path::Path;

pub static SPEC: cli::Spec = cli::Spec {
    name: "keksh",
    about: "upload images to kek.sh",
    args: &[cli::Arg::new("IMAGE", &["image(s) to upload"]).multiple()],
    opts: &[],
    notes: &[],
};

const URL: &str = "https://kek.sh/api/v1/posts";

pub fn content_type(path: &Path) -> &'static str {
    let ext = path
        .extension()
        .map(|e| e.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    match ext.as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "bmp" => "image/bmp",
        _ => "application/octet-stream",
    }
}

pub fn boundary() -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    format!("----pearl{nanos:x}{:x}", std::process::id())
}

fn multipart(boundary: &str, file_name: &str, ctype: &str, data: &[u8]) -> Vec<u8> {
    let safe: String = file_name
        .chars()
        .map(|c| if matches!(c, '"' | '\r' | '\n') { '_' } else { c })
        .collect();
    let mut body = Vec::with_capacity(data.len() + 256);
    body.extend_from_slice(
        format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"{safe}\"\r\nContent-Type: {ctype}\r\n\r\n"
        )
        .as_bytes(),
    );
    body.extend_from_slice(data);
    body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    body
}

/// Uploads the bytes as a file with the given name and content type.
pub fn upload_bytes(agent: &ureq::Agent, data: &[u8], file_name: &str, ctype: &str) -> Result<String, String> {
    let boundary = boundary();
    let body = multipart(&boundary, file_name, ctype, data);
    let mut resp = agent
        .post(URL)
        .header("Content-Type", format!("multipart/form-data; boundary={boundary}"))
        .send(&body[..])
        .map_err(|e| format!("request failed: {e}"))?;
    let status = resp.status().as_u16();
    let text = resp
        .body_mut()
        .read_to_string()
        .map_err(|e| format!("cannot read response: {e}"))?;
    if !(200..300).contains(&status) {
        return Err(format!("HTTP {status}: {}", net::excerpt(&text, 200)));
    }
    let json: serde_json::Value = serde_json::from_str(&text)
        .map_err(|_| format!("HTTP {status}: invalid response: {}", net::excerpt(&text, 200)))?;
    match json.get("filename").and_then(|f| f.as_str()) {
        Some(f) if !f.is_empty() => Ok(format!("https://i.kek.sh/{f}")),
        _ => Err(format!("HTTP {status}: no filename in response: {}", net::excerpt(&text, 200))),
    }
}

pub(super) fn upload(agent: &ureq::Agent, path: &Path) -> Result<String, String> {
    let data = std::fs::read(path).map_err(|e| format!("cannot read file: {e}"))?;
    let file_name = path
        .file_name()
        .map_or_else(|| "file".into(), |n| n.to_string_lossy().into_owned());
    upload_bytes(agent, &data, &file_name, content_type(path))
}

pub fn run(m: &cli::Matches) -> i32 {
    let agent = net::agent_long();
    let mut failed = false;
    for path in m.paths() {
        match upload(&agent, &path) {
            Ok(url) => {
                let name = path
                    .file_name()
                    .map_or_else(String::new, |n| n.to_string_lossy().into_owned());
                rprintln!("[bold cyan]{}[/bold cyan]: {}", markup::escape(&name), markup::escape(&url));
            }
            Err(e) => {
                ui::error(&format!("{}: {}", ui::name(&path), markup::escape(&e)));
                failed = true;
            }
        }
    }
    i32::from(failed)
}
