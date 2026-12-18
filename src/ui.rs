//! Error and warning lines, and small markup helpers.

use crate::{markup, reprintln};
use std::path::Path;

/// Prints `ERROR: <msg>` to stderr. `msg_markup` is markup: escape user text.
pub fn error(msg_markup: &str) {
    reprintln!("[color(231) on red]ERROR:[/color(231) on red] {msg_markup}");
}

/// Prints the error and exits with status 1.
pub fn fail(msg_markup: &str) -> ! {
    error(msg_markup);
    std::process::exit(1);
}

#[allow(dead_code)]
/// Prints `WARNING: <msg>` to stderr. `msg_markup` is markup.
pub fn warn(msg_markup: &str) {
    reprintln!("[black on yellow]WARNING:[/black on yellow] {msg_markup}");
}

/// The file name of `p` as markup.
#[allow(dead_code)]
pub fn name(p: &Path) -> String {
    let n = p
        .file_name()
        .map_or_else(|| p.to_string_lossy(), |n| n.to_string_lossy());
    format!("[bold cyan]{}[/bold cyan]", markup::escape(&n))
}
