//! Picks a route for a request before the model sees it: rules first, then
//! a chain of decision models. A route narrows the tools the model is
//! offered, may run a tool before the model, and a rule may answer without
//! the model at all.

use std::collections::BTreeMap;
use std::time::Duration;

use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::config::{OpenAiProvider, Provider};
use crate::fillers::Category;

/// The route of a request no backend could place; without a `chat` route
/// it gets every tool.
pub const CHAT: &str = "chat";
const MAX_TIMEOUT_MS: u64 = 5_000;
pub const INSTRUCTIONS: &str = "Распознанная речь пользователя голосовому ассистенту (возможны \
                                ошибки распознавания). Какой маршрут обработает запрос?";

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Router {
    #[serde(default = "enabled_by_default")]
    pub enabled: bool,
    /// Decision models tried in order until one answers.
    #[serde(default)]
    pub backends: Vec<Backend>,
    /// For the whole backend chain; past it the request goes to chat.
    #[serde(default = "default_timeout")]
    pub timeout_ms: u64,
    /// A less confident decision goes to chat.
    #[serde(default = "default_min_confidence")]
    pub min_confidence: f64,
    #[serde(default = "default_routes")]
    pub routes: BTreeMap<String, Route>,
    #[serde(default = "default_rules")]
    pub rules: Vec<Rule>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Backend {
    pub provider: String,
    pub model: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Route {
    /// What the decision model is told the route is for.
    pub description: String,
    /// Skills whose tools the model is offered; without it, every tool,
    /// and an empty list, none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skills: Option<Vec<String>>,
    /// A tool run with the user's words as `query` before the model, which
    /// then answers from its result without tools.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub call: Option<String>,
    /// The kind of filler said at once, for a route that is slow to answer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub filler: Option<Category>,
}

/// Matched against the words lowercased, with `ё` as `е` and without
/// end punctuation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Rule {
    pub pattern: String,
    pub route: String,
    /// Run with `args` instead of asking the model; `say` is the answer. If
    /// the tool fails, the model handles the request after all.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool: Option<String>,
    #[serde(default, skip_serializing_if = "Map::is_empty")]
    pub args: Map<String, Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub say: Option<String>,
}

fn enabled_by_default() -> bool {
    true
}

fn default_timeout() -> u64 {
    600
}

fn default_min_confidence() -> f64 {
    0.6
}

impl Default for Router {
    /// No backends: they name providers, which only the config knows.
    fn default() -> Self {
        Self {
            enabled: true,
            backends: Vec::new(),
            timeout_ms: default_timeout(),
            min_confidence: default_min_confidence(),
            routes: default_routes(),
            rules: default_rules(),
        }
    }
}

/// The chain the panel suggests, for the providers that exist.
pub fn default_backends() -> Vec<Backend> {
    [
        ("openrouter", "perplexity/pplx-decider-flash-v1.3:free"),
        ("commandcode", "typesafe/jev"),
        ("openrouter", "typesafe/jev-1.14"),
    ]
    .map(|(provider, model)| Backend {
        provider: provider.into(),
        model: model.into(),
    })
    .into()
}

fn default_routes() -> BTreeMap<String, Route> {
    let route = |description: &str, skills: Option<&[&str]>| Route {
        description: description.into(),
        skills: skills.map(|s| s.iter().map(|s| (*s).to_owned()).collect()),
        call: None,
        filler: None,
    };
    let mut routes: BTreeMap<String, Route> = [
        (
            "home",
            route(
                "управление умным домом: устройства, свет, сценарии",
                Some(&["light", "switch", "scene", "devices", "ha_scripts"]),
            ),
        ),
        (
            "lists",
            route(
                "списки покупок и дел: добавить, убрать, прочитать",
                Some(&["lists"]),
            ),
        ),
        (
            "phone",
            route("найти телефон: позвонить на него", Some(&["phone"])),
        ),
        (
            "music",
            route(
                "включить музыку, песни, исполнителей, радио",
                Some(&["music", "radio", "sounds"]),
            ),
        ),
        (
            "search",
            route(
                "нужна свежая информация из интернета: спортивные результаты, цены, \
                 текущие события, факты после 2024 года",
                Some(&["search"]),
            ),
        ),
        (
            "device",
            route(
                "таймеры, будильники, напоминания, громкость, шёпот",
                Some(&[
                    "timers",
                    "reminders",
                    "alarms",
                    "volume",
                    "sounds",
                    "whisper",
                ]),
            ),
        ),
        ("weather", route("прогноз погоды", Some(&["weather"]))),
        (
            "news",
            route(
                "сводка новостей: последние новости, что нового в мире и в стране",
                Some(&["news"]),
            ),
        ),
        (
            CHAT,
            route(
                "общие вопросы, объяснения, разговор, шутки, знания без интернета",
                Some(&[]),
            ),
        ),
    ]
    .into_iter()
    .map(|(name, r)| (name.to_owned(), r))
    .collect();
    if let Some(news) = routes.get_mut("news") {
        news.call = Some("get_news".into());
    }
    if let Some(search) = routes.get_mut("search") {
        search.call = Some("web_search".into());
        search.filler = Some(Category::Search);
    }
    if let Some(music) = routes.get_mut("music") {
        music.filler = Some(Category::Music);
    }
    routes
}

fn default_rules() -> Vec<Rule> {
    let rule = |pattern: &str, route: &str| Rule {
        pattern: pattern.into(),
        route: route.into(),
        tool: None,
        args: Map::new(),
        say: None,
    };
    let direct = |pattern: &str, tool: &str, say: &str| Rule {
        tool: Some(tool.into()),
        say: Some(say.into()),
        ..rule(pattern, "music")
    };
    let whisper = |pattern: &str, on: bool, say: &str| Rule {
        tool: Some("whisper_mode".into()),
        args: [("on".to_owned(), Value::Bool(on))].into_iter().collect(),
        say: Some(say.into()),
        ..rule(pattern, "device")
    };
    vec![
        rule(
            r"^(поставь |заведи |установи )?(таймер|будильник)|^(разбуди|напомни)",
            "device",
        ),
        rule(r"^(сделай )?(громче|тише)|^громкость", "device"),
        rule(
            r"^(включи|выключи|зажги|погаси) (свет|лампу|люстру|торшер|ночник)",
            "home",
        ),
        rule(r"^(какая )?погода|^что с погодой", "weather"),
        rule(
            r"^(добавь|запиши|внеси|убери|удали|вычеркни) .*списо?к|^(что (у меня )?в списке|прочитай список)",
            "lists",
        ),
        rule(r"^(найди|позвони на|где) (мой )?телефон", "phone"),
        rule(
            r"^(расскажи |какие |свежие |главные )?(последние |свежие |главные )?новости|^что нового",
            "news",
        ),
        rule(
            r"^(сколько (сейчас )?времени|сколько время|который (сейчас )?час|какое сегодня число|какой сегодня день)",
            "chat",
        ),
        direct(r"^(выключи|останови) музыку$", "stop_music", "Выключила."),
        direct(
            r"^(поставь музыку на паузу|пауза музыки|останови музыку на паузу)$",
            "pause_music",
            "Поставила на паузу.",
        ),
        direct(
            r"^(продолжи|включи снова) музыку$",
            "resume_music",
            "Продолжаю.",
        ),
        // Only while the speaker holds our track paused; else the model decides.
        Rule {
            args: [("if_paused".to_owned(), Value::Bool(true))]
                .into_iter()
                .collect(),
            ..direct(
                r"^(продолжи|продолжи играть|играй дальше)$",
                "resume_music",
                "Продолжаю.",
            )
        },
        whisper(
            r"^(говори|отвечай|разговаривай) шепотом$|^включи (режим )?шепот",
            true,
            "Хорошо, буду говорить шёпотом.",
        ),
        whisper(
            r"^(выключи|отключи) (режим )?шепот|^(говори|отвечай) (нормально|обычно|вслух)$|^(перестань|хватит) (говорить )?шепотом",
            false,
            "Хорошо, говорю обычным голосом.",
        ),
        rule(
            r"^(найди|поищи|посмотри|глянь|узнай)( мне)?,? (в интернете|в сети|в гугле|в яндексе)|^(погугли|загугли)|что (пишут|говорят) (в интернете|в сети)",
            "search",
        ),
    ]
}

impl Router {
    pub fn validate(&self, providers: &BTreeMap<String, Provider>) -> Result<(), String> {
        if !(1..=MAX_TIMEOUT_MS).contains(&self.timeout_ms) {
            return Err(format!("router: timeout_ms must be 1..={MAX_TIMEOUT_MS}"));
        }
        if !(0.0..=1.0).contains(&self.min_confidence) {
            return Err("router: min_confidence must be 0..1".into());
        }
        for (name, r) in &self.routes {
            if name.is_empty() || !name.chars().all(|c| c.is_ascii_lowercase() || c == '_') {
                return Err(format!(
                    "router: route name {name:?} must be latin lowercase"
                ));
            }
            if r.description.trim().is_empty() {
                return Err(format!("router: route {name} needs a description"));
            }
        }
        for (i, rule) in self.rules.iter().enumerate() {
            let at = format!("router: rule {}", i + 1);
            Regex::new(&rule.pattern).map_err(|e| format!("{at}: {e}"))?;
            if !self.routes.contains_key(&rule.route) {
                return Err(format!("{at}: unknown route {}", rule.route));
            }
            if rule.tool.is_some() != rule.say.is_some() {
                return Err(format!("{at}: a tool and what to say go together"));
            }
        }
        for b in &self.backends {
            let at = format!("router: backend {}/{}", b.provider, b.model);
            let p = providers
                .get(&b.provider)
                .ok_or_else(|| format!("{at}: unknown provider"))?;
            let p = p
                .openai()
                .ok_or_else(|| format!("{at}: needs an OpenAI-compatible provider"))?;
            if decisions_url(p).is_none() {
                return Err(format!(
                    "{at}: the provider has no decisions_path and none is known for its host"
                ));
            }
        }
        Ok(())
    }

    /// The backends to try: free models of providers whose free requests run
    /// low go last.
    pub fn ordered(&self, low: impl Fn(&str) -> bool) -> Vec<Backend> {
        let late = |b: &Backend| b.model.ends_with(":free") && low(&b.provider);
        let (last, first): (Vec<_>, Vec<_>) = self.backends.iter().cloned().partition(late);
        first.into_iter().chain(last).collect()
    }

    /// The route descriptions as the decision model's choices.
    pub fn criteria(&self) -> Map<String, Value> {
        self.routes
            .iter()
            .map(|(name, r)| (name.clone(), Value::String(r.description.clone())))
            .collect()
    }

    pub fn timeout(&self) -> Duration {
        Duration::from_millis(self.timeout_ms)
    }
}

/// Where a provider answers decision requests: `decisions_path` on its
/// host, or the path known for OpenRouter and CommandCode.
pub fn decisions_url(p: &OpenAiProvider) -> Option<String> {
    let base = reqwest::Url::parse(&p.base_url).ok()?;
    let path = match (p.decisions_path.as_deref(), base.host_str()?) {
        (Some(path), _) if path.starts_with("https://") => return Some(path.to_owned()),
        (Some(path), _) => path,
        (None, "openrouter.ai") => "/api/alpha/decisions",
        (None, "api.commandcode.ai") => "/provider/v1/systemone",
        (None, _) => return None,
    };
    base.join(path).ok().map(String::from)
}

/// The rules, compiled once.
pub struct Rules(Vec<(Regex, Rule)>);

impl Rules {
    /// Rules that do not compile are left out; validation refuses them.
    pub fn new(rules: &[Rule]) -> Self {
        Self(
            rules
                .iter()
                .filter_map(|r| Some((Regex::new(&r.pattern).ok()?, r.clone())))
                .collect(),
        )
    }

    /// The first rule that matches `text`, with its number from 1.
    pub fn find(&self, text: &str) -> Option<(usize, &Rule)> {
        let words = normalize(text);
        self.0
            .iter()
            .enumerate()
            .find(|(_, (re, _))| re.is_match(&words))
            .map(|(i, (_, rule))| (i + 1, rule))
    }
}

fn normalize(text: &str) -> String {
    text.to_lowercase()
        .replace('ё', "е")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .trim_matches(|c: char| c.is_ascii_punctuation() || c.is_whitespace())
        .to_owned()
}

/// What the router decided for one request.
#[derive(Debug, Clone, PartialEq)]
pub struct Decision {
    pub route: String,
    /// The rule or backend that decided, or why the request went to chat.
    pub by: String,
    pub confidence: Option<f64>,
    pub took: Duration,
    /// A rule that answers without the model.
    pub rule: Option<Rule>,
    /// Tokens the decision model spent, when the provider says.
    pub tokens: Option<crate::providers::Usage>,
    /// Nothing decided: the request goes to chat with every tool.
    pub fallback: bool,
}

impl Decision {
    pub fn chat(why: impl Into<String>, took: Duration) -> Self {
        Self {
            route: CHAT.into(),
            by: why.into(),
            confidence: None,
            took,
            rule: None,
            tokens: None,
            fallback: true,
        }
    }
}

/// A decision model's answer.
#[derive(Debug, Clone, PartialEq)]
pub enum Answer {
    Choice { route: String, confidence: f64 },
    Refusal,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn provider(base: &str, path: Option<&str>) -> OpenAiProvider {
        OpenAiProvider {
            base_url: base.into(),
            key_file: String::new(),
            balance_check: false,
            keep_warm: true,
            decisions_path: path.map(str::to_owned),
        }
    }

    #[test]
    fn decision_endpoints_are_known_by_host_or_given() {
        let or = provider("https://openrouter.ai/api/v1", None);
        assert_eq!(
            decisions_url(&or).as_deref(),
            Some("https://openrouter.ai/api/alpha/decisions")
        );
        let cc = provider("https://api.commandcode.ai/provider/v1", None);
        assert_eq!(
            decisions_url(&cc).as_deref(),
            Some("https://api.commandcode.ai/provider/v1/systemone")
        );
        assert_eq!(
            decisions_url(&provider("http://10.0.0.2:8080/v1", None)),
            None
        );
        let own = provider("http://10.0.0.2:8080/v1", Some("/decide"));
        assert_eq!(
            decisions_url(&own).as_deref(),
            Some("http://10.0.0.2:8080/decide")
        );
    }

    #[test]
    fn default_rules_place_obvious_commands() {
        let rules = Rules::new(&Router::default().rules);
        let route = |text: &str| rules.find(text).map(|(_, r)| r.route.clone());
        assert_eq!(
            route("Поставь таймер на 5 минут.").as_deref(),
            Some("device")
        );
        assert_eq!(route("Напомни через час").as_deref(), Some("device"));
        assert_eq!(route("Сделай громче").as_deref(), Some("device"));
        assert_eq!(route("Говори шёпотом.").as_deref(), Some("device"));
        assert_eq!(route("Выключи шёпот").as_deref(), Some("device"));
        assert_eq!(route("Включи свет на кухне").as_deref(), Some("home"));
        assert_eq!(route("Какая погода завтра?").as_deref(), Some("weather"));
        assert_eq!(route("Включи Битлз"), None);
        assert_eq!(route("Кто президент Франции?"), None);
        assert_eq!(route("Найди телефон").as_deref(), Some("phone"));
        assert_eq!(
            route("Добавь молоко в список покупок").as_deref(),
            Some("lists")
        );
        assert_eq!(route("Что в списке покупок?").as_deref(), Some("lists"));
        for search in [
            "Найди в интернете, кто президент Франции.",
            "Поищи в сети рецепт борща",
            "Погугли курс доллара",
            "Загугли, когда открывается Эрмитаж",
            "Посмотри в интернете расписание электричек",
            "Посмотри, что пишут в интернете о выборах",
            "Найди мне в интернете новости",
        ] {
            assert_eq!(route(search).as_deref(), Some("search"), "{search}");
        }
        for news in [
            "Новости на сегодня",
            "Расскажи последние новости",
            "Какие новости?",
            "Что нового в мире",
        ] {
            assert_eq!(route(news).as_deref(), Some("news"), "{news}");
        }
        assert_eq!(route("Сколько время").as_deref(), Some("chat"));
        assert_eq!(route("Который час?").as_deref(), Some("chat"));
        assert_eq!(route("Какое сегодня число").as_deref(), Some("chat"));
        assert_eq!(
            route("Перестань говорить шёпотом").as_deref(),
            Some("device")
        );
        let (_, stop) = rules.find("Выключи музыку!").unwrap();
        assert_eq!(stop.tool.as_deref(), Some("stop_music"));
        for bare in ["Продолжи.", "Играй дальше", "продолжи играть"]
        {
            let (_, resume) = rules.find(bare).unwrap();
            assert_eq!(resume.tool.as_deref(), Some("resume_music"), "{bare}");
            assert_eq!(resume.args["if_paused"], true);
        }
        assert_eq!(route("Продолжи рассказ"), None);
    }

    #[test]
    fn defaults_are_valid_and_routes_are_criteria() {
        let router = Router::default();
        router.validate(&BTreeMap::new()).unwrap();
        let criteria = router.criteria();
        for name in [
            "home", "music", "search", "device", "weather", "news", "chat",
        ] {
            assert!(criteria.contains_key(name), "{name}");
        }
        assert_eq!(router.routes["search"].call.as_deref(), Some("web_search"));
        assert_eq!(router.routes["news"].call.as_deref(), Some("get_news"));
        assert!(!router.routes["search"].description.contains("новост"));
    }

    #[test]
    fn bad_rules_and_backends_are_refused() {
        let mut router = Router::default();
        router.rules[0].pattern = "(".into();
        assert!(
            router
                .validate(&BTreeMap::new())
                .unwrap_err()
                .contains("rule 1")
        );
        let mut router = Router::default();
        router.rules[0].route = "nowhere".into();
        assert!(router.validate(&BTreeMap::new()).is_err());
        let mut router = Router {
            backends: default_backends(),
            ..Router::default()
        };
        let err = router.validate(&BTreeMap::new()).unwrap_err();
        assert!(err.contains("unknown provider"), "{err}");
        let providers = [(
            "openrouter".to_owned(),
            Provider::Openai(provider("http://10.0.0.2/v1", None)),
        )]
        .into();
        router.backends.truncate(1);
        let err = router.validate(&providers).unwrap_err();
        assert!(err.contains("decisions_path"), "{err}");
    }

    #[test]
    fn free_models_of_a_low_provider_go_last() {
        let router = Router {
            backends: default_backends(),
            ..Router::default()
        };
        let models = |low: bool| {
            router
                .ordered(|p| low && p == "openrouter")
                .into_iter()
                .map(|b| b.model)
                .collect::<Vec<_>>()
        };
        assert_eq!(models(false)[0], "perplexity/pplx-decider-flash-v1.3:free");
        assert_eq!(
            models(true),
            [
                "typesafe/jev",
                "typesafe/jev-1.14",
                "perplexity/pplx-decider-flash-v1.3:free"
            ]
        );
    }
}
