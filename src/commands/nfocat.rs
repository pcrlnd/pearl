use crate::{cli, cp437, ui};
use crate::markup::escape;
use std::io::Write;

pub static SPEC: cli::Spec = cli::Spec {
    name: "nfocat",
    about: "print NFO files (CP437) in the terminal",
    args: &[cli::Arg::new("INPUT", &["NFO file(s)"]).multiple()],
    opts: &[],
    notes: &[],
};

pub fn run(m: &cli::Matches) -> i32 {
    let mut code = 0;
    let mut out = std::io::stdout().lock();
    for input in m.paths() {
        let bytes = match std::fs::read(&input) {
            Ok(b) => b,
            Err(e) => {
                ui::error(&format!("can't read {}: {}", ui::name(&input), escape(&e.to_string())));
                code = 1;
                continue;
            }
        };
        let text = cp437::decode_nfo(&bytes).replace("\r\n", "\n");
        if out.write_all(text.as_bytes()).is_err() {
            return code;
        }
    }
    if out.flush().is_err() {
        return code;
    }
    code
}
