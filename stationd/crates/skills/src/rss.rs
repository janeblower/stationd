//! RSS feeds: fetched together and parsed into headlines with short
//! descriptions. Feeds outgrow what a script may hold, so parsing is here.

use std::time::Duration;

use serde_json::{Value, json};
use stationd_helpers::web::Guarded;

const ITEMS_PER_FEED: usize = 8;
const MAX_DESCRIPTION_CHARS: usize = 200;
const MAX_FEED_BYTES: usize = 1 << 20;

/// `{"feeds": […], "failures": […]}`: the headlines of the feeds that answered
/// in two thirds of `within`, and why the others did not.
pub async fn fetch(api: &Guarded, urls: &[String], within: Duration) -> Value {
    let each = urls.iter().map(|url| async move {
        let call = api.call("GET", url, &[], &[], None, MAX_FEED_BYTES);
        match tokio::time::timeout(within * 2 / 3, call).await {
            Err(_) => Err(format!("{url}: timed out")),
            Ok(Err(e)) => Err(format!("{url}: {e:#}")),
            Ok(Ok((200..=299, Value::String(text)))) => Ok(parse(&text)),
            Ok(Ok((200..=299, _))) => Err(format!("{url}: not RSS")),
            Ok(Ok((status, _))) => Err(format!("{url}: HTTP {status}")),
        }
    });
    let done = futures_util::future::join_all(each).await;
    let (feeds, failures): (Vec<_>, Vec<_>) = done.into_iter().partition(Result::is_ok);
    let feeds: Vec<Value> = feeds.into_iter().flatten().collect();
    let failures: Vec<String> = failures.into_iter().filter_map(Result::err).collect();
    json!({ "feeds": feeds, "failures": failures })
}

/// `{"source": channel title, "items": ["headline. description", ...]}`.
fn parse(rss: &str) -> Value {
    let (channel, items) = rss.split_once("<item").unwrap_or((rss, ""));
    let items: Vec<String> = items
        .split("<item")
        .take(ITEMS_PER_FEED)
        .filter_map(|item| {
            let title = tag(item, "title").filter(|t| !t.is_empty())?;
            Some(match tag(item, "description").filter(|d| !d.is_empty()) {
                Some(d) => format!("{title}. {}", shorten(&d)),
                None => title,
            })
        })
        .collect();
    json!({"source": tag(channel, "title").unwrap_or_default(), "items": items})
}

/// Text of the first `<name>` element, without CDATA, markup and entities.
fn tag(xml: &str, name: &str) -> Option<String> {
    let open = xml.find(&format!("<{name}"))?;
    let rest = &xml[open + name.len() + 1..];
    if rest.starts_with("/>") {
        return Some(String::new());
    }
    let body = &rest[rest.find('>')? + 1..];
    let body = &body[..body.find(&format!("</{name}>"))?];
    let body = body.replace("<![CDATA[", "").replace("]]>", "");
    Some(collapse(&decode(&strip_markup(&body))))
}

fn strip_markup(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut in_tag = false;
    for c in text.chars() {
        match c {
            '<' => in_tag = true,
            '>' if in_tag => {
                in_tag = false;
                out.push(' ');
            }
            _ if !in_tag => out.push(c),
            _ => {}
        }
    }
    out
}

fn decode(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find('&') {
        out.push_str(&rest[..at]);
        rest = &rest[at..];
        let entity = rest
            .find(';')
            .filter(|end| *end <= 10)
            .and_then(|end| Some((entity(&rest[1..end])?, end)));
        match entity {
            Some((c, end)) => {
                out.push(c);
                rest = &rest[end + 1..];
            }
            None => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

fn entity(name: &str) -> Option<char> {
    let number = |digits: &str, radix| u32::from_str_radix(digits, radix).ok();
    match name {
        "amp" => Some('&'),
        "lt" => Some('<'),
        "gt" => Some('>'),
        "quot" => Some('"'),
        "apos" => Some('\''),
        "nbsp" => Some(' '),
        "laquo" => Some('«'),
        "raquo" => Some('»'),
        "mdash" => Some('—'),
        "ndash" => Some('–'),
        _ => name
            .strip_prefix("#x")
            .and_then(|hex| number(hex, 16))
            .or_else(|| name.strip_prefix('#').and_then(|dec| number(dec, 10)))
            .and_then(char::from_u32),
    }
}

fn collapse(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn shorten(text: &str) -> String {
    if text.chars().count() <= MAX_DESCRIPTION_CHARS {
        return text.to_owned();
    }
    let cut: String = text.chars().take(MAX_DESCRIPTION_CHARS).collect();
    let cut = cut.rsplit_once(' ').map_or(cut.as_str(), |(head, _)| head);
    format!("{cut}…")
}

#[cfg(test)]
mod tests {
    use super::*;

    const RBC: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<rss version="2.0"><channel><title>www.rbc.ru</title><image><title>Logo</title></image>
<item><title><![CDATA[Баффет объяснил пожертвование]]></title>
<description><![CDATA[Уоррен Баффет <b>объяснил</b> решение &laquo;желанием&raquo; помочь &amp; фондам]]></description></item>
<item><title>Без описания</title><description/></item>
<item><title></title><description>Нет заголовка</description></item>
</channel></rss>"#;

    #[test]
    fn parses_headlines_with_cleaned_descriptions() {
        assert_eq!(
            parse(RBC),
            json!({"source": "www.rbc.ru", "items": [
                "Баффет объяснил пожертвование. Уоррен Баффет объяснил решение «желанием» помочь & фондам",
                "Без описания"
            ]})
        );
        let long = format!(
            "<item><title>T</title><description>{}</description></item>",
            "слово ".repeat(100)
        );
        let item = parse(&long)["items"][0].as_str().unwrap().to_owned();
        assert!(
            item.ends_with("слово…") && item.chars().count() < 210,
            "{item}"
        );
        assert_eq!(decode("a &#1071; &#x42; &bogus; & b"), "a Я B &bogus; & b");
    }
}
