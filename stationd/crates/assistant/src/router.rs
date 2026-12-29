//! Picks the route of a phrase no rule matched: a chain of small decision
//! models. A route narrows the tools the model is offered.

use std::collections::BTreeMap;
use std::sync::LazyLock;
use std::time::Duration;

use regex::Regex;
use serde_json::{Map, Value, json};
use stationd_core::ProviderError;
use stationd_helpers::journal::log;
use stationd_helpers::text::normalize;
use stationd_providers::fallback::{Chain, ChainError, Success};
use stationd_providers::{Answer, DecisionRoute, PRESETS, ProviderStatus};
use stationd_skills::{Route, Rule, RuleSpec, ToolSet};
use tokio::time::{Instant, timeout_at};

use crate::brain::Ctx;
use crate::config::Config;
use crate::turns::StepStage;

/// The route without tools, which no folder has: its id and what a decision
/// model is told of it.
pub const CHAT: (&str, &str) = (
    "chat",
    "разговор и знания без интернета, например «расскажи анекдот», «что такое фотосинтез»",
);

const INSTRUCTIONS: &str = "Фраза пользователя умной колонке, распознанная из речи (возможны \
                            ошибки). Выбери модуль, который выполнит запрос.";
/// For all decision models together.
const WITHIN: Duration = Duration::from_millis(600);
/// A model given less than this would only time out.
const MIN_TIME: Duration = Duration::from_millis(30);
/// Surer than this, one route is taken; surer than [`SHARED`], the likeliest
/// [`SHARE`] routes offer their tools together; else every tool is offered.
const SURE: f64 = 0.6;
const SHARED: f64 = 0.3;
const SHARE: usize = 2;
/// The share of a day's free requests under which free models go last.
const FREE_LOW: f64 = 0.1;

/// The time and the date are in the prompt, so no folder has a rule for them. It
/// is tried after those of the folders.
pub(crate) static TIME: LazyLock<Rule> = LazyLock::new(|| {
    let pattern = "^(сколько (сейчас )?времени|сколько время|который (сейчас )?час|\
                   какое сегодня число|какой сегодня день( недели)?)( сейчас)?$";
    let spec = RuleSpec {
        pattern: pattern.into(),
        tool: None,
        args: Map::new(),
        say: None,
        route: Some(CHAT.0.into()),
    };
    Rule::compile(&spec, None).expect("a valid pattern")
});

/// What the config says of routes.
pub(crate) struct Router {
    /// Tried before the manifests' own.
    pub rules: Vec<Rule>,
    pub alice_first: Vec<String>,
    deciders: Vec<DecisionRoute>,
}

impl Router {
    pub fn new(config: &Config) -> Self {
        let rules = config.router.rules.iter().filter_map(|spec| {
            Rule::compile(spec, None)
                .map_err(|err| log(format_args!("router: rule {:?}: {err}", spec.pattern)))
                .ok()
        });
        let deciders = config.router.models.clone();
        Self {
            rules: rules.collect(),
            alice_first: config.router.alice_first.clone(),
            deciders: deciders.unwrap_or_else(|| built_in(config)),
        }
    }

    /// Whether every one of `routes` asks Alice before the models.
    pub fn asks_alice(&self, routes: &[String]) -> bool {
        !routes.is_empty() && routes.iter().all(|r| self.alice_first.contains(r))
    }
}

/// The first model of each provider there is, then the second of each.
fn built_in(config: &Config) -> Vec<DecisionRoute> {
    let with = |preset: &str| {
        let mut providers = config.providers.iter();
        let (id, _) = providers.find(|(id, p)| p.preset.as_ref().unwrap_or(id) == preset)?;
        Some(id.clone())
    };
    let known = PRESETS
        .iter()
        .filter_map(|p| Some((p.id, p.decisions?.models)));
    let mut routes: Vec<(usize, DecisionRoute)> = known
        .filter_map(|(preset, models)| Some((with(preset)?, models)))
        .flat_map(|(provider, models)| {
            let route = move |model: &&str| DecisionRoute {
                provider: provider.clone(),
                model: (*model).to_owned(),
            };
            models.iter().map(route).enumerate()
        })
        .collect();
    routes.sort_by_key(|(place, _)| *place);
    routes.into_iter().map(|(_, route)| route).collect()
}

