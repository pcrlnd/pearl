//! Spec-driven command line parsing and the colored help.
//!
//! Every command describes itself with a static [`Spec`]; the parser and the
//! help renderer are generic, so all help pages look the same. Text in `help`,
//! `default_help` and `notes` is markup (see `markup.rs`): escape a literal
//! `[` as `\[`. Metavars and literal values are written
//! `[bold color(231)]x[/bold color(231)]`, flags `[green]-x[/green]`.

use crate::markup::escape;
use crate::{config, reprintln, rprintln, term, ui, wrap};
use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::path::PathBuf;
use std::str::FromStr;
use std::sync::OnceLock;

pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// A positional argument.
pub struct Arg {
    /// Metavar, e.g. `INPUT`.
    pub name: &'static str,
    /// Markup lines.
    pub help: &'static [&'static str],
    /// Takes all the remaining positionals (`INPUT ...`).
    pub multiple: bool,
    pub required: bool,
    /// Last positional that takes everything after the preceding positionals
    /// as it is: no option parsing, no `-h`, no glob expansion (`pearl runat TIME COMMAND ...`).
    pub rest: bool,
    /// Windows expands globs in file arguments; `false` for plain text arguments.
    pub expand: bool,
}

impl Arg {
    /// A required, single positional.
    pub const fn new(name: &'static str, help: &'static [&'static str]) -> Arg {
        Arg { name, help, multiple: false, required: true, rest: false, expand: true }
    }
    pub const fn multiple(self) -> Arg {
        Arg { multiple: true, ..self }
    }
    /// The last positional takes the rest of the command line untouched (implies `multiple`).
    pub const fn rest(self) -> Arg {
        Arg { rest: true, multiple: true, ..self }
    }
    /// A plain text argument: never expanded as a glob on Windows (`*` and `[x]` are text).
    pub const fn text(self) -> Arg {
        Arg { expand: false, ..self }
    }
    pub const fn optional(self) -> Arg {
        Arg { required: false, ..self }
    }
}

/// An option or flag.
pub struct Opt {
    /// `-m` (may be several letters like `-min`).
    pub short: Option<&'static str>,
    /// `--mode`
    pub long: &'static str,
    /// Metavar like `MODE`; `None` = flag.
    pub value: Option<&'static str>,
    pub choices: &'static [&'static str],
    /// Raw default: applied when the option is absent and shown in the help.
    pub default: Option<&'static str>,
    /// Markup shown instead of the default value (descriptive defaults); shown even if `default` is `None`.
    pub default_help: Option<&'static str>,
    /// May be given several times (values are collected).
    pub repeat: bool,
    /// Can't be set in the config (per-run options).
    pub no_config: bool,
    /// Never print the value in the help (a config value shows as `set in config`).
    pub secret: bool,
    /// Markup lines.
    pub help: &'static [&'static str],
}

#[allow(dead_code)]
impl Opt {
    const BASE: Opt = Opt {
        short: None,
        long: "",
        value: None,
        choices: &[],
        default: None,
        default_help: None,
        repeat: false,
        no_config: false,
        secret: false,
        help: &[],
    };
    /// Flag with a short form: `Opt::flag("-d", "--dither", &["..."])`.
    pub const fn flag(short: &'static str, long: &'static str, help: &'static [&'static str]) -> Opt {
        Opt { short: Some(short), long, help, ..Opt::BASE }
    }
    /// Flag with only a long form.
    pub const fn long_flag(long: &'static str, help: &'static [&'static str]) -> Opt {
        Opt { long, help, ..Opt::BASE }
    }
    /// Option with a value and a short form: `Opt::val("-m", "--mode", "MODE", &["..."])`.
    pub const fn val(
        short: &'static str,
        long: &'static str,
        metavar: &'static str,
        help: &'static [&'static str],
    ) -> Opt {
        Opt { short: Some(short), long, value: Some(metavar), help, ..Opt::BASE }
    }
    /// Option with a value and only a long form.
    pub const fn long_val(long: &'static str, metavar: &'static str, help: &'static [&'static str]) -> Opt {
        Opt { long, value: Some(metavar), help, ..Opt::BASE }
    }
    pub const fn choices(self, choices: &'static [&'static str]) -> Opt {
        Opt { choices, ..self }
    }
    pub const fn default(self, default: &'static str) -> Opt {
        Opt { default: Some(default), ..self }
    }
    pub const fn default_help(self, default_help: &'static str) -> Opt {
        Opt { default_help: Some(default_help), ..self }
    }
    pub const fn repeat(self) -> Opt {
        Opt { repeat: true, ..self }
    }
    /// Not configurable in the config file.
    pub const fn no_config(self) -> Opt {
        Opt { no_config: true, ..self }
    }

    /// The config value is a secret: the help doesn't print it.
    pub const fn secret(self) -> Opt {
        Opt { secret: true, ..self }
    }

    /// `-m/--mode` or `--mode`, as used in error messages.
    pub fn label(&self) -> String {
        match self.short {
            Some(s) => format!("{s}/{}", self.long),
            None => self.long.to_string(),
        }
    }
}

