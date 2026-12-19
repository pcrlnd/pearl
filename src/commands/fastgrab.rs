use crate::grab::{self, Client, FileInfo, Probed};
use crate::links::{self, Url};
use crate::markup::escape;
use crate::net::format_bytes;
use crate::runners::{self, Task};
use crate::{cli, rprintln, tools, ui};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};

pub static SPEC: cli::Spec = cli::Spec {
    name: "fastgrab",
    about: "download files over many connections",
    args: &[cli::Arg::new(
        "URL",
        &["direct link(s) or link(s) to a directory listing", "[bold color(231)]https://user:password@host/[/bold color(231)] logs in"],
    )
    .multiple()],
    opts: &[
        cli::Opt::val("-d", "--downloader", "NAME", &["program that downloads the files"])
            .choices(&["aria2", "curl"])
            .default_help("aria2, or curl if aria2 isn't installed"),
        cli::Opt::val("-c", "--connections", "N", &["connections per file (1-128), aria2 only"]).default("16"),
        cli::Opt::val("-t", "--threads", "N", &["files downloaded at once"]).default("4"),
        cli::Opt::val("-o", "--output", "DIR", &["output folder"]).default_help("current directory"),
        cli::Opt::flag("-f", "--force", &["download files that are already there again"]).no_config(),
    ],
    notes: &[],
};

#[derive(Clone, Copy, PartialEq)]
enum Downloader {
    Aria2,
    Curl,
}

fn is_aria2_unfinished(dest: &Path) -> bool {
    let mut name = dest.as_os_str().to_owned();
    name.push(".aria2");
    Path::new(&name).exists()
}

/// Asks the server about every URL, `workers` at a time. The result of URL `i` is in slot `i`.
fn probe_all(client: &Client, urls: &[Url], workers: usize) -> Vec<Result<Probed, String>> {
    let next = AtomicUsize::new(0);
    let slots: Vec<std::sync::Mutex<Option<Result<Probed, String>>>> = urls.iter().map(|_| std::sync::Mutex::new(None)).collect();
    std::thread::scope(|scope| {
        for _ in 0..workers.min(urls.len()) {
            scope.spawn(|| {
                loop {
                    let i = next.fetch_add(1, Ordering::SeqCst);
                    let Some(url) = urls.get(i) else { break };
                    *slots[i].lock().expect("slot") = Some(grab::probe(client, url));
                }
            });
        }
    });
    slots.into_iter().map(|s| s.into_inner().expect("slot").expect("probed")).collect()
}

fn report(url: &Url, error: &str) {
    ui::error(&format!("{}: {}", escape(&url.to_string()), escape(error)));
}

