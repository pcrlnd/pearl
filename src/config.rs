//! The per-user TOML config: one table per command, keys are the long option
//! names without the dashes. The values become the defaults of the options
//! (command line > config > built-in default); see `cli.rs`.

use crate::cli::Spec;
use crate::commands::COMMANDS;
use crate::markup::{escape, strip};
use crate::commands::Group;
use crate::{reprintln, rprintln, ui};
use crate::toml_highlight::highlight;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

/// The defaults a config gives to one command.
#[derive(Default)]
pub struct Defaults {
    /// Option (long name) -> values (several only for repeat options).
    pub values: HashMap<&'static str, Vec<String>>,
    /// Flags (long name) turned on.
    pub flags: HashSet<&'static str>,
}

fn non_empty_env(name: &str) -> Option<PathBuf> {
    std::env::var_os(name).filter(|v| !v.is_empty()).map(PathBuf::from)
}

/// `PEARL_CONFIG`, else `config.toml` in the folder of the running binary
/// (symlinks resolved).
pub fn path() -> Option<PathBuf> {
    if let Some(p) = non_empty_env("PEARL_CONFIG") {
        return Some(p);
    }
    Some(exe_dir()?.join("config.toml"))
}

/// The folder of the running binary (symlinks resolved).
pub fn exe_dir() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let exe = exe.canonicalize().unwrap_or(exe);
    Some(exe.parent()?.to_path_buf())
}

/// The key of an option: the long name without the leading dashes.
fn key_of(long: &str) -> &str {
    long.trim_start_matches('-')
}

/// A value as the parser would get it from the command line.
fn scalar(v: &toml::Value) -> Option<String> {
    match v {
        toml::Value::String(s) => Some(s.clone()),
        toml::Value::Integer(i) => Some(i.to_string()),
        toml::Value::Float(f) => Some(f.to_string()),
        _ => None,
    }
}

/// Reads and parses the file; `Ok(None)` when it doesn't exist. The error is markup.
fn read_table(path: &std::path::Path) -> Result<Option<toml::Table>, String> {
    let shown = escape(&path.display().to_string());
    let text = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("{shown}: could not read the file: {}", escape(&e.to_string()))),
    };
    text.parse::<toml::Table>()
        .map(Some)
        .map_err(|e: toml::de::Error| format!("{shown}: {}", escape(e.to_string().trim_end())))
}

/// Checks the table names of the whole file.
fn check_tables(shown: &str, table: &toml::Table) -> Result<(), String> {
    for (name, value) in table {
        let Some(command) = COMMANDS.iter().find(|c| c.spec.name == name) else {
            if name == "sub-full-to-forced" {
                return Err(format!(
                    "{shown}: {}: the sub-full-to-forced command was merged into substoforced",
                    escape(&format!("[{name}]"))
                ));
            }
            return Err(format!("{shown}: {}: unknown command table", escape(&format!("[{name}]"))));
        };
        if !value.is_table() {
            return Err(format!(
                "{shown}: {}: expected a table",
                escape(&format!("[{}]", command.spec.name))
            ));
        }
    }
    Ok(())
}

/// Reads the config and returns the defaults for `spec`. The error is markup.
/// A missing file is no config.
pub fn load(spec: &'static Spec) -> Result<Defaults, String> {
    let Some(path) = path() else {
        return Ok(Defaults::default());
    };
    let shown = escape(&path.display().to_string());
    let Some(table) = read_table(&path)? else {
        return Ok(Defaults::default());
    };
    check_tables(&shown, &table)?;
    defaults_of(&shown, &table, spec)
}

fn defaults_of(shown: &str, table: &toml::Table, spec: &'static Spec) -> Result<Defaults, String> {
    let mut out = Defaults::default();
    let Some(toml::Value::Table(section)) = table.get(spec.name) else {
        return Ok(out);
    };
    for (key, value) in section {
        let at = format!("{shown}: {} {}", escape(&format!("[{}]", spec.name)), escape(key));
        let Some(opt) = spec.opts.iter().find(|o| key_of(o.long) == key) else {
            return Err(format!("{at}: unknown option"));
        };
        if opt.no_config {
            return Err(format!("{at}: this option can't be set in the config"));
        }
        if opt.value.is_none() {
            match value {
                toml::Value::Boolean(true) => {
                    out.flags.insert(opt.long);
                }
                toml::Value::Boolean(false) => {}
                _ => return Err(format!("{at}: expected true or false")),
            }
            continue;
        }
        let items: Vec<String> = if opt.repeat {
            let strings = match value {
                toml::Value::Array(a) => a
                    .iter()
                    .map(|v| if let toml::Value::String(s) = v { Some(s.clone()) } else { None })
                    .collect::<Option<Vec<String>>>(),
                _ => None,
            };
            strings.ok_or_else(|| format!("{at}: expected an array of strings"))?
        } else {
            vec![scalar(value).ok_or_else(|| format!("{at}: expected a string or a number"))?]
        };
        if !opt.choices.is_empty() {
            for item in &items {
                if !opt.choices.contains(&item.as_str()) {
                    return Err(format!(
                        "{at}: invalid choice: '{}' (choose from {})",
                        escape(item),
                        opt.choices.join(", ")
                    ));
                }
            }
        }
        if !items.is_empty() {
            out.values.insert(opt.long, items);
        }
    }
    Ok(out)
}

