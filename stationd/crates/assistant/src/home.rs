//! What the panel's first page shows.

use std::collections::BTreeSet;
use std::sync::LazyLock;

use serde::Serialize;
use serde_json::{Value, json};
use stationd_cloud::Status;
use stationd_providers::{Need, ProviderStatus, RouteState, preset};
use uuid::Uuid;

use crate::Assistant;
use crate::config::{ALICE, Chains, Config, Who, chains};

const TALKS: usize = 5;

/// Something a person can fix.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Problem {
    /// Stays the same while the problem does: `key:openrouter`.
    pub id: String,
    pub level: Severity,
    pub text: String,
    pub fix: Option<Fix>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Severity {
    Bad,
    Warn,
}

/// A button: its title and the address in the page it opens.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Fix {
    pub title: String,
    pub go: String,
}

impl Problem {
    pub fn bad(id: impl Into<String>, text: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            level: Severity::Bad,
            text: text.into(),
            fix: None,
        }
    }

    pub fn warn(id: impl Into<String>, text: impl Into<String>) -> Self {
        Self {
            level: Severity::Warn,
            ..Self::bad(id, text)
        }
    }

    pub fn fix(self, title: &str, go: impl Into<String>) -> Self {
        let title = title.into();
        let go = go.into();
        Self {
            fix: Some(Fix { title, go }),
            ..self
        }
    }
}

/// `GET /api/home` without `wifi`. Blocks, as [`Assistant::body_state`] does.
pub(crate) fn home(a: &Assistant) -> Value {
    /// Another one after every start of the daemon.
    static BOOT: LazyLock<String> = LazyLock::new(|| Uuid::new_v4().to_string());
    let status = a.cloud().status().borrow().clone();
    let profile = a.profile();
    let (talks, _) = a.turns(TALKS, None);
    json!({
        "boot": *BOOT,
        "version": env!("CARGO_PKG_VERSION"),
        "device": {
            "model": profile.id,
            "title": profile.title,
            "name": profile.name,
            "verified": profile.verified,
        },
        "answers": answers(&chains(&a.config(), false, &status), &a.engines().status()),
        "alice": {"state": status.key(), "text": status.text()},
        "problems": a.problems(),
        "talks": talks,
    })
}

/// Who is asked first; nobody without a model and without Alice.
fn answers(chains: &Chains, providers: &[ProviderStatus]) -> Value {
    match chains.models.first() {
        Some(Who::Route(route)) => {
            let status = providers.iter().find(|p| p.id == route.provider);
            let provider = status.map_or(route.provider.as_str(), |p| p.title.as_str());
            json!({"title": route.model, "provider": provider, "own": true})
        }
        Some(_) => json!({"title": "Алиса", "provider": "", "own": false}),
        None => json!({"title": "", "provider": "", "own": false}),
    }
}

/// Every problem there is now, the worst first.
pub(crate) fn problems(a: &Assistant) -> Vec<Problem> {
    let config = a.config();
    let engines = a.engines();
    let status = a.cloud().status().borrow().clone();
    let mut problems = a.load_problems();
    let state = a.body_state();
    problems.extend(state.iter().flat_map(|state| of_body(&config, state)));
    problems.extend(of_alice(&config, &status));
    problems.extend(of_stages(&config, engines.local().up(), &status));
    problems.extend(of_providers(&config, &engines.status()));
    let others = engines.problems().into_iter();
    problems.extend(others.map(|text| Problem::warn(format!("engine:{text}"), text)));
    problems.extend(of_skills(&a.skills().view()["integrations"]));
    problems.sort_by_key(|p| p.level);
    problems
}

/// What only a real speaker has.
pub(crate) struct BodyState {
    pub firewall: bool,
    /// Sound comes from the microphones, switched off or not.
    pub hears: bool,
    /// Wake words without a working model.
    pub deaf: Vec<String>,
}

fn of_body(config: &Config, state: &BodyState) -> Vec<Problem> {
    let mut problems = Vec::new();
    if !state.hears {
        let text = "Микрофон не работает: колонка ничего не слышит";
        problems.push(Problem::bad("mic", text));
    }
    if !state.firewall {
        let text = "Защита от Яндекса не включена: перезагрузите колонку";
        problems.push(Problem::bad("firewall", text));
    }
    if !state.deaf.is_empty() {
        let words = state.deaf.join("», «");
        let text = format!("На слово активации «{words}» колонка не откликается: нет модели");
        let problem = match state.deaf.len() < config.wake_words().len() {
            true => Problem::warn("wake", text),
            false => Problem::bad("wake", text + ". Слушает только по кнопке"),
        };
        problems.push(problem.fix("Выбрать слово", "#more/system"));
    }
    problems
}