/// The routes `user` may mean, most likely first; none, when nobody is sure and
/// the model gets every tool.
pub(crate) async fn decide(c: Ctx<'_>, set: &ToolSet, user: &str) -> Vec<String> {
    let deciders = by_limits(&c.live.router.deciders, &c.live.engines.status());
    if deciders.is_empty() || set.routes().is_empty() {
        return Vec::new();
    }
    let began = Instant::now();
    let (routes, by, failed) = match ask(c, set, user, deciders, began + WITHIN).await {
        Ok(ok) => {
            let (routes, confidence) = ok.value;
            (routes, format!("{} {confidence:.2}", ok.route), ok.failures)
        }
        Err(ChainError(failed)) => (Vec::new(), String::new(), failed),
    };
    let title = match routes.is_empty() {
        true => "every tool".into(),
        false => routes.join("+"),
    };
    let (trace, stage) = (c.trace, StepStage::Route);
    trace.asked(stage, &title, began, &by, None, &failed);
    routes
}

async fn ask(
    c: Ctx<'_>,
    set: &ToolSet,
    user: &str,
    deciders: Vec<DecisionRoute>,
    by: Instant,
) -> Result<Success<(Vec<String>, f64)>, ChainError> {
    let question = question(set);
    let order = deciders.into_iter().map(|r| (r.key(), r)).collect();
    let mut chain = Chain::new(order, c.live.engines.cooldowns());
    while Instant::now() + MIN_TIME < by
        && let Some(route) = chain.next()
    {
        let asked = c.live.engines.decide(&route, user, &question);
        let answer = timeout_at(by, asked).await;
        match answer.unwrap_or(Err(ProviderError::Timeout)) {
            Ok(answer) => {
                return Ok(chain.done(pick(answer, set.routes())));
            }
            Err(err) => chain.failed(err),
        }
    }
    Err(chain.give_up())
}

/// The free models of providers whose free requests run low go last.
fn by_limits(deciders: &[DecisionRoute], status: &[ProviderStatus]) -> Vec<DecisionRoute> {
    let low = |id: &str| {
        let limits = status.iter().find(|s| s.id == id)?.limits.as_ref()?;
        let free = &limits["free_model_daily_requests"];
        let limit = free["limit"].as_f64().filter(|l| *l > 0.0)?;
        Some(free["remaining"].as_f64()? / limit < FREE_LOW)
    };
    let mut deciders = deciders.to_vec();
    deciders.sort_by_key(|r| r.model.ends_with(":free") && low(&r.provider).unwrap_or(false));
    deciders
}

/// What a decision model chooses from: the routes with a tool on offer.
fn question(set: &ToolSet) -> Value {
    let offered = |r: &Route| r.skills.is_empty() || !set.definitions(Some(&r.skills)).is_empty();
    let mut criteria: Map<String, Value> = set
        .routes()
        .iter()
        .filter(|(_, r)| offered(r))
        .map(|(id, r)| (id.clone(), json!(r.about)))
        .collect();
    criteria.insert(CHAT.0.into(), json!(CHAT.1));
    json!({"type": "choice", "instructions": INSTRUCTIONS, "criteria": criteria})
}

fn pick(answer: Answer, routes: &BTreeMap<String, Route>) -> (Vec<String>, f64) {
    let Answer::Choice {
        route,
        confidence,
        mut probabilities,
    } = answer
    else {
        return (Vec::new(), 0.0);
    };
    let known = |id: &String| *id == CHAT.0 || routes.contains_key(id);
    if confidence >= SURE && known(&route) {
        return (vec![route], confidence);
    }
    if confidence < SHARED {
        return (Vec::new(), confidence);
    }
    probabilities.retain(|(id, _)| known(id));
    probabilities.sort_by(|a, b| b.1.total_cmp(&a.1));
    let likely = probabilities.into_iter().take(SHARE).map(|(id, _)| id);
    (likely.collect(), confidence)
}