// ---------------------------------------------------------------- -c / -gc

/// `-c`: the config location and the current config.
pub fn show() -> ! {
    let Some(path) = path() else {
        ui::fail("can't find the config location");
    };
    rprintln!(
        "[bold cyan]Your config location:[/bold cyan]\n{}\n\n[bold cyan]Your current config:[/bold cyan]",
        escape(&path.display().to_string())
    );
    let text = match std::fs::read_to_string(&path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            rprintln!("You don't have a config currently.");
            rprintln!("run [green]pearl -gc[/green] to create one");
            std::process::exit(0);
        }
        Err(e) => ui::fail(&format!(
            "{}: could not read the file: {}",
            escape(&path.display().to_string()),
            escape(&e.to_string())
        )),
    };
    rprintln!("{}", highlight(&text));
    let shown = escape(&path.display().to_string());
    let checked = match text.parse::<toml::Table>() {
        Ok(table) => check_tables(&shown, &table).and_then(|()| {
            COMMANDS.iter().try_for_each(|c| defaults_of(&shown, &table, c.spec).map(|_| ()))
        }),
        Err(e) => Err(format!("{shown}: {}", escape(e.to_string().trim_end()))),
    };
    if let Err(e) = checked {
        reprintln!("");
        ui::fail(&e);
    }
    std::process::exit(0);
}

/// `-gc`: writes the template, asking before overwriting.
pub fn generate_asking() -> ! {
    let Some(path) = path() else {
        ui::fail("can't find the config location");
    };
    let shown = escape(&path.display().to_string());
    if path.exists() {
        if !std::io::IsTerminal::is_terminal(&std::io::stdin()) {
            ui::fail(&format!(
                "config.toml already exists at {shown}, and stdin is not a terminal to ask before overwriting it"
            ));
        }
        if !crate::update::confirm(&format!("config.toml already exists at {shown}, overwrite it?")) {
            std::process::exit(1);
        }
    }
    let template = template();
    if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty())
        && let Err(e) = std::fs::create_dir_all(dir)
    {
        ui::fail(&format!("could not create {}: {}", escape(&dir.display().to_string()), escape(&e.to_string())));
    }
    if let Err(e) = std::fs::write(&path, &template) {
        ui::fail(&format!("could not write {shown}: {}", escape(&e.to_string())));
    }
    rprintln!("\n{}", highlight(&template));
    rprintln!("\n[bold cyan]The above config has been created at:[/bold cyan]\n{shown}");
    std::process::exit(0);
}

/// A default as a TOML value: numbers stay numbers, the rest is a quoted string.
fn toml_value(s: &str) -> String {
    let numeric = format!("v = {s}")
        .parse::<toml::Table>()
        .is_ok_and(|t| matches!(t.get("v"), Some(toml::Value::Integer(_) | toml::Value::Float(_))));
    if numeric { s.to_string() } else { toml::Value::String(s.to_string()).to_string() }
}

/// The commented-out template, generated from the command specs.
pub fn template() -> String {
    let mut out = String::from(
        "# pearl config: the command line overrides these values.\n\
         # uncomment a line to change a default; the commented value is the built-in default.\n",
    );
    for group in Group::ALL {
        let cmds: Vec<_> = COMMANDS.iter().filter(|c| c.group == group).collect();
        if cmds.is_empty() {
            continue;
        }
        out.push_str(&format!("\n# ---- {} ----\n", group.heading()));
        for c in cmds {
            out.push_str(&format!("\n[{}]\n", c.spec.name));
            let mut lines: Vec<(String, String)> = Vec::new();
            for o in c.spec.opts.iter().filter(|o| !o.no_config) {
                let key = key_of(o.long);
                let (code, note) = if o.value.is_none() {
                    (format!("# {key} = false"), String::new())
                } else {
                    let value = match (o.default, o.repeat) {
                        (Some(d), false) => toml_value(d),
                        (Some(d), true) => format!("[{}]", toml_value(d)),
                        (None, false) => "\"\"".to_string(),
                        (None, true) => "[]".to_string(),
                    };
                    let note = if !o.choices.is_empty() {
                        o.choices.join(" / ")
                    } else if o.default.is_none() {
                        o.default_help.map(strip).unwrap_or_default()
                    } else {
                        String::new()
                    };
                    (format!("# {key} = {value}"), note)
                };
                lines.push((code, note));
            }
            let width = lines
                .iter()
                .filter(|(_, n)| !n.is_empty())
                .map(|(c, _)| c.chars().count())
                .max()
                .unwrap_or(0);
            for (code, note) in lines {
                if note.is_empty() {
                    out.push_str(&format!("{code}\n"));
                } else {
                    let pad = " ".repeat(width - code.chars().count());
                    out.push_str(&format!("{code}{pad}  # {note}\n"));
                }
            }
        }
    }
    out
}
