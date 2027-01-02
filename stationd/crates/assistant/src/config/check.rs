//! What serde cannot tell of a config.

use std::net::SocketAddr;
use std::ops::RangeInclusive;

use jiff::tz::TimeZone;
use stationd_providers::gemini_live::normalize_ws_url;
use stationd_providers::{Need, Preset, Provider, Stage, preset};
use stationd_skills::Rule;

use super::{ALICE, Config, EditError, invalid};

/// The enclosures the lights are calibrated for.
const LED_COLORS: [&str; 6] = ["beige", "green", "pink", "purple", "red", "yellow"];
const MAX_ID: usize = 32;
/// Of a live conversation.
const IDLE_S: RangeInclusive<u64> = 5..=300;

pub(super) fn check(config: &Config) -> Result<(), EditError> {
    for (id, provider) in &config.providers {
        check_provider(id, provider)?;
    }
    check_routes(config)?;
    for (n, rule) in config.router.rules.iter().enumerate() {
        Rule::compile(rule, None).map_err(|e| invalid(format!("router.rules[{n}].match"), e))?;
    }
    let zone = config.timezone.as_deref().unwrap_or("UTC");
    if TimeZone::get(zone).is_err() {
        return Err(invalid("timezone", format!("нет такого пояса: {zone}")));
    }
    check_speaker(&config.speaker)?;
    check_live(config)?;
    if config.panel.listen.parse::<SocketAddr>().is_err() {
        return Err(invalid("panel.listen", "нужны адрес и порт: 0.0.0.0:8080"));
    }
    Ok(())
}

/// Latin letters, digits, `_` and `-`: also a safe name of a file.
pub(super) fn is_word(text: &str) -> bool {
    let allowed = |c| matches!(c, b'a'..=b'z' | b'0'..=b'9' | b'_' | b'-');
    !text.is_empty() && text.bytes().all(allowed)
}

/// The preset of the provider `id`, by its own name if it names none.
pub(super) fn preset_of(id: &str, provider: &Provider) -> Option<&'static Preset> {
    preset(provider.preset.as_deref().unwrap_or(id))
}

fn check_provider(id: &str, provider: &Provider) -> Result<(), EditError> {
    let path = format!("providers.{id}");
    if !is_word(id) || id.len() > MAX_ID || id == ALICE {
        return Err(invalid(
            path,
            "имя: до 32 латинских строчных букв, цифр, - и _",
        ));
    }
    let Some(preset) = preset_of(id, provider) else {
        return Err(invalid(format!("{path}.preset"), "нет такого сервиса"));
    };
    let no_url = provider.url.as_ref().is_none_or(|u| u.trim().is_empty());
    if no_url && preset.needs.contains(&Need::Url) {
        return Err(invalid(format!("{path}.url"), "нужен адрес"));
    }
    Ok(())
}

fn check_routes(config: &Config) -> Result<(), EditError> {
    let models = config.models.iter().map(|r| (&r.provider, r.timeout_ms));
    let hearing = config.hearing.iter().map(|r| (&r.provider, r.timeout_ms));
    let voices = config.voices.iter().map(|r| (&r.provider, r.timeout_ms));
    let stages = [
        ("models", Stage::Models, models.collect::<Vec<_>>()),
        ("hearing", Stage::Hearing, hearing.collect()),
        ("voices", Stage::Voices, voices.collect()),
    ];
    for (name, stage, routes) in stages {
        for (n, (provider, timeout)) in routes.into_iter().enumerate() {
            if provider != ALICE && !serves(config, provider, stage) {
                let error = format!("«{provider}» здесь не подходит или не настроен");
                return Err(invalid(format!("{name}[{n}].provider"), error));
            }
            if timeout == Some(0) {
                return Err(invalid(format!("{name}[{n}].timeout_ms"), "больше нуля"));
            }
        }
    }
    for (n, voice) in config.voices.iter().enumerate() {
        if voice.rate == Some(0) {
            return Err(invalid(format!("voices[{n}].rate"), "больше нуля"));
        }
        if voice.speed.is_some_and(|s| s <= 0.0) {
            return Err(invalid(format!("voices[{n}].speed"), "больше нуля"));
        }
    }
    for (n, model) in config.router.models.iter().flatten().enumerate() {
        if !config.providers.contains_key(&model.provider) {
            let error = format!("«{}» не настроен", model.provider);
            return Err(invalid(format!("router.models[{n}].provider"), error));
        }
    }
    Ok(())
}

/// A server that chats may do the rest too, whatever its preset offers.
fn serves(config: &Config, id: &str, stage: Stage) -> bool {
    let preset = config.providers.get(id).and_then(|p| preset_of(id, p));
    preset.is_some_and(|p| p.stages.contains(&stage) || p.stages.contains(&Stage::Models))
}

