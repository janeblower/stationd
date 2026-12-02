//! Splits an answer into sentences while it streams in, so speech can start
//! before the whole answer is written.

/// Pieces shorter than this are joined with the next one: a TTS round trip
/// per word wastes the rate limit and sounds choppy.
const MIN_CHARS: usize = 20;
const TERMINATORS: [char; 4] = ['.', '!', '?', '…'];
/// Where the first sentence may be cut early: speech synthesis takes longer
/// the longer the text, and nothing plays until the first piece is ready.
const CLAUSE_BREAKS: [char; 4] = [',', ';', ':', '—'];

/// Cuts streamed text into trimmed, non-empty sentences. A sentence ends
/// after `.`, `!`, `?` or `…` followed by whitespace; the very first piece
/// already ends at a clause break once it is long enough.
#[derive(Debug, Default)]
pub struct Splitter {
    unsplit: String,
    short: String,
    started: bool,
}

impl Splitter {
    /// Adds the next piece of text and returns the sentences it completed.
    pub fn push(&mut self, text: &str) -> Vec<String> {
        self.unsplit.push_str(text);
        let mut done = Vec::new();
        loop {
            let sentence = sentence_end(&self.unsplit);
            let clause = if self.started || !done.is_empty() {
                None
            } else {
                let joined = self.short.chars().count() + usize::from(!self.short.is_empty());
                clause_end(&self.unsplit, MIN_CHARS.saturating_sub(joined))
            };
            let Some(end) = [sentence, clause].into_iter().flatten().min() else {
                break;
            };
            let piece: String = self.unsplit.drain(..end).collect();
            done.extend(self.join_short(piece.trim()));
        }
        self.started |= !done.is_empty();
        done
    }

    /// The text left once the stream has ended, however short.
    pub fn finish(mut self) -> Option<String> {
        let rest = std::mem::take(&mut self.unsplit);
        self.join_short(rest.trim())
            .or_else(|| (!self.short.is_empty()).then_some(self.short))
    }

    fn join_short(&mut self, sentence: &str) -> Option<String> {
        if sentence.is_empty() {
            return None;
        }
        if !self.short.is_empty() {
            self.short.push(' ');
        }
        self.short.push_str(sentence);
        (self.short.chars().count() >= MIN_CHARS).then(|| std::mem::take(&mut self.short))
    }
}

/// Byte offset just past the first sentence terminator that is followed by
/// whitespace; a terminator at the very end may still continue (`3.` → `3.14`).
fn sentence_end(text: &str) -> Option<usize> {
    let mut chars = text.char_indices().peekable();
    while let Some((i, c)) = chars.next() {
        let followed_by_space = chars.peek().is_some_and(|(_, next)| next.is_whitespace());
        if TERMINATORS.contains(&c) && followed_by_space {
            return Some(i + c.len_utf8());
        }
    }
    None
}

/// Byte offset just past the first clause break followed by whitespace that
/// has at least `min_chars` characters before it.
fn clause_end(text: &str, min_chars: usize) -> Option<usize> {
    let mut chars = text.char_indices().enumerate().peekable();
    while let Some((n, (i, c))) = chars.next() {
        let followed_by_space = chars
            .peek()
            .is_some_and(|(_, (_, next))| next.is_whitespace());
        if CLAUSE_BREAKS.contains(&c) && followed_by_space && n + 1 >= min_chars {
            return Some(i + c.len_utf8());
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Feeds `text` a few characters at a time, as a model streams it.
    fn split(text: &str) -> Vec<String> {
        let chars: Vec<char> = text.chars().collect();
        let mut splitter = Splitter::default();
        let mut out: Vec<String> = chars
            .chunks(3)
            .flat_map(|piece| splitter.push(&piece.iter().collect::<String>()))
            .collect();
        out.extend(splitter.finish());
        out
    }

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
    fn sentences_come_out_as_soon_as_they_end() {
        let mut s = Splitter::default();
        assert!(s.push("Первое длинное предложение").is_empty());
        assert!(s.push(" тут.").is_empty(), "the next word may continue it");
        assert_eq!(s.push(" Вто"), ["Первое длинное предложение тут."]);
        assert!(s.push("рое.").is_empty());
        assert_eq!(s.finish().as_deref(), Some("Второе."));
    }

    #[test]
    fn short_fragments_join_the_next_sentence() {
        assert_eq!(
            split("Да. Конечно! Сегодня отличная погода для прогулки… Ок."),
            ["Да. Конечно! Сегодня отличная погода для прогулки…", "Ок."]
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
    fn a_long_first_sentence_is_cut_at_a_clause() {
        let text = "Жил-был в тайге маленький бурундук, который очень боялся темноты.                     Однажды ночью, когда все спали, он вышел из норки.";
        let expected = [
            "Жил-был в тайге маленький бурундук,",
            "который очень боялся темноты.",
            "Однажды ночью, когда все спали, он вышел из норки.",
        ];
        assert_eq!(split(text), expected);
        let mut whole = Splitter::default();
        let mut out = whole.push(text);
        out.extend(whole.finish());
        assert_eq!(out, expected, "even when it arrives all at once");
    }

    #[test]
    fn short_clauses_are_not_cut() {
        assert_eq!(
            split("Да, конечно, сейчас всё расскажу подробно."),
            ["Да, конечно, сейчас всё расскажу подробно."]
        );
        assert_eq!(split("Сейчас 21:46, среда."), ["Сейчас 21:46, среда."]);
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
