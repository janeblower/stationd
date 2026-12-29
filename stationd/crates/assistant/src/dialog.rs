//! Short-term conversation memory and prompt assembly.

use std::collections::VecDeque;
use std::time::Duration;

use jiff::ZonedDateTime;
use jiff::civil::Weekday;
use tokio::time::Instant;
use uuid::Uuid;

use stationd_providers::legacy::providers::{ChatMessage, Role};

/// A remembered tool result is cut to this, so history stays small.
const STEP_RESULT_CHARS: usize = 300;

/// Said to the model with every request: past answers in the history must
/// not stand in for tools or for the clock.
const RULES: &str = "Никогда не сообщай о действии (поставила, включила, выключила, \
                     остановила, удалила, готово), если не вызвала для него инструмент \
                     в этом ходе: прошлые ответы не в счёт. На вопросы о будильниках, \
                     таймерах и напоминаниях вызывай list_timers. Время и дату бери \
                     только из строки «Сейчас», а не из прошлых ответов. Не объявляй, \
                     что ищешь или что сейчас сделаешь («Сейчас поищу», «Секунду»): \
                     колонка скажет это сама, а ты сразу вызывай инструмент и \
                     отвечай по сути.";

struct Turn {
    user: String,
    /// The tool calls and results of the turn, so the model sees that past
    /// actions came from tools.
    steps: Vec<ChatMessage>,
    assistant: String,
    at: Instant,
}

/// The last few exchanges, forgotten once they are older than the TTL.
pub struct Dialog {
    turns: VecDeque<Turn>,
    max_turns: usize,
    ttl: Duration,
    session: String,
}

impl Dialog {
    pub fn new(max_turns: usize, ttl: Duration) -> Self {
        Self {
            turns: VecDeque::new(),
            max_turns,
            ttl,
            session: String::new(),
        }
    }

    /// Builds the chat request for `user`, dropping expired turns first.
    pub fn messages(&mut self, system: String, user: &str, now: Instant) -> Vec<ChatMessage> {
        if self.is_fresh(now) {
            self.session = Uuid::new_v4().to_string();
        }
        let history = self.turns.iter().flat_map(|t| {
            std::iter::once(ChatMessage::new(Role::User, t.user.clone()))
                .chain(t.steps.iter().cloned())
                .chain(std::iter::once(ChatMessage::new(
                    Role::Assistant,
                    t.assistant.clone(),
                )))
        });
        std::iter::once(ChatMessage::new(Role::System, system))
            .chain(history)
            .chain(std::iter::once(ChatMessage::new(Role::User, user)))
            .collect()
    }

    /// Identifies the conversation of the last [`Self::messages`] to providers.
    pub fn session(&self) -> &str {
        &self.session
    }

    /// True when no earlier turn is still remembered: a new conversation.
    pub fn is_fresh(&mut self, now: Instant) -> bool {
        self.forget_expired(now);
        self.turns.is_empty()
    }

