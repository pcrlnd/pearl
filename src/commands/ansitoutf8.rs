use crate::markup::escape;
use crate::{cli, reprintln, ui};
use encoding_rs::Encoding;
use std::path::{Path, PathBuf};

pub static SPEC: cli::Spec = cli::Spec {
    name: "ansitoutf8",
    about: "convert ANSI (Windows-1250) text files to UTF-8",
    args: &[cli::Arg::new("INPUT", &["input file(s)"]).multiple()],
    opts: &[
        cli::Opt::val("-o", "--output", "DIR", &["output folder, created if missing"]).default("utf8"),
        cli::Opt::val("-e", "--encoding", "ENCODING", &["the ANSI code page, any WHATWG label", "(e.g. [bold color(231)]windows-1252[/bold color(231)])"])
            .default("windows-1250"),
    ],
    notes: &[],
};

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
    let data: Vec<u8> = if !bytes.is_ascii() && std::str::from_utf8(&bytes).is_ok() {
        ui::warn(&format!("{} is already UTF-8, copied as is", ui::name(input)));
        bytes
    } else {
        let (text, _) = enc.decode_without_bom_handling(&bytes);
        text.into_owned().into_bytes()
    };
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
    let outdir = PathBuf::from(m.value("--output").unwrap_or("utf8"));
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