/// The description of a command.
pub struct Spec {
    /// `downmix`
    pub name: &'static str,
    /// One line, plain lowercase sentence without a trailing dot.
    pub about: &'static str,
    pub args: &'static [Arg],
    /// `-h/--help` is added automatically as the first row.
    pub opts: &'static [Opt],
    /// Markup lines printed at the end (e.g. examples), may be empty.
    pub notes: &'static [&'static str],
}

/// The parsed command line.
#[allow(dead_code)]
pub struct Matches {
    spec: &'static Spec,
    flags: HashSet<&'static str>,
    values: HashMap<&'static str, Vec<String>>,
    positionals: Vec<OsString>,
    /// Options whose value comes from the config.
    from_config: HashSet<&'static str>,
}

#[allow(dead_code)]
impl Matches {
    pub fn spec(&self) -> &'static Spec {
        self.spec
    }
    /// Whether the flag (given by its long name, e.g. `"--dither"`) was set.
    pub fn flag(&self, long: &str) -> bool {
        self.flags.contains(long)
    }
    fn opt(&self, long: &str) -> &'static Opt {
        self.spec
            .opts
            .iter()
            .find(|o| o.long == long)
            .unwrap_or_else(|| panic!("unknown option {long} in the spec of {}", self.spec.name))
    }
    /// The value of an option (the last one given, else the default).
    pub fn value(&self, long: &str) -> Option<&str> {
        match self.values.get(long) {
            Some(v) => v.last().map(String::as_str),
            None => self.opt(long).default,
        }
    }
    /// All values of a repeatable option (the default if none was given).
    pub fn values(&self, long: &str) -> Vec<&str> {
        match self.values.get(long) {
            Some(v) => v.iter().map(String::as_str).collect(),
            None => self.opt(long).default.into_iter().collect(),
        }
    }
    /// [`value`](Self::value) parsed; a bad value is a usage error (exit 2).
    pub fn parsed<T: FromStr>(&self, long: &str) -> Option<T> {
        let v = self.value(long)?;
        match v.parse::<T>() {
            Ok(t) => Some(t),
            Err(_) => usage_error(
                self.spec,
                &format!(
                    "argument {}: invalid value: '{}'",
                    self.opt(long).label(),
                    escape(v)
                ),
            ),
        }
    }
    pub fn positionals(&self) -> &[OsString] {
        &self.positionals
    }
    pub fn paths(&self) -> Vec<PathBuf> {
        self.positionals.iter().map(PathBuf::from).collect()
    }
}

// ---------------------------------------------------------------- help

/// `[bold color(231)]text[/bold color(231)]`: a metavar or literal value.
fn m(text: &str) -> String {
    format!("[bold color(231)]{text}[/bold color(231)]")
}

/// `[green]text[/green]`: a flag.
fn g(text: &str) -> String {
    format!("[green]{text}[/green]")
}

const DESC_COL: usize = 28;

/// One row: `head` (markup, `width` visible columns) and the description
/// lines. A long head puts the description on the next line.
fn row(head: &str, width: usize, desc: &[String]) -> String {
    let indent = " ".repeat(DESC_COL);
    if desc.is_empty() {
        return format!("  {head}");
    }
    let body = desc.join(&format!("\n{indent}"));
    // keep at least two spaces between the head and the description
    if width + 3 >= DESC_COL {
        format!("  {head}\n{indent}{body}")
    } else {
        format!("  {head}{}{body}", " ".repeat(DESC_COL - 2 - width))
    }
}

