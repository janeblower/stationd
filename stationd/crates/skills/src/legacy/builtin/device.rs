use super::*;

#[tokio::test(flavor = "multi_thread")]
async fn timers_are_set_paused_listed_and_cancelled() {
    let speaker = Recorder::new();
    let host = || device(&speaker);
    let set = call("set_timer", host(), json!({"seconds": 300, "title": "чай"}))
        .await
        .unwrap();
    assert_eq!(
        (&set["id"], &set["kind"], &set["text"], &set["seconds_left"]),
        (&json!(1), &json!("timer"), &json!("чай"), &json!(300))
    );
    assert!(
        set["at"].is_string() && set.get("paused").is_none(),
        "{set}"
    );
    let paused = call("pause_timer", host(), json!({"id": 1})).await.unwrap();
    assert_eq!(paused["paused"], true);
    assert_eq!(
        call("pause_timer", host(), json!({"id": 1}))
            .await
            .unwrap_err(),
        "timer 1 is already paused"
    );
    let resumed = call("resume_timer", host(), json!({"id": 1}))
        .await
        .unwrap();
    assert!(resumed.get("paused").is_none(), "{resumed}");
    let list = call("list_timers", host(), json!({})).await.unwrap();
    assert_eq!(list["items"][0]["id"], 1);
    assert_eq!(list["items"].as_array().unwrap().len(), 1);
    call("cancel_timer", host(), json!({"id": 1}))
        .await
        .unwrap();
    assert_eq!(
        call("cancel_timer", host(), json!({"id": 1}))
            .await
            .unwrap_err(),
        "no timer or reminder 1"
    );
    assert_eq!(
        call("list_timers", host(), json!({})).await.unwrap(),
        json!({"items": []})
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn timer_arguments_are_checked() {
    let speaker = Recorder::new();
    let host = || device(&speaker);
    for (name, args, error) in [
        ("set_timer", json!({}), "seconds is required"),
        ("set_timer", json!({"seconds": 1.5}), "seconds is required"),
        (
            "set_timer",
            json!({"seconds": 0}),
            "a timer runs from 1 s to 86400 s",
        ),
        ("cancel_timer", json!({}), "id is required"),
        ("cancel_timer", json!({"id": -1}), "id is required"),
        ("pause_timer", json!({"id": "1"}), "id is required"),
        ("resume_timer", json!({"id": 7}), "no timer 7"),
        (
            "set_alarm",
            json!({"time": "07:00", "days": [1, "2"]}),
            "days are numbers 1 to 7",
        ),
        (
            "set_alarm",
            json!({"time": "07:00", "days": [300]}),
            "days are numbers 1 to 7",
        ),
        (
            "set_alarm",
            json!({"time": "07:00", "days": [8]}),
            "days go from 1 (Monday) to 7 (Sunday)",
        ),
        (
            "set_alarm",
            json!({"time": "утром"}),
            "\"утром\" is not HH:MM",
        ),
    ] {
        let err = call(name, host(), args.clone()).await.unwrap_err();
        assert!(err.starts_with(error), "{name} {args}: {err}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn alarms_and_reminders_describe_themselves() {
    let speaker = Recorder::new();
    let host = || device(&speaker);
    let alarm = call(
        "set_alarm",
        host(),
        json!({"time": "07:30", "days": [5, 1], "title": "работа", "date": ""}),
    )
    .await
    .unwrap();
    assert_eq!(
        (&alarm["kind"], &alarm["weekdays"], &alarm["text"]),
        (&json!("alarm"), &json!([1, 5]), &json!("работа"))
    );
    let once = call(
        "set_alarm",
        host(),
        json!({"time": "06:00", "date": "2099-01-02", "days": "по будням"}),
    )
    .await
    .unwrap();
    assert!(once.get("weekdays").is_none(), "{once}");
    let reminder = call(
        "set_reminder",
        host(),
        json!({"at": "2099-01-01T09:00", "text": "позвонить"}),
    )
    .await
    .unwrap();
    assert_eq!(
        (&reminder["kind"], &reminder["at"]),
        (&json!("reminder"), &json!("2099-01-01T09:00:00"))
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn volume_takes_levels_and_rounds_percent() {
    let speaker = Recorder::new();
    for (args, level) in [
        (json!({"level": 7}), 7),
        (json!({"level": 0}), 0),
        (json!({"percent": 30}), 3),
        (json!({"percent": 50}), 5),
        (json!({"percent": 45}), 5),
        (json!({"percent": 100}), 10),
        (json!({"level": 2, "percent": 90}), 9),
    ] {
        let out = call("set_volume", device(&speaker), args.clone()).await;
        assert_eq!(out.unwrap(), json!({ "level": level }), "{args}");
        assert_eq!(speaker.sent(), [Command::Volume(level)]);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn volume_above_ten_is_refused_so_the_model_asks_again() {
    let speaker = Recorder::new();
    for (args, error) in [
        (
            json!({"level": 15}),
            "volume goes from 0 to 10, not 15; ask the user again",
        ),
        (
            json!({"level": -1}),
            "volume goes from 0 to 10, not -1; ask the user again",
        ),
        (
            json!({"percent": 150}),
            "150 percent is not 0 to 100; ask the user again",
        ),
        (json!({}), "give a level or a percent"),
        (json!({"level": "5"}), "level is a whole number"),
        (json!({"percent": null}), "percent is a whole number"),
        (json!({"percent": 5.5}), "percent is a whole number"),
    ] {
        let err = call("set_volume", device(&speaker), args.clone()).await;
        assert_eq!(err.unwrap_err(), error, "{args}");
    }
    assert_eq!(speaker.sent(), []);
}

#[tokio::test(flavor = "multi_thread")]
async fn mute_pushes_the_switch() {
    let speaker = Recorder::new();
    let out = call("mute_sound", device(&speaker), json!({"muted": false})).await;
    assert_eq!(out.unwrap(), json!({"muted": false}));
    assert_eq!(speaker.sent(), [Command::Mute(false)]);
    let out = call("mute_sound", device(&speaker), json!({"muted": true})).await;
    assert_eq!(out.unwrap(), json!({"muted": true}));
    assert_eq!(speaker.sent(), [Command::Mute(true)]);
    let err = call("mute_sound", device(&speaker), json!({"muted": 1})).await;
    assert_eq!(err.unwrap_err(), "muted is required");
}

#[tokio::test(flavor = "multi_thread")]
async fn current_volume_is_read_from_maind_files() {
    let dir = std::env::temp_dir().join(format!("stationd-vol-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir(&dir).unwrap();
    let speaker = Recorder::new();
    let host = || Host {
        volume_data: dir.clone(),
        ..device(&speaker)
    };
    let err = call("get_volume", host(), json!({})).await.unwrap_err();
    assert!(err.starts_with("read "), "{err}");
    std::fs::write(dir.join("last_vendor_volume"), "12\n").unwrap();
    std::fs::write(dir.join("is_speaker_muted"), "1").unwrap();
    let out = call("get_volume", host(), json!({})).await.unwrap();
    assert_eq!(out, json!({"level": 6, "muted": true}));
    std::fs::write(dir.join("last_vendor_volume"), "1").unwrap();
    std::fs::remove_file(dir.join("is_speaker_muted")).unwrap();
    let out = call("get_volume", host(), json!({})).await.unwrap();
    assert_eq!(out, json!({"level": 1, "muted": false}));
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_change_moves_from_the_current_level_within_the_scale() {
    let dir = std::env::temp_dir().join(format!("stationd-vol-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir(&dir).unwrap();
    std::fs::write(
        dir.join("last_vendor_volume"),
        "12
",
    )
    .unwrap();
    let speaker = Recorder::new();
    for (change, level) in [(2, 8), (-3, 3), (9, 10), (-7, 0)] {
        let host = Host {
            volume_data: dir.clone(),
            ..device(&speaker)
        };
        let out = call("set_volume", host, json!({ "change": change })).await;
        assert_eq!(out.unwrap(), json!({ "level": level }), "{change}");
        assert_eq!(speaker.sent(), [Command::Volume(level)]);
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn whisper_mode_sticks_until_switched_off() {
    use std::sync::atomic::Ordering::Relaxed;
    let speaker = Recorder::new();
    let host = device(&speaker);
    let local = host.local.clone();
    let host = || Host {
        local: local.clone(),
        ..device(&speaker)
    };
    let on = call("whisper_mode", host(), json!({"on": true})).await;
    assert_eq!(on.unwrap(), json!({"whisper": true}));
    assert!(local.whisper.load(Relaxed));
    let off = call("whisper_mode", host(), json!({"on": false, "once": true})).await;
    assert_eq!(off.unwrap(), json!({"whisper": false}));
    assert!(!local.whisper.load(Relaxed));
    let err = call("whisper_mode", host(), json!({})).await.unwrap_err();
    assert_eq!(err, "on is required");
    assert!(!local.whisper_once.load(Relaxed));
    let once = call("whisper_mode", host(), json!({"on": true, "once": true})).await;
    assert_eq!(once.unwrap(), json!({"whisper": "this reply"}));
    assert!(local.whisper_once.load(Relaxed) && !local.whisper.load(Relaxed));
}

fn sounds(speaker: &Arc<Recorder>, port: Option<u16>) -> Host {
    let own = json!({"sounds": {"Лес": "https://x/forest.mp3"}});
    Host {
        sound_port: port,
        settings: [("sounds".to_owned(), own)].into(),
        ..device(speaker)
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn sounds_are_found_by_name_and_own_ones_win() {
    let speaker = Recorder::new();
    for (asked, port, title, url) in [
        ("Шум дождя", Some(8), "дождь", "http://127.0.0.1:8/rain.wav"),
        ("шум", Some(8), "белый шум", "http://127.0.0.1:8/white.wav"),
        ("", Some(8), "белый шум", "http://127.0.0.1:8/white.wav"),
        (
            "pink",
            Some(8),
            "розовый шум",
            "http://127.0.0.1:8/pink.wav",
        ),
        ("звуки моря", Some(8), "море", "http://127.0.0.1:8/sea.wav"),
        ("лес", None, "Лес", "https://x/forest.mp3"),
    ] {
        let args = json!({ "sound": asked });
        let out = call("play_sound", sounds(&speaker, port), args).await;
        assert_eq!(
            out.unwrap(),
            json!({"playing": title, "minutes": null}),
            "{asked}"
        );
        let [Command::Play(stream)] = &speaker.sent()[..] else {
            panic!("{asked}")
        };
        assert_eq!(stream.url, url, "{asked}");
    }
    let err = call(
        "play_sound",
        sounds(&speaker, None),
        json!({"sound": "море"}),
    )
    .await;
    assert_eq!(err.unwrap_err(), "the sound server is not running");
    let err = call(
        "play_sound",
        sounds(&speaker, Some(8)),
        json!({"sound": " Камин "}),
    )
    .await;
    assert_eq!(
        err.unwrap_err(),
        "no sound \"камин\"; known: [\"дождь\", \"море\", \"белый шум\", \"розовый шум\", \
         \"коричневый шум\", \"Лес\"]"
    );
    assert_eq!(speaker.sent(), []);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_sleep_timer_comes_with_the_sound_and_stop_clears_it() {
    let speaker = Recorder::new();
    let play = json!({"sound": "море", "minutes": 30});
    let out = call("play_sound", sounds(&speaker, Some(8)), play).await;
    assert_eq!(out.unwrap(), json!({"playing": "море", "minutes": 30}));
    assert!(matches!(speaker.sent()[..], [Command::Play(_)]));
    assert_eq!(speaker.schedule.list().len(), 1);
    let again = json!({"sound": "море", "minutes": 1.5});
    let out = call("play_sound", sounds(&speaker, Some(8)), again).await;
    assert_eq!(out.unwrap(), json!({"playing": "море", "minutes": null}));
    assert!(
        speaker.schedule.list().is_empty(),
        "a new sound without minutes clears it"
    );
    call(
        "play_sound",
        sounds(&speaker, Some(8)),
        json!({"sound": "море", "minutes": 10}),
    )
    .await
    .unwrap();
    let out = call("stop_sound", sounds(&speaker, Some(8)), json!({})).await;
    assert_eq!(out.unwrap(), json!({"stopped": true}));
    assert!(matches!(
        speaker.sent()[..],
        [Command::Play(_), Command::Play(_), Command::StopPlayer]
    ));
    assert!(speaker.schedule.list().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_sleep_timer_stops_the_stream_playing_unless_it_stopped_first() {
    let speaker = Recorder::new();
    let host = || device(&speaker);
    let radio = || {
        speaker
            .schedule
            .observe(&stationd_core::legacy::device::Player {
                state: "playing",
                stream_id: "stationd-radio-1".into(),
                offset_ms: 0,
            });
    };
    let err = call("sleep_timer", host(), json!({"minutes": 30})).await;
    assert_eq!(err.unwrap_err(), "nothing is playing");
    radio();
    let set = call("sleep_timer", host(), json!({"minutes": 30}))
        .await
        .unwrap();
    assert_eq!(
        (&set["kind"], &set["seconds_left"]),
        (&json!("stop"), &json!(1800))
    );
    let due = jiff::Timestamp::now() + jiff::SignedDuration::from_mins(30);
    assert_eq!(speaker.schedule.fire_due(due).len(), 1);

    for (args, left) in [(json!({"seconds": 30}), 30), (json!({"minutes": 0.5}), 30)] {
        radio();
        let set = call("sleep_timer", host(), args).await.unwrap();
        assert_eq!(set["seconds_left"], json!(left));
    }
    call("sleep_timer", host(), json!({"seconds": 0}))
        .await
        .unwrap();

    radio();
    call("sleep_timer", host(), json!({"minutes": 30}))
        .await
        .unwrap();
    let out = call("sleep_timer", host(), json!({"minutes": 0})).await;
    assert_eq!(out.unwrap(), json!({"cancelled": true}));
    assert!(speaker.schedule.list().is_empty());

    call("sleep_timer", host(), json!({"minutes": 30}))
        .await
        .unwrap();
    call("stop_radio", host(), json!({})).await.unwrap();
    assert_eq!(speaker.sent(), [Command::StopPlayer]);
    assert!(
        speaker.schedule.list().is_empty(),
        "a stopped player drops it"
    );
    assert!(speaker.schedule.fire_due(due).is_empty());
}
