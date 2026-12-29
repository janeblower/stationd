//! The built-in tools but Home Assistant's.

use std::time::Duration;

use serde_json::{Value, json};
use stationd_cloud::Reply;
use stationd_core::{Command, Noise, Source, Stream};
use stationd_providers::{Completion, ProviderStatus, RouteState};
use wiremock::matchers::{body_partial_json, header, method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::{Bench, Setup, copy};

/// The one stream the speaker was told to play.
fn played(bench: &Bench) -> Stream {
    match &bench.sent()[..] {
        [Command::Play(stream)] | [Command::Play(stream), Command::ClearStop] => stream.clone(),
        other => panic!("{other:?}"),
    }
}

fn url(stream: &Stream) -> &str {
    match &stream.source {
        Source::Url { url, .. } => url,
        Source::Noise(_) => panic!("a noise"),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn timers_are_set_paused_listed_and_cancelled() {
    let bench = Bench::plain().await;
    let args = json!({"seconds": "300", "title": "чай"});
    let set = bench.run("set_timer", args).await.unwrap();
    assert_eq!(
        (&set["id"], &set["kind"], &set["text"]),
        (&json!(1), &json!("timer"), &json!("чай"))
    );
    assert!(set["seconds_left"].as_i64().unwrap() >= 299, "{set}");
    assert!(
        set["at"].is_string() && set.get("paused").is_none(),
        "{set}"
    );
    let id = json!({"id": 1});
    let paused = bench.run("pause_timer", id.clone()).await.unwrap();
    assert_eq!(paused["paused"], true);
    assert!(bench.run("pause_timer", id.clone()).await.is_err());
    let resumed = bench.run("resume_timer", id.clone()).await.unwrap();
    assert!(resumed.get("paused").is_none(), "{resumed}");
    let list = bench.run("list_timers", json!({})).await.unwrap();
    assert_eq!(list["items"].as_array().unwrap().len(), 1);
    bench.run("cancel_timer", id.clone()).await.unwrap();
    assert_eq!(
        bench.run("cancel_timer", id).await.unwrap_err(),
        "записи 1 нет"
    );
    let list = bench.run("list_timers", json!({})).await.unwrap();
    assert_eq!(list, json!({"items": []}));
}

#[tokio::test(flavor = "multi_thread")]
async fn arguments_of_timers_are_checked() {
    let bench = Bench::plain().await;
    for (tool, args, error) in [
        ("set_timer", json!({}), "seconds is required"),
        (
            "set_timer",
            json!({"seconds": 1.5}),
            "seconds must be a whole number",
        ),
        ("set_timer", json!({"seconds": 0}), "таймер бывает"),
        ("cancel_timer", json!({"id": -1}), "id is a number"),
        ("resume_timer", json!({"id": 7}), "таймера 7 нет"),
        (
            "set_alarm",
            json!({"time": "07:00", "days": [300]}),
            "days are numbers 1 to 7",
        ),
        (
            "set_alarm",
            json!({"time": "07:00", "days": [8]}),
            "дни недели",
        ),
        ("set_alarm", json!({"time": "утром"}), "\"утром\" не похоже"),
    ] {
        let err = bench.run(tool, args.clone()).await.unwrap_err();
        assert!(err.starts_with(error), "{tool} {args}: {err}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn alarms_and_reminders_describe_themselves() {
    let bench = Bench::plain().await;
    let weekly = json!({"time": "07:30", "days": [5, "1"], "title": "работа", "date": ""});
    let alarm = bench.run("set_alarm", weekly).await.unwrap();
    assert_eq!(
        (&alarm["kind"], &alarm["weekdays"], &alarm["text"]),
        (&json!("alarm"), &json!([1, 5]), &json!("работа"))
    );
    let once = json!({"time": "06:00", "date": "2099-01-02"});
    let once = bench.run("set_alarm", once).await.unwrap();
    assert!(once.get("weekdays").is_none(), "{once}");
    let reminder = json!({"at": "2099-01-01T09:00", "text": "позвонить"});
    let reminder = bench.run("set_reminder", reminder).await.unwrap();
    assert_eq!(reminder["kind"], "reminder");
}

#[tokio::test(flavor = "multi_thread")]
async fn volume_takes_levels_percents_and_changes() {
    let bench = Bench::plain().await;
    for (args, level) in [
        (json!({"level": 7}), 7),
        (json!({"level": "0"}), 0),
        (json!({"percent": 30}), 3),
        (json!({"percent": 45}), 5),
        (json!({"level": 2, "percent": 90}), 9),
        (json!({"level": 6}), 6),
        (json!({"change": 2}), 8),
        (json!({"change": -5}), 3),
        (json!({"change": 9}), 10),
        (json!({"change": -10}), 0),
    ] {
        let out = bench.run("set_volume", args.clone()).await;
        assert_eq!(out.unwrap(), json!({ "level": level }), "{args}");
        assert_eq!(bench.sent(), [Command::Volume(level)]);
    }
    for (args, error) in [
        (
            json!({"level": 15}),
            "volume goes from 0 to 10, not 15; ask the user again",
        ),
        (
            json!({"percent": 150}),
            "150 percent is not 0 to 100; ask the user again",
        ),
        (json!({}), "give a level or a percent"),
        (json!({"percent": 5.5}), "percent must be a whole number"),
    ] {
        let err = bench.run("set_volume", args.clone()).await.unwrap_err();
        assert_eq!(err, error, "{args}");
    }
    assert_eq!(bench.sent(), []);
    let out = bench
        .run("mute_sound", json!({"muted": true}))
        .await
        .unwrap();
    assert_eq!(out, json!({"muted": true}));
    assert_eq!(bench.sent(), [Command::Mute(true)]);
    bench.room.0.set(|s| (s.volume, s.muted) = (6, true));
    let out = bench.run("get_volume", json!({})).await.unwrap();
    assert_eq!(out, json!({"level": 6, "muted": true}));
}

#[tokio::test(flavor = "multi_thread")]
async fn whispers_for_good_or_once() {
    let bench = Bench::plain().await;
    for (args, answer, sent) in [
        (json!({"on": true}), json!(true), Command::Whisper(true)),
        (
            json!({"on": false, "once": true}),
            json!(false),
            Command::Whisper(false),
        ),
        (
            json!({"on": true, "once": true}),
            json!("this reply"),
            Command::WhisperOnce,
        ),
    ] {
        let out = bench.run("whisper_mode", args).await.unwrap();
        assert_eq!(out, json!({ "whisper": answer }));
        assert_eq!(bench.sent(), [sent]);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn sounds_are_found_by_name_and_own_ones_win() {
    let own = json!({"sounds": {"sounds": {"Лес": "https://x/forest.mp3"}}});
    let bench = Bench::new(Setup {
        integrations: own,
        ..Setup::default()
    })
    .await;
    for (asked, title, noise) in [
        ("Шум дождя", "дождь", Noise::Rain),
        ("шум", "белый шум", Noise::White),
        ("Розовый шум", "розовый шум", Noise::Pink),
        ("звуки моря", "море", Noise::Sea),
        ("rain", "дождь", Noise::Rain),
    ] {
        let out = bench.run("play_sound", json!({ "sound": asked })).await;
        assert_eq!(
            out.unwrap(),
            json!({"playing": title, "minutes": null}),
            "{asked}"
        );
        assert_eq!(played(&bench).source, Source::Noise(noise), "{asked}");
    }
    bench
        .run("play_sound", json!({"sound": "лес"}))
        .await
        .unwrap();
    assert_eq!(url(&played(&bench)), "https://x/forest.mp3");
    let err = bench
        .run("play_sound", json!({"sound": "Камин"}))
        .await
        .unwrap_err();
    assert!(
        err.starts_with("no sound \"Камин\"; known: ") && err.contains("Лес"),
        "{err}"
    );
    assert_eq!(bench.sent(), []);

    let timed = json!({"sound": "море", "minutes": 30});
    bench.run("play_sound", timed).await.unwrap();
    assert_eq!(bench.room.0.schedule.list().len(), 1);
    bench
        .run("play_sound", json!({"sound": "море"}))
        .await
        .unwrap();
    assert!(
        bench.room.0.schedule.list().is_empty(),
        "no minutes, no timer"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn whatever_plays_is_paused_stopped_and_timed() {
    let bench = Bench::plain().await;
    for tool in ["pause_playback", "sleep_timer"] {
        let args = json!({"minutes": 30});
        assert!(
            bench.run(tool, args).await.is_err(),
            "{tool}: nothing plays"
        );
    }
    bench.room.now("someone's", true, 0);
    for (args, left) in [
        (json!({"seconds": 30}), 30),
        (json!({"minutes": 0.5}), 30),
        (json!({"minutes": 30}), 1800),
    ] {
        let set = bench.run("sleep_timer", args).await.unwrap();
        assert_eq!(set["kind"], "stop");
        assert!(
            (left - 1..=left).contains(&set["seconds_left"].as_i64().unwrap()),
            "{set}"
        );
    }
    let out = bench
        .run("sleep_timer", json!({"minutes": 0}))
        .await
        .unwrap();
    assert_eq!(out, json!({"cancelled": true}));
    assert!(bench.room.0.schedule.list().is_empty());
    bench.sent();
    let out = bench.run("pause_playback", json!({})).await.unwrap();
    assert_eq!(out, json!({"paused": "t"}));
    bench.run("stop_playback", json!({})).await.unwrap();
    assert_eq!(bench.sent(), [Command::Pause, Command::StopPlayer]);
}

fn stations(default: Option<&str>) -> Setup {
    let stations = json!({"DFM": "d", "Радио Рекорд": "r", "Рекорд Рок": "rr", "Шансон": "s"});
    Setup {
        integrations: json!({"radio": {"stations": stations, "default": default}}),
        ..Setup::default()
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn stations_are_found_by_any_spelling() {
    let bench = Bench::new(stations(None)).await;
    for (asked, station, at) in [
        ("рекорд рок", "Рекорд Рок", "rr"),
        ("Рекорд", "Радио Рекорд", "r"),
        ("радио шансон", "Шансон", "s"),
        ("", "Радио Рекорд", "r"),
    ] {
        let out = bench.run("play_radio", json!({ "station": asked })).await;
        assert_eq!(out.unwrap(), json!({ "playing": station }), "{asked}");
        assert_eq!(url(&played(&bench)), at, "{asked}");
    }
    let err = bench.run("play_radio", json!({"station": "Европа"})).await;
    assert_eq!(
        err.unwrap_err(),
        "no station \"Европа\"; known: [\"DFM\", \"Радио Рекорд\", \"Рекорд Рок\", \"Шансон\"]"
    );
    let bench = Bench::new(stations(Some("Шансон"))).await;
    bench.refresh().await;
    let radio = bench.definition("play_radio").unwrap();
    let about = radio["description"].as_str().unwrap();
    assert!(
        about.ends_with("Without a station, plays Шансон."),
        "{about}"
    );
    let known = &radio["parameters"]["properties"]["station"]["enum"];
    assert_eq!(known.as_array().unwrap().len(), 4);
    let out = bench.run("play_radio", json!({})).await.unwrap();
    assert_eq!(out, json!({"playing": "Шансон"}));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_station_goes_on_live() {
    let bench = Bench::new(stations(None)).await;
    let paused = || json!({"if_paused": true});
    let err = bench.run("resume_radio", paused()).await.unwrap_err();
    assert_eq!(err, "no station was played");
    bench
        .run("play_radio", json!({"station": "DFM"}))
        .await
        .unwrap();
    let id = played(&bench).id;
    let err = bench.run("resume_radio", paused()).await.unwrap_err();
    assert_eq!(err, "the radio already plays");
    let out = bench.run("resume_radio", json!({})).await.unwrap();
    assert_eq!(
        out,
        json!({"playing": "DFM"}),
        "«включи радио» while it plays"
    );
    assert_eq!(bench.sent(), [], "and the stream goes on");
    bench.room.now("someone-else", false, 0);
    let err = bench.run("resume_radio", paused()).await.unwrap_err();
    assert_eq!(err, "the radio is not paused");
    bench.room.now(&id, false, 5_000);
    // The id holds the millisecond it was made in.
    tokio::time::sleep(Duration::from_millis(2)).await;
    bench.run("resume_radio", paused()).await.unwrap();
    let again = played(&bench);
    assert_eq!((url(&again), again.offset_ms), ("d", 0));
    assert_ne!(again.id, id, "a fresh stream, live");
}

async fn resolver(q: &str, status: u16, body: Value) -> MockServer {
    let server = MockServer::start().await;
    Mock::given(path("/resolve"))
        .and(query_param("q", q))
        .and(header("authorization", "Bearer t0k"))
        .respond_with(ResponseTemplate::new(status).set_body_json(body))
        .mount(&server)
        .await;
    server
}

async fn music(url: &str) -> Bench {
    Bench::new(Setup {
        integrations: json!({"music": {"url": url}}),
        secrets: vec![("music/token", "t0k")],
        ..Setup::default()
    })
    .await
}

/// An answer of the resolver whose link expires `in_s` from now.
fn track(url: &str, in_s: i64) -> Value {
    json!({"url": url, "title": "Yesterday", "artist": "The Beatles",
           "duration_s": 126, "expires_at": jiff::Timestamp::now().as_second() + in_s})
}

#[tokio::test(flavor = "multi_thread")]
async fn music_plays_and_goes_on_from_where_it_was() {
    let server = resolver("битлз", 200, track("https://g/v?1", 10_000)).await;
    let bench = music(&server.uri()).await;
    let none = bench.run("now_playing", json!({})).await.unwrap();
    assert_eq!(none, json!({"playing": null}));
    let err = bench.run("resume_music", json!({})).await.unwrap_err();
    assert_eq!(err, "nothing was played");
    let out = bench.run("play_music", json!({"query": " битлз "})).await;
    assert_eq!(
        out.unwrap(),
        json!({"playing": "Yesterday", "artist": "The Beatles", "duration_s": 126})
    );
    let id = played(&bench).id;
    let now = bench.run("now_playing", json!({})).await.unwrap();
    assert_eq!(
        now,
        json!({"title": "Yesterday", "artist": "The Beatles", "state": "playing"})
    );
    let err = bench.run("resume_music", json!({"if_paused": true})).await;
    assert_eq!(err.unwrap_err(), "Музыка уже играет");

    bench.room.now(&id, false, 61_000);
    let out = bench.run("resume_music", json!({"if_paused": true})).await;
    assert_eq!(out.unwrap(), json!({"playing": "Yesterday"}));
    let on = played(&bench);
    assert_eq!((on.id.as_str(), on.offset_ms), (id.as_str(), 61_000));

    bench.room.now("someone-else", true, 0);
    let now = bench.run("now_playing", json!({})).await.unwrap();
    assert_eq!(now["state"], "stopped");
    let err = bench.run("resume_music", json!({"if_paused": true})).await;
    assert_eq!(err.unwrap_err(), "the music is not paused");
    assert_eq!(bench.sent(), []);
    // The id of a stream is the millisecond it began in.
    tokio::time::sleep(Duration::from_millis(2)).await;
    bench.run("resume_music", json!({})).await.unwrap();
    let anew = played(&bench);
    assert_eq!(anew.offset_ms, 0);
    assert_ne!(anew.id, id, "from the start, not from a pause");
    assert_eq!(server.received_requests().await.unwrap().len(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stale_link_is_resolved_again() {
    let server = resolver("битлз", 200, track("https://g/v?1", 100)).await;
    let bench = music(&server.uri()).await;
    bench
        .run("play_music", json!({"query": "битлз"}))
        .await
        .unwrap();
    let first = played(&bench).id;
    bench.room.now(&first, false, 5_000);
    tokio::time::sleep(Duration::from_millis(2)).await;
    bench.run("resume_music", json!({})).await.unwrap();
    let again = played(&bench);
    assert_eq!(again.offset_ms, 5_000);
    assert_ne!(again.id, first, "a fresh stream id");
    assert_eq!(server.received_requests().await.unwrap().len(), 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn music_says_what_went_wrong() {
    let e = json!({"error": "e"});
    let link = json!({"url": "file:///etc/passwd", "title": "t"});
    for (status, body, error) in [
        (404, e.clone(), "Не нашла"),
        (401, e.clone(), "Сервис музыки не принял ключ"),
        (503, e.clone(), "Сервис музыки недоступен"),
        (502, e, "Не получилось включить: HTTP 502 e"),
        (500, json!([1]), "Не получилось включить: HTTP 500 "),
        (200, link, "the resolver gave no web link"),
        (200, json!({"title": 5}), "the resolver's answer is unclear"),
    ] {
        let server = resolver("x", status, body).await;
        let bench = music(&server.uri()).await;
        let err = bench.run("play_music", json!({"query": "x"})).await;
        assert_eq!(err.unwrap_err(), error);
    }
    let bench = music("http://127.0.0.1:9").await;
    let err = bench.run("play_music", json!({"query": "x"})).await;
    assert_eq!(err.unwrap_err(), "Сервис музыки недоступен");
    let err = bench.run("play_music", json!({"query": "  "})).await;
    assert_eq!(err.unwrap_err(), "query is required");
}

#[tokio::test(flavor = "multi_thread")]
async fn the_resolver_is_checked_with_its_token() {
    let server = MockServer::start().await;
    Mock::given(path("/resolve"))
        .and(header("authorization", "Bearer t0k"))
        .respond_with(ResponseTemplate::new(400))
        .mount(&server)
        .await;
    let bench = music(&server.uri()).await;
    bench.refresh().await;
    assert_eq!(bench.view("music")["state"], "ok");
}

fn feed(title: &str, items: usize) -> String {
    let items: String = (0..items)
        .map(|i| {
            format!("<item><title>Новость {i}</title><description>Коротко</description></item>")
        })
        .collect();
    format!("<rss><channel><title>{title}</title>{items}</channel></rss>")
}

async fn news(server: &MockServer, feeds: &[&str]) -> Bench {
    let feeds: Vec<String> = feeds
        .iter()
        .map(|f| format!("{}{f}", server.uri()))
        .collect();
    Bench::new(Setup {
        integrations: json!({"news": {"feeds": feeds}}),
        ..Setup::default()
    })
    .await
}

#[tokio::test(flavor = "multi_thread")]
async fn news_merge_feeds_skip_failures_and_are_kept() {
    let server = MockServer::start().await;
    for (at, title, items) in [("/rbc", "РБК", 2), ("/tass", "ТАСС", 12)] {
        Mock::given(method("GET"))
            .and(path(at))
            .respond_with(ResponseTemplate::new(200).set_body_string(feed(title, items)))
            .expect(1)
            .mount(&server)
            .await;
    }
    let bench = news(&server, &["/rbc", "/tass", "/missing"]).await;
    let got = bench.run("get_news", json!({})).await.unwrap();
    let feeds = got["feeds"].as_array().unwrap();
    assert_eq!(
        feeds[0],
        json!({"source": "РБК", "items": ["Новость 0. Коротко", "Новость 1. Коротко"]})
    );
    assert_eq!(
        (feeds.len(), feeds[1]["items"].as_array().unwrap().len()),
        (2, 8)
    );
    let again = bench.run("get_news", json!({})).await.unwrap();
    assert_eq!(again, got, "the second time without a download");

    let bench = news(&server, &["/missing", "/gone"]).await;
    let err = bench.run("get_news", json!({})).await.unwrap_err();
    assert!(err.starts_with("no feed answered: "), "{err}");
    assert_eq!(err.matches("HTTP 404").count(), 2, "{err}");

    let bench = news(&server, &["/gone", "/late"]).await;
    let late = ResponseTemplate::new(200).set_body_string(feed("Поздняя", 1));
    Mock::given(path("/late"))
        .respond_with(late)
        .mount(&server)
        .await;
    bench.refresh().await;
    assert_eq!(bench.view("news")["state"], "down", "the first feed is");
    let got = bench.run("get_news", json!({})).await.unwrap();
    assert_eq!(
        got["feeds"][0]["source"], "Поздняя",
        "the others still tell"
    );
}

/// Weather with Open-Meteo played by `server`.
async fn weather(server: &MockServer, place: Value) -> Bench {
    let uri = server.uri();
    let changes = [
        ("https://api.open-meteo.com", uri.as_str()),
        ("https://geocoding-api.open-meteo.com", uri.as_str()),
    ];
    Bench::new(Setup {
        folders: vec![("weather", copy("weather", &changes))],
        integrations: json!({"weather": {"place": place}}),
        ..Setup::default()
    })
    .await
}

fn moscow() -> Value {
    json!({"name": "Москва", "latitude": 55.75, "longitude": 37.62})
}

#[tokio::test(flavor = "multi_thread")]
async fn the_forecast_at_home_is_compact() {
    let server = MockServer::start().await;
    let forecast = json!({
        "current": {"time": "2026-12-02T22:15", "temperature_2m": -9.8,
                    "apparent_temperature": -13.6, "relative_humidity_2m": 83,
                    "weather_code": 73, "wind_speed_10m": 0.85, "precipitation": 0.08},
        "daily": {"time": ["2026-12-02", "2026-12-03"], "weather_code": [73, 0],
                  "temperature_2m_max": [-7.0, -10.3], "temperature_2m_min": [-11.2, -19.4],
                  "precipitation_probability_max": [100],
                  "precipitation_sum": "x"}
    });
    Mock::given(method("GET"))
        .and(path("/v1/forecast"))
        .and(query_param("latitude", "55.75"))
        .and(query_param("longitude", "37.62"))
        .and(query_param("forecast_days", "2"))
        .and(query_param("timezone", "auto"))
        .and(query_param("wind_speed_unit", "ms"))
        .respond_with(ResponseTemplate::new(200).set_body_json(forecast))
        .expect(1)
        .mount(&server)
        .await;
    let bench = weather(&server, moscow()).await;
    let args = json!({"days": 2, "city": " москва "});
    assert_eq!(
        bench.run("get_weather", args).await.unwrap(),
        json!({
            "place": "Москва",
            "now": {"local_time": "2026-12-02T22:15", "weather": "снег", "temperature_c": -9.8,
                    "feels_like_c": -13.6, "humidity_pct": 83, "wind_ms": 0.85,
                    "precipitation_mm": 0.08},
            "daily": [
                {"date": "2026-12-02", "weather": "снег", "min_c": -11.2, "max_c": -7.0,
                 "precipitation_chance_pct": 100, "precipitation_mm": null},
                {"date": "2026-12-03", "weather": "ясно", "min_c": -19.4, "max_c": -10.3,
                 "precipitation_chance_pct": null, "precipitation_mm": null}
            ]
        })
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn days_are_clamped_and_gaps_are_null() {
    let server = MockServer::start().await;
    for (days, sent) in [(0, "1"), (30, "7")] {
        Mock::given(path("/v1/forecast"))
            .and(query_param("forecast_days", sent))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({})))
            .expect(1)
            .mount(&server)
            .await;
        let bench = weather(&server, moscow()).await;
        let got = bench
            .run("get_weather", json!({ "days": days }))
            .await
            .unwrap();
        assert_eq!(got["now"]["weather"], "нет данных");
        assert_eq!(got["daily"], json!([]));
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_city_is_looked_up_and_needed_without_a_place() {
    let server = MockServer::start().await;
    let omsk = json!({"results": [
        {"name": "Омск", "latitude": 54.99, "longitude": 73,
         "country": "Россия", "admin1": "Омская Область"}
    ]});
    Mock::given(path("/v1/search"))
        .and(query_param("name", "Омск"))
        .respond_with(ResponseTemplate::new(200).set_body_json(omsk))
        .mount(&server)
        .await;
    Mock::given(path("/v1/search"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({})))
        .mount(&server)
        .await;
    Mock::given(path("/v1/forecast"))
        .and(query_param("latitude", "54.99"))
        .and(query_param("longitude", "73"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({})))
        .mount(&server)
        .await;
    let bench = weather(&server, Value::Null).await;
    let got = bench
        .run("get_weather", json!({"city": "Омск"}))
        .await
        .unwrap();
    assert_eq!(got["place"], "Омск, Омская Область, Россия");
    let err = bench.run("get_weather", json!({"city": "Нетакого"})).await;
    assert_eq!(err.unwrap_err(), "city not found: Нетакого");
    let err = bench.run("get_weather", json!({})).await.unwrap_err();
    assert!(err.contains("ask the user for a city"), "{err}");
    bench.refresh().await;
    let required = &bench.definition("get_weather").unwrap()["parameters"]["required"];
    assert_eq!(required, &json!(["city"]));

    let ask = serde_json::from_value(json!({"id": "weather", "field": "place", "query": "Омск"}));
    let options = bench.skills.options(ask.unwrap()).await.unwrap();
    assert_eq!(options[0].title, "Омск, Омская Область, Россия");
    assert_eq!(options[0].value["latitude"], 54.99);
}

fn openrouter(state: RouteState) -> ProviderStatus {
    ProviderStatus {
        id: "openrouter".into(),
        state,
        text: "Ключ не подходит".into(),
        ..ProviderStatus::default()
    }
}

/// Search with Tavily played by `server` if there is one.
async fn search(
    server: Option<&MockServer>,
    engines: stationd_providers::testing::Script,
    alice: stationd_cloud::testing::Script,
) -> Bench {
    let uri = server.map(MockServer::uri).unwrap_or_default();
    let changes = [("https://api.tavily.com", uri.as_str())];
    Bench::new(Setup {
        folders: server
            .map(|_| ("search", copy("search", &changes)))
            .into_iter()
            .collect(),
        secrets: server.map(|_| ("search/key", "tvly")).into_iter().collect(),
        engines,
        alice,
        ..Setup::default()
    })
    .await
}

fn off() -> stationd_cloud::testing::Script {
    stationd_cloud::testing::Script {
        status: stationd_cloud::Status::Off,
        ..Default::default()
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn tavily_gives_a_short_result() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/search"))
        .and(header("authorization", "Bearer tvly"))
        .and(body_partial_json(json!({"query": "курс биткоина",
            "search_depth": "basic", "max_results": 5, "include_answer": true})))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "answer": "Около 90 000 долларов.",
            "results": [{"title": "BTC", "url": "https://x", "content": "б".repeat(900)}]})))
        .expect(1)
        .mount(&server)
        .await;
    let bench = search(Some(&server), Default::default(), off()).await;
    let out = bench
        .run("web_search", json!({"query": " курс биткоина "}))
        .await
        .unwrap();
    assert_eq!(out["answer"], "Около 90 000 долларов.");
    let first = &out["results"][0];
    assert_eq!(first["text"].as_str().unwrap().chars().count(), 500);
    assert!(first.get("url").is_none());
}

#[tokio::test(flavor = "multi_thread")]
async fn the_next_source_answers_when_one_cannot() {
    let server = MockServer::start().await;
    Mock::given(path("/search"))
        .respond_with(ResponseTemplate::new(432))
        .mount(&server)
        .await;
    let query = || json!({"query": "курс биткоина"});
    let engines = |state| stationd_providers::testing::Script {
        chat: [Ok(Completion {
            text: " Около 90 тысяч. ".into(),
            ..Completion::default()
        })]
        .into(),
        status: vec![openrouter(state)],
        ..Default::default()
    };
    let bench = search(Some(&server), engines(RouteState::Ok), off()).await;
    let out = bench.run("web_search", query()).await.unwrap();
    assert_eq!(
        out,
        json!({"answer": "Около 90 тысяч.", "source": "google/gemini-2.5-flash-lite:online"})
    );
    let bench = search(Some(&server), engines(RouteState::BadKey), off()).await;
    let err = bench.run("web_search", query()).await.unwrap_err();
    for why in [
        "закончился лимит",
        "Ключ не подходит",
        "Выключена в настройках",
    ] {
        assert!(err.contains(why), "{err}");
    }
    let alice = stationd_cloud::testing::Script {
        ask: [Ok(Reply {
            text: "Дорого.".into(),
            ..Reply::default()
        })]
        .into(),
        ..Default::default()
    };
    let bench = search(Some(&server), Default::default(), alice).await;
    let out = bench.run("web_search", query()).await.unwrap();
    assert_eq!(out, json!({"answer": "Дорого.", "source": "alice"}));
}

#[tokio::test(flavor = "multi_thread")]
async fn search_is_offered_with_any_source_and_alice_only_when_she_is_on() {
    let bench = search(None, Default::default(), Default::default()).await;
    bench.refresh().await;
    let names = bench.names();
    assert!(names.contains(&"web_search".into()) && names.contains(&"ask_alice".into()));
    let bench = search(None, Default::default(), off()).await;
    bench.refresh().await;
    let names = bench.names();
    assert!(!names.contains(&"web_search".into()) && !names.contains(&"ask_alice".into()));
    let view = bench.view("search");
    let held = |name: &str| {
        let tools = view["tools"].as_array().unwrap();
        tools.iter().find(|t| t["name"] == name).unwrap()["held"].clone()
    };
    assert_eq!(held("web_search"), "нет ни одного источника поиска");
    assert_eq!(held("ask_alice"), "Выключена в настройках");
}