fn usage_opt(o: &Opt) -> String {
    let name = g(o.short.unwrap_or(o.long));
    match o.value {
        Some(v) => format!("[{name}\u{a0}{}]", m(v)),
        None => format!("[{name}]"),
    }
}

fn usage_arg(a: &Arg) -> String {
    let mut s = m(a.name);
    if a.multiple {
        s.push('\u{a0}');
        s.push_str(&m("..."));
    }
    if a.required { s } else { format!("[{s}]") }
}

fn usage_line(spec: &Spec) -> String {
    let mut parts = vec![format!(
        "[yellow]USAGE[/yellow]: [bold cyan]pearl\u{a0}{}[/bold cyan]",
        spec.name
    )];
    parts.push(format!("[{}]", g("-h")));
    parts.extend(spec.opts.iter().map(usage_opt));
    parts.extend(spec.args.iter().map(usage_arg));
    parts.join(" ")
}

fn opt_row(o: &Opt, cfg: Option<&config::Defaults>) -> String {
    let mut head = String::new();
    let mut width = 0;
    if let Some(s) = o.short {
        head.push_str(&format!("{}, ", g(s)));
        width += s.chars().count() + 2;
    }
    head.push_str(&g(o.long));
    width += o.long.chars().count();
    if let Some(v) = o.value {
        head.push(' ');
        head.push_str(&m(v));
        width += 1 + v.chars().count();
    }
    let mut desc: Vec<String> = Vec::new();
    if !o.choices.is_empty() {
        let list: Vec<String> = o.choices.iter().map(|c| m(c)).collect();
        desc.push(format!(
            "[underline magenta]options:[/underline magenta] {}",
            list.join(" / ")
        ));
    }
    let configured = cfg.and_then(|c| c.values.get(o.long));
    if configured.is_some() && o.secret {
        desc.push(format!(
            "[underline magenta]default:[/underline magenta] {}",
            m("set in config")
        ));
    } else if let Some(v) = configured {
        desc.push(format!(
            "[underline magenta]default:[/underline magenta] {} (config)",
            m(&escape(&v.join(", ")))
        ));
    } else if o.value.is_none() && cfg.is_some_and(|c| c.flags.contains(o.long)) {
        desc.push(format!("[underline magenta]config:[/underline magenta] {}", m("on")));
    } else if let Some(d) = o.default_help {
        desc.push(format!("[underline magenta]default:[/underline magenta] {d}"));
    } else if let Some(d) = o.default {
        desc.push(format!("[underline magenta]default:[/underline magenta] {}", m(d)));
    }
    desc.extend(o.help.iter().map(|l| l.to_string()));
    row(&head, width, &desc)
}

fn arg_row(a: &Arg) -> String {
    let name = if a.multiple { format!("{} ...", a.name) } else { a.name.to_string() };
    let desc: Vec<String> = a.help.iter().map(|l| l.to_string()).collect();
    row(&m(&name), name.chars().count(), &desc)
}

fn usage_text(spec: &Spec) -> String {
    format!("[bold cyan]pearl {}[/bold cyan]\n\n{}", spec.name, usage_line(spec))
}

fn help_text(spec: &Spec, cfg: Option<&config::Defaults>) -> String {
    let mut out = format!(
        "[bold cyan]pearl {}[/bold cyan]\n\n{}\n\n{}",
        spec.name,
        escape(spec.about),
        usage_line(spec)
    );
    if !spec.args.is_empty() {
        out.push_str("\n\n[yellow]ARGUMENTS[/yellow]:\n");
        out.push_str(&spec.args.iter().map(arg_row).collect::<Vec<_>>().join("\n"));
    }
    let help_row = row(
        &format!("{}, {}", g("-h"), g("--help")),
        10,
        &["show this help message.".to_string()],
    );
    let mut rows = vec![help_row];
    rows.extend(spec.opts.iter().map(|o| opt_row(o, cfg)));
    out.push_str("\n\n[yellow]FLAGS[/yellow]:\n");
    out.push_str(&rows.join("\n"));
    if !spec.notes.is_empty() {
        out.push_str("\n\n");
        out.push_str(&spec.notes.join("\n"));
    }
    out
}

fn wrapped(text: &str) -> String {
    format!(
        "[not bold white]{}[/not bold white]",
        wrap::wrap_help(text, term::console_width())
    )
}

