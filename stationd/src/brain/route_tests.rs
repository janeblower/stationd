use std::time::Duration;

use serde_json::json;
use tokio::sync::mpsc;
use wiremock::matchers::{body_string_contains, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::tests::{FEED, brain_with, completion, config, event_stream, llm_bodies, tool_call};
use super::*;
use crate::router::CHAT;

/// News and weather plugins, and a router that asks `server`'s `/decide`
/// through provider `free`.
fn routed(server: &MockServer, router: serde_json::Value) -> Brain {
    let mut cfg = config(server);
    if let Some(Provider::Openai(p)) = cfg.providers.get_mut("free") {
        p.decisions_path = Some("/decide".into());
    }
    cfg.plugins = serde_json::from_value(json!({
        "news": {"connections": {"rss": {"type": "rss", "feeds": [format!("{}/rss", server.uri())]}}},
        "weather": {"connections": {"open_meteo": {"type": "open_meteo", "name": "Дом",
            "latitude": 55.7, "longitude": 37.6}}}
    }))
    .unwrap();
    let mut router: Router = serde_json::from_value(router).unwrap();
    router.backends = vec![Backend {
        provider: "free".into(),
        model: "decider".into(),
    }];
    cfg.router = Some(router);
    cfg.validate().unwrap();
    brain_with(cfg)
}

fn routes() -> serde_json::Value {
    json!({"routes": {
        "news": {"description": "новости", "skills": ["news"]},
        "lookup": {"description": "поиск", "skills": ["news"], "call": "get_news", "filler": "Ищу."},
        "chat": {"description": "разговор"}
    }, "rules": [
        {"pattern": "^прочитай новости$", "route": "news", "tool": "get_news", "say": "Вот новости."},
        {"pattern": "^новости", "route": "news"}
    ]})
}

fn decided(route: &str, confidence: f64) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(json!({"answers": {"route":
        {"type": "choice", "choice": route, "confidence": confidence}}}))
}

async fn rss(server: &MockServer, status: u16) {
    Mock::given(path("/rss"))
        .respond_with(ResponseTemplate::new(status).set_body_string(FEED))
        .mount(server)
        .await;
}

async fn think_routed(b: &Brain, user: &str) -> (Option<Decision>, Vec<String>, Thought) {
    let decision = b.route(user).await;
    let (tx, mut rx) = mpsc::unbounded_channel();
    let result = b.think_as(user, decision.as_ref(), &tx).await;
    drop(tx);
    let mut said = Vec::new();
    while let Some(sentence) = rx.recv().await {
        said.push(sentence);
    }
    (decision, said, result.unwrap().value)
}

#[tokio::test]
async fn a_rule_decides_without_asking_the_backends() {
    let server = MockServer::start().await;
    Mock::given(path("/decide"))
        .respond_with(decided("chat", 0.9))
        .expect(0)
        .mount(&server)
        .await;
    let b = routed(&server, routes());
    let d = b.route("Новости спорта?").await.unwrap();
    assert_eq!((d.route.as_str(), d.by.as_str()), ("news", "rule 2"));
    assert!(d.rule.is_none());
}

#[tokio::test]
async fn a_direct_rule_answers_without_the_model_unless_its_tool_fails() {
    let server = MockServer::start().await;
    rss(&server, 200).await;
    Mock::given(path("/free/chat/completions"))
        .respond_with(completion("Ответила модель."))
        .mount(&server)
        .await;
    let b = routed(&server, routes());
    let (_, said, thought) = think_routed(&b, "Прочитай новости!").await;
    assert_eq!(said, ["Вот новости."]);
    assert!(thought.tools[0].starts_with("get_news"));
    assert!(llm_bodies(&server).await.is_empty());

    let server = MockServer::start().await;
    rss(&server, 500).await;
    Mock::given(path("/free/chat/completions"))
        .respond_with(completion("Ответила модель."))
        .mount(&server)
        .await;
    let b = routed(&server, routes());
    let (_, said, _) = think_routed(&b, "Прочитай новости").await;
    assert_eq!(said, ["Ответила модель."]);
}

