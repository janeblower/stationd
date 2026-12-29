//! Whether a phrase scored by the speaker's own recognizer is sure enough.

use std::collections::HashSet;

/// How a phrase recognized on the speaker shows in the log.
pub const ROUTE: &str = "local asr";
/// One phrase the offline recognizer heard.
#[derive(Debug, Clone, PartialEq)]
pub struct Heard {
    pub text: String,
    /// Closer to zero is more confident.
    pub score: Option<f64>,
}

/// Words of the recognizer's `words.txt`, which lists `word id` per line.
pub fn command_words(list: &str) -> HashSet<String> {
    list.lines()
        .filter_map(|line| line.split_whitespace().next())
        .filter(|word| *word != "SIL")
        .map(str::to_owned)
        .collect()
}

/// Whether `heard` is trustworthy enough to skip cloud recognition: it
/// scores at least `min_score`, or `command_min_score` if it is two or more
/// command words.
pub fn accepts(
    heard: &Heard,
    (min_score, command_min_score): (f64, f64),
    commands: &HashSet<String>,
) -> bool {
    let Some(score) = heard.score else {
        return !heard.text.is_empty();
    };
    let words: Vec<&str> = heard.text.split_whitespace().collect();
    // A lone word at a low score is too often a fragment, such as «включи».
    let command = words.len() >= 2 && words.iter().all(|w| commands.contains(*w));
    !words.is_empty() && (score >= min_score || command && score >= command_min_score)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn heard(text: &str, score: Option<f64>) -> Heard {
        Heard {
            text: text.into(),
            score,
        }
    }

    #[test]
    fn short_commands_of_two_words_are_trusted_at_a_lower_score() {
        let commands = command_words(
            "SIL 0
стоп 12
выключи 19
свет 20
SIL 22
",
        );
        assert_eq!(commands.len(), 3);
        let thresholds = (-0.8, -3.5);
        let accepts = |text, score| accepts(&heard(text, score), thresholds, &commands);
        assert!(accepts("выключи все выключатели света в доме", Some(-0.77)));
        assert!(!accepts(
            "поставь всем светильником красный цвет",
            Some(-0.81)
        ));
        assert!(accepts("выключи свет", Some(-2.0)));
        assert!(!accepts("выключи свет", Some(-3.9)));
        assert!(
            !accepts("стоп", Some(-3.13)),
            "one word needs the normal score"
        );
        assert!(!accepts("выключи", Some(-1.447)));
        assert!(accepts("стоп", Some(-0.5)));
        assert!(!accepts("почему небо голубое", Some(-1.18)));
        assert!(accepts("привет", None));
        assert!(!accepts("", Some(0.0)));
    }
}
