//! Terminal size.

/// Width of the console: `COLUMNS`, else the terminal, else 80.
pub fn console_width() -> usize {
    if let Some(columns) = std::env::var("COLUMNS")
        .ok()
        .filter(|c| !c.is_empty() && c.bytes().all(|b| b.is_ascii_digit()))
        .and_then(|c| c.parse::<usize>().ok())
    {
        return columns;
    }
    terminal_size::terminal_size_of(std::io::stdout())
        .or_else(|| terminal_size::terminal_size_of(std::io::stderr()))
        .map_or(80, |(w, _)| usize::from(w.0))
}