fn check_speaker(speaker: &super::Speaker) -> Result<(), EditError> {
    if let Some(n) = speaker.wake.iter().position(|w| !is_word(w)) {
        return Err(invalid(format!("speaker.wake[{n}]"), "нет такого слова"));
    }
    let color = speaker.led_color.as_deref();
    if color.is_some_and(|c| !LED_COLORS.contains(&c)) {
        let error = format!("один из: {}", LED_COLORS.join(", "));
        return Err(invalid("speaker.led_color", error));
    }
    let country = speaker.wifi_country.as_bytes();
    if country.len() != 2 || !country.iter().all(u8::is_ascii_uppercase) {
        return Err(invalid("speaker.wifi_country", "две буквы, как RU"));
    }
    Ok(())
}

fn check_live(config: &Config) -> Result<(), EditError> {
    let live = &config.live;
    if !IDLE_S.contains(&live.idle_timeout_s) {
        let error = format!("от {} до {} секунд", IDLE_S.start(), IDLE_S.end());
        return Err(invalid("live.idle_timeout_s", error));
    }
    let url = live.url.as_deref().map(str::trim).filter(|u| !u.is_empty());
    if let Some(Err(err)) = url.map(normalize_ws_url) {
        return Err(invalid("live.url", err));
    }
    let Some(wake) = &live.wake else {
        return Ok(());
    };
    if !is_word(wake) {
        return Err(invalid("live.wake", "нет такого слова"));
    }
    let Some(provider) = config.providers.get(&live.provider) else {
        let error = format!("«{}» не настроен", live.provider);
        return Err(invalid("live.provider", error));
    };
    // Its key would go to Google.
    let google = preset_of(&live.provider, provider).is_some_and(|p| p.id == "gemini");
    if url.is_none() && !google {
        return Err(invalid("live.url", "этому сервису нужен свой адрес"));
    }
    if live.model.trim().is_empty() {
        return Err(invalid("live.model", "нужно имя модели"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::super::from_value;
    use super::*;

    #[test]
    fn what_does_not_fit_together_is_named_by_its_place() {
        let cases = [
            (
                json!({"models": [{"provider": "x", "model": "m"}]}),
                "models[0].provider",
            ),
            (
                json!({"providers": {"vosk": {"url": "ws://h:2700"}},
                       "voices": [{"provider": "alice"}, {"provider": "vosk"}]}),
                "voices[1].provider",
            ),
            (json!({"providers": {"vosk": {}}}), "providers.vosk.url"),
            (json!({"providers": {"home": {}}}), "providers.home.preset"),
            (
                json!({"providers": {"alice": {"preset": "openai"}}}),
                "providers.alice",
            ),
            (
                json!({"providers": {"../x": {"preset": "openai"}}}),
                "providers.../x",
            ),
            (
                json!({"voices": [{"provider": "alice", "rate": 0}]}),
                "voices[0].rate",
            ),
            (
                json!({"router": {"models": [{"provider": "x", "model": "m"}]}}),
                "router.models[0].provider",
            ),
            (
                json!({"router": {"rules": [{"match": "("}]}}),
                "router.rules[0].match",
            ),
            (json!({"timezone": "Mars/Olympus"}), "timezone"),
            (json!({"speaker": {"wake": ["../x"]}}), "speaker.wake[0]"),
            (
                json!({"speaker": {"led_color": "black"}}),
                "speaker.led_color",
            ),
            (
                json!({"speaker": {"wifi_country": "ru"}}),
                "speaker.wifi_country",
            ),
            (json!({"panel": {"listen": "here"}}), "panel.listen"),
            (json!({"live": {"wake": "../x"}}), "live.wake"),
            (json!({"live": {"url": "ftp://bad"}}), "live.url"),
            (
                json!({"live": {"idle_timeout_s": 2}}),
                "live.idle_timeout_s",
            ),
            (json!({"live": {"wake": "yandex"}}), "live.provider"),
            (
                json!({"providers": {"openai": {}},
                       "live": {"wake": "yandex", "provider": "openai"}}),
                "live.url",
            ),
            (
                json!({"providers": {"gemini": {}},
                       "live": {"wake": "yandex", "model": " "}}),
                "live.model",
            ),
        ];
        for (config, place) in cases {
            let Err(EditError::Invalid { path, .. }) = from_value(config) else {
                panic!("{place} is taken");
            };
            assert_eq!(path, place);
        }
    }

    #[test]
    fn a_server_that_chats_may_hear_and_speak() {
        let config = json!({
            "providers": {"groq": {}, "home": {"preset": "openai-compatible", "url": "http://h/v1"}},
            "voices": [{"provider": "groq"}, {"provider": "home"}],
        });
        assert!(from_value(config).is_ok());
    }
}
