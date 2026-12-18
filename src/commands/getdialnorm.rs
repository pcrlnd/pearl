use crate::{ac3, cli};

pub static SPEC: cli::Spec = cli::Spec {
    name: "getdialnorm",
    about: "show where the dialnorm of AC-3/E-AC-3 changes",
    args: &[cli::Arg::new(
        "INPUT",
        &["a .ac3/.eac3 file or any file with an AC-3/E-AC-3 track"],
    )
    .multiple()],
    opts: &[cli::Opt::val(
        "-ti",
        "--track",
        "N",
        &["audio track to read (counted from 0)"],
    )
    .default("0")],
    notes: &[
        "times are exact (milliseconds) and counted from the first audio frame; for a track in a container a container delay isn't included",
    ],
};

pub fn run(m: &cli::Matches) -> i32 {
    ac3::run_report(m, |i| format!("{} dB", i.dialnorm))
}
