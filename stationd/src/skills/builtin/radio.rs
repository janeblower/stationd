use super::*;
use crate::config::{Connection, RadioConnection};

fn stations(default: Option<&str>) -> RadioConnection {
    RadioConnection {
        stations: [
            ("DFM", "d"),
            ("Радио Рекорд", "r"),
            ("Рекорд Рок", "rr"),
            ("Шансон", "s"),
        ]
        .map(|(n, u)| (n.to_owned(), u.to_owned()))
        .into(),
        default: default.map(str::to_owned),
    }
}

fn host(schedule: &Arc<Schedule>, radio: &RadioConnection) -> Host {
    Host {
        connections: [("radio".to_owned(), view(&Connection::Radio(radio.clone())))].into(),
        ..device(schedule)
    }
}

/// Plays `asked` and returns the station and the URL the player got.
async fn played(radio: &RadioConnection, asked: &str) -> Result<(Value, String), String> {
    let schedule = schedule();
    let mut rx = schedule.subscribe();
    let out = call(
        "play_radio",
        host(&schedule, radio),
        json!({"station": asked}),
    )
    .await?;
    let sent = format!("{:?}", rx.try_recv().unwrap());
    assert!(sent.contains("audio_play"), "{sent}");
    Ok((out, sent))
}

#[tokio::test(flavor = "multi_thread")]
async fn finds_stations_by_any_spelling() {
    let s = stations(None);
    for (asked, station, url) in [
        ("рекорд рок", "Рекорд Рок", "\"rr\""),
        ("Рекорд", "Радио Рекорд", "\"r\""),
        ("радио шансон", "Шансон", "\"s\""),
    ] {
        let (out, sent) = played(&s, asked).await.unwrap();
        assert_eq!(out, json!({ "playing": station }), "{asked}");
        assert!(sent.contains(url), "{asked}: {sent}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn unnamed_station_is_the_chosen_default_not_the_first_by_name() {
    let (out, _) = played(&stations(None), "").await.unwrap();
    assert_eq!(out, json!({"playing": "Радио Рекорд"}));
    let (out, _) = played(&stations(Some("Шансон")), " ").await.unwrap();
    assert_eq!(out, json!({"playing": "Шансон"}));
    let custom = RadioConnection {
        stations: [("Б", "b"), ("А", "a")]
            .map(|(n, u)| (n.to_owned(), u.to_owned()))
            .into(),
        default: None,
    };
    let (out, _) = played(&custom, "").await.unwrap();
    assert_eq!(out, json!({"playing": "А"}));
}

#[tokio::test(flavor = "multi_thread")]
async fn unknown_station_lists_the_known_ones() {
    let schedule = schedule();
    let err = call(
        "play_radio",
        host(&schedule, &stations(None)),
        json!({"station": "Европа"}),
    )
    .await
    .unwrap_err();
    assert_eq!(
        err,
        "no station \"Европа\"; known: [\"DFM\", \"Радио Рекорд\", \"Рекорд Рок\", \"Шансон\"]"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn stop_and_a_disconnected_speaker() {
    let schedule = schedule();
    let s = stations(None);
    let err = call("stop_radio", host(&schedule, &s), json!({})).await;
    assert_eq!(err.unwrap_err(), "the speaker is not connected");
    let mut rx = schedule.subscribe();
    let out = call("stop_radio", host(&schedule, &s), json!({})).await;
    assert_eq!(out.unwrap(), json!({"stopped": true}));
    assert_eq!(rx.try_recv().unwrap()[0].name, "audio_stop");
}

#[tokio::test(flavor = "multi_thread")]
async fn pause_and_resume_the_station_live() {
    use crate::device::Player;
    use crate::skills::{Local, lock};
    let (schedule, local) = (schedule(), Arc::new(Local::default()));
    let s = stations(None);
    let mut rx = schedule.subscribe();
    let run = |name: &'static str, args: Value| {
        let host = Host {
            local: local.clone(),
            ..host(&schedule, &s)
        };
        async move { call(name, host, args).await }
    };
    let player = |state: &'static str, stream_id: &str| {
        *lock(&local.player) = Some(Player {
            state,
            stream_id: stream_id.into(),
            offset_ms: 5_000,
        });
    };
    let paused = json!({"if_paused": true});
    assert_eq!(
        run("resume_radio", paused.clone()).await.unwrap_err(),
        "no station was played"
    );
    run("play_radio", json!({"station": "DFM"})).await.unwrap();
    let id = format!("{:?}", rx.try_recv().unwrap());
    let id = regex::Regex::new(r"stationd-radio-\d+")
        .unwrap()
        .find(&id)
        .unwrap()
        .as_str()
        .to_owned();
    assert_eq!(
        run("pause_radio", json!({})).await.unwrap_err(),
        "nothing is playing"
    );
    player("playing", &id);
    assert_eq!(
        run("pause_radio", json!({})).await.unwrap(),
        json!({"paused": true})
    );
    assert_eq!(rx.try_recv().unwrap()[0].name, "player_pause");
    assert_eq!(
        run("resume_radio", paused.clone()).await.unwrap_err(),
        "the radio already plays"
    );
    assert_eq!(
        run("resume_radio", json!({})).await.unwrap(),
        json!({"playing": "DFM"}),
        "«включи радио» while it plays"
    );
    assert!(rx.try_recv().is_err(), "and the stream goes on");
    player("paused", "someone-else");
    assert_eq!(
        run("resume_radio", paused.clone()).await.unwrap_err(),
        "the radio is not paused"
    );
    player("paused", &id);
    let out = run("resume_radio", paused).await.unwrap();
    assert_eq!(out, json!({"playing": "DFM"}));
    let sent = format!("{:?}", rx.try_recv().unwrap());
    assert!(
        sent.contains("audio_play") && sent.contains("\"d\""),
        "{sent}"
    );
    assert!(!sent.contains(&id), "a fresh stream, live: {sent}");
}
