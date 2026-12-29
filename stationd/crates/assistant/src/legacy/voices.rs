//! Which voice speaks: the policy picks the preferred TTS route, the remaining
//! routes stay behind it as fallbacks in configured order.

use serde::{Deserialize, Serialize};

use crate::legacy::config::TtsRoute;

const DAYS_IN_WEEK: usize = 7;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case", deny_unknown_fields)]
pub enum VoicePolicy {
    /// Always the same voice.
    Fixed { voice: String },
    /// A random voice from the pool, kept for the whole conversation.
    Random { pool: Vec<String> },
    /// The pool in turn, one voice per local day.
    Daily { pool: Vec<String> },
    /// A voice per weekday, Monday first.
    Weekdays { days: Vec<String> },
}

impl VoicePolicy {
    /// Every voice name the policy refers to.
    pub fn voices(&self) -> &[String] {
        match self {
            Self::Fixed { voice } => std::slice::from_ref(voice),
            Self::Random { pool } | Self::Daily { pool } => pool,
            Self::Weekdays { days } => days,
        }
    }

    pub fn validate(&self) -> Result<(), String> {
        match self {
            Self::Random { pool } | Self::Daily { pool } if pool.is_empty() => {
                Err("voice pool is empty".into())
            }
            Self::Weekdays { days } if days.len() != DAYS_IN_WEEK => Err(format!(
                "weekdays needs {DAYS_IN_WEEK} voices, got {}",
                days.len()
            )),
            _ => Ok(()),
        }
    }
}

/// What the policy may depend on, captured at request time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Moment {
    /// Days since the Unix epoch in local time.
    pub local_day: i64,
    /// 0 for Monday through 6 for Sunday.
    pub weekday: usize,
    /// Changes when a new conversation starts.
    pub conversation_seed: u64,
}

/// Voices named so speak only whispered replies.
pub const WHISPER: &str = "whisper";

pub fn is_whisper(route: &TtsRoute) -> bool {
    route.name.starts_with(WHISPER)
}

/// Routes in the order to try them: the policy's choice first. Whisper
/// voices are left out unless the policy picks one.
pub fn ordered<'a>(
    routes: &'a [TtsRoute],
    policy: Option<&VoicePolicy>,
    at: Moment,
) -> Vec<&'a TtsRoute> {
    let preferred = policy.and_then(|p| pick(p, at));
    let first = routes.iter().filter(|r| Some(r.name.as_str()) == preferred);
    let rest = routes
        .iter()
        .filter(|r| Some(r.name.as_str()) != preferred && !is_whisper(r));
    first.chain(rest).collect()
}

/// For a whispered reply: the whisper voices in config order, then the
/// usual ones, which [`crate::legacy::brain`] plays quieter.
pub fn whispered<'a>(
    routes: &'a [TtsRoute],
    policy: Option<&VoicePolicy>,
    at: Moment,
) -> Vec<&'a TtsRoute> {
    let whisper = routes.iter().filter(|r| is_whisper(r));
    whisper.chain(ordered(routes, policy, at)).collect()
}

fn nth(list: &[String], n: u64) -> Option<&str> {
    let len = u64::try_from(list.len()).ok().filter(|l| *l > 0)?;
    let idx = usize::try_from(n % len).ok()?;
    list.get(idx).map(String::as_str)
}

fn pick(policy: &VoicePolicy, at: Moment) -> Option<&str> {
    match policy {
        VoicePolicy::Fixed { voice } => Some(voice),
        VoicePolicy::Random { pool } => nth(pool, at.conversation_seed),
        VoicePolicy::Daily { pool } => nth(pool, u64::try_from(at.local_day).unwrap_or_default()),
        VoicePolicy::Weekdays { days } => days.get(at.weekday).map(String::as_str),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn route(name: &str) -> TtsRoute {
        TtsRoute {
            name: name.into(),
            provider: "p".into(),
            model: "m".into(),
            voice: name.into(),
            language: None,
            pcm_rate: 44_100,
            timeout_ms: 1_000,
            speed: None,
            instructions: None,
            prefix: None,
        }
    }

    fn names(routes: &[&TtsRoute]) -> Vec<String> {
        routes.iter().map(|r| r.name.clone()).collect()
    }

    fn pool(names: &[&str]) -> Vec<String> {
        names.iter().map(|n| n.to_string()).collect()
    }

    const AT: Moment = Moment {
        local_day: 20_000,
        weekday: 2,
        conversation_seed: 7,
    };

    #[test]
    fn whisper_voices_speak_only_whispers() {
        let routes = [
            route("a"),
            route("whisper"),
            route("b"),
            route("whisper_alt"),
        ];
        assert_eq!(names(&ordered(&routes, None, AT)), ["a", "b"]);
        assert_eq!(
            names(&whispered(&routes, None, AT)),
            ["whisper", "whisper_alt", "a", "b"]
        );
    }

    #[test]
    fn without_policy_config_order_is_kept() {
        let routes = [route("a"), route("b"), route("c")];
        assert_eq!(names(&ordered(&routes, None, AT)), ["a", "b", "c"]);
    }

    #[test]
    fn fixed_voice_goes_first_and_others_remain_fallbacks() {
        let routes = [route("a"), route("b"), route("c")];
        let policy = VoicePolicy::Fixed { voice: "c".into() };
        assert_eq!(names(&ordered(&routes, Some(&policy), AT)), ["c", "a", "b"]);
    }

    #[test]
    fn random_is_stable_within_a_conversation() {
        let routes = [route("a"), route("b"), route("c")];
        let policy = VoicePolicy::Random {
            pool: pool(&["b", "c"]),
        };
        let first = ordered(&routes, Some(&policy), AT)[0].name.clone();
        let again = ordered(&routes, Some(&policy), AT)[0].name.clone();
        assert_eq!(first, again);
        let next = Moment {
            conversation_seed: AT.conversation_seed + 1,
            ..AT
        };
        let other = ordered(&routes, Some(&policy), next)[0].name.clone();
        assert_ne!(first, other, "a new conversation may get the other voice");
    }

    #[test]
    fn daily_rotates_through_the_pool() {
        let routes = [route("a"), route("b"), route("c")];
        let policy = VoicePolicy::Daily {
            pool: pool(&["a", "b", "c"]),
        };
        let picks: Vec<String> = (0..4)
            .map(|d| {
                let at = Moment {
                    local_day: AT.local_day + d,
                    ..AT
                };
                ordered(&routes, Some(&policy), at)[0].name.clone()
            })
            .collect();
        assert_eq!(picks[0], picks[3]);
        assert_ne!(picks[0], picks[1]);
        assert_ne!(picks[1], picks[2]);
    }

    #[test]
    fn weekdays_follow_the_schedule() {
        let routes = [route("a"), route("b")];
        let policy = VoicePolicy::Weekdays {
            days: pool(&["a", "a", "b", "a", "a", "a", "a"]),
        };
        assert_eq!(ordered(&routes, Some(&policy), AT)[0].name, "b");
    }

    #[test]
    fn validation() {
        assert!(VoicePolicy::Random { pool: vec![] }.validate().is_err());
        let short = VoicePolicy::Weekdays { days: pool(&["a"]) };
        assert!(short.validate().unwrap_err().contains("7 voices"));
        assert!(VoicePolicy::Fixed { voice: "a".into() }.validate().is_ok());
    }

    #[test]
    fn parses_from_json() {
        let p: VoicePolicy = serde_json::from_str(r#"{"mode": "daily", "pool": ["a"]}"#).unwrap();
        assert_eq!(p, VoicePolicy::Daily { pool: pool(&["a"]) });
    }
}
