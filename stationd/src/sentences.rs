//! Splits an answer into sentences so speech can start before the whole
//! answer is synthesized.

/// Pieces shorter than this are joined with the next one: a TTS round trip
/// per word wastes the rate limit and sounds choppy.
const MIN_CHARS: usize = 20;
const TERMINATORS: [char; 4] = ['.', '!', '?', '…'];

/// Sentences of `text` in order, trimmed, never empty. A sentence ends after
/// `.`, `!`, `?` or `…` followed by whitespace.
pub fn split(text: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut pending = String::new();
    for piece in raw_sentences(text) {
        if !pending.is_empty() {
            pending.push(' ');
        }
        pending.push_str(piece);
        if pending.chars().count() >= MIN_CHARS {
            out.push(std::mem::take(&mut pending));
        }
    }
    if !pending.is_empty() {
        match out.last_mut() {
            Some(last) => {
                last.push(' ');
                last.push_str(&pending);
            }
            None => out.push(pending),
        }
    }
    out
}

fn raw_sentences(text: &str) -> impl Iterator<Item = &str> {
    let mut start = 0;
    let mut chars = text.char_indices().peekable();
    std::iter::from_fn(move || {
        while let Some((i, c)) = chars.next() {
            let at_break = TERMINATORS.contains(&c)
                && chars.peek().is_some_and(|(_, next)| next.is_whitespace());
            if at_break {
                let end = i + c.len_utf8();
                let piece = &text[start..end];
                start = end;
                return Some(piece);
            }
        }
        let rest = &text[start..];
        start = text.len();
        (!rest.is_empty()).then_some(rest)
    })
    .map(str::trim)
    .filter(|s| !s.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_russian_sentences() {
        let text = "Сейчас в Москве минус пять градусов. Завтра обещают снег! \
                    Хотите узнать прогноз на неделю?";
        assert_eq!(
            split(text),
            [
                "Сейчас в Москве минус пять градусов.",
                "Завтра обещают снег!",
                "Хотите узнать прогноз на неделю?",
            ]
        );
    }

    #[test]
    fn short_fragments_join_the_next_sentence() {
        let text = "Да. Конечно! Сегодня отличная погода для прогулки… Ок.";
        assert_eq!(
            split(text),
            ["Да. Конечно! Сегодня отличная погода для прогулки… Ок."]
        );
        assert_eq!(
            split("Привет! Как у тебя сегодня дела? Расскажи мне всё подробно."),
            [
                "Привет! Как у тебя сегодня дела?",
                "Расскажи мне всё подробно."
            ]
        );
    }

    #[test]
    fn punctuation_inside_words_does_not_split() {
        assert_eq!(
            split("Версия 3.14 вышла в 2024 г.и работает."),
            ["Версия 3.14 вышла в 2024 г.и работает."]
        );
    }

    #[test]
    fn text_without_punctuation_is_one_sentence() {
        assert_eq!(split("просто текст без точки"), ["просто текст без точки"]);
    }

    #[test]
    fn whitespace_is_trimmed_and_empty_text_gives_nothing() {
        assert_eq!(
            split("  Первое длинное предложение тут.   Второе длинное предложение тут.  \n"),
            [
                "Первое длинное предложение тут.",
                "Второе длинное предложение тут."
            ]
        );
        assert!(split("").is_empty());
        assert!(split("   \n ").is_empty());
    }
}