/// Alice alone has to be able to answer; behind a model of the user's she only
/// has to be told of when something broke.
fn of_alice(config: &Config, status: &Status) -> Option<Problem> {
    let text = status.text();
    if !config.models.is_empty() {
        let broken = matches!(status, Status::Refused | Status::Offline(_));
        return broken.then(|| Problem::warn(ALICE, format!("Запасная Алиса не ответит: {text}")));
    }
    if matches!(status, Status::Online | Status::Connecting) {
        return None;
    }
    let problem = Problem::bad(ALICE, format!("Алиса не ответит: {text}"));
    Some(problem.fix("Подключить свою модель", "#models/add"))
}

/// A model of the user's needs somebody to hear for it and to speak.
fn of_stages(config: &Config, local_up: bool, status: &Status) -> Vec<Problem> {
    if config.models.is_empty() {
        return Vec::new();
    }
    let chains = chains(config, local_up, status);
    let offline = matches!(status, Status::Offline(_));
    let stages = [
        (
            "hearing",
            nobody(&chains.hearing, offline),
            "Некому распознавать речь",
        ),
        (
            "voices",
            nobody(&chains.voices, offline),
            "Некому озвучивать ответы",
        ),
    ];
    let missing = stages.into_iter().filter(|(_, empty, _)| *empty);
    missing
        .map(|(id, _, text)| Problem::bad(id, text).fix("Выбрать", "#more/chains"))
        .collect()
}

/// Whether a chain is only Alice, who is `offline`, or empty.
fn nobody<R>(chain: &[Who<R>], offline: bool) -> bool {
    chain.iter().all(|who| offline && matches!(who, Who::Alice))
}

/// Of the providers something is asked of.
fn of_providers(config: &Config, statuses: &[ProviderStatus]) -> Vec<Problem> {
    let models = config.models.iter().map(|r| &r.provider);
    let hearing = config.hearing.iter().map(|r| &r.provider);
    let voices = config.voices.iter().map(|r| &r.provider);
    let deciding = config.router.models.iter().flatten().map(|r| &r.provider);
    let live = config.live.wake.is_some().then_some(&config.live.provider);
    let used: BTreeSet<&String> = models
        .chain(hearing)
        .chain(voices)
        .chain(deciding)
        .chain(live)
        .collect();
    let used = statuses.iter().filter(|p| used.contains(&p.id));
    used.filter_map(of_provider).collect()
}

fn of_provider(p: &ProviderStatus) -> Option<Problem> {
    let needs_key = preset(&p.preset).is_some_and(|preset| preset.needs.contains(&Need::Key));
    let key = |text, title| {
        let problem = Problem::bad(format!("key:{}", p.id), text);
        problem.fix(title, format!("#models/key/{}", p.id))
    };
    match p.state {
        _ if needs_key && !p.key => Some(key(format!("Нет ключа {}", p.title), "Ввести ключ")),
        RouteState::BadKey => Some(key(
            format!("Ключ {} не подходит", p.title),
            "Заменить ключ",
        )),
        RouteState::NoMoney => {
            let text = format!("На балансе {} закончились деньги", p.title);
            Some(Problem::bad(format!("money:{}", p.id), text).fix("К моделям", "#models"))
        }
        _ => None,
    }
}

