//! The phrases the router has always known, against the manifests.

use serde_json::{Value, json};
use stationd_helpers::text::normalize;

use super::Bench;
use crate::Hit;

/// `normalize` drops a `%` at the end, so the word for it goes in before.
fn hits(bench: &Bench, phrase: &str) -> Vec<Hit> {
    let words = normalize(&phrase.replace('%', " процентов"));
    let set = bench.skills.set();
    set.rules().iter().filter_map(|r| r.hit(&words)).collect()
}

fn first(bench: &Bench, phrase: &str) -> Option<Hit> {
    hits(bench, phrase).into_iter().next()
}

fn call(bench: &Bench, phrase: &str) -> Option<(String, Value)> {
    let hit = first(bench, phrase)?;
    Some((hit.tool?, hit.args))
}

fn say(bench: &Bench, phrase: &str) -> String {
    first(bench, phrase).and_then(|h| h.say).unwrap()
}

#[tokio::test]
async fn rules_place_obvious_commands() {
    let bench = Bench::plain().await;
    for (route, phrases) in [
        (
            "device",
            &[
                "Поставь таймер на 5 минут.",
                "Напомни через час",
                "Сделай громче",
                "Говори шёпотом.",
                "Выключи шёпот",
                "Перестань говорить шёпотом",
            ][..],
        ),
        ("home", &["Включи свет на кухне"]),
        ("weather", &["Какая погода завтра?"]),
        ("phone", &["Найди телефон"]),
        (
            "lists",
            &["Добавь молоко в список покупок", "Что в списке покупок?"],
        ),
        (
            "search",
            &[
                "Найди в интернете, кто президент Франции.",
                "Поищи в сети рецепт борща",
                "Погугли курс доллара",
                "Загугли, когда открывается Эрмитаж",
                "Посмотри в интернете расписание электричек",
                "Посмотри, что пишут в интернете о выборах",
                "Найди мне в интернете новости",
            ],
        ),
        (
            "news",
            &[
                "Новости на сегодня",
                "Расскажи последние новости",
                "Какие новости?",
                "Что нового в мире",
            ],
        ),
        (
            "alice",
            &[
                "Спроси у Алисы, когда будет ноябрь",
                "Узнай у Алисы про пробки",
                "Спроси Алису о погоде",
            ],
        ),
    ] {
        for phrase in phrases {
            let hit = first(&bench, phrase);
            assert_eq!(
                hit.and_then(|h| h.route).as_deref(),
                Some(route),
                "{phrase}"
            );
        }
    }
    for other in [
        "Включи Битлз",
        "Кто президент Франции?",
        "Выпиши радио.",
        "Включи радио Рекорд",
        "Стоп-кран",
        "Продолжи рассказ",
    ] {
        assert_eq!(first(&bench, other), None, "{other}");
    }
}

#[tokio::test]
async fn the_player_pauses_stops_and_goes_on() {
    let bench = Bench::plain().await;
    let tools = |phrase: &str| -> Vec<(String, Value)> {
        let hits = hits(&bench, phrase).into_iter();
        hits.filter_map(|h| Some((h.tool?, h.args))).collect()
    };
    let bare = |tools: &[&str]| -> Vec<(String, Value)> {
        tools.iter().map(|t| ((*t).to_owned(), json!({}))).collect()
    };
    for stop in [
        "Выключи музыку!",
        "Выключи радио.",
        "Останови радио",
        "Останови звук",
        "Выключи музыку, пожалуйста",
    ] {
        assert_eq!(tools(stop), bare(&["stop_playback"]), "{stop}");
    }
    for pause in [
        "Пауза!",
        "Стоп",
        "Радио на паузу",
        "Поставь на паузу",
        "Поставь музыку на паузу",
    ] {
        assert_eq!(tools(pause), bare(&["pause_playback"]), "{pause}");
    }
    let paused = json!({"if_paused": true});
    for on in [
        "Продолжи.",
        "Продолжить",
        "Играй дальше",
        "продолжи играть",
        "Сними с паузы",
    ] {
        let either = [
            ("resume_music".to_owned(), paused.clone()),
            ("resume_radio".to_owned(), paused.clone()),
        ];
        assert_eq!(tools(on), either, "{on}");
    }
    for on in ["Продолжи радио", "Продолжить радио."] {
        assert_eq!(tools(on), bare(&["resume_radio"]), "{on}");
    }
    assert_eq!(tools("Продолжи музыку"), bare(&["resume_music"]));
    assert_eq!(
        tools("Включи радио."),
        bare(&["resume_radio", "play_radio"])
    );
}

