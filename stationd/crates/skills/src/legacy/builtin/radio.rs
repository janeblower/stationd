use super::*;
use crate::legacy::config::{Connection, RadioConnection};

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

fn host(speaker: &Arc<Recorder>, radio: &RadioConnection) -> Host {
    Host {
        connections: [("radio".to_owned(), view(&Connection::Radio(radio.clone())))].into(),
        ..device(speaker)
    }
}

/// The one stream the speaker was told to play.
fn stream(speaker: &Recorder) -> stationd_core::legacy::Stream {
    match &speaker.sent()[..] {
        [Command::Play(stream)] => stream.clone(),
        other => panic!("{other:?}"),
    }
}

/// Plays `asked` and returns the answer and the URL the player got.
async fn played(radio: &RadioConnection, asked: &str) -> Result<(Value, String), String> {
    let speaker = Recorder::new();
    let out = call(
        "play_radio",
        host(&speaker, radio),
        json!({"station": asked}),
    )
    .await?;
    Ok((out, stream(&speaker).url))
}

#[tokio::test(flavor = "multi_thread")]
async fn finds_stations_by_any_spelling() {
    let s = stations(None);
    for (asked, station, url) in [
        ("рекорд рок", "Рекорд Рок", "rr"),
        ("Рекорд", "Радио Рекорд", "r"),
        ("радио шансон", "Шансон", "s"),
    ] {
        let (out, sent) = played(&s, asked).await.unwrap();
        assert_eq!(out, json!({ "playing": station }), "{asked}");
        assert_eq!(sent, url, "{asked}");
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
    let speaker = Recorder::new();
    let err = call(
        "play_radio",
        host(&speaker, &stations(None)),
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
async fn stop_stops_the_player() {
    let speaker = Recorder::new();
    let s = stations(None);
    let out = call("stop_radio", host(&speaker, &s), json!({})).await;
    assert_eq!(out.unwrap(), json!({"stopped": true}));
    assert_eq!(speaker.sent(), [Command::StopPlayer]);
}

#[tokio::test(flavor = "multi_thread")]
async fn pause_and_resume_the_station_live() {
    use crate::legacy::{Local, lock};
    use stationd_core::legacy::device::Player;
    let (speaker, local) = (Recorder::new(), Arc::new(Local::default()));
    let s = stations(None);
    let run = |name: &'static str, args: Value| {
        let host = Host {
            local: local.clone(),
            ..host(&speaker, &s)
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
    let id = stream(&speaker).id;
    assert!(id.starts_with("stationd-radio-"), "{id}");
    assert_eq!(
        run("pause_radio", json!({})).await.unwrap_err(),
        "nothing is playing"
    );
    player("playing", &id);
    assert_eq!(
        run("pause_radio", json!({})).await.unwrap(),
        json!({"paused": true})
    );
    assert_eq!(speaker.sent(), [Command::Pause]);
    assert_eq!(
        run("resume_radio", paused.clone()).await.unwrap_err(),
        "the radio already plays"
    );
    assert_eq!(
        run("resume_radio", json!({})).await.unwrap(),
        json!({"playing": "DFM"}),
        "«включи радио» while it plays"
    );
    assert_eq!(speaker.sent(), [], "and the stream goes on");
    player("paused", "someone-else");
    assert_eq!(
        run("resume_radio", paused.clone()).await.unwrap_err(),
        "the radio is not paused"
    );
    player("paused", &id);
    let out = run("resume_radio", paused).await.unwrap();
    assert_eq!(out, json!({"playing": "DFM"}));
    let again = stream(&speaker);
    assert_eq!(again.url, "d");
    assert_ne!(again.id, id, "a fresh stream, live");
}
