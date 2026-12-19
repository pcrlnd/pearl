mod ac3;
mod cli;
mod commands;
mod config;
#[cfg(windows)]
mod console;
mod cp437;
mod dvd;
mod dovi;
mod font;
mod grab;
mod iso;
mod itunes;
mod links;
mod live;
mod markup;
mod mkv;
mod net;
mod pathenv;
mod pgs;
mod progress;
mod runners;
mod srt;
mod term;
mod tooldl;
mod toml_highlight;
mod tools;
mod ui;
mod update;
mod util;
mod wrap;

use std::ffi::OsString;

/// Edit distance between two words.
fn distance(a: &str, b: &str) -> usize {
    let b: Vec<char> = b.chars().collect();
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    for (i, ca) in a.chars().enumerate() {
        let mut cur = vec![i + 1];
        for (j, cb) in b.iter().enumerate() {
            let cost = usize::from(ca != *cb);
            cur.push((prev[j] + cost).min(prev[j + 1] + 1).min(cur[j] + 1));
        }
        prev = cur;
    }
    prev[b.len()]
}

fn main() {
    update::cleanup_leftovers();
    let mut args = std::env::args_os().skip(1);
    let Some(first) = args.next() else {
        cli::print_top_help();
        return;
    };
    let first = first.to_string_lossy().into_owned();
    match first.as_str() {
        "-h" | "--help" => cli::print_top_help(),
        "-v" | "--version" => rprintln!("[bold cyan]pearl[/bold cyan] {}", cli::VERSION),
        "-u" | "--update" => update::run(),
        "-gc" | "--generate-config" => config::generate_asking(),
        "-c" | "--config" => config::show(),
        s if s.starts_with('-') => cli::top_usage_error(&format!(
            "unrecognized arguments: {}",
            markup::escape(s)
        )),
        name => {
            let Some(command) = commands::COMMANDS.iter().find(|c| c.spec.name == name) else {
                let mut msg = format!("unknown command '{}'", markup::escape(name));
                let close = commands::COMMANDS
                    .iter()
                    .filter(|c| distance(name, c.spec.name) <= 2)
                    .min_by_key(|c| distance(name, c.spec.name));
                if let Some(c) = close {
                    msg.push_str(&format!(
                        ", did you mean [bold cyan]{}[/bold cyan]?",
                        c.spec.name
                    ));
                }
                cli::top_usage_error(&msg);
            };
            let rest: Vec<OsString> = args.collect();
            std::process::exit((command.run)(&cli::parse(command.spec, rest)));
        }
    }
}