/// Prints the help of a command to stdout (with the defaults from the
/// config); a broken config is reported after it. Returns whether the config
/// is fine.
pub fn print_help(spec: &'static Spec) -> bool {
    let cfg = config::load(spec);
    rprintln!("{}", wrapped(&help_text(spec, cfg.as_ref().ok())));
    match cfg {
        Ok(_) => true,
        Err(e) => {
            ui::error(&e);
            false
        }
    }
}

static CONFIG_SOURCE: OnceLock<(String, Vec<String>)> = OnceLock::new();

/// Adds `(from config.toml)` when the message is about an option whose value
/// came from the config.
fn with_source(msg: &str) -> String {
    if let Some((file, labels)) = CONFIG_SOURCE.get()
        && labels.iter().any(|l| msg.starts_with(&format!("argument {l}:")))
    {
        return format!("{msg} (from {})", escape(file));
    }
    msg.to_string()
}

/// Prints the USAGE block of the command and `pearl NAME: error: <msg>` to
/// stderr, then exits with 2. `msg` is markup: escape user text in it.
pub fn usage_error(spec: &Spec, msg: &str) -> ! {
    reprintln!("{}", wrapped(&usage_text(spec)));
    reprintln!(
        "[not bold white]pearl {}: error: {}[/not bold white]",
        spec.name,
        with_source(msg)
    );
    std::process::exit(2);
}

fn top_usage_text() -> String {
    format!(
        "[bold cyan]pearl[/bold cyan] {VERSION}\n\n[yellow]USAGE[/yellow]: [bold cyan]pearl[/bold cyan] \
         [{}] [{}] [{}] [{}] [{}] {} [{}\u{a0}...]",
        g("-h"),
        g("-v"),
        g("-u"),
        g("-gc"),
        g("-c"),
        m("COMMAND"),
        m("ARGS"),
    )
}

/// Prints the top-level help to stdout.
pub fn print_top_help() {
    let mut text = top_usage_text();
    text.push_str("\n\n[yellow]FLAGS[/yellow]:\n");
    let flags = [
        ("-h", "--help", "show this help message."),
        ("-v", "--version", "show the version."),
        ("-u", "--update", "update pearl to the latest release."),
        (
            "-gc",
            "--generate-config",
            "generate a config.toml next to pearl with every option, commented out",
        ),
        ("-c", "--config", "show the config location and the current config"),
    ];
    let rows: Vec<String> = flags
        .iter()
        .map(|(s, l, d)| {
            row(
                &format!("{}, {}", g(s), g(l)),
                s.len() + 2 + l.len(),
                &[d.to_string()],
            )
        })
        .collect();
    text.push_str(&rows.join("\n"));
    for group in crate::commands::Group::ALL {
        let cmds: Vec<String> = crate::commands::COMMANDS
            .iter()
            .filter(|c| c.group == group)
            .map(|c| row(&g(c.spec.name), c.spec.name.len(), &[escape(c.spec.about)]))
            .collect();
        if cmds.is_empty() {
            continue;
        }
        text.push_str(&format!("\n\n[yellow]{}[/yellow]:\n", group.heading()));
        text.push_str(&cmds.join("\n"));
    }
    text.push_str(&format!(
        "\n\nrun [bold cyan]pearl[/bold cyan] {} {} to see a command's options.",
        m("COMMAND"),
        g("-h")
    ));
    rprintln!("{}", wrapped(&text));
}

/// Prints the top-level USAGE block and `pearl: error: <msg>` to stderr, then exits with 2.
pub fn top_usage_error(msg: &str) -> ! {
    reprintln!("{}", wrapped(&top_usage_text()));
    reprintln!("[not bold white]pearl: error: {msg}[/not bold white]");
    std::process::exit(2);
}

// ---------------------------------------------------------------- parsing

/// The glob pattern for a file argument, or `None` if it has no `*` or `?`.
/// Only `*` and `?` are wildcards: `[` and `]` are ordinary characters.
#[cfg_attr(not(windows), allow(dead_code))]
fn wildcard_pattern(s: &str) -> Option<String> {
    s.contains(['*', '?']).then(|| s.replace('[', "[[]"))
}

