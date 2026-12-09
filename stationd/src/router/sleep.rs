//! The sleep timer without the model: «выключи радио через полчаса»,
//! «поставь таймер сна на 20 минут», «отмени таймер сна».

use serde_json::{Map, Value};

use super::Rule;
use super::volume::number;

const SET: &str = "Хорошо, выключу.";
const CANCEL: &str = "Таймер сна отменён.";

/// A rule running the sleep timer tool for `text`; `None` for anything else.
pub fn rule(text: &str) -> Option<Rule> {
    let text = super::normalize(text);
    let words: Vec<&str> = text
        .split_whitespace()
        .map(|w| w.trim_matches(|c: char| c.is_ascii_punctuation()))
        .filter(|w| !w.is_empty() && *w != "пожалуйста")
        .collect();
    let (minutes, say) = match words.as_slice() {
        [
            "отмени" | "выключи" | "отключи" | "убери" | "удали" | "сбрось",
            "таймер",
            "сна",
        ] => (0, CANCEL),
        [
            "поставь" | "включи" | "заведи" | "установи",
            "таймер",
            "сна",
            "на",
            rest @ ..,
        ]
        | ["таймер", "сна", "на", rest @ ..] => (duration(rest)?, SET),
        ["через", rest @ ..] => (stop_before(rest)?, SET),
        [verb, rest @ ..] if stops(verb) => (stop_after(rest)?, SET),
        _ => return None,
    };
    let args: Map<String, Value> = [("minutes".to_owned(), minutes.into())]
        .into_iter()
        .collect();
    Some(Rule {
        pattern: String::new(),
        route: "device".into(),
        tool: Some("sleep_timer".into()),
        args,
        say: Some(say.into()),
    })
}

/// Every answer [`rule`] gives, so it can be voiced ahead of time.
pub fn answers() -> Vec<String> {
    vec![SET.into(), CANCEL.into()]
}

fn stops(verb: &str) -> bool {
    matches!(
        verb,
        "выключи"
            | "выключись"
            | "отключи"
            | "отключись"
            | "останови"
            | "выруби"
            | "вырубись"
    )
}

/// `words` without what the verb may stop, said before or after the time.
fn object<'a, 'b>(words: &'a [&'b str]) -> &'a [&'b str] {
    match words {
        [
            "радио" | "музыку" | "звук" | "звуки" | "шум" | "плеер" | "все",
            rest @ ..,
        ] => rest,
        [
            rest @ ..,
            "радио" | "музыку" | "звук" | "звуки" | "шум" | "плеер" | "все",
        ] => rest,
        _ => words,
    }
}

/// «через <время>» after the stop: «выключи радио через час».
fn stop_after(words: &[&str]) -> Option<i64> {
    match object(words) {
        ["через", time @ ..] => duration(object(time)),
        _ => None,
    }
}

/// The stop after «через <время>»: «через полчаса выключи радио».
fn stop_before(words: &[&str]) -> Option<i64> {
    let at = words.iter().position(|w| stops(w))?;
    object(&words[at + 1..])
        .is_empty()
        .then(|| duration(&words[..at]))?
}

fn duration(words: &[&str]) -> Option<i64> {
    match words {
        ["минуту"] => Some(1),
        ["полчаса" | "полчасика"] => Some(30),
        ["час" | "часик"] => Some(60),
        ["полтора", "часа"] => Some(90),
        [n @ .., "минуту" | "минуты" | "минут" | "мин"] => number(n),
        [n @ .., "час" | "часа" | "часов"] => number(n).map(|h| h * 60),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn minutes(text: &str) -> Option<i64> {
        let r = rule(text)?;
        assert_eq!(
            (r.route.as_str(), r.tool.as_deref()),
            ("device", Some("sleep_timer"))
        );
        r.args["minutes"].as_i64()
    }

    #[test]
    fn stops_in_minutes_and_hours() {
        for (text, want) in [
            ("Выключи радио через минуту.", 1),
            ("выключи музыку через 20 минут", 20),
            ("выключи через полчаса", 30),
            ("Выключи радио через пятнадцать минут, пожалуйста", 15),
            ("останови музыку через сорок пять минут", 45),
            ("выключись через час", 60),
            ("выключи через полтора часа", 90),
            ("выключи через два часа", 120),
            ("выключи через 1 час радио", 60),
            ("через полчаса выключи радио", 30),
            ("через 10 минут выключи", 10),
            ("поставь таймер сна на 20 минут", 20),
            ("таймер сна на час", 60),
            ("Отмени таймер сна", 0),
        ] {
            assert_eq!(minutes(text), Some(want), "{text}");
        }
    }

    #[test]
    fn anything_else_is_left_to_the_model() {
        for text in [
            "выключи радио",
            "выключи звук",
            "выключи радио через пятнадцать секунд",
            "выключи свет через 10 минут",
            "поставь таймер на 20 минут",
            "через 10 минут напомни выключить радио",
            "когда выключится радио",
        ] {
            assert_eq!(rule(text), None, "{text}");
        }
    }

    #[test]
    fn every_answer_is_listed_for_voicing_ahead() {
        let said = rule("выключи через минуту").and_then(|r| r.say);
        let cancelled = rule("отмени таймер сна").and_then(|r| r.say);
        for say in [said, cancelled] {
            assert!(answers().contains(&say.unwrap()));
        }
    }
}