    /// `steps` are the turn's tool calls and results; anything else in them
    /// is left out, and long results are cut.
    pub fn remember(&mut self, user: &str, steps: &[ChatMessage], assistant: &str, now: Instant) {
        if self.max_turns == 0 {
            return;
        }
        while self.turns.len() >= self.max_turns {
            self.turns.pop_front();
        }
        let steps = steps
            .iter()
            .filter(|m| m.role == Role::Tool || !m.tool_calls.is_empty())
            .map(|m| ChatMessage {
                content: cut(&m.content, STEP_RESULT_CHARS),
                ..m.clone()
            })
            .collect();
        self.turns.push_back(Turn {
            user: user.to_owned(),
            steps,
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

fn cut(text: &str, max: usize) -> String {
    match text.char_indices().nth(max) {
        Some((at, _)) => format!("{}…", &text[..at]),
        None => text.to_owned(),
    }
}

/// Appends the rules and the local date, which the model cannot know
/// otherwise, with tomorrow's so it need not count weekdays. The time is left
/// to [`time_note`]: changing every minute, it would keep the provider from
/// caching the prompt and the tools after it.
pub fn system_prompt(base: &str, now: &ZonedDateTime) -> String {
    let tomorrow = match now.date().tomorrow() {
        Ok(d) => format!(
            " Завтра {}, {}.",
            d.strftime("%d.%m.%Y"),
            weekday_ru(d.weekday())
        ),
        Err(_) => String::new(),
    };
    format!(
        "{base}\n\n{RULES}\n\nСегодня {}, {}.{tomorrow} Часовой пояс: {}.",
        now.strftime("%d.%m.%Y"),
        weekday_ru(now.weekday()),
        now.time_zone().iana_name().unwrap_or("UTC"),
    )
}

/// Put after the user's words, where the model looks last, so it does not
/// repeat a time from an earlier answer.
pub fn time_note(now: &ZonedDateTime) -> String {
    format!(
        "\n\n(Сейчас {}, {}, {}.)",
        now.strftime("%H:%M"),
        weekday_ru(now.weekday()),
        now.strftime("%d.%m.%Y"),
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
        d.remember("привет", &[], "здравствуй", Instant::now());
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
    async fn the_session_lasts_as_long_as_the_history() {
        let mut d = Dialog::new(2, Duration::from_secs(60));
        let mut ask = |remember: bool| {
            d.messages("s".into(), "x", Instant::now());
            if remember {
                d.remember("x", &[], "y", Instant::now());
            }
            d.session().to_owned()
        };
        let first = ask(true);
        assert_eq!(ask(false), first);
        tokio::time::advance(Duration::from_secs(61)).await;
        assert_ne!(ask(false), first);
    }

    #[tokio::test(start_paused = true)]
    async fn old_turns_expire_and_count_is_capped() {
        let mut d = Dialog::new(2, Duration::from_secs(60));
        d.remember("a", &[], "1", Instant::now());
        tokio::time::advance(Duration::from_secs(50)).await;
        d.remember("b", &[], "2", Instant::now());
        d.remember("c", &[], "3", Instant::now());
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
        d.remember("a", &[], "1", now);
        assert_eq!(d.messages("s".into(), "b", now).len(), 2);
    }

    #[test]
    fn prompt_carries_local_time() {
        let now: ZonedDateTime = "2026-12-02T20:15:00+07:00[Asia/Bangkok]".parse().unwrap();
        let p = system_prompt("Ты помощник.", &now);
        assert!(
            p.starts_with("Ты помощник.\n\nНикогда не сообщай о действии"),
            "{p}"
        );
        assert!(p.contains("вызывай list_timers"), "{p}");
        assert!(!p.contains("  "), "a lost line continuation: {p}");
        assert!(
            p.ends_with(
                "Сегодня 02.12.2026, среда. Завтра 03.12.2026, четверг. \
                 Часовой пояс: Asia/Bangkok."
            ),
            "{p}"
        );
        assert_eq!(time_note(&now), "\n\n(Сейчас 20:15, среда, 02.12.2026.)");
    }

    #[test]
    fn tool_steps_are_remembered_cut_and_replayed() {
        use stationd_providers::legacy::providers::{FunctionCall, ToolCall};
        let mut d = Dialog::new(4, Duration::from_secs(300));
        let now = Instant::now();
        let call = ToolCall {
            id: "call_1".into(),
            kind: "function".into(),
            function: FunctionCall {
                name: "set_alarm".into(),
                arguments: r#"{"time":"12:58"}"#.into(),
            },
        };
        let steps = [
            ChatMessage::calling("", vec![call]),
            ChatMessage::tool_result("call_1", "x".repeat(1000)),
            ChatMessage::new(Role::User, "исправься"),
        ];
        d.remember("разбуди в 12:58", &steps, "Поставила.", now);
        let msgs = d.messages("s".into(), "что с будильником", now);
        let kinds: Vec<_> = msgs.iter().map(|m| m.role).collect();
        assert_eq!(
            kinds,
            [
                Role::System,
                Role::User,
                Role::Assistant,
                Role::Tool,
                Role::Assistant,
                Role::User
            ]
        );
        assert_eq!(msgs[2].tool_calls[0].function.name, "set_alarm");
        assert_eq!(msgs[3].content.chars().count(), STEP_RESULT_CHARS + 1);
    }

    #[test]
    fn markdown_is_not_spoken() {
        let text = "## Ответ\n- **Первое**: `код`\n> цитата\nобычный_текст  тут";
        assert_eq!(speakable(text), "Ответ Первое: код цитата обычныйтекст тут");
    }
}