#[cfg(windows)]
fn expand(arg: OsString) -> Vec<OsString> {
    let Some(pattern) = arg.to_str().and_then(wildcard_pattern) else {
        return vec![arg];
    };
    if std::path::Path::new(&arg).exists() {
        return vec![arg];
    }
    let options = glob::MatchOptions { case_sensitive: false, ..glob::MatchOptions::new() };
    match glob::glob_with(&pattern, options) {
        Ok(paths) => {
            let mut v: Vec<OsString> = paths.filter_map(Result::ok).map(PathBuf::into_os_string).collect();
            v.sort();
            if v.is_empty() { vec![arg] } else { v }
        }
        Err(_) => vec![arg],
    }
}

/// Applies `expand` to the positionals that are file arguments: not the rest
/// argument and not the plain text ones ([`Arg::text`]).
#[cfg_attr(not(windows), allow(dead_code))]
fn expand_positionals(
    spec: &Spec,
    positionals: Vec<OsString>,
    expand: impl Fn(OsString) -> Vec<OsString>,
) -> Vec<OsString> {
    let rest_at = rest_index(spec).unwrap_or(usize::MAX);
    positionals
        .into_iter()
        .enumerate()
        .flat_map(|(i, p)| {
            let arg = spec.args.get(i).or_else(|| spec.args.last().filter(|a| a.multiple));
            if i < rest_at && arg.is_some_and(|a| a.expand) { expand(p) } else { vec![p] }
        })
        .collect()
}

/// Why parsing stopped early.
#[derive(Debug, PartialEq)]
enum Stop {
    Help,
    /// A usage error (markup message).
    Usage(String),
}

/// Index of the positional that takes the rest of the command line, if any.
fn rest_index(spec: &Spec) -> Option<usize> {
    spec.args.iter().position(|a| a.rest)
}

/// Whether `-h`/`--help` is among the arguments the parser would look at.
fn asks_help(spec: &Spec, args: &[OsString]) -> bool {
    let Some(rest_at) = rest_index(spec) else {
        return args
            .iter()
            .take_while(|a| *a != "--")
            .any(|a| a == "-h" || a == "--help");
    };
    let mut count = 0;
    let mut only_positionals = false;
    let mut it = args.iter();
    while let Some(arg) = it.next() {
        if count == rest_at {
            return false;
        }
        let Some(s) = arg.to_str() else {
            count += 1;
            continue;
        };
        if only_positionals || s == "-" || !s.starts_with('-') {
            count += 1;
        } else if s == "--" {
            only_positionals = true;
        } else if s == "-h" || s == "--help" {
            return true;
        } else if !s.contains('=') && spec.opts.iter().any(|o| o.value.is_some() && (o.long == s || o.short == Some(s))) {
            it.next();
        }
    }
    false
}

/// The result of parsing: flags, values, options from the config, positionals.
type Parsed = (
    HashSet<&'static str>,
    HashMap<&'static str, Vec<String>>,
    HashSet<&'static str>,
    Vec<OsString>,
);

