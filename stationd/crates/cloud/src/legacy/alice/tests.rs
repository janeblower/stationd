use serde_json::json;

use super::*;
use crate::legacy::testing::directive;

#[test]
fn speech_is_said_mapped_actions_run_and_the_rest_is_handed_over() {
    let p = Alice {
        settings: AliceProvider::new(),
        native: Native::default(),
    };
    let speech = |text: &str| Answer {
        text: text.into(),
        directives: vec![directive(
            "tts_play_placeholder",
            json!({"channel": "Dialog"}),
        )],
    };
    assert_eq!(
        judge(&p, &speech("Сейчас 13:45.")),
        Verdict::Say { steps: Vec::new() }
    );
    let timer = Answer {
        text: "Время пошло!".into(),
        directives: vec![directive("set_timer", json!({"duration": 300.0}))],
    };
    assert_eq!(
        judge(&p, &timer),
        Verdict::Say {
            steps: vec![Step::Tool("set_timer".into(), json!({"seconds": 300}))]
        }
    );
    let alarm = Answer {
        text: "Завела!".into(),
        directives: vec![directive(
            "alarms_update",
            json!({"state": "BEGIN:VCALENDAR"}),
        )],
    };
    assert!(matches!(judge(&p, &alarm), Verdict::HandOver(why) if why.contains("alarms_update")));
    assert!(matches!(
        judge(&p, &speech("Я пока не умею так.")),
        Verdict::HandOver(_)
    ));
    assert!(matches!(judge(&p, &speech("")), Verdict::HandOver(_)));
}
