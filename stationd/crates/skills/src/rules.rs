//! Phrases answered without a model.

use std::sync::LazyLock;

use regex::{Captures, Regex};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use stationd_helpers::text::{duration, number};

/// A rule as a manifest or the config writes it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RuleSpec {
    /// Searched in the normalized words; `{n:number}` and `{t:duration}` are
    /// slots.
    #[serde(rename = "match")]
    pub pattern: String,
    /// Run with `args` instead of asking the model; without it the rule only
    /// picks the route.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool: Option<String>,
    /// A string that is only `{n}`, `-{n}` or `{n|1}` becomes a number.
    #[serde(default, skip_serializing_if = "Map::is_empty")]
    pub args: Map<String, Value>,
    /// The answer once the tool has run; `{t}` in it is what the user said there.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub say: Option<String>,
    /// Only in the config: a rule of a manifest belongs to the route it is in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub route: Option<String>,
}

/// A rule ready to match.
#[derive(Debug, Clone)]
pub struct Rule {
    /// The same pattern with greedy slots, then with lazy ones: which of them
    /// stops at the words that parse depends on what follows the slot.
    patterns: Vec<Regex>,
    slots: Vec<(String, Parse)>,
    hit: Hit,
}

type Parse = fn(&str) -> Option<i64>;

#[derive(Debug, Clone, PartialEq)]
pub struct Hit {
    pub route: Option<String>,
    pub tool: Option<String>,
    /// With the slots filled.
    pub args: Value,
    pub say: Option<String>,
}

static SLOT: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\{([a-z]\w*):(number|duration)\}").expect("a constant pattern"));
static FILLED: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^(-?)\{(\w+)(?:\|(-?\d+))?\}$").expect("a constant pattern"));

impl Rule {
    /// `route` is the one a manifest has the rule in.
    pub fn compile(r: &RuleSpec, route: Option<&str>) -> Result<Self, String> {
        if r.pattern.trim().is_empty() {
            return Err("пустое выражение подходит к любой фразе".into());
        }
        let slots: Vec<(String, Parse)> = SLOT
            .captures_iter(&r.pattern)
            .map(|c| {
                let parse: Parse = if &c[2] == "number" { number } else { duration };
                (c[1].to_owned(), parse)
            })
            .collect();
        let with = |words: &str| {
            Regex::new(&SLOT.replace_all(&r.pattern, words)).map_err(|e| e.to_string())
        };
        let mut patterns = vec![with(r"(?<$1>\S+(?: \S+){0,3})")?];
        if !slots.is_empty() {
            patterns.push(with(r"(?<$1>\S+(?: \S+){0,3}?)")?);
        }
        for text in r.args.values().filter_map(Value::as_str) {
            if let Some(c) = FILLED.captures(text)
                && !slots.iter().any(|(name, _)| *name == c[2])
            {
                return Err(format!("в match нет {{{}:…}}", &c[2]));
            }
        }
        Ok(Self {
            patterns,
            slots,
            hit: Hit {
                route: r.route.clone().or_else(|| route.map(str::to_owned)),
                tool: r.tool.clone(),
                args: Value::Object(r.args.clone()),
                say: r.say.clone(),
            },
        })
    }

    /// `normalized` is what `stationd_helpers::text::normalize` gives.
    pub fn hit(&self, normalized: &str) -> Option<Hit> {
        self.matched(normalized)
            .or_else(|| self.matched(&plain(normalized)))
    }

    /// The answer when it is always the same, to be voiced ahead of time.
    pub fn ready_say(&self) -> Option<&str> {
        self.hit.say.as_deref().filter(|say| !say.contains('{'))
    }

    fn matched(&self, words: &str) -> Option<Hit> {
        self.patterns
            .iter()
            .filter_map(|p| p.captures(words))
            .find_map(|said| self.filled(&said))
    }