fn parse_with(
    spec: &'static Spec,
    args: Vec<OsString>,
    defaults: config::Defaults,
) -> Result<Parsed, Stop> {
    let find = |name: &str| {
        spec.opts
            .iter()
            .find(|o| o.long == name || o.short == Some(name))
    };
    let mut flags: HashSet<&'static str> = defaults.flags;
    let mut values: HashMap<&'static str, Vec<String>> = defaults.values;
    let mut from_config: HashSet<&'static str> = values.keys().copied().collect();
    let mut positionals: Vec<OsString> = Vec::new();
    let mut unknown: Vec<String> = Vec::new();
    let mut only_positionals = false;
    let rest_at = rest_index(spec);
    let mut it = args.into_iter();
    while let Some(arg) = it.next() {
        if rest_at == Some(positionals.len()) {
            // everything from here on belongs to the last positional, untouched;
            // one `--` right before it is dropped
            if arg != "--" {
                positionals.push(arg);
            }
            positionals.extend(it.by_ref());
            break;
        }
        let Some(s) = arg.to_str() else {
            positionals.push(arg);
            continue;
        };
        if only_positionals || s == "-" || !s.starts_with('-') {
            positionals.push(arg);
            continue;
        }
        if s == "--" {
            only_positionals = true;
            continue;
        }
        if s == "-h" || s == "--help" {
            return Err(Stop::Help);
        }
        let (name, inline) = match s.split_once('=') {
            Some((n, v)) if find(n).is_some() => (n, Some(v)),
            _ => (s, None),
        };
        let Some(opt) = find(name) else {
            unknown.push(s.to_string());
            continue;
        };
        let Some(_) = opt.value else {
            if let Some(v) = inline {
                return Err(Stop::Usage(format!(
                    "argument {}: ignored explicit argument '{}'",
                    opt.label(),
                    escape(v)
                )));
            }
            flags.insert(opt.long);
            continue;
        };
        let value = match inline {
            Some(v) => v.to_string(),
            None => match it.next() {
                Some(v) => v.to_string_lossy().into_owned(),
                None => {
                    return Err(Stop::Usage(format!(
                        "argument {}: expected one argument",
                        opt.label()
                    )));
                }
            },
        };
        if !opt.choices.is_empty() && !opt.choices.contains(&value.as_str()) {
            return Err(Stop::Usage(format!(
                "argument {}: invalid choice: '{}' (choose from {})",
                opt.label(),
                escape(&value),
                opt.choices.join(", ")
            )));
        }
        let list = values.entry(opt.long).or_default();
        let was_config = from_config.remove(opt.long);
        if !opt.repeat || was_config {
            list.clear();
        }
        list.push(value);
    }

    #[cfg(windows)]
    {
        positionals = expand_positionals(spec, positionals, expand);
    }

    let missing: Vec<&str> = spec
        .args
        .iter()
        .enumerate()
        .filter(|(i, a)| a.required && *i >= positionals.len())
        .map(|(_, a)| a.name)
        .collect();
    if !missing.is_empty() {
        return Err(Stop::Usage(format!(
            "the following arguments are required: {}",
            missing.join(", ")
        )));
    }
    if !spec.args.iter().any(|a| a.multiple) && positionals.len() > spec.args.len() {
        unknown.extend(
            positionals
                .drain(spec.args.len()..)
                .map(|p| p.to_string_lossy().into_owned()),
        );
    }
    if !unknown.is_empty() {
        let list: Vec<String> = unknown.iter().map(|u| escape(u)).collect();
        return Err(Stop::Usage(format!("unrecognized arguments: {}", list.join(" "))));
    }
    Ok((flags, values, from_config, positionals))
}

/// Parses the arguments after the command name. Prints the help and exits
/// itself, and exits with 2 on a usage error.
pub fn parse(spec: &'static Spec, args: Vec<OsString>) -> Matches {
    if args.is_empty() && spec.args.iter().any(|a| a.required) {
        print_help(spec);
        std::process::exit(1);
    }
    let defaults = if asks_help(spec, &args) {
        config::Defaults::default()
    } else {
        config::load(spec).unwrap_or_else(|e| ui::fail(&e))
    };
    let (flags, values, from_config, positionals) = match parse_with(spec, args, defaults) {
        Ok(p) => p,
        Err(Stop::Help) => std::process::exit(if print_help(spec) { 0 } else { 1 }),
        Err(Stop::Usage(msg)) => usage_error(spec, &msg),
    };
    if !from_config.is_empty() {
        let labels = spec
            .opts
            .iter()
            .filter(|o| from_config.contains(o.long))
            .map(Opt::label)
            .collect();
        let file = config::path()
            .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
            .unwrap_or_else(|| "config".to_string());
        let _ = CONFIG_SOURCE.set((file, labels));
    }
    Matches { spec, flags, values, positionals, from_config }
}

#[cfg(test)]
mod tests {
    use super::*;

    static SPEC: Spec = Spec {
        name: "t",
        about: "t",
        args: &[Arg::new("TIME", &[]), Arg::new("COMMAND", &[]).rest()],
        opts: &[],
        notes: &[],
    };
    static PLAIN: Spec = Spec {
        name: "p",
        about: "p",
        args: &[Arg::new("INPUT", &[]).multiple()],
        opts: &[Opt::val("-o", "--out", "OUT", &[])],
        notes: &[],
    };

    fn os(v: &[&str]) -> Vec<OsString> {
        v.iter().map(OsString::from).collect()
    }
    fn run(spec: &'static Spec, v: &[&str]) -> Result<Vec<String>, Stop> {
        parse_with(spec, os(v), config::Defaults::default())
            .map(|p| p.3.iter().map(|s| s.to_string_lossy().into_owned()).collect())
    }

    #[test]
    fn rest_is_untouched() {
        let got = run(&SPEC, &["12:00", "ls", "-la", "--help", "x=*.y", "--", "-h"]).unwrap();
        assert_eq!(got, ["12:00", "ls", "-la", "--help", "x=*.y", "--", "-h"]);
    }

