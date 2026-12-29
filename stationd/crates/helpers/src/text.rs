//! Russian words: a phrase in one form, and the numbers in it.

/// The numbers of the volume levels.
pub const NAMES: [&str; 11] = [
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

/// Lowercase words with single spaces, `е` for `ё` and a word for `%`, without
/// punctuation around them: what the rules match against.
pub fn normalize(text: &str) -> String {
    text.to_lowercase()
        .replace('ё', "е")
        .replace('%', " процентов")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .trim_matches(|c: char| c.is_ascii_punctuation() || c.is_whitespace())
        .to_owned()
}

/// A whole number in digits or in words up to «сто девяносто девять».
pub fn number(words: &str) -> Option<i64> {
    let words: Vec<&str> = words.split_whitespace().collect();
    if let [w] = words[..]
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

/// Seconds in «тридцать секунд», «полчаса», «2 часа».
pub fn duration(words: &str) -> Option<i64> {
    let words: Vec<&str> = words.split_whitespace().collect();
    let number = |words: &[&str]| number(&words.join(" "));
    match &words[..] {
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

/// The first `max` characters, the last of them `…` when more are left out.
pub fn cut(text: &str, max: usize) -> String {
    if text.char_indices().nth(max).is_none() {
        return text.to_owned();
    }
    let head = text.char_indices().nth(max.saturating_sub(1));
    let mut out = head.map_or_else(String::new, |(at, _)| text[..at].to_owned());
    if max > 0 {
        out.push('…');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compound_numbers() {
        assert_eq!(number("двадцать пять"), Some(25));
        assert_eq!(number("сто девятнадцать"), Some(119));
        assert_eq!(number("сто двадцать три"), Some(123));
        assert_eq!(number("42"), Some(42));
        assert_eq!(number("пять двадцать"), None);
        assert_eq!(number("десять пять"), None);
        assert_eq!(number(""), None);
    }

    #[test]
    fn durations_in_words_and_digits() {
        assert_eq!(duration("полчаса"), Some(1800));
        assert_eq!(duration("двадцать пять минут"), Some(1500));
        assert_eq!(duration("2 часа"), Some(7200));
        assert_eq!(duration("минут"), None);
        assert_eq!(duration("пять"), None);
    }

    #[test]
    fn a_long_text_is_cut_on_a_character() {
        assert_eq!(cut("привет", 6), "привет");
        assert_eq!(cut("привет", 4), "при…");
        assert_eq!(cut("привет", 0), "");
    }
}
