use super::*;
use crate::config::RssConnection;
use crate::skills::Local;
use crate::skills::news::News;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn feed(title: &str, items: usize) -> String {
    let items: String = (0..items)
        .map(|i| {
            format!("<item><title>Новость {i}</title><description>Коротко</description></item>")
        })
        .collect();
    format!("<rss><channel><title>{title}</title>{items}</channel></rss>")
}

fn host(server: &MockServer, feeds: &[&str], local: &Arc<Local>) -> Host {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let feeds = feeds
        .iter()
        .map(|f| format!("{}{f}", server.uri()))
        .collect();
    let news = News::new(
        reqwest::Client::new(),
        RssConnection { feeds },
        Duration::from_millis(600),
    );
    Host {
        rss: Some(Arc::new(news)),
        local: local.clone(),
        ..Host::default()
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn merges_feeds_skips_failures_and_caches() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/rbc"))
        .respond_with(ResponseTemplate::new(200).set_body_string(feed("РБК", 2)))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(path("/tass"))
        .respond_with(ResponseTemplate::new(200).set_body_string(feed("ТАСС", 12)))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(path("/slow"))
        .respond_with(ResponseTemplate::new(200).set_delay(Duration::from_secs(2)))
        .mount(&server)
        .await;
    let local = Arc::default();
    let feeds = ["/rbc", "/tass", "/slow", "/missing"];
    let started = std::time::Instant::now();
    let got = call("get_news", host(&server, &feeds, &local), json!({}))
        .await
        .unwrap();
    assert!(
        started.elapsed() < Duration::from_millis(600),
        "slow feed is cut off"
    );
    let feeds_got = got["feeds"].as_array().unwrap();
    assert_eq!(feeds_got.len(), 2, "{got}");
    assert_eq!(
        feeds_got[0],
        json!({"source": "РБК", "items": ["Новость 0. Коротко", "Новость 1. Коротко"]})
    );
    assert_eq!(feeds_got[1]["source"], "ТАСС");
    assert_eq!(feeds_got[1]["items"].as_array().unwrap().len(), 8);
    let again = call("get_news", host(&server, &feeds, &local), json!({}))
        .await
        .unwrap();
    assert_eq!(again, got, "second call is served from cache");
}

#[tokio::test(flavor = "multi_thread")]
async fn all_feeds_failing_is_an_error() {
    let server = MockServer::start().await;
    let host = host(&server, &["/missing", "/gone"], &Arc::default());
    let err = call("get_news", host, json!({})).await.unwrap_err();
    assert!(err.starts_with("no feed answered: "), "{err}");
    assert_eq!(err.matches("404").count(), 2, "{err}");
    assert_eq!(err.matches("; ").count(), 1, "{err}");
}