    #[test]
    fn dash_dash_after_time_is_dropped_once() {
        assert_eq!(run(&SPEC, &["12:00", "--", "cmd"]).unwrap(), ["12:00", "cmd"]);
        assert_eq!(run(&SPEC, &["12:00", "--", "--", "x"]).unwrap(), ["12:00", "--", "x"]);
        assert_eq!(run(&SPEC, &["12:00", "-h"]).unwrap(), ["12:00", "-h"]);
    }

    #[test]
    fn help_and_missing() {
        assert_eq!(run(&SPEC, &["-h"]), Err(Stop::Help));
        assert_eq!(run(&SPEC, &["--help"]), Err(Stop::Help));
        assert_eq!(run(&SPEC, &["-h", "12:00", "x"]), Err(Stop::Help));
        assert!(matches!(run(&SPEC, &["12:00"]), Err(Stop::Usage(_))));
        assert!(matches!(run(&SPEC, &["12:00", "--"]), Err(Stop::Usage(_))));
        assert!(matches!(run(&SPEC, &["-x", "12:00", "c"]), Err(Stop::Usage(_))));
    }

    #[test]
    fn asks_help_stops_at_the_rest() {
        assert!(asks_help(&SPEC, &os(&["-h"])));
        assert!(asks_help(&SPEC, &os(&["--help"])));
        assert!(!asks_help(&SPEC, &os(&["12:00", "ls", "-h"])));
        assert!(!asks_help(&SPEC, &os(&["12:00", "--help"])));
        assert!(!asks_help(&SPEC, &os(&["12:00", "--", "-h"])));
        assert!(!asks_help(&SPEC, &[]));
    }

    static TEXTS: Spec = Spec {
        name: "x",
        about: "x",
        args: &[Arg::new("FROM", &[]).text(), Arg::new("TO", &[]).text(), Arg::new("FILE", &[]).multiple()],
        opts: &[],
        notes: &[],
    };

    #[test]
    fn text_arguments_are_not_expanded() {
        let star = |p: OsString| vec![p.clone(), p];
        let got = |spec: &Spec, v: &[&str]| -> Vec<String> {
            expand_positionals(spec, os(v), star).iter().map(|s| s.to_string_lossy().into_owned()).collect()
        };
        assert_eq!(got(&TEXTS, &["*", "[a]", "*.mkv", "b"]), ["*", "[a]", "*.mkv", "*.mkv", "b", "b"]);
        // other commands: every positional is expanded, the rest argument is not
        assert_eq!(got(&PLAIN, &["a"]), ["a", "a"]);
        assert_eq!(got(&SPEC, &["12:00", "*"]), ["12:00", "12:00", "*"]);
    }

    #[test]
    fn only_star_and_question_mark_are_wildcards() {
        let m = |arg: &str, name: &str, case: bool| {
            let pat = glob::Pattern::new(&wildcard_pattern(arg).unwrap()).unwrap();
            pat.matches_with(name, glob::MatchOptions { case_sensitive: case, ..glob::MatchOptions::new() })
        };
        assert_eq!(wildcard_pattern("[a] b.mkv"), None);
        assert!(m("[Group] Show*.mkv", "[Group] Show 01.mkv", false));
        assert!(!m("[Group] Show*.mkv", "G Show 01.mkv", false));
        assert!(m("*.mkv", "MOVIE.MKV", false));
        assert!(!m("*.mkv", "MOVIE.MKV", true));
        assert!(m("a[1]?.x", "a[1]b.x", false));
        assert!(m("a]*", "a]z", false));
    }

    #[test]
    fn other_commands_parse_as_before() {
        assert_eq!(run(&PLAIN, &["a", "-o", "x", "b"]).unwrap(), ["a", "b"]);
        assert_eq!(run(&PLAIN, &["a", "--", "-h"]).unwrap(), ["a", "-h"]);
        assert_eq!(run(&PLAIN, &["a", "-h"]), Err(Stop::Help));
        assert!(asks_help(&PLAIN, &os(&["-o", "-h"])));
        assert!(!asks_help(&PLAIN, &os(&["a", "--", "-h"])));
        assert!(matches!(run(&PLAIN, &["-z"]), Err(Stop::Usage(_))));
    }
}