#[tokio::test]
async fn volume_in_words_digits_and_percents() {
    let bench = Bench::plain().await;
    for (phrase, args) in [
        ("Громкость шесть", json!({"level": 6})),
        ("громкость на пять", json!({"level": 5})),
        ("Поставь громкость десять.", json!({"level": 10})),
        ("сделай громкость ноль", json!({"level": 0})),
        ("Громкость 6.", json!({"level": 6})),
        ("громкость на 3", json!({"level": 3})),
        ("установи громкость на два", json!({"level": 2})),
        ("Громкость на максимум", json!({"level": 10})),
        ("Максимальная громкость", json!({"level": 10})),
        ("громкость на полную", json!({"level": 10})),
        ("громкость минимум", json!({"level": 1})),
        ("громкость пятнадцать", json!({"level": 15})),
        ("громкость тридцать процентов", json!({"percent": 30})),
        (
            "громкость на двадцать пять процентов",
            json!({"percent": 25}),
        ),
        ("громкость сто процентов", json!({"percent": 100})),
        ("громкость 40%", json!({"percent": 40})),
        ("громкость 50 процентов", json!({"percent": 50})),
        ("Громче", json!({"change": 1})),
        ("тише", json!({"change": -1})),
        ("погромче", json!({"change": 1})),
        ("Потише.", json!({"change": -1})),
        ("Сделай потише", json!({"change": -1})),
        ("сделай погромче, пожалуйста", json!({"change": 1})),
        ("сделай звук потише", json!({"change": -1})),
        ("сделай чуть тише", json!({"change": -1})),
        ("сделай чуть-чуть тише", json!({"change": -1})),
        ("громче на два", json!({"change": 2})),
        ("Тише на три.", json!({"change": -3})),
        ("тише на 4", json!({"change": -4})),
    ] {
        assert_eq!(
            call(&bench, phrase),
            Some(("set_volume".into(), args)),
            "{phrase}"
        );
    }
    for (phrase, muted) in [("Выключи звук", true), ("включи звук", false)] {
        let wanted = ("mute_sound".to_owned(), json!({ "muted": muted }));
        assert_eq!(call(&bench, phrase), Some(wanted), "{phrase}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn other_words_about_volume_are_the_models() {
    let bench = Bench::plain().await;
    for phrase in [
        "громкость какая сейчас",
        "какая громкость",
        "громкость",
        "громче на",
        "громче на пять двадцать",
        "громкость шесть и расскажи анекдот",
        "сделай громче музыку на кухне",
        "говори тише",
        "тише едешь дальше будешь",
        "выключи звук на телевизоре",
        "громкость двадцать десять",
        "громкость сто сто",
        "громче на двадцать процентов",
        "включи музыку",
    ] {
        assert_eq!(call(&bench, phrase), None, "{phrase}");
    }
    // The tool refuses it, and then the model asks.
    for phrase in ["тише на двадцать", "громкость пятнадцать"] {
        let (tool, args) = call(&bench, phrase).unwrap();
        assert!(bench.run(&tool, args).await.is_err(), "{phrase}");
    }
    assert_eq!(bench.sent(), []);
}

#[tokio::test]
async fn volume_answers_are_voiced_ahead() {
    let bench = Bench::plain().await;
    let set = bench.skills.set();
    let ready: Vec<&str> = set.rules().iter().filter_map(|r| r.ready_say()).collect();
    for phrase in [
        "громкость шесть",
        "громкость ноль",
        "громкость пятнадцать",
        "громкость на максимум",
        "громкость минимум",
        "громкость 30%",
        "громче",
        "тише на два",
        "выключи звук",
        "включи звук",
        "отмени таймер сна",
    ] {
        let say = say(&bench, phrase);
        assert!(ready.contains(&say.as_str()), "{phrase}: {say}");
    }
    assert_eq!(say(&bench, "громкость 6"), "Громкость шесть.");
}

#[tokio::test]
async fn the_sleep_timer_takes_any_time_and_answers_in_the_users_words() {
    let bench = Bench::plain().await;
    for (phrase, seconds, answer) in [
        (
            "Выключи радио через тридцать секунд",
            30,
            "Хорошо, выключу радио через тридцать секунд.",
        ),
        (
            "выключи музыку через 45 сек",
            45,
            "Хорошо, выключу музыку через 45 сек.",
        ),
        (
            "через полминуты выключи",
            30,
            "Хорошо, выключу через полминуты.",
        ),
        (
            "Выключи радио через минуту.",
            60,
            "Хорошо, выключу радио через минуту.",
        ),
        (
            "выключи через полчаса",
            1800,
            "Хорошо, выключу через полчаса.",
        ),
        (
            "Выключи радио через пятнадцать минут, пожалуйста",
            900,
            "Хорошо, выключу радио через пятнадцать минут.",
        ),
        (
            "останови музыку через сорок пять минут",
            2700,
            "Хорошо, выключу музыку через сорок пять минут.",
        ),
        ("выключись через час", 3600, "Хорошо, выключу через час."),
        (
            "выключи через полтора часа",
            5400,
            "Хорошо, выключу через полтора часа.",
        ),
        (
            "выключи через 1 час радио",
            3600,
            "Хорошо, выключу радио через 1 час.",
        ),
        (
            "через полчаса выключи радио",
            1800,
            "Хорошо, выключу радио через полчаса.",
        ),
        (
            "поставь таймер сна на 20 минут",
            1200,
            "Таймер сна на 20 минут.",
        ),
        ("таймер сна на час", 3600, "Таймер сна на час."),
        ("Отмени таймер сна", 0, "Таймер сна отменён."),
    ] {
        let wanted = ("sleep_timer".to_owned(), json!({ "seconds": seconds }));
        assert_eq!(call(&bench, phrase), Some(wanted), "{phrase}");
        assert_eq!(say(&bench, phrase), answer);
    }
    for phrase in [
        "выключи свет через 10 минут",
        "поставь таймер на 20 минут",
        "через 10 минут напомни выключить радио",
        "когда выключится радио",
    ] {
        assert_eq!(call(&bench, phrase), None, "{phrase}");
    }
}

#[tokio::test]
async fn folders_share_routes() {
    let bench = Bench::plain().await;
    let set = bench.skills.set();
    let routes = set.routes();
    let names: Vec<&str> = routes.keys().map(String::as_str).collect();
    assert_eq!(
        names,
        [
            "alice", "device", "home", "lists", "music", "news", "phone", "search", "weather"
        ]
    );
    assert_eq!(
        routes["music"].skills,
        ["music", "radio", "sleep", "sounds"]
    );
    assert_eq!(
        routes["device"].skills,
        [
            "volume",
            "sleep",
            "timers",
            "alarms",
            "reminders",
            "sounds",
            "whisper"
        ]
    );
    assert_eq!(
        routes["music"].about, "музыка и радио, например «включи Битлз», «включи радио»",
        "the same words are said once"
    );
    assert_eq!(routes["search"].call.as_deref(), Some("web_search"));
    assert_eq!(routes["news"].call.as_deref(), Some("get_news"));
    assert!(!routes["search"].about.contains("новост"));
}