#[tokio::test]
async fn a_decided_route_narrows_the_tools() {
    let server = MockServer::start().await;
    Mock::given(path("/decide"))
        .respond_with(decided("news", 0.93))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(path("/free/chat/completions"))
        .respond_with(completion("Ответ."))
        .mount(&server)
        .await;
    let b = routed(&server, routes());
    let (d, _, _) = think_routed(&b, "что пишут в газетах").await;
    let d = d.unwrap();
    assert_eq!(d.route, "news");
    assert_eq!(d.by, "router free/decider");
    assert_eq!(d.confidence, Some(0.93));
    let body = &llm_bodies(&server).await[0];
    assert!(
        body.contains("get_news") && !body.contains("get_weather"),
        "{body}"
    );
}

#[tokio::test]
async fn unsure_refused_or_slow_decisions_go_to_chat_with_every_tool() {
    for (answer, why) in [
        (decided("news", 0.4), "news not taken"),
        (
            ResponseTemplate::new(200)
                .set_body_json(json!({"answers": {"route": {"type": "refusal"}}})),
            "refused",
        ),
        (
            decided("news", 0.9).set_delay(Duration::from_secs(2)),
            "timed out",
        ),
    ] {
        let server = MockServer::start().await;
        Mock::given(path("/decide"))
            .respond_with(answer)
            .mount(&server)
            .await;
        Mock::given(path("/free/chat/completions"))
            .respond_with(completion("Ответ."))
            .mount(&server)
            .await;
        let mut router = routes();
        router["timeout_ms"] = json!(200);
        let b = routed(&server, router);
        let (d, _, _) = think_routed(&b, "что-то непонятное").await;
        let d = d.unwrap();
        assert_eq!(d.route, CHAT);
        assert!(d.by.contains(why), "{}", d.by);
        assert!(d.took < Duration::from_millis(600), "{:?}", d.took);
        let body = &llm_bodies(&server).await[0];
        assert!(body.contains("get_news") && body.contains("get_weather"));
    }
}

#[tokio::test]
async fn a_route_with_a_call_runs_it_first_and_the_model_only_answers() {
    let server = MockServer::start().await;
    Mock::given(path("/decide"))
        .respond_with(decided("lookup", 0.9))
        .mount(&server)
        .await;
    rss(&server, 200).await;
    Mock::given(path("/free/chat/completions"))
        .respond_with(completion("В Москве снег."))
        .mount(&server)
        .await;
    let b = routed(&server, routes());
    let (_, said, thought) = think_routed(&b, "что случилось сегодня").await;
    assert_eq!(said, ["Ищу.", "В Москве снег."]);
    assert_eq!(thought.text, "Ищу. В Москве снег.");
    let bodies = llm_bodies(&server).await;
    assert_eq!(bodies.len(), 1);
    assert!(!bodies[0].contains("\"tools\""));
    assert!(bodies[0].contains("Снег в Москве"), "{}", bodies[0]);
}

