//! What the panel shows of the providers.

use std::time::Duration;

use serde::Serialize;
use serde_json::{Value, json};
use stationd_core::ProviderError;
use tokio::time::Instant;

use crate::account::Left;
use crate::engines::{Inner, Source};
use crate::{PRESETS, Preset, Stage};

/// Alice stands in a chain under this name; she is no provider.
const ALICE: &str = "alice";

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RouteState {
    Ok,
    /// Failed a moment ago and is asked last.
    Resting,
    BadKey,
    NoMoney,
    #[default]
    Unknown,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct ProviderStatus {
    pub id: String,
    pub preset: String,
    pub title: String,
    pub url: Option<String>,
    /// Whether a key is saved.
    pub key: bool,
    /// Dollars.
    pub balance: Option<f64>,
    pub limits: Option<Value>,
    pub checked_s: Option<u64>,
    pub state: RouteState,
    pub text: String,
}

/// The last word about an account.
#[derive(Debug, Clone)]
pub(crate) struct Checked {
    pub(crate) at: Instant,
    pub(crate) left: Result<Left, ProviderError>,
}

/// An error in words for the panel.
pub(crate) fn describe(err: &ProviderError) -> String {
    match err {
        ProviderError::RateLimited { .. } => "Лимит запросов исчерпан".into(),
        ProviderError::NoCredits => "Закончились деньги на балансе".into(),
        ProviderError::Status { status: 401, .. } => "Ключ не подходит".into(),
        ProviderError::Status { status: 404, .. } => "Модель или адрес не найдены".into(),
        ProviderError::Status { status, body } => format!("Ошибка {status}: {}", message(body)),
        ProviderError::Timeout => "Не отвечает вовремя".into(),
        ProviderError::Transport(why) => format!("Нет связи: {why}"),
        ProviderError::BadResponse(why) => format!("Непонятный ответ: {why}"),
        ProviderError::NoSpeech => "Речи не слышно".into(),
        ProviderError::Unsure(text) => format!("Не уверен: «{text}»"),
        ProviderError::Declined(why) => format!("Отказ: {why}"),
    }
}

/// What an error's body says, without the JSON around it.
fn message(body: &str) -> String {
    let json: Value = serde_json::from_str(body).unwrap_or_default();
    let error = &json["error"];
    let said = [&error["message"], error, &json["message"], &json["detail"]];
    let said = said.into_iter().find_map(Value::as_str);
    said.unwrap_or(body).to_owned()
}

type Said = (RouteState, String, Option<Duration>);

impl Inner {
    /// How the route `key` of `provider` does.
    fn route_state(&self, provider: &str, key: &str) -> Said {
        if let Some(source) = self.sources.get(provider) {
            if let Err(why) = &source.target {
                return (RouteState::Unknown, why.clone(), None);
            }
            if source.locked() {
                return (RouteState::BadKey, "Нет ключа".into(), None);
            }
        }
        let paid = !key.ends_with(":free");
        let broke = (
            RouteState::NoMoney,
            describe(&ProviderError::NoCredits),
            None,
        );
        if paid && self.broke(provider) {
            return broke;
        }
        let Some(last) = self.shared.cooldowns.last(key) else {
            return (RouteState::Unknown, String::new(), None);
        };
        let rest = last.rests(Instant::now());
        let state = match &last.error {
            None => return (RouteState::Ok, String::new(), None),
            Some(ProviderError::Status { status: 401, .. }) => RouteState::BadKey,
            Some(ProviderError::NoCredits) => RouteState::NoMoney,
            Some(_) if rest.is_some() => RouteState::Resting,
            Some(_) => RouteState::Unknown,
        };
        let text = last.error.as_ref().map(describe).unwrap_or_default();
        (state, text, rest)
    }

    /// The routes of the settings: stage, provider and key.
    fn routes(&self) -> Vec<(Stage, &str, String)> {
        let s = &self.settings;
        let models = s.models.iter();
        let models = models.map(|r| (Stage::Models, r.provider.as_str(), r.key()));
        let hearing = s.hearing.iter();
        let hearing = hearing.map(|r| (Stage::Hearing, r.provider.as_str(), r.key()));
        let voices = s.voices.iter();
        let voices = voices.map(|r| (Stage::Voices, r.provider.as_str(), r.key()));
        let all = models.chain(hearing).chain(voices);
        all.filter(|(_, provider, _)| *provider != ALICE).collect()
    }

    pub(crate) fn status(&self) -> Vec<ProviderStatus> {
        let sources = self.sources.iter();
        sources.map(|(id, s)| self.provider_status(id, s)).collect()
    }

    fn provider_status(&self, id: &str, source: &Source) -> ProviderStatus {
        let checked = self.checked(id);
        let left = checked.as_ref().and_then(|c| c.left.as_ref().ok());
        let refused = checked.as_ref().and_then(|c| c.left.as_ref().err());
        let mine = self.routes().into_iter().filter(|(_, p, _)| *p == id);
        let mut said: Vec<Said> = mine.map(|(_, _, key)| self.route_state(id, &key)).collect();
        if said.is_empty() {
            said.push(self.route_state(id, id));
        }
        if matches!(refused, Some(ProviderError::Status { status: 401, .. })) {
            let text = refused.map(describe).unwrap_or_default();
            said.push((RouteState::BadKey, text, None));
        }
        // One route that answers does not hide a key or a balance that is bad.
        let worst = [
            RouteState::BadKey,
            RouteState::NoMoney,
            RouteState::Ok,
            RouteState::Resting,
        ];
        let rank = |s: &Said| worst.iter().position(|w| *w == s.0).unwrap_or(worst.len());
        let (mut state, text, _) = said.into_iter().min_by_key(rank).unwrap_or_default();
        if state == RouteState::Unknown && text.is_empty() && left.is_some() {
            state = RouteState::Ok;
        }
        ProviderStatus {
            id: id.to_owned(),
            preset: source.preset.map_or("", |p| p.id).to_owned(),
            title: self.title(id),
            url: self.settings.providers.get(id).and_then(|p| p.url.clone()),
            key: source.key.is_some(),
            balance: left.and_then(|(balance, _)| *balance),
            limits: left.map(|(_, limits)| limits.clone()),
            checked_s: checked.as_ref().map(|c| c.at.elapsed().as_secs()),
            state,
            text,
        }
    }

    pub(crate) fn title(&self, id: &str) -> String {
        if id == ALICE {
            return "Алиса".into();
        }
        let url = self.settings.providers.get(id).and_then(|p| p.url.as_ref());
        match self.sources.get(id).and_then(|s| s.preset) {
            Some(preset) if preset.id == id => preset.title.into(),
            Some(preset) => {
                let url = url.map_or(id, |u| u.split_once("://").map_or(u.as_str(), |(_, at)| at));
                let host = url.split('/').next().unwrap_or(id);
                format!("{} ({host})", preset.title)
            }
            None => id.to_owned(),
        }
    }

    pub(crate) fn problems(&self) -> Vec<String> {
        let mut out = Vec::new();
        for (id, source) in &self.sources {
            if let Err(why) = &source.target {
                out.push(format!("{}: {why}", self.title(id)));
            }
        }
        for (stage, provider, _) in self.routes() {
            let what = match stage {
                Stage::Models => "отвечать на вопросы",
                Stage::Hearing => "распознавать речь",
                Stage::Voices => "говорить",
                Stage::Decisions => "выбирать",
            };
            let problem = match self.sources.get(provider).map(|s| s.preset) {
                None => format!("Сервис «{provider}» не настроен"),
                Some(Some(p)) if !p.stages.contains(&stage) => {
                    format!("{} не умеет {what}", self.title(provider))
                }
                _ => continue,
            };
            if !out.contains(&problem) {
                out.push(problem);
            }
        }
        if self.shared.local.failed() {
            out.push("Распознаватель речи на колонке не запускается".into());
        }
        out
    }

    pub(crate) fn view(&self) -> Value {
        let models = self.settings.models.iter().map(|r| {
            let (state, text, rest) = self.route_state(&r.provider, &r.key());
            json!({
                "provider": r.provider,
                "provider_title": self.title(&r.provider),
                "model": r.model,
                "state": state,
                "text": text,
                "rest_s": rest.map_or(0, |r| r.as_secs()),
            })
        });
        let local = &self.shared.local;
        json!({
            "models": models.collect::<Vec<_>>(),
            "providers": self.status(),
            "presets": PRESETS.iter().map(preset_view).collect::<Vec<_>>(),
            "local": {"golos": local.golos(), "tiny": local.tiny()},
        })
    }
}

fn preset_view(p: &Preset) -> Value {
    json!({
        "id": p.id,
        "title": p.title,
        "hint": p.hint,
        "key_url": p.key_url,
        "needs": p.needs,
        "stages": p.stages,
        "recommended": p.recommended,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_error_is_told_without_its_json() {
        for body in [
            r#"{"error": {"message": "out of memory"}}"#,
            r#"{"error": "out of memory"}"#,
            r#"{"detail": "out of memory"}"#,
            "out of memory",
        ] {
            let err = ProviderError::Status {
                status: 500,
                body: body.into(),
            };
            assert_eq!(describe(&err), "Ошибка 500: out of memory");
        }
    }
}
