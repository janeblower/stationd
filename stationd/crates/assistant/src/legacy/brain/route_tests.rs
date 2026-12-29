use std::time::Duration;

use serde_json::json;
use tokio::sync::mpsc;
use wiremock::matchers::{body_string_contains, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::tests::{FEED, brain_with, completion, config, event_stream, llm_bodies, tool_call};
use super::*;
use crate::legacy::router::CHAT;
use stationd_helpers::legacy::convert::Speech;

/// News and weather plugins, and a router that asks `server`'s `/decide`
/// through provider `free`.
fn routed(server: &MockServer, router: serde_json::Value) -> Brain {
    brain_with(routed_config(server, router))
}

fn routed_config(server: &MockServer, router: serde_json::Value) -> Config {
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
    cfg
}

fn routes() -> serde_json::Value {
    json!({"routes": {
        "news": {"description": "новости", "skills": ["news"]},
        "lookup": {"description": "поиск", "skills": ["news"], "call": "get_news", "filler": "search"},
        "chat": {"description": "разговор", "skills": []}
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
    let result = b
        .think_as(user, decision.as_ref(), &Default::default(), &tx)
        .await;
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
    assert!(d.rules.is_empty());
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
async fn a_decided_route_without_skills_gets_no_tools() {
    let server = MockServer::start().await;
    Mock::given(path("/decide"))
        .respond_with(decided("chat", 0.95))
        .mount(&server)
        .await;
    Mock::given(path("/free/chat/completions"))
        .respond_with(completion("Ответ."))
        .mount(&server)
        .await;
    let b = routed(&server, routes());
    think_routed(&b, "а если бы я был медведем").await;
    let body = &llm_bodies(&server).await[0];
    assert!(
        !body.contains("\"tools\"") && !body.contains("get_news"),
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
    ready(&b, &["Ищу."]);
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
    let speaker = stationd_core::legacy::testing::Recorder::new();
    let b = brain_with(cfg).with_speaker(speaker.clone(), speaker.schedule.clone());
    ready(&b, &["Включаю."]);
    let (said, _) = super::tests::think(&b, "Включи Кино Группа крови").await;
    assert_eq!(said, ["Включаю.", "«Группа крови» группы Кино."]);
    let bodies = llm_bodies(&server).await;
    assert!(
        bodies[1].contains(r#""content":"Включаю.""#),
        "{}",
        bodies[1]
    );
}

/// Filler audio of `texts` in the test config's only voice.
fn ready(b: &Brain, texts: &[&str]) {
    for text in texts {
        let speech = Speech {
            pcm: vec![0; 240],
            rate: 24_000,
        };
        b.fillers.put("main", text, speech);
    }
}

#[tokio::test]
async fn a_silent_answer_gets_one_generic_filler() {
    let server = MockServer::start().await;
    Mock::given(path("/free/chat/completions"))
        .respond_with(completion("Ответ.").set_delay(Duration::from_millis(400)))
        .mount(&server)
        .await;
    let mut cfg = config(&server);
    cfg.fillers = Some(crate::legacy::fillers::Settings {
        watchdog_ms: 100,
        ..Default::default()
    });
    let b = brain_with(cfg);
    ready(&b, &["Секунду.", "Ищу."]);
    let (said, answer) = super::tests::think(&b, "Вопрос").await;
    assert_eq!(said, ["Секунду.", "Ответ."]);
    assert_eq!(answer.unwrap().value.text, "Секунду. Ответ.");
}

#[tokio::test]
async fn a_slow_route_says_its_filler_once_and_quick_answers_none() {
    let server = MockServer::start().await;
    Mock::given(path("/decide"))
        .respond_with(decided("lookup", 0.9))
        .mount(&server)
        .await;
    rss(&server, 200).await;
    Mock::given(path("/free/chat/completions"))
        .respond_with(completion("Снег.").set_delay(Duration::from_millis(300)))
        .mount(&server)
        .await;
    let mut router = routes();
    router["routes"]["chat"]["filler"] = json!("none");
    let b = routed(&server, router);
    ready(&b, &["Ищу.", "Секунду.", "Сейчас."]);
    let (_, said, _) = think_routed(&b, "что случилось").await;
    assert_eq!(said, ["Ищу.", "Снег."], "the watchdog adds nothing");

    let b = brain_with(config(&server));
    ready(&b, &["Секунду."]);
    let (said, _) = super::tests::think(&b, "Вопрос").await;
    assert_eq!(said, ["Снег."], "answered before the watchdog");
}

#[tokio::test]
async fn the_model_does_not_announce_the_search_after_the_route_filler() {
    let server = MockServer::start().await;
    Mock::given(path("/decide"))
        .respond_with(decided("lookup", 0.9))
        .mount(&server)
        .await;
    rss(&server, 200).await;
    Mock::given(path("/free/chat/completions"))
        .respond_with(completion("Сейчас поищу. Снег."))
        .mount(&server)
        .await;
    let b = routed(&server, routes());
    ready(&b, &["Ищу."]);
    let (_, said, _) = think_routed(&b, "что случилось").await;
    assert_eq!(said, ["Ищу.", "Снег."]);
}

#[tokio::test]
async fn no_filler_without_audio_in_the_answering_voice() {
    let server = MockServer::start().await;
    Mock::given(path("/free/chat/completions"))
        .respond_with(completion("Ответ.").set_delay(Duration::from_millis(300)))
        .mount(&server)
        .await;
    let mut cfg = config(&server);
    cfg.fillers = Some(crate::legacy::fillers::Settings {
        watchdog_ms: 50,
        ..Default::default()
    });
    let b = brain_with(cfg);
    let speech = Speech {
        pcm: vec![0; 240],
        rate: 24_000,
    };
    b.fillers.put("other", "Секунду.", speech);
    let (said, _) = super::tests::think(&b, "Вопрос").await;
    assert_eq!(said, ["Ответ."]);
}

#[tokio::test]
async fn filler_audio_is_made_once_kept_on_disk_and_remade_for_new_text() {
    let server = MockServer::start().await;
    Mock::given(path("/paid/audio/speech"))
        .respond_with(super::tests::speech())
        .expect(2)
        .mount(&server)
        .await;
    let dir = std::env::temp_dir().join(format!("stationd-fill-{}", uuid::Uuid::new_v4()));
    let mut cfg = config(&server);
    cfg.dir = dir.clone();
    let only = |text: &str| crate::legacy::fillers::Settings {
        phrases: Some([("generic".to_owned(), vec![text.to_owned()])].into()),
        ..Default::default()
    };
    cfg.fillers = Some(only("Секунду."));
    let b = brain_with(cfg.clone());
    assert_eq!(b.prepare_fillers().await, Ok(1));
    assert_eq!(b.prepare_fillers().await, Ok(0));
    assert!(b.filler_speech("Секунду.").is_some());
    let manifest = std::fs::read_to_string(dir.join("fillers/main/manifest.json")).unwrap();
    assert!(manifest.contains("Секунду.") && manifest.contains("tts:free"));

    let restarted = brain_with(cfg.clone());
    assert_eq!(restarted.prepare_fillers().await, Ok(0), "read from disk");
    assert!(restarted.filler_speech("Секунду.").is_some());

    cfg.fillers = Some(only("Минутку."));
    let edited = brain_with(cfg);
    assert_eq!(edited.prepare_fillers().await, Ok(1));
    let files: Vec<_> = std::fs::read_dir(dir.join("fillers/main"))
        .unwrap()
        .filter_map(|e| e.ok())
        .filter(|e| e.path().extension().is_some_and(|x| x == "pcm"))
        .collect();
    assert_eq!(files.len(), 1, "the old phrase's audio is gone");
    assert_eq!(
        edited.filler_status()["categories"]["generic"][0]["ready"],
        true
    );
    std::fs::remove_dir_all(dir).unwrap();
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

fn decided_with(confidence: f64, probabilities: serde_json::Value) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(json!({"answers": {"route":
        {"type": "choice", "choice": "news", "confidence": confidence,
         "probabilities": probabilities}}}))
}

#[tokio::test]
async fn an_unsure_decision_offers_the_likeliest_routes_and_a_hopeless_one_every_tool() {
    let likely = json!({"news": 0.5, "chat": 0.3, "lookup": 0.2});
    for (confidence, route, weather) in [(0.45, "news+chat", false), (0.2, CHAT, true)] {
        let server = MockServer::start().await;
        Mock::given(path("/decide"))
            .and(body_string_contains("Куда это?"))
            .respond_with(decided_with(confidence, likely.clone()))
            .mount(&server)
            .await;
        Mock::given(path("/free/chat/completions"))
            .respond_with(completion("Ответ."))
            .mount(&server)
            .await;
        let mut router = routes();
        router["instructions"] = json!("Куда это?");
        let b = routed(&server, router);
        let (d, _, _) = think_routed(&b, "что-то среднее").await;
        let d = d.unwrap();
        assert_eq!(d.route, route, "{confidence}");
        let body = &llm_bodies(&server).await[0];
        assert!(body.contains("get_news"), "{body}");
        assert_eq!(
            body.contains("get_weather"),
            weather,
            "{confidence}: {body}"
        );
    }
}

#[tokio::test]
async fn the_router_model_is_not_offered_routes_without_a_skill_on_offer() {
    let server = MockServer::start().await;
    Mock::given(path("/decide"))
        .respond_with(decided("news", 0.9))
        .mount(&server)
        .await;
    Mock::given(path("/free/chat/completions"))
        .respond_with(completion("Ответ."))
        .mount(&server)
        .await;
    let mut router = routes();
    router["routes"]["ghost"] = json!({"description": "призрак", "skills": ["no_such_skill"]});
    let b = routed(&server, router);
    think_routed(&b, "что-то").await;
    let asked = server.received_requests().await.unwrap();
    let body = asked
        .iter()
        .find(|r| r.url.path() == "/decide")
        .map(|r| String::from_utf8_lossy(&r.body).into_owned())
        .unwrap();
    assert!(body.contains("news") && body.contains("chat"), "{body}");
    assert!(!body.contains("ghost"), "{body}");
}

#[tokio::test]
async fn a_rule_that_cannot_answer_hands_over_to_the_next_one_with_the_same_words() {
    let server = MockServer::start().await;
    rss(&server, 200).await;
    let mut router = routes();
    // Not on offer here: no device skills.
    router["rules"].as_array_mut().unwrap().insert(
        0,
        json!({"pattern": "^прочитай новости$", "route": "chat", "tool": "whisper_mode",
               "args": {"on": true}, "say": "Буду шептать."}),
    );
    let b = routed(&server, router);
    let (d, said, thought) = think_routed(&b, "Прочитай новости").await;
    let d = d.unwrap();
    assert_eq!((d.route.as_str(), d.rules.len()), ("chat", 2));
    assert_eq!(said, ["Вот новости."]);
    assert!(thought.tools[0].starts_with("get_news"));
    assert!(llm_bodies(&server).await.is_empty());
}

#[tokio::test]
async fn stop_pauses_the_radio_whatever_rules_the_config_saved() {
    let server = MockServer::start().await;
    Mock::given(path("/decide"))
        .respond_with(decided("device", 0.98))
        .expect(0)
        .mount(&server)
        .await;
    // routes() holds no player rules, as a config saved before they existed.
    let mut cfg = routed_config(&server, routes());
    cfg.plugins = serde_json::from_value(json!({"radio": {"connections": {"radio":
        {"type": "radio", "stations": {"Рекорд": "https://r/p.m3u8"}}}}}))
    .unwrap();
    cfg.validate().unwrap();
    let speaker = stationd_core::legacy::testing::Recorder::new();
    let b = brain_with(cfg).with_speaker(speaker.clone(), speaker.schedule.clone());
    b.set_player(Some(stationd_core::legacy::device::Player {
        state: "playing",
        stream_id: "stationd-radio-1796732783708".into(),
        offset_ms: 163_581,
    }));
    let (d, said, thought) = think_routed(&b, "Стоп.").await;
    let d = d.unwrap();
    assert!(d.by.starts_with("player "), "{}", d.by);
    assert_eq!(said, ["Поставила на паузу."]);
    assert!(
        thought.tools[0].starts_with("pause_radio"),
        "{:?}",
        thought.tools
    );
    assert_eq!(speaker.sent(), [stationd_core::legacy::Command::Pause]);
    assert!(llm_bodies(&server).await.is_empty());
}

#[tokio::test]
async fn volume_commands_skip_the_rules_and_the_backends() {
    let server = MockServer::start().await;
    Mock::given(path("/decide"))
        .respond_with(decided("chat", 0.9))
        .expect(0)
        .mount(&server)
        .await;
    let b = routed(&server, routes());
    let d = b.route("Сделай потише").await.unwrap();
    assert_eq!((d.route.as_str(), d.by.as_str()), ("device", "volume"));
    let [rule] = d.rules.as_slice() else {
        panic!("{:?}", d.rules)
    };
    assert_eq!(rule.tool.as_deref(), Some("set_volume"));
    assert_eq!(rule.args["change"], -1);
}

#[tokio::test]
async fn a_sleep_timer_is_set_without_the_model() {
    let server = MockServer::start().await;
    Mock::given(path("/decide"))
        .respond_with(decided("chat", 0.9))
        .expect(0)
        .mount(&server)
        .await;
    let cfg = routed_config(&server, routes());
    let speaker = stationd_core::legacy::testing::Recorder::new();
    let schedule = &speaker.schedule;
    let b = brain_with(cfg).with_speaker(speaker.clone(), schedule.clone());
    b.set_player(Some(stationd_core::legacy::device::Player {
        state: "playing",
        stream_id: "stationd-radio-1".into(),
        offset_ms: 0,
    }));
    let (d, said, _) = think_routed(&b, "Выключи радио через полчаса.").await;
    assert_eq!(d.unwrap().by, "sleep");
    assert_eq!(said, ["Хорошо, выключу радио через полчаса."]);
    let [stop] = schedule.list().try_into().unwrap();
    assert_eq!(stop.kind, stationd_core::legacy::schedule::Kind::Stop);
    assert!(llm_bodies(&server).await.is_empty());
}

#[tokio::test]
async fn answers_without_the_model_are_voiced_ahead_and_need_no_synthesis() {
    let server = MockServer::start().await;
    Mock::given(path("/paid/audio/speech"))
        .respond_with(super::tests::speech())
        .expect(0)
        .mount(&server)
        .await;
    let b = routed(&server, routes());
    let ahead = b.offline_answers();
    for text in ["Вот новости.", "Сделала тише.", "Громкость шесть."]
    {
        assert!(ahead.contains(&text.to_owned()), "{text}");
    }
    let speech = Speech {
        pcm: vec![0; 240],
        rate: 24_000,
    };
    b.fillers.put("main", "Сделала тише.", speech);
    let voiced = b.voice("Сделала тише.").await.unwrap();
    assert_eq!(voiced.route, "filler main");
    assert!(!voiced.value.is_empty());
}
