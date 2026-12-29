//! The providers stationd knows. The page gets them from here.

use serde::Serialize;

use crate::settings::{Stage, Wire};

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

#[derive(Debug, Clone, Copy)]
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
}

const CHAT: Proto = Proto::Http(Wire::Chat);
const SPEECH: &[Stage] = &[Stage::Hearing, Stage::Voices];
const THREE: &[Stage] = &[Stage::Models, Stage::Hearing, Stage::Voices];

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
    }
}

pub static PRESETS: &[Preset] = &[
    cloud(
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
    ),
    cloud(
        "commandcode",
        "CommandCode",
        "https://api.commandcode.ai/provider/v1",
        "https://commandcode.ai",
        &[Stage::Models, Stage::Decisions],
    ),
    Preset {
        proto: Proto::Http(Wire::Responses),
        ..cloud(
            "openai",
            "OpenAI",
            "https://api.openai.com/v1",
            "https://platform.openai.com/api-keys",
            THREE,
        )
    },
    Preset {
        proto: Proto::Http(Wire::Messages),
        ..cloud(
            "anthropic",
            "Anthropic",
            "https://api.anthropic.com/v1",
            "https://console.anthropic.com/settings/keys",
            &[Stage::Models],
        )
    },
    cloud(
        "gemini",
        "Google Gemini",
        "https://generativelanguage.googleapis.com/v1beta/openai",
        "https://aistudio.google.com/apikey",
        &[Stage::Models],
    ),
    cloud(
        "deepseek",
        "DeepSeek",
        "https://api.deepseek.com",
        "https://platform.deepseek.com/api_keys",
        &[Stage::Models],
    ),
    cloud(
        "groq",
        "Groq",
        "https://api.groq.com/openai/v1",
        "https://console.groq.com/keys",
        &[Stage::Models, Stage::Hearing],
    ),
    cloud(
        "mistral",
        "Mistral",
        "https://api.mistral.ai/v1",
        "https://console.mistral.ai/api-keys",
        &[Stage::Models, Stage::Hearing],
    ),
    cloud(
        "xai",
        "xAI",
        "https://api.x.ai/v1",
        "https://console.x.ai",
        &[Stage::Models],
    ),
    cloud(
        "moonshot",
        "Moonshot (Kimi)",
        "https://api.moonshot.ai/v1",
        "https://platform.moonshot.ai/console/api-keys",
        &[Stage::Models],
    ),
    cloud(
        "zai",
        "Z.ai (GLM)",
        "https://api.z.ai/api/paas/v4",
        "https://z.ai/manage-apikey/apikey-list",
        &[Stage::Models],
    ),
    cloud(
        "qwen",
        "Qwen",
        "https://dashscope-intl.aliyuncs.com/compatible-mode/v1",
        "https://modelstudio.console.alibabacloud.com",
        &[Stage::Models],
    ),
    server(
        "openai-compatible",
        "Свой сервер",
        "Ollama, LM Studio, llama.cpp, vLLM, LocalAI, speaches",
        CHAT,
        THREE,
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