/// `integrations` as the skills show them.
fn of_skills(integrations: &Value) -> Vec<Problem> {
    let used = |i: &&Value| match i["state"].as_str() {
        Some("error") => true,
        Some("down") => i["skills"]
            .as_array()
            .is_some_and(|skills| skills.iter().any(|s| s["on"] == true)),
        _ => false,
    };
    let text = |v: &Value| v.as_str().unwrap_or_default().to_owned();
    integrations
        .as_array()
        .into_iter()
        .flatten()
        .filter(used)
        .map(|i| {
            let id = text(&i["id"]);
            let what = format!("{}: {}", text(&i["title"]), text(&i["text"]));
            Problem::warn(format!("skills:{id}"), what).fix("Открыть", format!("#skills/{id}"))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config(value: Value) -> Config {
        serde_json::from_value(value).unwrap()
    }

    fn own() -> Config {
        config(json!({"models": [{"provider": "openrouter", "model": "m"}]}))
    }

    fn ids(problems: impl IntoIterator<Item = Problem>) -> Vec<String> {
        problems.into_iter().map(|p| p.id).collect()
    }

    #[test]
    fn a_speaker_nobody_answers_on_says_so() {
        let empty = Config::default();
        assert_eq!(of_alice(&empty, &Status::Online), None);
        let alone = of_alice(&empty, &Status::NoAccount).unwrap();
        assert_eq!(alone.level, Severity::Bad);
        assert_eq!(alone.fix.unwrap().go, "#models/add");
        assert_eq!(of_alice(&own(), &Status::NoAccount), None, "not needed");
        let spare = of_alice(&own(), &Status::Refused).unwrap();
        assert_eq!(spare.level, Severity::Warn);

        assert!(of_stages(&empty, false, &Status::NoAccount).is_empty());
        assert!(of_stages(&own(), false, &Status::Online).is_empty());
        let deaf = of_stages(&own(), false, &Status::NoAccount);
        assert_eq!(ids(deaf), ["hearing", "voices"]);
        let mute = of_stages(&own(), true, &Status::NoAccount);
        assert_eq!(ids(mute), ["voices"]);
        let cut_off = of_stages(&own(), false, &Status::Offline("нет сети".into()));
        assert_eq!(ids(cut_off), ["hearing", "voices"]);
    }

    #[test]
    fn a_deaf_or_unprotected_speaker_says_so() {
        let state = |firewall, hears, deaf: &[&str]| BodyState {
            firewall,
            hears,
            deaf: deaf.iter().map(ToString::to_string).collect(),
        };
        let one = Config::default();
        assert!(of_body(&one, &state(true, true, &[])).is_empty());
        let all = of_body(&one, &state(false, false, &["alisa"]));
        assert!(all.iter().all(|p| p.level == Severity::Bad));
        assert_eq!(ids(all), ["mic", "firewall", "wake"]);
        let two = config(json!({"speaker": {"wake": ["alisa", "nosuch"]}}));
        let some = of_body(&two, &state(true, true, &["nosuch"]));
        assert_eq!(some[0].level, Severity::Warn);
    }

    #[test]
    fn the_keys_of_providers_in_use_are_told_of() {
        let status = |id: &str, key, state| ProviderStatus {
            id: id.into(),
            preset: id.into(),
            title: id.into(),
            key,
            state,
            ..ProviderStatus::default()
        };
        let used = json!({
            "models": [{"provider": "openrouter", "model": "m"}, {"provider": "groq", "model": "m"}],
            "hearing": [{"provider": "wyoming"}],
            "voices": [{"provider": "mistral"}],
        });
        let statuses = [
            status("openrouter", true, RouteState::BadKey),
            status("groq", false, RouteState::Unknown),
            status("mistral", true, RouteState::NoMoney),
            status("wyoming", false, RouteState::Ok),
            status("openai", false, RouteState::Unknown),
        ];
        let problems = of_providers(&config(used), &statuses);
        let fix = problems[0].fix.clone().unwrap();
        assert_eq!(fix.go, "#models/key/openrouter");
        assert_eq!(
            ids(problems),
            ["key:openrouter", "key:groq", "money:mistral"]
        );
    }

    #[test]
    fn a_folder_that_is_down_counts_while_a_skill_of_it_is_on() {
        let folder = |id: &str, state: &str, on: bool| json!({"id": id, "title": id, "text": "why", "state": state, "skills": [{"on": on}]});
        let view = json!([
            folder("music", "down", true),
            folder("news", "down", false),
            folder("mine", "error", false),
            folder("weather", "setup", true),
        ]);
        assert_eq!(ids(of_skills(&view)), ["skills:music", "skills:mine"]);
        assert!(of_skills(&Value::Null).is_empty());
    }

    #[test]
    fn who_answers_is_the_first_of_the_models() {
        let statuses = [ProviderStatus {
            id: "openrouter".into(),
            title: "OpenRouter".into(),
            ..ProviderStatus::default()
        }];
        let who = |config: &Config, status| answers(&chains(config, false, &status), &statuses);
        let own = who(&own(), Status::Online);
        assert_eq!(
            own,
            json!({"title": "m", "provider": "OpenRouter", "own": true})
        );
        assert_eq!(who(&Config::default(), Status::Online)["title"], "Алиса");
        assert_eq!(who(&Config::default(), Status::Off)["title"], "");
    }
}