    /// The hit with what was said in the slots; `None` when one does not parse.
    fn filled(&self, said: &Captures<'_>) -> Option<Hit> {
        let mut values = Map::new();
        for (name, parse) in &self.slots {
            if let Some(words) = said.name(name) {
                values.insert(name.clone(), parse(words.as_str())?.into());
            }
        }
        let mut hit = self.hit.clone();
        for value in hit.args.as_object_mut()?.values_mut() {
            let Some(slot) = value.as_str().and_then(|text| FILLED.captures(text)) else {
                continue;
            };
            let given = values.get(&slot[2]).and_then(Value::as_i64);
            let n = given.or_else(|| slot.get(3)?.as_str().parse().ok())?;
            *value = if slot[1].is_empty() { n } else { -n }.into();
        }
        hit.say = hit.say.map(|say| {
            let names = self.patterns[0].capture_names().flatten();
            names.fold(say, |say, name| {
                let words = said.name(name).map_or("", |m| m.as_str());
                say.replace(&format!("{{{name}}}"), words)
            })
        });
        Some(hit)
    }
}

/// The words without the punctuation around each and without «пожалуйста».
fn plain(words: &str) -> String {
    words
        .split_whitespace()
        .map(|w| w.trim_matches(|c: char| c.is_ascii_punctuation()))
        .filter(|w| !w.is_empty() && *w != "пожалуйста")
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn rule(spec: Value) -> Result<Rule, String> {
        Rule::compile(&serde_json::from_value(spec).unwrap(), Some("r"))
    }

    #[test]
    fn slots_take_up_to_four_words_that_parse() {
        let louder = rule(json!({"match": "^(громче|тише)( на {n:number})?( звук)?$",
            "tool": "v", "args": {"by": "{n|1}", "back": "-{n|1}", "keep": "{", "on": true},
            "say": "На {n}."}))
        .unwrap();
        let hit = |words: &str| louder.hit(words);
        let args = |words: &str| hit(words).map(|h| h.args);
        assert_eq!(
            args("громче на двадцать пять"),
            Some(json!({"by": 25, "back": -25, "keep": "{", "on": true}))
        );
        assert_eq!(args("тише").unwrap()["back"], -1);
        assert_eq!(args("громче на два звук").unwrap()["by"], 2);
        assert_eq!(args("громче на пять, пожалуйста").unwrap()["by"], 5);
        assert_eq!(args("громче на кухне"), None);
        assert_eq!(args("громче на сто сто"), None);
        assert_eq!(
            hit("громче на двадцать пять").unwrap().say.as_deref(),
            Some("На двадцать пять.")
        );
        assert_eq!(hit("громче").unwrap().route.as_deref(), Some("r"));
        assert_eq!(louder.ready_say(), None, "it depends on the words");

        let sleep = rule(
            json!({"match": "^через {t:duration} выключи(?<what> радио)?$",
            "tool": "s", "args": {"seconds": "{t}"}, "say": "Выключу{what} через {t}."}),
        )
        .unwrap();
        let hit = sleep.hit("через полтора часа выключи радио").unwrap();
        assert_eq!(hit.args, json!({"seconds": 5400}));
        assert_eq!(
            hit.say.as_deref(),
            Some("Выключу радио через полтора часа.")
        );
        let hit = sleep.hit("через 45 сек выключи").unwrap();
        assert_eq!(hit.say.as_deref(), Some("Выключу через 45 сек."));
    }

    #[test]
    fn a_slot_in_the_middle_of_a_phrase_may_be_followed_by_anything() {
        let open = rule(json!({"match": "^таймер на {t:duration}", "tool": "t",
            "args": {"s": "{t}"}}))
        .unwrap();
        for words in ["таймер на пять минут", "таймер на час и чай"]
        {
            assert!(open.hit(words).is_some(), "{words}");
        }
    }

    #[test]
    fn an_empty_pattern_is_refused() {
        for empty in ["", " "] {
            assert!(rule(json!({"match": empty, "route": "chat"})).is_err());
        }
    }

    #[test]
    fn a_rule_without_slots_answers_ahead_of_time() {
        let stop = rule(json!({"match": "^стоп$", "tool": "s", "say": "Готово."})).unwrap();
        assert_eq!(stop.ready_say(), Some("Готово."));
        assert!(stop.hit("стоп-кран").is_none());
        assert!(rule(json!({"match": "("})).is_err());
        let lost = json!({"match": "^а$", "tool": "t", "args": {"n": "{n}"}});
        assert!(rule(lost).unwrap_err().contains("{n:"));
    }
}