#[tokio::test]
async fn the_model_does_not_repeat_the_music_filler() {
    let server = MockServer::start().await;
    Mock::given(path("/free/chat/completions"))
        .and(wiremock::matchers::body_string_contains(
            "\"role\":\"tool\"",
        ))
        .respond_with(event_stream(&[super::tests::delta(
            "Включаю «Группа крови» группы Кино.",
        )]))
        .with_priority(1)
        .mount(&server)
        .await;
    Mock::given(path("/free/chat/completions"))
        .respond_with(event_stream(&[tool_call(
            "play_music",
            r#"{"query":"Кино Группа крови"}"#,
        )]))
        .with_priority(2)
        .mount(&server)
        .await;
    let mut cfg = config(&server);
    cfg.plugins = serde_json::from_value(json!({"music": {"connections": {"yt_resolver":
        {"type": "http", "base_url": format!("{}/yt", server.uri()), "allow_private": true}}}}))
    .unwrap();
    let schedule = crate::schedule::Schedule::load(None, jiff::tz::TimeZone::UTC).unwrap();
    let b = brain_with(cfg).with_schedule(Arc::new(schedule));
    let (said, _) = super::tests::think(&b, "Включи Кино Группа крови").await;
    assert_eq!(said[0], "Включаю Кино Группа крови.");
    assert_eq!(said[1], "«Группа крови» группы Кино.");
    let bodies = llm_bodies(&server).await;
    assert!(
        bodies[1].contains(r#""content":"Включаю Кино Группа крови.""#),
        "{}",
        bodies[1]
    );
}

#[test]
fn a_repeated_filler_word_is_dropped() {
    let filler = || Some("Включаю Кино.".to_owned());
    assert_eq!(unrepeated(filler(), "Включаю Кино.".into()), None);
    assert_eq!(
        unrepeated(filler(), "Включаю: Группа крови.".into()).as_deref(),
        Some("Группа крови.")
    );
    assert_eq!(
        unrepeated(filler(), "Играет Кино.".into()).as_deref(),
        Some("Играет Кино.")
    );
    assert_eq!(
        unrepeated(None, "Включаю.".into()).as_deref(),
        Some("Включаю.")
    );
}

fn news_brain(server: &MockServer) -> Brain {
    let mut cfg = config(server);
    cfg.plugins = serde_json::from_value(json!({"news": {"connections": {"rss":
        {"type": "rss", "feeds": [format!("{}/rss", server.uri())]}}}}))
    .unwrap();
    brain_with(cfg)
}

#[tokio::test]
async fn a_claimed_action_without_a_tool_is_asked_again_and_not_spoken() {
    let server = MockServer::start().await;
    rss(&server, 200).await;
    let llm = || Mock::given(path("/free/chat/completions"));
    llm()
        .and(body_string_contains("\"role\":\"tool\""))
        .respond_with(completion("В Москве снег."))
        .with_priority(1)
        .mount(&server)
        .await;
    llm()
        .and(body_string_contains("не вызвала инструмент"))
        .respond_with(event_stream(&[tool_call("get_news", "{}")]))
        .with_priority(2)
        .mount(&server)
        .await;
    llm()
        .respond_with(completion("Готово, будильник на 12:58."))
        .with_priority(3)
        .mount(&server)
        .await;
    let b = news_brain(&server);
    let (said, answer) = super::tests::think(&b, "Поставь будильник").await;
    assert_eq!(said, ["В Москве снег."]);
    let tools = answer.unwrap().value.tools;
    assert!(tools[0].starts_with("claimed without a tool"), "{tools:?}");
    let bodies = llm_bodies(&server).await;
    assert!(bodies[0].contains("Никогда не сообщай о действии"));
    assert!(
        bodies[0].contains(r"Поставь будильник\n\n(Сейчас "),
        "{}",
        bodies[0]
    );
}

#[tokio::test]
async fn a_second_claim_without_a_tool_is_reported_as_not_done() {
    let server = MockServer::start().await;
    Mock::given(path("/free/chat/completions"))
        .respond_with(completion("Готово. Будильник поставлен."))
        .mount(&server)
        .await;
    let b = news_brain(&server);
    let (said, _) = super::tests::think(&b, "Поставь будильник").await;
    assert_eq!(said, [NOT_DONE]);
    assert_eq!(llm_bodies(&server).await.len(), 2);
}

#[tokio::test]
async fn plain_answers_and_answers_without_tools_are_not_held() {
    let server = MockServer::start().await;
    Mock::given(path("/free/chat/completions"))
        .respond_with(completion("Готово, вот анекдот."))
        .mount(&server)
        .await;
    let b = brain_with(config(&server));
    let (said, _) = super::tests::think(&b, "Расскажи анекдот").await;
    assert_eq!(
        said,
        ["Готово, вот анекдот."],
        "no tools offered, nothing to guard"
    );
    assert!(!claims_action("Сейчас 12:53."));
    assert!(claims_action("Остановила музыку."));
}
