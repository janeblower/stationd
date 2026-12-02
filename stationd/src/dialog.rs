//! Short-term conversation memory and prompt assembly.

use std::collections::VecDeque;
use std::time::Duration;

use jiff::ZonedDateTime;
use jiff::civil::Weekday;
use tokio::time::Instant;

use crate::providers::{ChatMessage, Role};

struct Turn {
    user: String,
    assistant: String,
    at: Instant,
}

/// The last few exchanges, forgotten once they are older than the TTL.
pub struct Dialog {
    turns: VecDeque<Turn>,
    max_turns: usize,
    ttl: Duration,
}

impl Dialog {
    pub fn new(max_turns: usize, ttl: Duration) -> Self {
        Self {
            turns: VecDeque::new(),
            max_turns,
            ttl,
        }
    }

    /// Builds the chat request for `user`, dropping expired turns first.
    pub fn messages(&mut self, system: String, user: &str, now: Instant) -> Vec<ChatMessage> {
        self.forget_expired(now);
        let history = self.turns.iter().flat_map(|t| {
            [
                ChatMessage::new(Role::User, t.user.clone()),
                ChatMessage::new(Role::Assistant, t.assistant.clone()),
            ]
        });
        std::iter::once(ChatMessage::new(Role::System, system))
            .chain(history)
            .chain(std::iter::once(ChatMessage::new(Role::User, user)))
            .collect()
    }

    /// True when no earlier turn is still remembered: a new conversation.
    pub fn is_fresh(&mut self, now: Instant) -> bool {
        self.forget_expired(now);
        self.turns.is_empty()
    }

    pub fn remember(&mut self, user: &str, assistant: &str, now: Instant) {
        if self.max_turns == 0 {
            return;
        }
        while self.turns.len() >= self.max_turns {
            self.turns.pop_front();
        }
        self.turns.push_back(Turn {
            user: user.to_owned(),
            assistant: assistant.to_owned(),
            at: now,
        });
    }

    fn forget_expired(&mut self, now: Instant) {
        while self
            .turns
            .front()
            .is_some_and(|t| now.duration_since(t.at) > self.ttl)
        {
            self.turns.pop_front();
        }
    }
}

/// Appends the local date and time, which the model cannot know otherwise.
pub fn system_prompt(base: &str, now: &ZonedDateTime) -> String {
    format!(
        "{base}\n\nСейчас {}, {}, {}. Часовой пояс: {}.",
        now.strftime("%d.%m.%Y"),
        weekday_ru(now.weekday()),
        now.strftime("%H:%M"),
        now.time_zone().iana_name().unwrap_or("UTC"),
    )
}

fn weekday_ru(day: Weekday) -> &'static str {
    match day {
        Weekday::Monday => "понедельник",
        Weekday::Tuesday => "вторник",
        Weekday::Wednesday => "среда",
        Weekday::Thursday => "четверг",
        Weekday::Friday => "пятница",
        Weekday::Saturday => "суббота",
        Weekday::Sunday => "воскресенье",
    }
}

/// Strips Markdown that a speech engine would read out loud.
pub fn speakable(text: &str) -> String {
    text.lines()
        .map(|line| {
            line.trim_start()
                .trim_start_matches(['#', '>'])
                .trim_start_matches("- ")
        })
        .flat_map(str::split_whitespace)
        .map(|word| word.replace(['*', '_', '`'], ""))
        .filter(|word| !word.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn roles(msgs: &[ChatMessage]) -> Vec<(Role, &str)> {
        msgs.iter().map(|m| (m.role, m.content.as_str())).collect()
    }

    #[tokio::test(start_paused = true)]
    async fn history_is_sent_in_order() {
        let mut d = Dialog::new(4, Duration::from_secs(300));
        d.remember("привет", "здравствуй", Instant::now());
        let msgs = d.messages("sys".into(), "как дела", Instant::now());
        assert_eq!(
            roles(&msgs),
            [
                (Role::System, "sys"),
                (Role::User, "привет"),
                (Role::Assistant, "здравствуй"),
                (Role::User, "как дела"),
            ]
        );
    }

    #[tokio::test(start_paused = true)]
    async fn old_turns_expire_and_count_is_capped() {
        let mut d = Dialog::new(2, Duration::from_secs(60));
        d.remember("a", "1", Instant::now());
        tokio::time::advance(Duration::from_secs(50)).await;
        d.remember("b", "2", Instant::now());
        d.remember("c", "3", Instant::now());
        let msgs = d.messages("s".into(), "d", Instant::now());
        assert_eq!(msgs.len(), 6, "only the last two turns are kept");
        assert!(!d.is_fresh(Instant::now()));
        tokio::time::advance(Duration::from_secs(61)).await;
        assert!(d.is_fresh(Instant::now()));
        assert_eq!(d.messages("s".into(), "e", Instant::now()).len(), 2);
    }

    #[test]
    fn zero_turns_disables_memory() {
        let mut d = Dialog::new(0, Duration::from_secs(60));
        let now = Instant::now();
        d.remember("a", "1", now);
        assert_eq!(d.messages("s".into(), "b", now).len(), 2);
    }

    #[test]
    fn prompt_carries_local_time() {
        let now: ZonedDateTime = "2026-12-02T20:15:00+07:00[Asia/Bangkok]"
            .parse()
            .unwrap();
        let p = system_prompt("Ты помощник.", &now);
        assert_eq!(
            p,
            "Ты помощник.\n\nСейчас 02.12.2026, среда, 20:15. Часовой пояс: Asia/Bangkok."
        );
    }

    #[test]
    fn markdown_is_not_spoken() {
        let text = "## Ответ\n- **Первое**: `код`\n> цитата\nобычный_текст  тут";
        assert_eq!(speakable(text), "Ответ Первое: код цитата обычныйтекст тут");
    }
}
