//! The providers stationd knows. The page gets them from here.

use serde::Serialize;

use crate::settings::{Stage, Wire};

/// How to ask what is left on the account of a key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Account {
    OpenRouter,
    CommandCode,
}

/// Where a provider answers questions with a choice, and the models to ask
/// when the user named none.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Decisions {
    pub path: &'static str,
    pub models: &'static [&'static str],
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Need {
    Key,
    Url,
}

/// How a provider is spoken to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Proto {
    /// OpenAI's paths; chat over this wire unless a route says otherwise.
    Http(Wire),
    Wyoming,
    Vosk,
    HomeAssistant,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Preset {
    pub id: &'static str,
    pub title: &'static str,
    pub hint: &'static str,
    /// None for a server of the user's own.
    pub url: Option<&'static str>,
    /// Where a person makes a key.
    pub key_url: &'static str,
    pub needs: &'static [Need],
    pub proto: Proto,
    pub stages: &'static [Stage],
    /// The model offered first.
    pub recommended: Option<&'static str>,
    pub account: Option<Account>,
    pub decisions: Option<Decisions>,
    /// Refuses a request with a field it does not know.
    pub strict: bool,
}

const CHAT: Proto = Proto::Http(Wire::Chat);
const MODELS: &[Stage] = &[Stage::Models];
const SPEECH: &[Stage] = &[Stage::Hearing, Stage::Voices];
const HEARS: &[Stage] = &[Stage::Models, Stage::Hearing];

/// A cloud asked over OpenAI's chat API with a key.
const fn cloud(
    id: &'static str,
    title: &'static str,
    url: &'static str,
    key_url: &'static str,
    stages: &'static [Stage],
) -> Preset {
    Preset {
        id,
        title,
        hint: "",
        url: Some(url),
        key_url,
        needs: &[Need::Key],
        proto: CHAT,
        stages,
        recommended: None,
        account: None,
        decisions: None,
        strict: false,
    }
}

/// A server of the user's own.
const fn server(
    id: &'static str,
    title: &'static str,
    hint: &'static str,
    proto: Proto,
    stages: &'static [Stage],
) -> Preset {
    Preset {
        id,
        title,
        hint,
        url: None,
        key_url: "",
        needs: &[Need::Url],
        proto,
        stages,
        recommended: None,
        account: None,
        decisions: None,
        strict: false,
    }
}

pub static PRESETS: &[Preset] = &[
    Preset {
        hint: "Модели почти всех компаний с одним ключом, есть бесплатные",
        recommended: Some("deepseek/deepseek-v4.1-flash"),
        account: Some(Account::OpenRouter),
        decisions: Some(Decisions {
            path: "decisions",
            models: &[
                "perplexity/pplx-decider-flash-v1.3:free",
                "typesafe/jev-1.14",
            ],
        }),
        ..cloud(
            "openrouter",
            "OpenRouter",
            "https://openrouter.ai/api/v1",
            "https://openrouter.ai/settings/keys",
            &[
                Stage::Models,
                Stage::Hearing,
                Stage::Voices,
                Stage::Decisions,
            ],
        )
    },
    Preset {
        recommended: Some("deepseek/deepseek-v4.1-flash-ultrafast"),
        account: Some(Account::CommandCode),
        decisions: Some(Decisions {
            path: "systemone",
            models: &["typesafe/jev", "subquadratic/subq-snap-1.3"],
        }),
        ..cloud(
            "commandcode",
            "CommandCode",
            "https://api.commandcode.ai/provider/v1",
            "https://commandcode.ai/settings/keys",
            &[Stage::Models, Stage::Decisions],
        )
    },
    // Without voices: its speech API shuts down on 2027-01-06.
    Preset {
        hint: "Модели ChatGPT",
        proto: Proto::Http(Wire::Responses),
        ..cloud(
            "openai",
            "OpenAI",
            "https://api.openai.com/v1",
            "https://platform.openai.com/api-keys",
            HEARS,
        )
    },
    Preset {
        hint: "Модели Claude",
        proto: Proto::Http(Wire::Messages),
        ..cloud(
            "anthropic",
            "Anthropic",
            "https://api.anthropic.com/v1",
            "https://platform.claude.com/settings/keys",
            MODELS,
        )
    },
    cloud(
        "gemini",
        "Google Gemini",
        "https://generativelanguage.googleapis.com/v1beta/openai",
        "https://aistudio.google.com/apikey",
        MODELS,
    ),
    Preset {
        recommended: Some("deepseek-flash"),
        ..cloud(
            "deepseek",
            "DeepSeek",
            "https://api.deepseek.com",
            "https://platform.deepseek.com/api_keys",
            MODELS,
        )
    },
    cloud(
        "groq",
        "Groq",
        "https://api.groq.com/openai/v1",
        "https://console.groq.com/keys",
        HEARS,
    ),
    // Its voices have an API of their own.
    Preset {
        strict: true,
        ..cloud(
            "mistral",
            "Mistral",
            "https://api.mistral.ai/v1",
            "https://console.mistral.ai/api-keys",
            HEARS,
        )
    },
    // Its speech has an API of its own.
    cloud(
        "xai",
        "xAI",
        "https://api.x.ai/v1",
        "https://console.x.ai",
        MODELS,
    ),
    cloud(
        "moonshot",
        "Moonshot (Kimi)",
        "https://api.moonshot.ai/v1",
        "https://platform.kimi.ai/console/api-keys",
        MODELS,
    ),
    cloud(
        "zai",
        "Z.ai (GLM)",
        "https://api.z.ai/api/paas/v4",
        "https://z.ai/manage-apikey/apikey-list",
        MODELS,
    ),
    cloud(
        "qwen",
        "Qwen",
        "https://dashscope-intl.aliyuncs.com/compatible-mode/v1",
        "https://modelstudio.console.alibabacloud.com/ap-southeast-1/settings/api-key",
        MODELS,
    ),
    server(
        "openai-compatible",
        "Свой сервер",
        "Ollama, LM Studio, llama.cpp, vLLM, LocalAI, speaches",
        CHAT,
        &[Stage::Models, Stage::Hearing, Stage::Voices],
    ),
    server(
        "wyoming",
        "Wyoming",
        "Whisper и Piper из Home Assistant, host:port",
        Proto::Wyoming,
        SPEECH,
    ),
    server(
        "vosk",
        "Vosk",
        "Сервер распознавания, ws://host:port",
        Proto::Vosk,
        &[Stage::Hearing],
    ),
    Preset {
        needs: &[],
        ..server(
            "home_assistant",
            "Home Assistant",
            "Движки речи вашего Home Assistant",
            Proto::HomeAssistant,
            SPEECH,
        )
    },
];

pub fn preset(id: &str) -> Option<&'static Preset> {
    PRESETS.iter().find(|p| p.id == id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn presets_are_whole() {
        for (i, p) in PRESETS.iter().enumerate() {
            assert!(PRESETS[..i].iter().all(|q| q.id != p.id), "{}", p.id);
            let key = p.needs.contains(&Need::Key);
            assert_eq!(key, p.url.is_some(), "{}", p.id);
            assert_eq!(key, p.key_url.starts_with("https://"), "{}", p.id);
            let decides = p.stages.contains(&Stage::Decisions);
            assert_eq!(decides, p.decisions.is_some(), "{}", p.id);
        }
    }
}
