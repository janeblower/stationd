//! The sleep timer without the model: «выключи радио через полчаса»,
//! «поставь таймер сна на 20 минут», «отмени таймер сна».

use serde_json::{Map, Value};

use super::Rule;
use super::volume::number;

const CANCEL: &str = "Таймер сна отменён.";

/// A rule running the sleep timer tool for `text`; `None` for anything else.
/// The answer repeats what was asked in the user's words.
pub fn rule(text: &str) -> Option<Rule> {
    let text = super::normalize(text);
    let words: Vec<&str> = text
        .split_whitespace()
        .map(|w| w.trim_matches(|c: char| c.is_ascii_punctuation()))
        .filter(|w| !w.is_empty() && *w != "пожалуйста")
        .collect();
    let (seconds, say) = match words.as_slice() {
        [
            "отмени" | "выключи" | "отключи" | "убери" | "удали" | "сбрось",
            "таймер",
            "сна",
        ] => (0, CANCEL.to_owned()),
        [
            "поставь" | "включи" | "заведи" | "установи",
            "таймер",
            "сна",
            "на",
            time @ ..,
        ]
        | ["таймер", "сна", "на", time @ ..] => (
            duration(time)?,
            format!("Таймер сна на {}.", time.join(" ")),
        ),
        ["через", rest @ ..] => stop_before(rest)?,
        [verb, rest @ ..] if stops(verb) => stop_after(rest)?,
        _ => return None,
    };
    let args: Map<String, Value> = [("seconds".to_owned(), seconds.into())]
        .into_iter()
        .collect();
    Some(Rule {
        pattern: String::new(),
        route: "device".into(),
        tool: Some("sleep_timer".into()),
        args,
        say: Some(say),
    })
}

/// The answers [`rule`] gives whatever the time, voiced ahead of time.
pub fn answers() -> Vec<String> {
    vec![CANCEL.into()]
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

const OBJECTS: [&str; 7] = ["радио", "музыку", "звук", "звуки", "шум", "плеер", "все"];

/// `words` without what the verb may stop, said before or after the time,
/// and that thing.
fn object<'a, 'b>(words: &'a [&'b str]) -> (&'a [&'b str], Option<&'b str>) {
    match words {
        [first, rest @ ..] if OBJECTS.contains(first) => (rest, Some(first)),
        [rest @ .., last] if OBJECTS.contains(last) => (rest, Some(last)),
        _ => (words, None),
    }
}

/// «Хорошо, выключу радио через тридцать секунд.»
fn answer(what: Option<&str>, time: &[&str]) -> String {
    let what = what.map_or(String::new(), |w| format!(" {w}"));
    format!("Хорошо, выключу{what} через {}.", time.join(" "))
}

/// «через <время>» after the stop: «выключи радио через час».
fn stop_after(words: &[&str]) -> Option<(i64, String)> {
    let (rest, before) = object(words);
    let ["через", time @ ..] = rest else {
        return None;
    };
    let (time, after) = object(time);
    Some((duration(time)?, answer(before.or(after), time)))
}

/// The stop after «через <время>»: «через полчаса выключи радио».
fn stop_before(words: &[&str]) -> Option<(i64, String)> {
    let at = words.iter().position(|w| stops(w))?;
    let (rest, what) = object(&words[at + 1..]);
    if !rest.is_empty() {
        return None;
    }
    let time = &words[..at];
    Some((duration(time)?, answer(what, time)))
}

/// Seconds in «тридцать секунд», «полчаса», «2 часа».
fn duration(words: &[&str]) -> Option<i64> {
    match words {
        ["минуту"] => Some(60),
        ["полминуты"] => Some(30),
        ["полчаса" | "полчасика"] => Some(1800),
        ["час" | "часик"] => Some(3600),
        ["полтора", "часа"] => Some(5400),
        [n @ .., "секунду" | "секунды" | "секунд" | "сек"] => number(n),
        [n @ .., "минуту" | "минуты" | "минут" | "мин"] => {
            number(n).map(|m| m * 60)
        }
        [n @ .., "час" | "часа" | "часов"] => number(n).map(|h| h * 3600),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seconds(text: &str) -> Option<i64> {
        let r = rule(text)?;
        assert_eq!(
            (r.route.as_str(), r.tool.as_deref()),
            ("device", Some("sleep_timer"))
        );
        r.args["seconds"].as_i64()
    }

    #[test]
    fn stops_in_seconds_minutes_and_hours() {
        for (text, want) in [
            ("Выключи радио через тридцать секунд", 30),
            ("выключи музыку через 45 сек", 45),
            ("через полминуты выключи", 30),
            ("Выключи радио через минуту.", 60),
            ("выключи музыку через 20 минут", 1200),
            ("выключи через полчаса", 1800),
            ("Выключи радио через пятнадцать минут, пожалуйста", 900),
            ("останови музыку через сорок пять минут", 2700),
            ("выключись через час", 3600),
            ("выключи через полтора часа", 5400),
            ("выключи через два часа", 7200),
            ("выключи через 1 час радио", 3600),
            ("через полчаса выключи радио", 1800),
            ("через 10 минут выключи", 600),
            ("поставь таймер сна на 20 минут", 1200),
            ("таймер сна на час", 3600),
            ("Отмени таймер сна", 0),
        ] {
            assert_eq!(seconds(text), Some(want), "{text}");
        }
    }

    #[test]
    fn anything_else_is_left_to_the_model() {
        for text in [
            "выключи радио",
            "выключи звук",
            "выключи свет через 10 минут",
            "поставь таймер на 20 минут",
            "через 10 минут напомни выключить радио",
            "когда выключится радио",
        ] {
            assert_eq!(rule(text), None, "{text}");
        }
    }

    #[test]
    fn answers_in_the_users_words() {
        let say = |text| rule(text).and_then(|r| r.say);
        let said = [
            (
                "Выключи радио через тридцать секунд",
                "Хорошо, выключу радио через тридцать секунд.",
            ),
            (
                "через полчаса выключи музыку",
                "Хорошо, выключу музыку через полчаса.",
            ),
            (
                "выключи через 1 час радио",
                "Хорошо, выключу радио через 1 час.",
            ),
            ("выключись через час", "Хорошо, выключу через час."),
            ("поставь таймер сна на 20 минут", "Таймер сна на 20 минут."),
        ];
        for (text, want) in said {
            assert_eq!(say(text).as_deref(), Some(want), "{text}");
            assert!(!want.contains("сна") || text.contains("сна"));
        }
        assert!(answers().contains(&say("отмени таймер сна").unwrap()));
    }
}