/// Whether `text` only says to stop, as «Алиса, стоп»: with nothing playing,
/// ringing or said it asks for nothing.
pub(crate) fn only_stops(text: &str) -> bool {
    static STOP: LazyLock<Regex> = LazyLock::new(|| {
        let words = "пауза|стоп|хватит|выключи|выключись|останови|остановись|замолчи|перестань";
        let pause = "(поставь )?((радио|музыку|песню|трек) )?на паузу";
        Regex::new(&format!("^({words}|{pause})$")).expect("a valid pattern")
    });
    STOP.is_match(&normalize(text))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::config;

    fn routes(ids: &[&str]) -> BTreeMap<String, Route> {
        ids.iter()
            .map(|id| ((*id).to_owned(), Route::default()))
            .collect()
    }

    fn choice(route: &str, confidence: f64, probabilities: &[(&str, f64)]) -> Answer {
        Answer::Choice {
            route: route.into(),
            confidence,
            probabilities: probabilities
                .iter()
                .map(|(r, p)| ((*r).to_owned(), *p))
                .collect(),
        }
    }

    #[test]
    fn an_unsure_choice_shares_the_likeliest_routes_and_a_hopeless_one_takes_none() {
        let routes = routes(&["music", "home", "news"]);
        let pick = |a| pick(a, &routes).0;
        let odds = [
            ("home", 0.2),
            ("gone", 0.4),
            ("music", 0.35),
            ("news", 0.05),
        ];
        assert_eq!(pick(choice("music", 0.7, &odds)), ["music"]);
        assert_eq!(pick(choice("chat", 0.7, &[])), ["chat"]);
        assert_eq!(pick(choice("music", 0.45, &odds)), ["music", "home"]);
        assert_eq!(pick(choice("gone", 0.9, &odds)), ["music", "home"]);
        assert!(pick(choice("music", 0.2, &odds)).is_empty());
        assert!(pick(choice("music", 0.45, &[])).is_empty());
        assert!(pick(Answer::Refusal).is_empty());
    }

    #[test]
    fn the_built_in_models_are_those_of_the_providers_there_are() {
        let models = |value| -> Vec<String> {
            let router = Router::new(&config(value));
            router.deciders.iter().map(DecisionRoute::key).collect()
        };
        let mine = json!({"providers": {"mine": {"preset": "openrouter"}, "openai": {}}});
        assert_eq!(
            models(mine),
            [
                "mine/perplexity/pplx-decider-flash-v1.3:free",
                "mine/typesafe/jev-1.14"
            ]
        );
        let both = json!({"providers": {"openrouter": {}, "commandcode": {}}});
        assert_eq!(
            models(both)[..3],
            [
                "openrouter/perplexity/pplx-decider-flash-v1.3:free",
                "commandcode/typesafe/jev",
                "openrouter/typesafe/jev-1.14"
            ]
        );
        let none = json!({"providers": {"openrouter": {}}, "router": {"models": []}});
        assert!(models(none).is_empty());
        assert!(models(json!({})).is_empty());
    }

    #[test]
    fn free_models_go_last_when_the_days_requests_run_out() {
        let route = |model: &str| DecisionRoute {
            provider: "openrouter".into(),
            model: model.into(),
        };
        let left = |n: u32| {
            [ProviderStatus {
                id: "openrouter".into(),
                limits: Some(json!({"free_model_daily_requests": {"remaining": n, "limit": 50}})),
                ..ProviderStatus::default()
            }]
        };
        let deciders = [route("a:free"), route("b")];
        assert_eq!(by_limits(&deciders, &left(4))[0].model, "b");
        assert_eq!(by_limits(&deciders, &left(5))[0].model, "a:free");
        assert_eq!(by_limits(&deciders, &[])[0].model, "a:free");
    }

    #[test]
    fn the_time_is_asked_of_the_model_alone() {
        let hit = |text: &str| TIME.hit(&normalize(text)).and_then(|hit| hit.route);
        for text in [
            "Сколько времени?",
            "который сейчас час",
            "какой сегодня день недели",
            "сколько времени сейчас",
        ] {
            assert_eq!(hit(text).as_deref(), Some("chat"), "{text}");
        }
        for text in ["сколько времени осталось на таймере", "какой сегодня курс"]
        {
            assert_eq!(hit(text), None, "{text}");
        }
    }

    #[test]
    fn a_bare_stop_names_nothing_to_stop() {
        for text in [
            "Стоп.",
            "хватит",
            "Выключись!",
            "поставь на паузу",
            "радио на паузу",
        ] {
            assert!(only_stops(text), "{text}");
        }
        for text in ["стоп музыка", "выключи свет", "пауза между песнями"]
        {
            assert!(!only_stops(text), "{text}");
        }
    }
}