pub fn run(m: &cli::Matches) -> i32 {
    let connections = m.parsed::<usize>("--connections").unwrap_or(16);
    if !(1..=128).contains(&connections) {
        cli::usage_error(m.spec(), "argument -c/--connections: must be between 1 and 128");
    }
    let threads = m.parsed::<usize>("--threads").unwrap_or(4);
    if threads == 0 {
        cli::usage_error(m.spec(), "argument -t/--threads: must be at least 1");
    }
    let (downloader, program, fallback) = match m.value("--downloader") {
        Some("aria2") => (Downloader::Aria2, tools::find("aria2c"), false),
        Some(_) => (Downloader::Curl, tools::find("curl"), false),
        None => match (tools::find_optional("aria2c"), tools::find_optional("curl")) {
            (Some(aria2c), _) => (Downloader::Aria2, aria2c, false),
            (None, Some(curl)) => (Downloader::Curl, curl, true),
            (None, None) => ui::fail("neither [bold yellow]aria2c[/bold yellow] nor [bold yellow]curl[/bold yellow] was found, install one of them"),
        },
    };
    if downloader == Downloader::Curl
        && let Err(e) = runners::check_curl(&program)
    {
        ui::fail(&escape(&e));
    }
    if fallback {
        rprintln!("note: aria2c was not found, curl downloads each file over one connection, install aria2 to make it faster");
    }
    let force = m.flag("--force");
    let dir = m.value("--output").map_or_else(|| PathBuf::from("."), PathBuf::from);
    let client = Client::new();
    let mut failed = false;

    // the URLs: a login in a URL is kept for its origin, the same URL once
    let mut urls: Vec<Url> = Vec::new();
    for arg in m.positionals() {
        match links::parse(&arg.to_string_lossy()) {
            Ok(parsed) => {
                if let Some((user, pass)) = parsed.login {
                    client.creds.set(&parsed.url, grab::Login::new(user, pass));
                }
                if !urls.contains(&parsed.url) {
                    urls.push(parsed.url);
                }
            }
            Err(e) => {
                ui::error(&escape(&e));
                failed = true;
            }
        }
    }
    if urls.is_empty() {
        return 1;
    }
    if let Err(e) = std::fs::create_dir_all(&dir) {
        ui::error(&format!("could not create {}: {}", ui::name(&dir), escape(&e.to_string())));
        return 1;
    }

    // what each URL is; the files a listing links to are asked about too
    let probe_workers = threads.max(8).min(16);
    let mut wanted: Vec<Url> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    let mut files: Vec<(Url, FileInfo)> = Vec::new();
    for (url, probed) in urls.iter().zip(probe_all(&client, &urls, probe_workers)) {
        match probed {
            Ok(Probed::File(info)) => {
                if seen.insert(url.to_string()) {
                    files.push((url.clone(), info));
                }
            }
            Ok(Probed::Listing { url: listing_url, html }) => {
                let listing = links::listing_files(&listing_url, &html);
                if listing.files.is_empty() {
                    report(url, "no files in the directory listing");
                    failed = true;
                    continue;
                }
                let skipped = if listing.folders == 0 {
                    String::new()
                } else {
                    format!(", {} subfolder{} skipped", listing.folders, if listing.folders == 1 { "" } else { "s" })
                };
                rprintln!(
                    "[bold cyan]{}[/bold cyan]: {} file{}{skipped}",
                    escape(&listing_url.to_string()),
                    listing.files.len(),
                    if listing.files.len() == 1 { "" } else { "s" }
                );
                for file in listing.files {
                    if seen.insert(file.to_string()) {
                        wanted.push(file);
                    }
                }
            }
            Err(e) => {
                report(url, &e);
                failed = true;
            }
        }
    }
    for (url, probed) in wanted.iter().zip(probe_all(&client, &wanted, probe_workers)) {
        match probed {
            Ok(Probed::File(info)) => files.push((url.clone(), info)),
            Ok(Probed::Listing { .. }) => {
                report(url, "this is a directory listing, not a file");
                failed = true;
            }
            Err(e) => {
                report(url, &e);
                failed = true;
            }
        }
    }

    // file names: one file per name, the later URL of a name is an error
    let mut items: Vec<FileInfo> = Vec::new();
    let mut names: HashMap<String, Url> = HashMap::new();
    let mut skipped = 0usize;
    for (url, info) in files {
        let key = if cfg!(any(windows, target_os = "macos")) { info.name.to_lowercase() } else { info.name.clone() };
        if let Some(first) = names.get(&key) {
            report(&url, &format!("the file name {} is used by {} already", info.name, first));
            failed = true;
            continue;
        }
        names.insert(key, url.clone());
        let dest = dir.join(&info.name);
        if let Ok(meta) = std::fs::metadata(&dest) {
            if meta.is_dir() {
                report(&url, &format!("{} is a folder", dest.display()));
                failed = true;
                continue;
            }
            // someone's unfinished aria2 download can have its full size already
            if !force && info.size == Some(meta.len()) && !is_aria2_unfinished(&dest) {
                rprintln!("[bold yellow]skipped:[/bold yellow] {} - already there ({})", escape(&info.name), format_bytes(meta.len()));
                skipped += 1;
                continue;
            }
        }
        items.push(info);
    }
    if skipped > 0 {
        rprintln!("note: {skipped} file{} skipped, use [green]-f[/green] to download again", if skipped == 1 { "" } else { "s" });
    }
    if items.is_empty() {
        return i32::from(failed);
    }

    let tasks: Vec<Task> = items
        .iter()
        .map(|item| Task {
            name: item.name.clone(),
            url: item.final_url.to_string(),
            login: client.creds.login_for(&item.final_url),
            size: item.size,
            ranged: item.ranged,
            etag: item.etag.clone(),
            last_modified: item.last_modified.clone(),
        })
        .collect();
    let results = match downloader {
        Downloader::Aria2 => {
            let (connections, lowered) = runners::aria2_connections(&program, connections);
            if lowered {
                ui::warn(&format!("this aria2c allows at most {connections} connections per file, using {connections}"));
            }
            runners::run_aria2(&program, &dir, &tasks, threads.min(tasks.len()), connections)
        }
        Downloader::Curl => runners::run_curl(&program, &dir, &tasks, threads.min(tasks.len())),
    };
    let interrupted = runners::interrupted();
    let mut done = 0;
    for (item, result) in items.iter().zip(&results) {
        match result {
            Ok(()) => done += 1,
            Err(_) if interrupted => failed = true,
            Err(e) => {
                failed = true;
                ui::error(&format!("{}: {}", escape(&item.name), escape(e)));
            }
        }
    }
    if interrupted {
        rprintln!("{done} downloaded, {skipped} skipped, [bold red]interrupted[/bold red]: running it again continues");
        return 130;
    }
    rprintln!("{done} downloaded, {skipped} skipped{}", if failed { ", [bold red]some failed[/bold red]" } else { "" });
    i32::from(failed)
}
