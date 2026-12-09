//! Volume commands the router answers without the model: «громкость
//! шесть», «сделай потише», «тише на три», «выключи звук». Anything it is
//! not sure of is left to the rules and the model.

use serde_json::{Map, Value};

use super::Rule;

const NAMES: [&str; 11] = [
    "ноль",
    "один",
    "два",
    "три",
    "четыре",
    "пять",
    "шесть",
    "семь",
    "восемь",
    "девять",
    "десять",
];
const MAX_LEVEL: i64 = 10;

/// A rule running the volume tool for `text`; `None` for anything else.
pub fn rule(text: &str) -> Option<Rule> {
    let text = super::normalize(&text.replace('%', " процентов"));
    let words: Vec<&str> = text
        .split_whitespace()
        .map(|w| w.trim_matches(|c: char| c.is_ascii_punctuation()))
        .filter(|w| !w.is_empty() && *w != "пожалуйста")
        .collect();
    let (tool, args, say) = mute(&words)
        .or_else(|| absolute(&words))
        .or_else(|| relative(&words))?;
    Some(Rule {
        pattern: String::new(),
        route: "device".into(),
        tool: Some(tool.into()),
        args,
        say: Some(say),
    })
}

/// Every answer [`rule`] gives, so it can be voiced ahead of time.
pub fn answers() -> Vec<String> {
    let fixed = [
        "Выключила звук.",
        "Включила звук.",
        "Громкость на максимуме.",
        "Громкость на минимуме.",
        "Готово.",
        "Сделала громче.",
        "Сделала тише.",
    ];
    NAMES
        .iter()
        .map(|name| format!("Громкость {name}."))
        .chain(fixed.map(String::from))
        .collect()
}

