//! The script that sends what a request template of 0.4 did.

use std::sync::LazyLock;

use regex::Regex;
use serde_json::Value;

use super::entries;

static PLACE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\{([A-Za-z0-9_]+)\}").expect("a constant"));

/// The value of an argument as text.
const TEXT: &str = r#"fn text(value, name) {
    if value == () { throw `missing argument ${name}`; }
    if type_of(value) == "string" { value } else { json_encode(value) }
}
"#;

/// A map without the arguments that were not given.
const GIVEN: &str = r"fn given(map) {
    let kept = #{};
    for key in map.keys() { if map[key] != () { kept[key] = map[key]; } }
    kept
}
";

/// The part of an answer at a path of keys.
const AT: &str = r#"fn at(value, path) {
    for key in path {
        if type_of(value) == "array" { key = parse_int(key); }
        value = value[key];
        if value == () { throw `no ${key} in the answer`; }
    }
    value
}
"#;

pub(super) fn of_request(connection: &Value, request: &Value) -> String {
    let method = request["method"].as_str().unwrap_or("GET");
    let call = format!(
        "let query = {};\nlet headers = {};\nlet body = {};\n\
         let r = http({}, {}, {}, query, headers, body);",
        pairs(&request["query"]),
        pairs(&request["headers"]),
        body(&request["body"]),
        literal(connection),
        literal(&method.into()),
        filled(request["url"].as_str().unwrap_or_default(), true),
    );
    let answer = match request["result"].as_str() {
        None | Some("") => "r.body".to_owned(),
        Some(pointer) => format!("at(r.body, [{}])", keys(pointer)),
    };
    let main = format!(
        "{call}\nif r.status < 200 || r.status > 299 {{ throw `HTTP ${{r.status}}`; }}\n{answer}\n"
    );
    let used = [("at(", AT), ("given(", GIVEN), ("text(", TEXT)];
    used.into_iter()
        .filter(|(call, _)| main.contains(call))
        .fold(main.clone(), |script, (_, function)| {
            format!("{function}{script}")
        })
}

/// A JSON value as Rhai writes it.
pub(super) fn literal(value: &Value) -> String {
    match value {
        Value::Null => "()".into(),
        Value::String(text) => quoted(text),
        Value::Array(items) => format!("[{}]", joined(items.iter().map(literal))),
        Value::Object(_) => map(value, literal),
        other => other.to_string(),
    }
}

fn joined(parts: impl Iterator<Item = String>) -> String {
    parts.collect::<Vec<_>>().join(", ")
}

fn map(value: &Value, each: impl Fn(&Value) -> String) -> String {
    let pairs = entries(value).map(|(k, v)| format!("{}: {}", quoted(k), each(v)));
    format!("#{{{}}}", joined(pairs))
}

fn quoted(text: &str) -> String {
    let mut out = String::from('"');
    for c in text.chars() {
        match c {
            '"' | '\\' => out.extend(['\\', c]),
            '\n' => out.push_str("\\n"),
            c if c.is_control() => out.push_str(&format!("\\u{:04x}", u32::from(c))),
            c => out.push(c),
        }
    }
    out + "\""
}

/// The argument a text consists of entirely.
fn whole(text: &str) -> Option<&str> {
    let found = PLACE.captures(text)?;
    (found.get(0)?.as_str() == text).then_some(found.get(1)?.as_str())
}

fn argument(name: &str) -> String {
    format!("args[{}]", quoted(name))
}

fn as_text(name: &str) -> String {
    format!("text({}, {})", argument(name), quoted(name))
}

/// A text with its arguments put in, for an URL each of them encoded.
fn filled(text: &str, encode: bool) -> String {
    let mut parts = Vec::new();
    let mut end = 0;
    for found in PLACE.captures_iter(text) {
        let (Some(all), Some(name)) = (found.get(0), found.get(1)) else {
            continue;
        };
        if all.start() > end {
            parts.push(quoted(&text[end..all.start()]));
        }
        let value = as_text(name.as_str());
        parts.push(if encode {
            format!("url_encode({value})")
        } else {
            value
        });
        end = all.end();
    }
    if end < text.len() || parts.is_empty() {
        parts.push(quoted(&text[end..]));
    }
    parts.join(" + ")
}

/// The map with its values made by `each`, without the pairs that are only an
/// argument which was not given.
fn given(template: &Value, each: impl Fn(&Value) -> String) -> String {
    let optional = |v: &Value| v.as_str().is_some_and(|v| whole(v).is_some());
    let made = map(template, each);
    if entries(template).any(|(_, v)| optional(v)) {
        format!("given({made})")
    } else {
        made
    }
}

/// Of a query or of headers: every value is a text.
fn pairs(templates: &Value) -> String {
    given(templates, |v| {
        let text = v.as_str().unwrap_or_default();
        match whole(text) {
            Some(name) => {
                let value = argument(name);
                format!("if {value} == () {{ () }} else {{ {} }}", as_text(name))
            }
            None => filled(text, false),
        }
    })
}

/// Arguments keep their type where they are a whole value.
fn body(template: &Value) -> String {
    match template {
        Value::String(text) => match whole(text) {
            Some(name) => argument(name),
            None => filled(text, false),
        },
        Value::Array(items) => format!("[{}]", joined(items.iter().map(body))),
        Value::Object(_) => given(template, body),
        other => literal(other),
    }
}

/// A JSON pointer as a list of keys.
fn keys(pointer: &str) -> String {
    let keys = pointer.split('/').skip(1);
    joined(keys.map(|key| filled(&key.replace("~1", "/").replace("~0", "~"), false)))
}
