//! News headlines from RSS feeds, so the model can retell them without
//! a web search.

use std::time::Duration;

use anyhow::bail;
use reqwest::Client;
use serde_json::{Value, json};
use tokio::sync::Mutex;
use tokio::time::Instant;

use crate::config::RssConnection;

/// Headlines change every few minutes, but a follow-up question should not
/// cost another round of downloads.
const CACHE: Duration = Duration::from_secs(300);
const ITEMS_PER_FEED: usize = 8;
const MAX_DESCRIPTION_CHARS: usize = 200;

pub struct News {
    http: Client,
    config: RssConnection,
    feed_timeout: Duration,
    cache: Mutex<Option<(Instant, Value)>>,
}

impl News {
    /// `timeout` bounds the whole tool call; each feed gets less, so the
    /// feeds that did answer still make it into the result.
    pub fn new(http: Client, config: RssConnection, timeout: Duration) -> Self {
        Self {
            http,
            config,
            feed_timeout: timeout * 2 / 3,
            cache: Mutex::new(None),
        }
    }

    pub fn definition() -> Value {
        json!({
            "type": "function",
            "function": {
                "name": "get_news",
                "description": "Latest news headlines with short descriptions from Russian \
                                news agencies. Retell the few most important ones briefly.",
                "parameters": {"type": "object", "properties": {}}
            }
        })
    }

    /// Whether any feed answers; only the status line is read.
    pub async fn probe(&self) -> anyhow::Result<()> {
        let mut failures = Vec::new();
        for url in &self.config.feeds {
            match super::reachable(&self.http, url).await {
                Ok(()) => return Ok(()),
                Err(err) => failures.push(format!("{err:#}")),
            }
        }
        bail!("no feed answered: {}", failures.join("; "))
    }

    pub async fn get(&self) -> anyhow::Result<Value> {
        let mut cache = self.cache.lock().await;
        if let Some((at, news)) = cache.as_ref()
            && at.elapsed() < CACHE
        {
            return Ok(news.clone());
        }
        let (feeds, failures) = self.fetch_all().await;
        if feeds.is_empty() {
            bail!("no feed answered: {}", failures.join("; "));
        }
        let news = json!({ "feeds": feeds });
        *cache = Some((Instant::now(), news.clone()));
        Ok(news)
    }

    /// Every feed at once: the headlines of those that answered in time
    /// and why the others did not.
    pub async fn fetch_all(&self) -> (Vec<Value>, Vec<String>) {
        let fetched =
            futures_util::future::join_all(self.config.feeds.iter().map(|url| self.fetch(url)))
                .await;
        let mut feeds = Vec::new();
        let mut failures = Vec::new();
        for result in fetched {
            match result {
                Ok(feed) => feeds.push(feed),
                Err(err) => failures.push(format!("{err:#}")),
            }
        }
        (feeds, failures)
    }

    async fn fetch(&self, url: &str) -> anyhow::Result<Value> {
        let text = self
            .http
            .get(url)
            .timeout(self.feed_timeout)
            .send()
            .await?
            .error_for_status()?
            .text()
            .await?;
        Ok(parse(&text))
    }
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
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    const RBC: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<rss version="2.0"><channel><title>www.rbc.ru</title><image><title>Logo</title></image>
<item><title><![CDATA[Баффет объяснил пожертвование]]></title>
<description><![CDATA[Уоррен Баффет <b>объяснил</b> решение &laquo;желанием&raquo; помочь &amp; фондам]]></description></item>
<item><title>Без описания</title><description/></item>
<item><title></title><description>Нет заголовка</description></item>
</channel></rss>"#;

    fn tass() -> String {
        let items: String = (0..12)
            .map(|i| {
                format!("<item><title>Новость {i}</title><description>Коротко</description></item>")
            })
            .collect();
        format!("<rss><channel><title>ТАСС</title>{items}</channel></rss>")
    }

    fn news(server: &MockServer, feeds: &[&str]) -> News {
        let feeds = feeds
            .iter()
            .map(|f| format!("{}{f}", server.uri()))
            .collect();
        News::new(
            Client::new(),
            RssConnection { feeds },
            Duration::from_millis(600),
        )
    }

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

    #[tokio::test]
    async fn merges_feeds_skips_failures_and_caches() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/rbc"))
            .respond_with(ResponseTemplate::new(200).set_body_string(RBC))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(path("/tass"))
            .respond_with(ResponseTemplate::new(200).set_body_string(tass()))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(path("/slow"))
            .respond_with(ResponseTemplate::new(200).set_delay(Duration::from_secs(2)))
            .mount(&server)
            .await;
        let n = news(&server, &["/rbc", "/tass", "/slow", "/missing"]);
        let started = Instant::now();
        let got = n.get().await.unwrap();
        assert!(
            started.elapsed() < Duration::from_millis(600),
            "slow feed is cut off"
        );
        let feeds = got["feeds"].as_array().unwrap();
        assert_eq!(feeds.len(), 2, "{got}");
        assert_eq!(feeds[1]["source"], "ТАСС");
        assert_eq!(feeds[1]["items"].as_array().unwrap().len(), ITEMS_PER_FEED);
        assert_eq!(
            n.get().await.unwrap(),
            got,
            "second call is served from cache"
        );
    }

    #[tokio::test]
    async fn all_feeds_failing_is_an_error() {
        let server = MockServer::start().await;
        let err = news(&server, &["/missing"]).get().await.unwrap_err();
        assert!(err.to_string().contains("404"), "{err}");
    }
}