type Call = (&'static str, Map<String, Value>, String);

fn call(tool: &'static str, key: &str, value: impl Into<Value>, say: impl Into<String>) -> Call {
    let args = [(key.to_owned(), value.into())].into_iter().collect();
    (tool, args, say.into())
}

fn mute(words: &[&str]) -> Option<Call> {
    match words {
        ["выключи" | "отключи", "звук"] => {
            Some(call("mute_sound", "muted", true, "Выключила звук."))
        }
        ["включи", "звук"] => Some(call("mute_sound", "muted", false, "Включила звук.")),
        _ => None,
    }
}

fn absolute(words: &[&str]) -> Option<Call> {
    let words = match words {
        ["поставь" | "сделай" | "установи", rest @ ..] => rest,
        _ => words,
    };
    let rest = match words {
        ["максимальную" | "максимальная", "громкость"] => {
            &["максимум"][..]
        }
        ["минимальную" | "минимальная", "громкость"] => {
            &["минимум"][..]
        }
        ["громкость", "на", rest @ ..] | ["громкость", rest @ ..] => rest,
        _ => return None,
    };
    match rest {
        ["максимум" | "максимальная" | "полную"] => {
            return Some(call(
                "set_volume",
                "level",
                MAX_LEVEL,
                "Громкость на максимуме.",
            ));
        }
        ["минимум" | "минимальная"] => {
            return Some(call("set_volume", "level", 1, "Громкость на минимуме."));
        }
        _ => {}
    }
    if let [n @ .., "процент" | "процента" | "процентов"] = rest {
        return Some(call("set_volume", "percent", number(n)?, "Готово."));
    }
    let level = number(rest)?;
    // Past 10 the tool refuses and the model asks again.
    let say = usize::try_from(level)
        .ok()
        .and_then(|l| NAMES.get(l))
        .map_or_else(|| "Готово.".to_owned(), |name| format!("Громкость {name}."));
    Some(call("set_volume", "level", level, say))
}

fn relative(words: &[&str]) -> Option<Call> {
    let words = match words {
        ["сделай", rest @ ..] => rest,
        _ => words,
    };
    let words: Vec<&str> = words.iter().copied().filter(|w| *w != "звук").collect();
    let words = match &words[..] {
        ["чуть" | "немного" | "чуть-чуть" | "еще", rest @ ..] => rest,
        rest => rest,
    };
    let (sign, say, rest) = match words {
        ["громче" | "погромче", rest @ ..] => (1, "Сделала громче.", rest),
        ["тише" | "потише", rest @ ..] => (-1, "Сделала тише.", rest),
        _ => return None,
    };
    let step = match rest {
        [] => 1,
        ["на", n @ ..] => number(n).filter(|n| (1..=MAX_LEVEL).contains(n))?,
        _ => return None,
    };
    Some(call("set_volume", "change", sign * step, say))
}

/// A whole number in digits or in words up to «сто девяносто девять».
pub(super) fn number(words: &[&str]) -> Option<i64> {
    if let [w] = words
        && let Ok(n) = w.parse()
    {
        return Some(n);
    }
    let mut total = 0;
    let mut prev = None;
    for w in words {
        let (value, class) = word(w)?;
        // Hundreds, then tens, then units: «двадцать пять», not «пять двадцать».
        let fits = match (prev, class) {
            (None, _) | (Some(Class::Tens), Class::Units) => true,
            (Some(Class::Hundreds), c) => c != Class::Hundreds,
            _ => false,
        };
        if !fits {
            return None;
        }
        total += value;
        prev = Some(class);
    }
    prev.map(|_| total)
}

#[derive(Clone, Copy, PartialEq)]
enum Class {
    Units,
    Teens,
    Tens,
    Hundreds,
}

fn word(w: &str) -> Option<(i64, Class)> {
    if let Some(n) = NAMES.iter().position(|name| *name == w) {
        let class = if n == 10 { Class::Teens } else { Class::Units };
        return Some((n as i64, class));
    }
    let (n, class) = match w {
        "одна" | "одну" => (1, Class::Units),
        "две" => (2, Class::Units),
        "одиннадцать" => (11, Class::Teens),
        "двенадцать" => (12, Class::Teens),
        "тринадцать" => (13, Class::Teens),
        "четырнадцать" => (14, Class::Teens),
        "пятнадцать" => (15, Class::Teens),
        "шестнадцать" => (16, Class::Teens),
        "семнадцать" => (17, Class::Teens),
        "восемнадцать" => (18, Class::Teens),
        "девятнадцать" => (19, Class::Teens),
        "двадцать" => (20, Class::Tens),
        "тридцать" => (30, Class::Tens),
        "сорок" => (40, Class::Tens),
        "пятьдесят" => (50, Class::Tens),
        "шестьдесят" => (60, Class::Tens),
        "семьдесят" => (70, Class::Tens),
        "восемьдесят" => (80, Class::Tens),
        "девяносто" => (90, Class::Tens),
        "сто" => (100, Class::Hundreds),
        _ => return None,
    };
    Some((n, class))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn parsed(text: &str) -> Option<(String, Value, String)> {
        let r = rule(text)?;
        Some((r.tool?, Value::Object(r.args), r.say?))
    }

    fn args(text: &str) -> Option<Value> {
        parsed(text).map(|(_, args, _)| args)
    }

    #[test]
    fn absolute_levels_in_words_and_digits() {
        for (text, level) in [
            ("Громкость шесть", 6),
            ("громкость на пять", 5),
            ("Поставь громкость десять.", 10),
            ("сделай громкость ноль", 0),
            ("Громкость 6.", 6),
            ("громкость на 3", 3),
            ("установи громкость на два", 2),
            ("Громкость на максимум", 10),
            ("Максимальная громкость", 10),
            ("громкость на полную", 10),
            ("громкость минимум", 1),
        ] {
            assert_eq!(args(text), Some(json!({"level": level})), "{text}");
        }
        assert_eq!(parsed("громкость шесть").unwrap().2, "Громкость шесть.");
    }

    #[test]
    fn above_ten_goes_to_the_tool_which_refuses_it() {
        assert_eq!(args("громкость пятнадцать"), Some(json!({"level": 15})));
        assert_eq!(parsed("громкость пятнадцать").unwrap().2, "Готово.");
    }

    #[test]
    fn percents_in_words_and_digits() {
        for (text, percent) in [
            ("громкость тридцать процентов", 30),
            ("громкость на двадцать пять процентов", 25),
            ("громкость сто процентов", 100),
            ("громкость 40%", 40),
            ("громкость 50 процентов", 50),
        ] {
            assert_eq!(args(text), Some(json!({"percent": percent})), "{text}");
        }
    }

    #[test]
    fn relative_changes() {
        for (text, change) in [
            ("Громче", 1),
            ("тише", -1),
            ("погромче", 1),
            ("Потише.", -1),
            ("Сделай потише", -1),
            ("сделай погромче, пожалуйста", 1),
            ("сделай звук потише", -1),
            ("сделай чуть тише", -1),
            ("громче на два", 2),
            ("Тише на три.", -3),
            ("тише на 4", -4),
        ] {
            assert_eq!(args(text), Some(json!({"change": change})), "{text}");
        }
        assert_eq!(parsed("тише").unwrap().0, "set_volume");
    }

    #[test]
    fn mute_and_unmute() {
        assert_eq!(
            parsed("Выключи звук").map(|(t, a, _)| (t, a)),
            Some(("mute_sound".into(), json!({"muted": true})))
        );
        assert_eq!(args("включи звук"), Some(json!({"muted": false})));
    }

    #[test]
    fn anything_else_is_left_to_the_model() {
        for text in [
            "громкость какая сейчас",
            "какая громкость",
            "громкость",
            "громче на",
            "тише на двадцать",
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
            assert_eq!(parsed(text), None, "{text}");
        }
    }

    #[test]
    fn every_answer_is_listed_for_voicing_ahead() {
        let answers = answers();
        for text in [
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
        ] {
            let (_, _, say) = parsed(text).unwrap();
            assert!(answers.contains(&say), "{say}");
        }
    }

    #[test]
    fn compound_numbers() {
        assert_eq!(number(&["двадцать", "пять"]), Some(25));
        assert_eq!(number(&["сто", "девятнадцать"]), Some(119));
        assert_eq!(number(&["сто", "двадцать", "три"]), Some(123));
        assert_eq!(number(&["пять", "двадцать"]), None);
        assert_eq!(number(&["десять", "пять"]), None);
        assert_eq!(number(&[]), None);
    }
}
