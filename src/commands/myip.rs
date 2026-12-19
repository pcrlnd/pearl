use crate::cli::{self, Opt};
use crate::{markup, net, rprintln, ui};

const URL: &str = "https://ipinfo.io/json";

pub static SPEC: cli::Spec = cli::Spec {
    name: "myip",
    about: "show your public IP address and location",
    args: &[],
    opts: &[Opt::flag("-j", "--json", &["print the answer as JSON."])],
    notes: &[],
};

/// Control characters from the server are replaced so they can't move the cursor.
fn clean(s: &str) -> String {
    s.chars().map(|c| if c.is_control() { '?' } else { c }).collect()
}

fn is_empty(v: &serde_json::Value) -> bool {
    match v {
        serde_json::Value::Null => true,
        serde_json::Value::String(s) => s.trim().is_empty(),
        serde_json::Value::Array(a) => a.is_empty(),
        serde_json::Value::Object(o) => o.is_empty(),
        _ => false,
    }
}

fn parse_object(text: &str) -> Result<serde_json::Map<String, serde_json::Value>, String> {
    match serde_json::from_str::<serde_json::Value>(text) {
        Ok(serde_json::Value::Object(o)) => Ok(o),
        _ => Err("the answer of ipinfo.io is not a JSON object".to_string()),
    }
}

/// The `key: value` lines (markup) for the answer, in its order.
fn format_lines(text: &str) -> Result<Vec<String>, String> {
    let object = parse_object(text)?;
    let rows: Vec<(String, String)> = object
        .iter()
        .filter(|(k, v)| k.as_str() != "readme" && !is_empty(v))
        .map(|(k, v)| {
            let value = match v {
                serde_json::Value::String(s) => s.clone(),
                other => other.to_string(),
            };
            (clean(k), clean(&value))
        })
        .collect();
    let width = rows.iter().map(|(k, _)| k.chars().count()).max().unwrap_or(0);
    Ok(rows
        .iter()
        .map(|(k, v)| {
            let pad = " ".repeat(width - k.chars().count());
            format!("[bold cyan]{}:[/bold cyan]{pad} {}", markup::escape(k), markup::escape(v))
        })
        .collect())
}

fn fetch() -> Result<String, String> {
    let mut resp = net::agent()
        .get(URL)
        .header("Accept", "application/json")
        .call()
        .map_err(|e| format!("cannot reach ipinfo.io: {e}"))?;
    let status = resp.status().as_u16();
    match status {
        200 => {}
        429 => return Err("ipinfo.io rate limited the request (HTTP 429), try again later".to_string()),
        _ => return Err(format!("ipinfo.io answered with HTTP {status}")),
    }
    resp.body_mut()
        .read_to_string()
        .map_err(|e| format!("cannot read the answer of ipinfo.io: {e}"))
}

pub fn run(m: &cli::Matches) -> i32 {
    let text = match fetch() {
        Ok(t) => t,
        Err(e) => {
            ui::error(&markup::escape(&e));
            return 1;
        }
    };
    if m.flag("--json") {
        match parse_object(&text).and_then(|o| serde_json::to_string_pretty(&o).map_err(|e| e.to_string())) {
            Ok(j) => markup::out_line(&j),
            Err(e) => {
                ui::error(&markup::escape(&e));
                return 1;
            }
        }
        return 0;
    }
    match format_lines(&text) {
        Ok(lines) if lines.is_empty() => {
            ui::error("the answer of ipinfo.io is empty");
            1
        }
        Ok(lines) => {
            for l in lines {
                rprintln!("{l}");
            }
            0
        }
        Err(e) => {
            ui::error(&markup::escape(&e));
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plain(text: &str) -> Vec<String> {
        format_lines(text).unwrap().iter().map(|l| markup::strip(l)).collect()
    }

    #[test]
    fn keeps_order_and_aligns() {
        let got = plain(r#"{"ip":"1.2.3.4","city":"X","zz":"y","country":"HU"}"#);
        assert_eq!(got, ["ip:      1.2.3.4", "city:    X", "zz:      y", "country: HU"]);
    }

    #[test]
    fn leaves_out_readme_and_empty() {
        let got = plain(r#"{"ip":"1","readme":"https://ipinfo.io/missingauth","a":"","b":null,"c":[],"d":{}}"#);
        assert_eq!(got, ["ip: 1"]);
    }

    #[test]
    fn unknown_number_and_nested() {
        let got = plain(r#"{"new_key":"v","n":5,"f":1.5,"b":true,"o":{"a":[1,"x"]}}"#);
        assert_eq!(
            got,
            ["new_key: v", "n:       5", "f:       1.5", "b:       true", r#"o:       {"a":[1,"x"]}"#]
        );
    }

    #[test]
    fn control_characters_and_markup() {
        let lines = format_lines("{\"k[x]\":\"a\\u001b[31mb\\nc\"}").unwrap();
        assert_eq!(markup::strip(&lines[0]), "k[x]: a?[31mb?c");
        assert!(!lines[0].contains('\u{1b}'));
    }

    #[test]
    fn empty_and_invalid() {
        assert!(format_lines("{}").unwrap().is_empty());
        assert!(format_lines("[1]").is_err());
        assert!(format_lines("<html>").is_err());
        assert!(format_lines("").is_err());
    }
}
