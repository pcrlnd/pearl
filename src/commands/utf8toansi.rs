use crate::markup::escape;
use crate::{cli, reprintln, ui};
use encoding_rs::{Encoding, EncoderResult};
use std::path::{Path, PathBuf};

pub static SPEC: cli::Spec = cli::Spec {
    name: "utf8toansi",
    about: "convert UTF-8 text files to ANSI (Windows-1250)",
    args: &[cli::Arg::new("INPUT", &["input file(s)"]).multiple()],
    opts: &[
        cli::Opt::val("-o", "--output", "DIR", &["output folder, created if missing"]).default("ansi"),
        cli::Opt::val("-e", "--encoding", "ENCODING", &["the ANSI code page, any WHATWG label", "(e.g. [bold color(231)]windows-1252[/bold color(231)])"])
            .default("windows-1250"),
    ],
    notes: &[],
};

/// Encodes char by char; unmappable characters become `?`. Returns the bytes and the count of them.
fn encode(enc: &'static Encoding, text: &str) -> (Vec<u8>, usize) {
    let mut encoder = enc.new_encoder();
    let mut out = Vec::with_capacity(text.len());
    let mut bad = 0;
    let mut buf = [0u8; 32];
    let mut tmp = [0u8; 4];
    for c in text.chars() {
        let s: &str = c.encode_utf8(&mut tmp);
        let (res, _, written) = encoder.encode_from_utf8_without_replacement(s, &mut buf, false);
        out.extend_from_slice(&buf[..written]);
        match res {
            EncoderResult::InputEmpty => {}
            EncoderResult::Unmappable(_) => {
                bad += 1;
                out.push(b'?');
            }
            EncoderResult::OutputFull => {}
        }
    }
    let (_, _, written) = encoder.encode_from_utf8_without_replacement("", &mut buf, true);
    out.extend_from_slice(&buf[..written]);
    (out, bad)
}

fn same_file(a: &Path, b: &Path) -> bool {
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

fn convert(input: &Path, outdir: &Path, enc: &'static Encoding) -> Result<(), String> {
    let Some(file_name) = input.file_name() else {
        return Err(format!("{} is not a file", escape(&input.to_string_lossy())));
    };
    let out: PathBuf = outdir.join(file_name);
    if same_file(input, &out) {
        return Err(format!("the output would overwrite the input {}", ui::name(input)));
    }
    let bytes = std::fs::read(input).map_err(|e| format!("can't read {}: {}", ui::name(input), escape(&e.to_string())))?;
    let bytes = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(&bytes);
    let text = std::str::from_utf8(bytes).map_err(|_| format!("{} is not valid UTF-8", ui::name(input)))?;
    let (data, bad) = encode(enc, text);
    if bad > 0 {
        ui::warn(&format!(
            "{}: {bad} character(s) can't be represented in {}, replaced with ?",
            ui::name(input),
            escape(enc.name())
        ));
    }
    std::fs::write(&out, data).map_err(|e| format!("can't write {}: {}", ui::name(&out), escape(&e.to_string())))?;
    reprintln!("{} -> [bold cyan]{}[/bold cyan]", ui::name(input), escape(&out.to_string_lossy()));
    Ok(())
}

pub fn run(m: &cli::Matches) -> i32 {
    let label = m.value("--encoding").unwrap_or("windows-1250");
    let enc = match Encoding::for_label(label.as_bytes()) {
        Some(e) if e.is_ascii_compatible() && e != encoding_rs::UTF_8 => e,
        _ => cli::usage_error(
            m.spec(),
            &format!("argument -e/--encoding: unsupported encoding: '{}'", escape(label)),
        ),
    };
    let outdir = PathBuf::from(m.value("--output").unwrap_or("ansi"));
    if let Err(e) = std::fs::create_dir_all(&outdir) {
        ui::fail(&format!("can't create {}: {}", escape(&outdir.to_string_lossy()), escape(&e.to_string())));
    }
    let mut code = 0;
    for input in m.paths() {
        if let Err(e) = convert(&input, &outdir, enc) {
            ui::error(&e);
            code = 1;
        }
    }
    code
}
