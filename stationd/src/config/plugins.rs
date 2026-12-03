//! Plugins: bundles of connections, tools and skills.
//!
//! A skill lists tools and a tool lists the connections it reaches. A tool is
//! offered to the model only while an enabled skill lists it and every one of
//! its connections is up. Built-in plugins keep their tools and skills in
//! code; the config holds only their connection settings and skill switches.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use super::{FORBIDDEN_HA_DOMAINS, default_radio_stations, default_rss_feeds};

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Plugin {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub connections: BTreeMap<String, Connection>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub tools: BTreeMap<String, Tool>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub skills: BTreeMap<String, Skill>,
}

/// Free-form settings of a kind that later stages will define.
pub type Spec = Map<String, Value>;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Connection {
    HomeAssistant(HomeAssistantConnection),
    OpenMeteo(OpenMeteoConnection),
    Rss(RssConnection),
    Radio(RadioConnection),
    Http(HttpConnection),
    /// An MCP server over Streamable HTTP; `base_url` is its endpoint and
    /// its tools are listed by the server, not the config.
    Mcp(HttpConnection),
}

impl Connection {
    pub fn kind(&self) -> &'static str {
        match self {
            Self::HomeAssistant(_) => "home_assistant",
            Self::OpenMeteo(_) => "open_meteo",
            Self::Rss(_) => "rss",
            Self::Radio(_) => "radio",
            Self::Http(_) => "http",
            Self::Mcp(_) => "mcp",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HomeAssistantConnection {
    pub base_url: String,
    /// Holds a long-lived access token; read on every use, so the connection
    /// comes up as soon as the file appears.
    pub token_file: String,
    /// How long the entity list is reused before it is fetched again.
    #[serde(default = "default_ha_cache")]
    pub cache_s: u64,
}

/// Open-Meteo forecasts; the home place answers questions that name no city.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OpenMeteoConnection {
    pub name: String,
    pub latitude: f64,
    pub longitude: f64,
}

/// Headlines from RSS feeds, for retelling the news.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RssConnection {
    #[serde(default = "default_rss_feeds")]
    pub feeds: Vec<String>,
}

/// Internet radio on the speaker's player, by station name. The player has no
/// ICY demuxer, so Icecast/Shoutcast streams fail; HLS playlists play.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RadioConnection {
    #[serde(default = "default_radio_stations")]
    pub stations: BTreeMap<String, String>,
    /// Played when no station is named.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default: Option<String>,
}

impl RadioConnection {
    /// `default`, else the first built-in station still listed, else the
    /// first by name: `stations` is sorted, so its own order means nothing.
    pub fn default_station(&self) -> Option<&str> {
        let builtin = super::DEFAULT_RADIO.iter().map(|(name, _)| *name);
        self.default
            .as_deref()
            .into_iter()
            .chain(builtin)
            .find(|name| self.stations.contains_key(*name))
            .or_else(|| self.stations.keys().next().map(String::as_str))
    }
}

/// A web API that `http` tools call.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HttpConnection {
    pub base_url: String,
    /// The secret itself lives in the connection's key file, written from the UI.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth: Option<HttpAuth>,
    /// Hosts the tools may reach; empty means the host of `base_url`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub allowed_hosts: Vec<String>,
    /// Checked for a 2xx answer; without it any answer to `HEAD base_url`
    /// below 500 counts as up.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub health_path: Option<String>,
    /// Lets tools reach loopback, private and link-local addresses, such as a
    /// home server; off, a public API cannot be pointed at the home network.
    #[serde(default, skip_serializing_if = "is_false")]
    pub allow_private: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HttpAuth {
    #[serde(default = "default_auth_header")]
    pub header: String,
    /// Put before the secret, as in `Bearer <secret>`; without it the header
    /// is the secret alone.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scheme: Option<String>,
}

/// A request template: `{param}` in `url`, `query` and `headers` is replaced
/// URL-encoded or as text; a `body` string that is exactly `{param}` becomes
/// the argument's JSON value.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HttpTool {
    #[serde(default = "default_method")]
    pub method: String,
    /// A path under the connection's `base_url`, or a full URL on an allowed host.
    pub url: String,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub query: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub headers: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body: Option<Value>,
    /// JSON pointer to the part of the answer the model gets; without it,
    /// the whole body, truncated.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_bytes: Option<u64>,
}

/// A Home Assistant script run as a tool; its `fields` are the parameters.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HaScriptTool {
    /// The script's object id, as in `script.<id>`.
    pub script: String,
    /// Runs the script to its end and gives the model what it returns;
    /// otherwise it is started and left to run.
    #[serde(default, skip_serializing_if = "is_false")]
    pub response: bool,
    /// The description as last imported, so a re-import can tell an edited
    /// description from a stale one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub imported_description: Option<String>,
}

/// A Rhai script run in a sandbox; it reaches only the connections in its
/// tool's `uses`, through the host functions stationd gives it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RhaiTool {
    pub script: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<u64>,
}

pub const RHAI_MAX_SCRIPT_BYTES: usize = 32 << 10;
pub const HTTP_METHODS: [&str; 5] = ["GET", "POST", "PUT", "PATCH", "DELETE"];
pub const HTTP_MAX_TIMEOUT_MS: u64 = 30_000;
pub const HTTP_MAX_BYTES: u64 = 4 << 20;

fn default_method() -> String {
    "GET".into()
}

fn default_auth_header() -> String {
    "Authorization".into()
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Tool {
    pub description: String,
    /// JSON schema of the arguments.
    #[serde(default = "empty_schema")]
    pub parameters: Value,
    pub implementation: Implementation,
    /// The only connections the tool may reach.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub uses: Vec<String>,
    /// The filler said while it runs; without it, one by the kind of tool.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub filler: Option<crate::fillers::Category>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Implementation {
    Builtin,
    Http(HttpTool),
    HaScript(HaScriptTool),
    Mcp(Spec),
    Rhai(RhaiTool),
}

/// A skill of a built-in plugin sets only `enabled` and, for Home Assistant
/// skills, `ha_domains`; the rest comes from the code.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Skill {
    #[serde(default = "enabled_by_default")]
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub examples: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tools: Vec<String>,
    /// Home Assistant domains `ha_call` may reach while the skill is on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ha_domains: Option<Vec<String>>,
    /// Added to the system prompt while the skill is on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt: Option<String>,
    /// Works without the internet.
    #[serde(default, skip_serializing_if = "is_false")]
    pub offline: bool,
    /// Tool arguments the skill fixes, by tool and parameter.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub pinned: BTreeMap<String, Map<String, Value>>,
    /// Settings of a built-in skill; each one takes only its own.
    #[serde(default, skip_serializing_if = "Settings::is_empty")]
    pub settings: Settings,
}

/// Settings of built-in skills, all optional.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Settings {
    /// The list `todo_*` tools use when none is named.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub todo_entity: Option<String>,
    /// Sleep sounds of the user's own, by name.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub sounds: BTreeMap<String, String>,
    /// Local `HH:MM` when night mode begins.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end: Option<String>,
    /// Highest volume level at night, 0–10.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_level: Option<u8>,
    /// Loudness of speech at night, percent of normal.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tts_percent: Option<u8>,
    /// The provider of the web search model used when the search service
    /// fails or runs out of credits.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fallback_provider: Option<String>,
    /// That model, such as an OpenRouter `:online` one; empty turns the
    /// fallback off.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fallback_model: Option<String>,
}

impl Settings {
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    /// Names of the settings that are set.
    fn names(&self) -> Vec<String> {
        match serde_json::to_value(self) {
            Ok(Value::Object(m)) => m.keys().cloned().collect(),
            _ => Vec::new(),
        }
    }
}

impl Skill {
    pub fn switched(enabled: bool) -> Self {
        Self {
            enabled,
            title: None,
            description: None,
            examples: Vec::new(),
            tools: Vec::new(),
            ha_domains: None,
            prompt: None,
            offline: false,
            pinned: BTreeMap::new(),
            settings: Settings::default(),
        }
    }
}

fn enabled_by_default() -> bool {
    true
}

fn is_false(v: &bool) -> bool {
    !v
}

fn empty_schema() -> Value {
    serde_json::json!({"type": "object", "properties": {}})
}

fn default_ha_cache() -> u64 {
    30
}

#[derive(Debug, Serialize)]
pub struct BuiltinPlugin {
    pub id: &'static str,
    pub title: &'static str,
    pub description: &'static str,
    pub connection: BuiltinConnection,
    pub tools: &'static [BuiltinTool],
    pub skills: &'static [BuiltinSkill],
}

#[derive(Debug, Serialize)]
pub struct BuiltinConnection {
    pub id: &'static str,
    #[serde(rename = "type")]
    pub kind: &'static str,
    pub title: &'static str,
    pub description: &'static str,
}

#[derive(Debug, Serialize)]
pub struct BuiltinTool {
    pub name: &'static str,
    pub uses: &'static [&'static str],
    /// The Rhai source of what the tool does; without one, Rust does it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub script: Option<&'static str>,
}

#[derive(Debug, Serialize)]
pub struct BuiltinSkill {
    pub id: &'static str,
    pub title: &'static str,
    pub description: &'static str,
    pub examples: &'static [&'static str],
    pub tools: &'static [&'static str],
    pub ha_domains: &'static [&'static str],
    /// Off until switched on: it changes how the speaker behaves unasked.
    pub off_by_default: bool,
    /// The [`Settings`] it takes.
    pub settings: &'static [&'static str],
    /// Added to the system prompt while the skill is on.
    pub prompt: Option<&'static str>,
}

/// A built-in tool's script, compiled into the binary.
macro_rules! script {
    ($package:literal, $tool:literal) => {
        Some(include_str!(concat!(
            "../skills/builtin/",
            $package,
            "/",
            $tool,
            ".rhai"
        )))
    };
}

/// The speaker itself: always there, never in the config.
pub const DEVICE: &str = "device";
pub const HA: &str = "home_assistant";
const HA_TOOLS: &[&str] = &["ha_find", "ha_state", "ha_call"];

pub const BUILTIN: [BuiltinPlugin; 7] = [
    BuiltinPlugin {
        id: "home_assistant",
        title: "Home Assistant",
        description: "Умный дом: свет, розетки, сцены и другие устройства из Home Assistant.",
        connection: BuiltinConnection {
            id: HA,
            kind: "home_assistant",
            title: "Home Assistant",
            description: "Ваш Home Assistant: адрес и долгоживущий токен доступа.",
        },
        tools: &[
            BuiltinTool {
                name: "ha_find",
                uses: &[HA],
                script: script!("home_assistant", "ha_find"),
            },
            BuiltinTool {
                name: "ha_state",
                uses: &[HA],
                script: script!("home_assistant", "ha_state"),
            },
            BuiltinTool {
                name: "ha_call",
                uses: &[HA],
                script: script!("home_assistant", "ha_call"),
            },
            BuiltinTool {
                name: "todo_list",
                uses: &[HA],
                script: script!("home_assistant", "todo_list"),
            },
            BuiltinTool {
                name: "todo_add",
                uses: &[HA],
                script: script!("home_assistant", "todo_add"),
            },
            BuiltinTool {
                name: "todo_remove",
                uses: &[HA],
                script: script!("home_assistant", "todo_remove"),
            },
            BuiltinTool {
                name: "find_phone",
                uses: &[HA],
                script: script!("home_assistant", "find_phone"),
            },
        ],
        skills: &[
            BuiltinSkill {
                id: "light",
                title: "Свет",
                description: "Включает и выключает свет, меняет яркость и цвет.",
                examples: &[
                    "Включи свет в коридоре",
                    "Поставь всем светильникам красный",
                    "Сделай свет на кухне на 30 процентов",
                ],
                tools: HA_TOOLS,
                ha_domains: &["light"],
                off_by_default: false,
                settings: &[],
                prompt: None,
            },
            BuiltinSkill {
                id: "switch",
                title: "Розетки и выключатели",
                description: "Включает и выключает умные розетки и реле.",
                examples: &["Включи чайник", "Выключи розетку в спальне"],
                tools: HA_TOOLS,
                ha_domains: &["switch"],
                off_by_default: false,
                settings: &[],
                prompt: None,
            },
            BuiltinSkill {
                id: "scene",
                title: "Сцены и скрипты",
                description: "Запускает сцены и скрипты Home Assistant как готовые пресеты.",
                examples: &["Включи сцену кино", "Запусти скрипт «ухожу»"],
                tools: HA_TOOLS,
                ha_domains: &["scene", "script"],
                off_by_default: false,
                settings: &[],
                prompt: None,
            },
            BuiltinSkill {
                id: "devices",
                title: "Другие устройства",
                description: "Шторы, климат, медиаплееры и вентиляторы; список доменов настраивается.",
                examples: &[
                    "Закрой шторы в спальне",
                    "Поставь кондиционер на 22 градуса",
                ],
                tools: HA_TOOLS,
                ha_domains: &["cover", "climate", "media_player", "fan"],
                off_by_default: false,
                settings: &[],
                prompt: None,
            },
            BuiltinSkill {
                id: "lists",
                title: "Списки",
                description: "Добавляет, читает и вычёркивает пункты списка покупок или другого                               списка дел Home Assistant (todo).",
                examples: &[
                    "Добавь молоко в список покупок",
                    "Что в списке покупок?",
                    "Удали хлеб из списка",
                ],
                tools: &["todo_list", "todo_add", "todo_remove"],
                ha_domains: &[],
                off_by_default: false,
                settings: &["todo_entity"],
                prompt: None,
            },
            BuiltinSkill {
                id: "phone",
                title: "Найди телефон",
                description: "Звонит на телефон с приложением Home Assistant: критическое                               уведомление со звуком даже в беззвучном режиме.",
                examples: &["Найди телефон", "Где мой телефон?"],
                tools: &["find_phone"],
                ha_domains: &[],
                off_by_default: false,
                settings: &[],
                prompt: None,
            },
        ],
    },
    BuiltinPlugin {
        id: "weather",
        title: "Погода",
        description: "Прогноз Open-Meteo без ключа.",
        connection: BuiltinConnection {
            id: "open_meteo",
            kind: "open_meteo",
            title: "Open-Meteo",
            description: "Прогноз погоды без ключа. Здесь задаётся домашнее место.",
        },
        tools: &[BuiltinTool {
            name: "get_weather",
            uses: &["open_meteo"],
            script: script!("weather", "get_weather"),
        }],
        skills: &[BuiltinSkill {
            id: "weather",
            title: "Погода",
            description: "Текущая погода и прогноз до 7 дней, дома или в названном городе.",
            examples: &["Какая погода?", "Погода в Москве на выходные"],
            tools: &["get_weather"],
            ha_domains: &[],
            off_by_default: false,
            settings: &[],
            prompt: None,
        }],
    },
    BuiltinPlugin {
        id: "news",
        title: "Новости",
        description: "Свежие заголовки из лент RSS.",
        connection: BuiltinConnection {
            id: "rss",
            kind: "rss",
            title: "RSS",
            description: "Ленты новостей, из которых модель пересказывает заголовки.",
        },
        tools: &[BuiltinTool {
            name: "get_news",
            uses: &["rss"],
            script: script!("news", "get_news"),
        }],
        skills: &[BuiltinSkill {
            id: "news",
            title: "Новости",
            description: "Пересказывает свежие заголовки из лент RSS.",
            examples: &["Что нового?", "Расскажи новости"],
            tools: &["get_news"],
            ha_domains: &[],
            off_by_default: false,
            settings: &[],
            prompt: None,
        }],
    },
    BuiltinPlugin {
        id: "radio",
        title: "Радио",
        description: "Интернет-радио на плеере колонки.",
        connection: BuiltinConnection {
            id: "radio",
            kind: "radio",
            title: "Радиостанции",
            description: "Список интернет-радиостанций для плеера колонки.",
        },
        tools: &[
            BuiltinTool {
                name: "play_radio",
                uses: &["radio", DEVICE],
                script: script!("radio", "play_radio"),
            },
            BuiltinTool {
                name: "stop_radio",
                uses: &["radio", DEVICE],
                script: script!("radio", "stop_radio"),
            },
        ],
        skills: &[BuiltinSkill {
            id: "radio",
            title: "Радио",
            description: "Включает интернет-радио на плеере колонки по названию станции.",
            examples: &["Включи радио Максимум", "Включи радио", "Выключи радио"],
            tools: &["play_radio", "stop_radio"],
            ha_domains: &[],
            off_by_default: false,
            settings: &[],
            prompt: None,
        }],
    },
    BuiltinPlugin {
        id: "music",
        title: "Музыка",
        description: "Песни и исполнители с YouTube Music через ваш сервис yt-resolver.",
        connection: BuiltinConnection {
            id: "yt_resolver",
            kind: "http",
            title: "yt-resolver",
            description: "Ваш сервис yt-resolver: находит трек и отдаёт ссылку на поток для                           плеера колонки. Ключ — токен сервиса.",
        },
        tools: &[
            BuiltinTool {
                name: "play_music",
                uses: &["yt_resolver", DEVICE],
                script: script!("music", "play_music"),
            },
            BuiltinTool {
                name: "pause_music",
                uses: &["yt_resolver", DEVICE],
                script: script!("music", "pause_music"),
            },
            BuiltinTool {
                name: "resume_music",
                uses: &["yt_resolver", DEVICE],
                script: script!("music", "resume_music"),
            },
            BuiltinTool {
                name: "stop_music",
                uses: &["yt_resolver", DEVICE],
                script: script!("music", "stop_music"),
            },
            BuiltinTool {
                name: "now_playing",
                uses: &["yt_resolver", DEVICE],
                script: script!("music", "now_playing"),
            },
        ],
        skills: &[BuiltinSkill {
            id: "music",
            title: "Музыка",
            description: "Включает песню, исполнителя или музыку под настроение, ставит на паузу,                           продолжает и называет, что играет.",
            examples: &[
                "Включи Битлз Yesterday",
                "Включи что-нибудь спокойное",
                "Поставь музыку на паузу",
                "Продолжи музыку",
                "Что сейчас играет?",
                "Выключи музыку",
            ],
            tools: &[
                "play_music",
                "pause_music",
                "resume_music",
                "stop_music",
                "now_playing",
            ],
            ha_domains: &[],
            off_by_default: false,
            settings: &[],
            prompt: Some(
                "Музыка: пока ищется трек, колонка уже говорит «Включаю …», поэтому после                  play_music назови только трек и исполнителя. Если play_music вернул ошибку,                  скажи её коротко, например «Не нашла» или «Сервис музыки недоступен». Для настроения («что-нибудь спокойное»)                  подбери конкретный запрос.",
            ),
        }],
    },
    BuiltinPlugin {
        id: "search",
        title: "Поиск в интернете",
        description: "Свежие факты, новости, цены и результаты через Tavily.",
        connection: BuiltinConnection {
            id: "tavily",
            kind: "http",
            title: "Tavily",
            description: "Поисковый API Tavily: 1000 запросов в месяц бесплатно. Ключ — API key                           из кабинета tavily.com.",
        },
        tools: &[BuiltinTool {
            name: "web_search",
            uses: &["tavily"],
            script: None,
        }],
        skills: &[BuiltinSkill {
            id: "search",
            title: "Поиск в интернете",
            description: "Ищет в интернете то, чего модель не знает: новости, события, цены,                           результаты матчей. Если Tavily не ответил, спрашивает модель с поиском.",
            examples: &[
                "Кто выиграл вчерашний матч Спартака?",
                "Сколько сейчас стоит биткоин?",
                "Найди в интернете, когда выйдет новый iPhone",
            ],
            tools: &["web_search"],
            ha_domains: &[],
            off_by_default: false,
            settings: &["fallback_provider", "fallback_model"],
            prompt: Some(
                "Поиск: для свежих фактов вызывай web_search и отвечай по найденному коротко,                  одной-двумя фразами, без ссылок и списков.",
            ),
        }],
    },
    BuiltinPlugin {
        id: "device",
        title: "Колонка",
        description: "Таймеры, будильники, напоминания, громкость, звуки для сна и ночной \n                      режим самой колонки.",
        connection: BuiltinConnection {
            id: DEVICE,
            kind: "device",
            title: "Колонка",
            description: "Сама колонка: stationd отправляет директивы в aliced — ставит таймеры, \
                          меняет громкость, включает плеер.",
        },
        tools: &[
            BuiltinTool {
                name: "set_timer",
                uses: &[DEVICE],
                script: script!("device", "set_timer"),
            },
            BuiltinTool {
                name: "set_reminder",
                uses: &[DEVICE],
                script: script!("device", "set_reminder"),
            },
            BuiltinTool {
                name: "list_timers",
                uses: &[DEVICE],
                script: script!("device", "list_timers"),
            },
            BuiltinTool {
                name: "cancel_timer",
                uses: &[DEVICE],
                script: script!("device", "cancel_timer"),
            },
            BuiltinTool {
                name: "set_volume",
                uses: &[DEVICE],
                script: script!("device", "set_volume"),
            },
            BuiltinTool {
                name: "mute_sound",
                uses: &[DEVICE],
                script: script!("device", "mute_sound"),
            },
            BuiltinTool {
                name: "get_volume",
                uses: &[DEVICE],
                script: script!("device", "get_volume"),
            },
            BuiltinTool {
                name: "pause_timer",
                uses: &[DEVICE],
                script: script!("device", "pause_timer"),
            },
            BuiltinTool {
                name: "resume_timer",
                uses: &[DEVICE],
                script: script!("device", "resume_timer"),
            },
            BuiltinTool {
                name: "set_alarm",
                uses: &[DEVICE],
                script: script!("device", "set_alarm"),
            },
            BuiltinTool {
                name: "play_sound",
                uses: &[DEVICE],
                script: script!("device", "play_sound"),
            },
            BuiltinTool {
                name: "stop_sound",
                uses: &[DEVICE],
                script: script!("device", "stop_sound"),
            },
            BuiltinTool {
                name: "whisper_mode",
                uses: &[DEVICE],
                script: script!("device", "whisper_mode"),
            },
        ],
        skills: &[
            BuiltinSkill {
                id: "timers",
                title: "Таймеры",
                description: "Ставит штатный таймер колонки до 24 часов; звенит сам, даже после \
                              перезапуска stationd.",
                examples: &[
                    "Поставь таймер на 5 минут",
                    "Какие у меня таймеры?",
                    "Отмени таймер",
                    "Поставь таймер на паузу",
                ],
                tools: &[
                    "set_timer",
                    "list_timers",
                    "cancel_timer",
                    "pause_timer",
                    "resume_timer",
                ],
                ha_domains: &[],
                off_by_default: false,
                settings: &[],
                prompt: None,
            },
            BuiltinSkill {
                id: "reminders",
                title: "Напоминания",
                description: "В назначенное время колонка говорит «Напоминаю: …».",
                examples: &[
                    "Напомни через 2 минуты проверить чайник",
                    "Напомни завтра в 9 позвонить маме",
                ],
                tools: &["set_reminder", "list_timers", "cancel_timer"],
                ha_domains: &[],
                off_by_default: false,
                settings: &[],
                prompt: None,
            },
            BuiltinSkill {
                id: "volume",
                title: "Громкость",
                description: "Ставит уровень громкости, выключает и включает звук, называет \
                              текущую громкость.",
                examples: &["Громкость 5", "Выключи звук", "Какая громкость?"],
                tools: &["set_volume", "mute_sound", "get_volume"],
                ha_domains: &[],
                off_by_default: false,
                settings: &[],
                prompt: None,
            },
            BuiltinSkill {
                id: "alarms",
                title: "Будильники",
                description: "Ставит штатный будильник колонки: разовый или по дням недели.                               Звенит сам, без сети, и сам плавно прибавляет громкость.",
                examples: &[
                    "Разбуди меня в 7 утра",
                    "Поставь будильник на 6:30 по будням",
                    "Какие у меня будильники?",
                    "Удали будильник на 7",
                ],
                tools: &["set_alarm", "list_timers", "cancel_timer"],
                ha_domains: &[],
                off_by_default: false,
                settings: &[],
                prompt: None,
            },
            BuiltinSkill {
                id: "sounds",
                title: "Звуки для сна",
                description: "Шум дождя, моря, белый, розовый и коричневый шум, которые stationd                               генерирует сам, и свои ссылки; можно выключить через N минут.",
                examples: &[
                    "Включи шум дождя",
                    "Включи белый шум на 30 минут",
                    "Выключи звуки",
                ],
                tools: &["play_sound", "stop_sound", "list_timers", "cancel_timer"],
                ha_domains: &[],
                off_by_default: false,
                settings: &["sounds"],
                prompt: None,
            },
            BuiltinSkill {
                id: "night",
                title: "Ночной режим",
                description: "В заданные часы не даёт громкости подняться выше потолка и говорит                               тише.",
                examples: &[],
                tools: &[],
                ha_domains: &[],
                off_by_default: true,
                settings: &["start", "end", "max_level", "tts_percent"],
                prompt: None,
            },
            BuiltinSkill {
                id: "whisper",
                title: "Шёпот",
                description: "Отвечает шёпотом, пока режим не выключат. Шёпот пользователя                               распознаётся и сам, см. настройку «Голос пользователя».",
                examples: &["Говори шёпотом", "Выключи шёпот"],
                tools: &["whisper_mode"],
                ha_domains: &[],
                off_by_default: false,
                settings: &[],
                prompt: None,
            },
        ],
    },
];

fn builtin(id: &str) -> Option<&'static BuiltinPlugin> {
    BUILTIN.iter().find(|p| p.id == id)
}

/// The package and script of built-in tool `name`, when a script does it.
pub fn builtin_script(name: &str) -> Option<(&'static str, &'static str)> {
    BUILTIN.iter().find_map(|p| {
        let tool = p.tools.iter().find(|t| t.name == name)?;
        Some((p.id, tool.script?))
    })
}

fn builtin_tool(name: &str) -> Option<&'static BuiltinTool> {
    BUILTIN
        .iter()
        .flat_map(|p| p.tools)
        .find(|t| t.name == name)
}

/// What the runtime needs from the plugins: every skill with its effective
/// settings, every tool with its connections, and the configured connections.
#[derive(Debug, Clone, PartialEq)]
pub struct Plan {
    pub skills: Vec<PlannedSkill>,
    /// Tool name to the connections it uses.
    pub tools: BTreeMap<String, Vec<String>>,
    /// Configured connections; the device is always among them.
    pub connections: BTreeSet<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PlannedSkill {
    pub id: String,
    pub enabled: bool,
    pub tools: Vec<String>,
    pub ha_domains: Vec<String>,
    pub prompt: Option<String>,
    pub pinned: BTreeMap<String, Map<String, Value>>,
    pub settings: Settings,
}

type Pins = Map<String, Value>;

/// A tool as offered under some name, with the arguments a skill fixes.
#[derive(Debug, Clone, PartialEq)]
pub struct Offer {
    pub tool: String,
    pub pinned: Map<String, Value>,
}

impl Plan {
    pub fn new(plugins: &BTreeMap<String, Plugin>) -> Self {
        let none = Plugin::default();
        let mut plan = Plan {
            skills: Vec::new(),
            tools: BTreeMap::new(),
            connections: [DEVICE.to_owned()].into(),
        };
        for b in &BUILTIN {
            let config = plugins.get(b.id).unwrap_or(&none);
            plan.connections.extend(config.connections.keys().cloned());
            for t in b.tools {
                let uses = t.uses.iter().map(|c| (*c).to_owned()).collect();
                plan.tools.insert(t.name.to_owned(), uses);
            }
            for s in b.skills {
                let own = config.skills.get(s.id);
                let domains = own.and_then(|o| o.ha_domains.clone());
                plan.skills.push(PlannedSkill {
                    id: s.id.to_owned(),
                    enabled: own.map_or(!s.off_by_default, |o| o.enabled),
                    tools: s.tools.iter().map(|t| (*t).to_owned()).collect(),
                    ha_domains: domains
                        .unwrap_or_else(|| s.ha_domains.iter().map(|d| (*d).to_owned()).collect()),
                    prompt: s.prompt.map(str::to_owned),
                    pinned: BTreeMap::new(),
                    settings: own.map(|o| o.settings.clone()).unwrap_or_default(),
                });
            }
        }
        for p in plugins
            .iter()
            .filter(|(id, _)| builtin(id).is_none())
            .map(|(_, p)| p)
        {
            plan.connections.extend(p.connections.keys().cloned());
            for (name, t) in &p.tools {
                plan.tools.insert(name.clone(), t.uses.clone());
            }
            for (id, s) in &p.skills {
                plan.skills.push(PlannedSkill {
                    id: id.clone(),
                    enabled: s.enabled,
                    tools: s.tools.clone(),
                    ha_domains: s.ha_domains.clone().unwrap_or_default(),
                    prompt: s.prompt.clone(),
                    pinned: s.pinned.clone(),
                    settings: Settings::default(),
                });
            }
        }
        let mcp: BTreeSet<&str> = plugins
            .values()
            .flat_map(|p| &p.connections)
            .filter(|(_, c)| matches!(c, Connection::Mcp(_)))
            .map(|(id, _)| id.as_str())
            .collect();
        let listed: Vec<String> = plan.skills.iter().flat_map(|s| s.tools.clone()).collect();
        for name in listed {
            if let Some((c, _)) = split_mcp(&name).filter(|(c, _)| mcp.contains(c)) {
                let uses = vec![c.to_owned()];
                plan.tools.entry(name).or_insert(uses);
            }
        }
        plan
    }

    /// Tools to offer, by the name the model sees: listed by an enabled
    /// skill, with every connection configured and `up`. A tool that enabled
    /// skills pin differently is offered once per skill as `<tool>__<skill>`.
    pub fn offered(&self, up: impl Fn(&str) -> bool) -> BTreeMap<String, Offer> {
        let usable = |tool: &str| {
            self.tools.get(tool).is_some_and(|uses| {
                uses.iter()
                    .all(|c| self.connections.contains(c) && up(c.as_str()))
            })
        };
        let mut by_tool: BTreeMap<&str, Vec<(&str, Pins)>> = BTreeMap::new();
        for s in self.skills.iter().filter(|s| s.enabled) {
            for t in s.tools.iter().filter(|t| usable(t)) {
                let pinned = s.pinned.get(t).cloned().unwrap_or_default();
                by_tool.entry(t).or_default().push((&s.id, pinned));
            }
        }
        let mut offered = BTreeMap::new();
        for (tool, uses) in by_tool {
            let alike = uses.windows(2).all(|w| w[0].1 == w[1].1);
            for (skill, pinned) in uses {
                let name = if alike {
                    tool.to_owned()
                } else {
                    format!("{tool}__{skill}")
                };
                let offer = Offer {
                    tool: tool.to_owned(),
                    pinned,
                };
                offered.insert(name, offer);
            }
        }
        offered
    }

    /// Domains `ha_call` may reach: those of the enabled skills that list it.
    pub fn ha_domains(&self) -> Vec<String> {
        let domains: BTreeSet<&String> = self
            .skills
            .iter()
            .filter(|s| s.enabled && s.tools.iter().any(|t| t == "ha_call"))
            .flat_map(|s| &s.ha_domains)
            .collect();
        domains.into_iter().cloned().collect()
    }

    /// The settings of skill `id` while it is enabled.
    pub fn enabled_settings(&self, id: &str) -> Option<&Settings> {
        self.skills
            .iter()
            .find(|s| s.id == id && s.enabled)
            .map(|s| &s.settings)
    }

    /// Whether `ha_script` tools may run: some enabled skill, such as the
    /// built-in scenes and scripts, lets voice reach the `script` domain.
    pub fn scripts_allowed(&self) -> bool {
        self.skills
            .iter()
            .any(|s| s.enabled && s.ha_domains.iter().any(|d| d == "script"))
    }

    /// Prompt hints of the enabled skills that have a tool on offer or need
    /// none.
    pub fn prompts(&self, offered: &BTreeMap<String, Offer>) -> Vec<&str> {
        let on_offer = |t: &String| offered.values().any(|o| o.tool == *t);
        self.skills
            .iter()
            .filter(|s| s.enabled)
            .filter(|s| s.tools.is_empty() || s.tools.iter().any(on_offer))
            .filter_map(|s| s.prompt.as_deref())
            .collect()
    }
}

pub fn validate(plugins: &BTreeMap<String, Plugin>) -> Result<(), String> {
    let mut skills: BTreeSet<&str> = BUILTIN
        .iter()
        .flat_map(|b| b.skills)
        .map(|s| s.id)
        .collect();
    let mut known = Known::default();
    for (id, p) in plugins {
        let user = builtin(id).is_none();
        for (cid, c) in &p.connections {
            let builtin_id = cid == DEVICE || BUILTIN.iter().any(|b| b.connection.id == cid);
            if known.connections.insert(cid, c).is_some() || (user && builtin_id) {
                return Err(format!("plugins.{id}: connection id {cid} is taken"));
            }
        }
        for (name, t) in p.tools.iter().filter(|_| user) {
            if builtin_tool(name).is_none() && known.tools.insert(name, t).is_some() {
                return Err(format!("plugins.{id}: tool {name} is defined twice"));
            }
        }
    }
    for (id, p) in plugins {
        match builtin(id) {
            Some(b) => validate_builtin(b, p),
            None => validate_user(id, p, &mut skills, &known),
        }
        .map_err(|e| format!("plugins.{id}: {e}"))?;
    }
    Ok(())
}

/// Connections and user tools of every plugin, by id.
#[derive(Default)]
struct Known<'a> {
    connections: BTreeMap<&'a str, &'a Connection>,
    tools: BTreeMap<&'a str, &'a Tool>,
}

fn validate_builtin(b: &BuiltinPlugin, p: &Plugin) -> Result<(), String> {
    if p.title.is_some() || p.description.is_some() || !p.tools.is_empty() {
        return Err("a built-in package sets only connections and skills".into());
    }
    for (id, c) in &p.connections {
        if *id != b.connection.id || c.kind() != b.connection.kind {
            return Err(format!(
                "connection {id} ({}) does not belong here",
                c.kind()
            ));
        }
        validate_connection(c).map_err(|e| format!("connection {id}: {e}"))?;
    }
    for (id, s) in &p.skills {
        let Some(known) = b.skills.iter().find(|k| k.id == id) else {
            return Err(format!("unknown skill {id}"));
        };
        let own = Skill {
            enabled: s.enabled,
            ha_domains: s.ha_domains.clone(),
            settings: s.settings.clone(),
            ..Skill::switched(true)
        };
        if *s != own {
            return Err(format!("skill {id}: a built-in skill sets only enabled"));
        }
        if let Some(name) = s
            .settings
            .names()
            .into_iter()
            .find(|n| !known.settings.contains(&n.as_str()))
        {
            return Err(format!("skill {id}: takes no setting {name}"));
        }
        check_settings(&s.settings).map_err(|e| format!("skill {id}: {e}"))?;
        if s.ha_domains.is_some() && known.ha_domains.is_empty() {
            return Err(format!("skill {id}: takes no ha_domains"));
        }
        check_ha_domains(s).map_err(|e| format!("skill {id}: {e}"))?;
    }
    Ok(())
}

fn validate_user<'a>(
    id: &str,
    p: &'a Plugin,
    skills: &mut BTreeSet<&'a str>,
    known: &Known,
) -> Result<(), String> {
    if !is_id(id) {
        return Err("id must be lowercase latin letters, digits and _".into());
    }
    if p.title.as_deref().is_none_or(|t| t.trim().is_empty()) {
        return Err("title is required".into());
    }
    for (cid, c) in &p.connections {
        match c {
            Connection::Http(_) | Connection::Mcp(_) if !is_id(cid) => {
                Err("id must be lowercase latin letters, digits and _".into())
            }
            Connection::Mcp(_) if cid.contains("__") => {
                Err("an mcp connection id may not contain __".into())
            }
            Connection::Http(_) | Connection::Mcp(_) => validate_connection(c),
            _ => Err(format!("type {} belongs to a built-in package", c.kind())),
        }
        .map_err(|e| format!("connection {cid}: {e}"))?;
    }
    for (name, t) in &p.tools {
        if builtin_tool(name).is_some() {
            return Err(format!("tool {name} would shadow a built-in tool"));
        }
        match &t.implementation {
            Implementation::Builtin => {
                Err("builtin implementations belong to built-in packages".into())
            }
            _ if !is_id(name) || name.contains("__") => {
                Err("name must be lowercase latin letters, digits and single _".into())
            }
            Implementation::Http(h) => validate_http_tool(t, h, known),
            Implementation::HaScript(s) => validate_script_tool(t, s),
            Implementation::Rhai(r) => validate_rhai_tool(t, r, known),
            Implementation::Mcp(_) => Err(
                "mcp tools come from their connection; list them in a skill as <connection>__<tool>"
                    .into(),
            ),
        }
        .map_err(|e| format!("tool {name}: {e}"))?;
    }
    for (sid, s) in &p.skills {
        if !is_id(sid) || !skills.insert(sid) {
            return Err(format!("skill id {sid} is taken or malformed"));
        }
        validate_user_skill(s, known).map_err(|e| format!("skill {sid}: {e}"))?;
    }
    Ok(())
}

fn validate_user_skill(s: &Skill, known: &Known) -> Result<(), String> {
    if s.title.as_deref().is_none_or(|t| t.trim().is_empty()) {
        return Err("title is required".into());
    }
    if !s.settings.is_empty() {
        return Err("settings belong to built-in skills".into());
    }
    if let Some(t) = s.pinned.keys().find(|t| !s.tools.contains(t)) {
        return Err(format!("pins tool {t} it does not list"));
    }
    let mcp = |t: &str| {
        split_mcp(t)
            .is_some_and(|(c, _)| matches!(known.connections.get(c), Some(Connection::Mcp(_))))
    };
    if let Some(t) = s
        .tools
        .iter()
        .find(|t| builtin_tool(t).is_none() && !known.tools.contains_key(t.as_str()) && !mcp(t))
    {
        return Err(format!("unknown tool {t}"));
    }
    for (tool, params) in &s.pinned {
        let Some(t) = known.tools.get(tool.as_str()) else {
            continue;
        };
        let props = &t.parameters["properties"];
        if let Some(param) = params.keys().find(|p| props.get(p.as_str()).is_none()) {
            return Err(format!("pins {tool}.{param}, which the tool does not take"));
        }
    }
    if s.tools.iter().any(|t| t == "ha_call") && s.ha_domains.as_ref().is_none_or(Vec::is_empty) {
        return Err("ha_call needs ha_domains".into());
    }
    check_ha_domains(s)
}

fn validate_http_tool(t: &Tool, h: &HttpTool, known: &Known) -> Result<(), String> {
    if t.description.trim().is_empty() {
        return Err("description is required".into());
    }
    match t.uses.as_slice() {
        [c] if matches!(known.connections.get(c.as_str()), Some(Connection::Http(_))) => {}
        _ => return Err("uses must name exactly one http connection".into()),
    }
    if !HTTP_METHODS.contains(&h.method.as_str()) {
        return Err(format!("method must be one of {}", HTTP_METHODS.join(", ")));
    }
    if h.body.is_some() && h.method == "GET" {
        return Err("a GET request has no body".into());
    }
    let Some(props) = t.parameters["properties"].as_object() else {
        return Err("parameters must be an object schema with properties".into());
    };
    if !(h.url.starts_with('/') || is_web(&h.url)) {
        return Err("url must start with / or http(s)://".into());
    }
    if let Some(name) = h
        .headers
        .keys()
        .find(|n| reqwest::header::HeaderName::from_bytes(n.as_bytes()).is_err())
    {
        return Err(format!("bad header name {name}"));
    }
    if h.result
        .as_deref()
        .is_some_and(|p| !p.is_empty() && !p.starts_with('/'))
    {
        return Err("result must be a JSON pointer such as /rates/USD".into());
    }
    if h.timeout_ms
        .is_some_and(|ms| ms == 0 || ms > HTTP_MAX_TIMEOUT_MS)
    {
        return Err(format!("timeout_ms must be 1..={HTTP_MAX_TIMEOUT_MS}"));
    }
    if h.max_bytes.is_some_and(|n| n == 0 || n > HTTP_MAX_BYTES) {
        return Err(format!("max_bytes must be 1..={HTTP_MAX_BYTES}"));
    }
    let mut names = Vec::new();
    let texts = [&h.url]
        .into_iter()
        .chain(h.query.values())
        .chain(h.headers.values())
        .chain(h.result.as_ref());
    for text in texts {
        collect_placeholders(text, &mut names);
    }
    if let Some(body) = &h.body {
        body_placeholders(body, &mut names);
    }
    match names.iter().find(|n| !props.contains_key(n.as_str())) {
        Some(n) => Err(format!("placeholder {{{n}}} is not a parameter")),
        None => Ok(()),
    }
}

fn validate_script_tool(t: &Tool, s: &HaScriptTool) -> Result<(), String> {
    if t.description.trim().is_empty() {
        return Err("description is required".into());
    }
    if t.uses != [HA] {
        return Err(format!("uses must be [{HA}]"));
    }
    if !is_id(&s.script) {
        return Err("script must be a script object id, such as morning".into());
    }
    if !t.parameters["properties"].is_object() {
        return Err("parameters must be an object schema with properties".into());
    }
    Ok(())
}

fn validate_rhai_tool(t: &Tool, r: &RhaiTool, known: &Known) -> Result<(), String> {
    if t.description.trim().is_empty() {
        return Err("description is required".into());
    }
    if !t.parameters["properties"].is_object() {
        return Err("parameters must be an object schema with properties".into());
    }
    for (i, c) in t.uses.iter().enumerate() {
        let reachable = c == HA
            || c == DEVICE
            || matches!(
                known.connections.get(c.as_str()),
                Some(
                    Connection::Http(_)
                        | Connection::OpenMeteo(_)
                        | Connection::Rss(_)
                        | Connection::Radio(_)
                )
            );
        if !reachable {
            return Err(format!(
                "uses may name http, open_meteo, rss and radio connections, {HA} and {DEVICE}, \
                 not {c}"
            ));
        }
        if t.uses[..i].contains(c) {
            return Err(format!("uses names {c} twice"));
        }
    }
    if r.timeout_ms
        .is_some_and(|ms| ms == 0 || ms > HTTP_MAX_TIMEOUT_MS)
    {
        return Err(format!("timeout_ms must be 1..={HTTP_MAX_TIMEOUT_MS}"));
    }
    crate::skills::rhai_tool::check(&r.script)
}

fn collect_placeholders(text: &str, names: &mut Vec<String>) {
    let _ = fill(text, |name| {
        names.push(name.to_owned());
        Ok::<_, ()>(String::new())
    });
}

fn body_placeholders(value: &Value, names: &mut Vec<String>) {
    match value {
        Value::String(text) => collect_placeholders(text, names),
        Value::Array(items) => items.iter().for_each(|v| body_placeholders(v, names)),
        Value::Object(map) => map.values().for_each(|v| body_placeholders(v, names)),
        _ => {}
    }
}

/// `text` with every `{name}` replaced by what `each` returns for it; a
/// name is latin letters, digits and `_`, and other braces stay as they are.
pub fn fill<E>(text: &str, mut each: impl FnMut(&str) -> Result<String, E>) -> Result<String, E> {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(open) = rest.find('{') {
        out.push_str(&rest[..open]);
        let after = &rest[open + 1..];
        match after.find('}') {
            Some(close) if is_param(&after[..close]) => {
                out.push_str(&each(&after[..close])?);
                rest = &after[close + 1..];
            }
            _ => {
                out.push('{');
                rest = after;
            }
        }
    }
    out.push_str(rest);
    Ok(out)
}

/// The parameter a template string consists of entirely, as in `"{amount}"`.
pub fn whole_placeholder(text: &str) -> Option<&str> {
    text.strip_prefix('{')
        .and_then(|t| t.strip_suffix('}'))
        .filter(|name| is_param(name))
}

fn is_param(name: &str) -> bool {
    !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

fn is_web(url: &str) -> bool {
    url.starts_with("https://") || url.starts_with("http://")
}

fn check_settings(s: &Settings) -> Result<(), String> {
    if let Some(e) = &s.todo_entity {
        let ok = e
            .strip_prefix("todo.")
            .is_some_and(|rest| !rest.is_empty() && is_id(rest));
        if !ok {
            return Err(format!("todo_entity must be todo.<id>, not {e}"));
        }
    }
    if let Some((name, url)) = s
        .sounds
        .iter()
        .find(|(n, u)| n.trim().is_empty() || !is_web(u))
    {
        return Err(format!("sound {name:?}: url must be http(s), not {url:?}"));
    }
    for time in [&s.start, &s.end].into_iter().flatten() {
        if time.parse::<jiff::civil::Time>().is_err() {
            return Err(format!("{time:?} is not HH:MM"));
        }
    }
    if s.max_level.is_some_and(|l| l > 10) {
        return Err("max_level must be 0..=10".into());
    }
    if s.tts_percent.is_some_and(|p| !(10..=100).contains(&p)) {
        return Err("tts_percent must be 10..=100".into());
    }
    Ok(())
}

fn check_ha_domains(s: &Skill) -> Result<(), String> {
    match s
        .ha_domains
        .iter()
        .flatten()
        .find(|d| FORBIDDEN_HA_DOMAINS.contains(&d.as_str()))
    {
        Some(d) => Err(format!("domain {d} must not be callable")),
        None => Ok(()),
    }
}

fn validate_connection(c: &Connection) -> Result<(), String> {
    let web = is_web;
    match c {
        Connection::Http(h) => validate_http_connection(h),
        Connection::Mcp(h) if h.health_path.is_some() => {
            Err("health_path does not apply: an mcp server is checked by listing its tools".into())
        }
        Connection::Mcp(h) => validate_http_connection(h),
        Connection::HomeAssistant(ha) if !web(&ha.base_url) => {
            Err("base_url must be http(s)".into())
        }
        Connection::OpenMeteo(w)
            if !((-90.0..=90.0).contains(&w.latitude)
                && (-180.0..=180.0).contains(&w.longitude)) =>
        {
            Err(format!("bad coordinates for {}", w.name))
        }
        Connection::Rss(rss) => match rss.feeds.iter().find(|f| !web(f)) {
            _ if rss.feeds.is_empty() => Err("at least one feed is required".into()),
            Some(f) => Err(format!("feed {f} must be http(s)")),
            None => Ok(()),
        },
        Connection::Radio(radio) => {
            if radio.stations.is_empty() {
                return Err("at least one station is required".into());
            }
            if let Some((name, _)) = radio.stations.iter().find(|(_, u)| !web(u)) {
                return Err(format!("station {name} must be http(s)"));
            }
            match &radio.default {
                Some(d) if !radio.stations.contains_key(d) => {
                    Err(format!("default {d} is not a station"))
                }
                _ => Ok(()),
            }
        }
        _ => Ok(()),
    }
}

fn validate_http_connection(h: &HttpConnection) -> Result<(), String> {
    let base = reqwest::Url::parse(&h.base_url).map_err(|e| format!("base_url: {e}"))?;
    if !is_web(&h.base_url) || base.host_str().is_none() {
        return Err("base_url must be an http(s) URL with a host".into());
    }
    let host = |s: &&String| {
        !s.is_empty()
            && s.chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '.' || c == '-')
    };
    if let Some(bad) = h.allowed_hosts.iter().find(|s| !host(s)) {
        return Err(format!(
            "allowed host {bad:?} must be a lowercase host name"
        ));
    }
    if h.health_path
        .as_deref()
        .is_some_and(|p| !p.starts_with('/'))
    {
        return Err("health_path must start with /".into());
    }
    if let Some(auth) = &h.auth {
        if reqwest::header::HeaderName::from_bytes(auth.header.as_bytes()).is_err() {
            return Err(format!("bad auth header name {}", auth.header));
        }
        let word = |s: &String| !s.is_empty() && s.chars().all(|c| c.is_ascii_graphic());
        if auth.scheme.as_ref().is_some_and(|s| !word(s)) {
            return Err("auth scheme must be one word".into());
        }
    }
    Ok(())
}

/// The connection id and the server's tool name in `<connection>__<tool>`,
/// the name an mcp tool is listed under in skills and offered to the model.
pub fn split_mcp(name: &str) -> Option<(&str, &str)> {
    name.split_once("__").filter(|(c, t)| {
        is_id(c)
            && !t.is_empty()
            && t.chars()
                .all(|ch| ch.is_ascii_alphanumeric() || ch == '_' || ch == '-')
    })
}

/// Where the secret of connection `id` is kept, under the config's directory.
pub fn connection_key_file(config_dir: &std::path::Path, id: &str) -> std::path::PathBuf {
    config_dir.join("keys").join(format!("connection-{id}"))
}

fn is_id(id: &str) -> bool {
    !id.is_empty()
        && id
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
}

/// A plugin manifest as exported: the plugin's fields plus its `id`.
pub fn parse_manifest(mut manifest: Value) -> Result<(String, Plugin), String> {
    let id = match manifest.as_object_mut().and_then(|m| m.remove("id")) {
        Some(Value::String(id)) => id,
        _ => return Err("manifest: id is required".into()),
    };
    if builtin(&id).is_some() {
        return Err(format!("manifest: {id} is a built-in package"));
    }
    let plugin = serde_json::from_value(manifest).map_err(|e| format!("manifest: {e}"))?;
    Ok((id, plugin))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn plugins(value: Value) -> BTreeMap<String, Plugin> {
        serde_json::from_value(value).unwrap()
    }

    fn ha() -> Value {
        json!({"type": "home_assistant", "base_url": "http://ha", "token_file": "t"})
    }

    fn names(set: &BTreeMap<String, Offer>) -> Vec<&str> {
        set.keys().map(String::as_str).collect()
    }

    #[test]
    fn mcp_tools_are_listed_by_name_and_use_their_connection() {
        let p = plugins(json!({"srv": {"title": "s",
            "connections": {"ha_mcp": {"type": "mcp", "base_url": "http://ha:8123/api/mcp",
                "allow_private": true, "auth": {"scheme": "Bearer"}}},
            "skills": {"home": {"title": "Дом", "tools": ["ha_mcp__HassTurnOn", "ha_mcp__get-state"],
                "pinned": {"ha_mcp__HassTurnOn": {"domain": "light"}}}}}}));
        validate(&p).unwrap();
        let plan = Plan::new(&p);
        assert_eq!(plan.tools["ha_mcp__HassTurnOn"], ["ha_mcp"]);
        let offered = plan.offered(|_| true);
        assert_eq!(offered["ha_mcp__HassTurnOn"].pinned["domain"], "light");
        assert!(
            !plan
                .offered(|c| c != "ha_mcp")
                .contains_key("ha_mcp__get-state")
        );
        assert_eq!(
            split_mcp("ha_mcp__get-state"),
            Some(("ha_mcp", "get-state"))
        );
        assert_eq!(split_mcp("ha_mcp__a.b"), None);
    }

    #[test]
    fn without_plugins_only_device_tools_are_offered() {
        let plan = Plan::new(&BTreeMap::new());
        assert_eq!(
            names(&plan.offered(|_| true)),
            [
                "cancel_timer",
                "get_volume",
                "list_timers",
                "mute_sound",
                "pause_timer",
                "play_sound",
                "resume_timer",
                "set_alarm",
                "set_reminder",
                "set_timer",
                "set_volume",
                "stop_sound",
                "whisper_mode"
            ]
        );
        assert!(plan.offered(|c| c != DEVICE).is_empty());
    }

    #[test]
    fn offered_tools_follow_skills_and_connection_health() {
        let p = plugins(json!({
            "home_assistant": {"connections": {"home_assistant": ha()},
                               "skills": {"scene": {"enabled": false}}},
            "weather": {"connections": {"open_meteo":
                {"type": "open_meteo", "name": "x", "latitude": 1.0, "longitude": 2.0}}},
            "device": {"skills": {"timers": {"enabled": false}, "volume": {"enabled": false},
                                  "alarms": {"enabled": false}, "sounds": {"enabled": false}}}
        }));
        validate(&p).unwrap();
        let plan = Plan::new(&p);
        let all = plan.offered(|_| true);
        assert_eq!(
            names(&all),
            [
                "cancel_timer",
                "find_phone",
                "get_weather",
                "ha_call",
                "ha_find",
                "ha_state",
                "list_timers",
                "set_reminder",
                "todo_add",
                "todo_list",
                "todo_remove",
                "whisper_mode"
            ]
        );
        let ha_down = plan.offered(|c| c != "home_assistant");
        assert!(!ha_down.contains_key("ha_call") && ha_down.contains_key("get_weather"));
        assert_eq!(
            plan.ha_domains(),
            ["climate", "cover", "fan", "light", "media_player", "switch"]
        );
    }

    #[test]
    fn built_in_settings_are_checked_and_night_mode_starts_off() {
        let plan = Plan::new(&BTreeMap::new());
        assert!(plan.enabled_settings("night").is_none());
        assert!(plan.enabled_settings("lists").is_some());
        let p = plugins(json!({"device": {"skills": {"night": {"enabled": true,
            "settings": {"start": "22:30", "max_level": 4}}}}}));
        validate(&p).unwrap();
        let night = Plan::new(&p).enabled_settings("night").cloned().unwrap();
        assert_eq!(
            (night.start.as_deref(), night.max_level),
            (Some("22:30"), Some(4))
        );
        for (bad, error) in [
            (
                json!({"device": {"skills": {"night": {"settings": {"max_level": 11}}}}}),
                "max_level",
            ),
            (
                json!({"device": {"skills": {"night": {"settings": {"start": "25:00"}}}}}),
                "HH:MM",
            ),
            (
                json!({"device": {"skills": {"timers": {"settings": {"start": "22:00"}}}}}),
                "takes no setting start",
            ),
            (
                json!({"home_assistant": {"skills": {"lists": {"settings": {"todo_entity": "light.x"}}}}}),
                "todo.",
            ),
            (
                json!({"device": {"skills": {"sounds": {"settings": {"sounds": {"Лес": "file:///x"}}}}}}),
                "http",
            ),
        ] {
            let err = validate(&plugins(bad)).unwrap_err();
            assert!(err.contains(error), "{err}");
        }
    }

    #[test]
    fn a_tool_shared_by_skills_stays_while_one_is_on() {
        let p = plugins(json!({"device": {"skills": {"timers": {"enabled": false}}}}));
        let offered = Plan::new(&p).offered(|_| true);
        assert!(offered.contains_key("list_timers") && !offered.contains_key("set_timer"));
    }

    #[test]
    fn unconfigured_connections_offer_nothing() {
        let p = plugins(json!({"home_assistant": {"skills": {"light": {"enabled": true}}}}));
        validate(&p).unwrap();
        assert!(!Plan::new(&p).offered(|_| true).contains_key("ha_call"));
    }

    #[test]
    fn user_skills_group_existing_tools() {
        let p = plugins(json!({
            "home_assistant": {"connections": {"home_assistant": ha()},
                "skills": {"light": {"enabled": false}, "switch": {"enabled": false},
                           "scene": {"enabled": false}, "devices": {"enabled": false}}},
            "climate": {"title": "Климат", "skills": {"climate": {
                "title": "Климат", "tools": ["ha_find", "ha_call"],
                "ha_domains": ["climate"], "prompt": "Комфорт — 22 градуса."}}}
        }));
        validate(&p).unwrap();
        let plan = Plan::new(&p);
        let offered = plan.offered(|_| true);
        assert!(offered.contains_key("ha_call") && !offered.contains_key("ha_state"));
        assert_eq!(plan.ha_domains(), ["climate"]);
        assert_eq!(plan.prompts(&offered), ["Комфорт — 22 градуса."]);
    }

    fn invalid(value: Value) -> String {
        match serde_json::from_value::<BTreeMap<String, Plugin>>(value) {
            Ok(p) => validate(&p).unwrap_err(),
            Err(e) => e.to_string(),
        }
    }

    #[test]
    fn rejects_bad_plugins_with_clear_errors() {
        let cases = [
            (
                json!({"weather": {"title": "x"}}),
                "built-in package sets only",
            ),
            (
                json!({"weather": {"connections": {"open_meteo": ha()}}}),
                "does not belong",
            ),
            (
                json!({"home_assistant": {"skills": {"lamp": {}}}}),
                "unknown skill lamp",
            ),
            (
                json!({"home_assistant": {"skills": {"light": {"title": "Лампы"}}}}),
                "sets only enabled",
            ),
            (
                json!({"weather": {"skills": {"weather": {"ha_domains": ["light"]}}}}),
                "takes no ha_domains",
            ),
            (
                json!({"home_assistant": {"skills": {"devices": {"ha_domains": ["hassio"]}}}}),
                "hassio",
            ),
            (json!({"x": {"skills": {}}}), "title is required"),
            (json!({"Bad Id": {"title": "x"}}), "lowercase"),
            (
                json!({"x": {"title": "x", "connections": {"api": {"type": "mcp", "url": "u"}}}}),
                "unknown field `url`",
            ),
            (
                json!({"x": {"title": "x", "connections": {"api": {"type": "mcp",
                    "base_url": "https://m.example/mcp", "health_path": "/h"}}}}),
                "health_path does not apply",
            ),
            (
                json!({"x": {"title": "x", "connections": {"a__b": {"type": "mcp",
                    "base_url": "https://m.example/mcp"}}}}),
                "may not contain __",
            ),
            (
                json!({"x": {"title": "x", "tools": {"fetch": {"description": "d",
                    "implementation": {"kind": "mcp"}}}}}),
                "come from their connection",
            ),
            (
                json!({"x": {"title": "x",
                    "connections": {"api": {"type": "http", "base_url": "https://a.example"}},
                    "skills": {"s": {"title": "t", "tools": ["api__x"]}}}}),
                "unknown tool api__x",
            ),
            (
                json!({"x": {"title": "x", "connections": {"ha2": ha()}}}),
                "belongs to a built-in package",
            ),
            (
                json!({"x": {"title": "x", "connections": {"api": {"type": "ftp"}}}}),
                "unknown variant `ftp`",
            ),
            (
                json!({"x": {"title": "x", "tools": {"get_news": {"description": "d",
                    "implementation": {"kind": "http", "url": "/x"}}}}}),
                "shadow a built-in tool",
            ),
            (
                json!({"x": {"title": "x", "tools": {"fetch": {"description": "d",
                    "implementation": {"kind": "rhai", "script": "let x = ;"}}}}}),
                "line 1",
            ),
            (
                json!({"x": {"title": "x", "tools": {"fetch": {"description": "d",
                    "implementation": {"kind": "rhai", "script": "eval(\"1\")"}}}}}),
                "eval",
            ),
            (
                json!({"x": {"title": "x", "tools": {"fetch": {"description": "d",
                    "uses": ["rss"], "implementation": {"kind": "rhai", "script": "1"}}}}}),
                "not rss",
            ),
            (
                json!({"x": {"title": "x", "tools": {"fetch": {"description": "d",
                    "uses": ["device", "device"], "implementation": {"kind": "rhai", "script": "1"}}}}}),
                "twice",
            ),
            (
                json!({"x": {"title": "x", "tools": {"fetch": {"description": "d",
                    "implementation": {"kind": "builtin"}}}}}),
                "belong to built-in packages",
            ),
            (
                json!({"x": {"title": "x", "tools": {"fetch": {"description": "d",
                    "implementation": {"kind": "shell"}}}}}),
                "unknown variant `shell`",
            ),
            (
                json!({"x": {"title": "x", "skills": {"light": {"title": "t", "tools": ["get_news"]}}}}),
                "skill id light is taken",
            ),
            (
                json!({"x": {"title": "x", "skills": {"s": {"title": "t", "tools": ["nope"]}}}}),
                "unknown tool nope",
            ),
            (
                json!({"x": {"title": "x", "skills": {"s": {"title": "t", "tools": ["ha_call"]}}}}),
                "ha_call needs ha_domains",
            ),
            (
                json!({"x": {"title": "x", "skills": {"s": {"tools": ["get_news"]}}}}),
                "title is required",
            ),
            (
                json!({"x": {"title": "x", "skills": {"s": {"title": "t", "tools": ["get_news"],
                    "pinned": {"get_weather": {"city": "Москва"}}}}}}),
                "pins tool get_weather it does not list",
            ),
        ];
        for (value, expected) in cases {
            let err = invalid(value.clone());
            assert!(err.contains(expected), "{value}: {err}");
        }
    }

    fn rates() -> Value {
        json!({"type": "http", "base_url": "https://api.example/v1"})
    }

    fn convert(implementation: Value) -> Value {
        json!({"description": "Курс валют", "uses": ["rates"],
            "parameters": {"type": "object", "properties": {
                "base": {"type": "string"}, "to": {"type": "string"}},
                "required": ["base", "to"]},
            "implementation": implementation})
    }

    fn with_tool(tool: Value) -> Value {
        json!({"fx": {"title": "Валюты", "connections": {"rates": rates()},
            "tools": {"convert": tool}}})
    }

    #[test]
    fn http_tools_are_validated() {
        let good = with_tool(convert(json!({"kind": "http", "url": "/latest/{base}",
            "query": {"symbols": "{to}"}, "result": "/rates"})));
        validate(&plugins(good)).unwrap();
        let cases = [
            (
                convert(json!({"kind": "http", "url": "/x/{amount}"})),
                "placeholder {amount} is not a parameter",
            ),
            (
                convert(
                    json!({"kind": "http", "url": "/x", "body": {"a": "{nope}"}, "method": "POST"}),
                ),
                "placeholder {nope}",
            ),
            (
                convert(json!({"kind": "http", "url": "/x", "body": {"a": 1}})),
                "GET request has no body",
            ),
            (
                convert(json!({"kind": "http", "url": "/x", "method": "TRACE"})),
                "method must be one of",
            ),
            (
                convert(json!({"kind": "http", "url": "x"})),
                "url must start with",
            ),
            (
                convert(json!({"kind": "http", "url": "/x", "result": "rates"})),
                "JSON pointer",
            ),
            (
                convert(json!({"kind": "http", "url": "/x", "timeout_ms": 999_999})),
                "timeout_ms",
            ),
            (
                convert(json!({"kind": "http", "url": "/x", "max_bytes": 0})),
                "max_bytes",
            ),
            (
                convert(json!({"kind": "http", "url": "/x", "headers": {"bad name": "1"}})),
                "bad header name",
            ),
            (
                json!({"description": "d", "uses": ["open_meteo"],
                    "implementation": {"kind": "http", "url": "/x"}}),
                "exactly one http connection",
            ),
        ];
        for (tool, expected) in cases {
            let err = invalid(with_tool(tool.clone()));
            assert!(err.contains(expected), "{tool}: {err}");
        }
    }

    #[test]
    fn http_names_are_unique_and_connections_checked() {
        let tool = convert(json!({"kind": "http", "url": "/x"}));
        let cases = [
            (
                json!({"a": {"title": "a", "connections": {"rates": rates()}},
                       "b": {"title": "b", "connections": {"rates": rates()}}}),
                "connection id rates is taken",
            ),
            (
                json!({"a": {"title": "a", "connections": {"rss": rates()}}}),
                "connection id rss is taken",
            ),
            (
                json!({"a": {"title": "a", "connections": {"rates": rates()},
                             "tools": {"convert": tool.clone()}},
                       "b": {"title": "b", "tools": {"convert": tool.clone()}}}),
                "tool convert is defined twice",
            ),
            (
                json!({"a": {"title": "a", "connections": {"rates": rates()},
                             "tools": {"get__rates": tool.clone()}}}),
                "single _",
            ),
            (
                json!({"a": {"title": "a", "connections": {"rates":
                    {"type": "http", "base_url": "ftp://x"}}}}),
                "http(s) URL",
            ),
            (
                json!({"a": {"title": "a", "connections": {"rates":
                    {"type": "http", "base_url": "https://x", "allowed_hosts": ["X.com/a"]}}}}),
                "lowercase host name",
            ),
            (
                json!({"a": {"title": "a", "connections": {"rates":
                    {"type": "http", "base_url": "https://x", "auth": {"scheme": "Bear er"}}}}}),
                "one word",
            ),
            (
                json!({"a": {"title": "a", "connections": {"rates":
                    {"type": "http", "base_url": "https://x", "health_path": "ping"}}}}),
                "health_path",
            ),
            (
                json!({"a": {"title": "a", "connections": {"rates": rates()},
                    "tools": {"convert": tool.clone()},
                    "skills": {"s": {"title": "s", "tools": ["convert"],
                                     "pinned": {"convert": {"amount": 1}}}}}}),
                "pins convert.amount",
            ),
        ];
        for (value, expected) in cases {
            let err = invalid(value.clone());
            assert!(err.contains(expected), "{value}: {err}");
        }
    }

    #[test]
    fn differently_pinned_tools_are_offered_once_per_skill() {
        let tool = convert(json!({"kind": "http", "url": "/x"}));
        let skill = |pinned: Value| json!({"title": "t", "tools": ["convert"], "pinned": pinned});
        let p = plugins(
            json!({"fx": {"title": "fx", "connections": {"rates": rates()},
            "tools": {"convert": tool},
            "skills": {"usd": skill(json!({"convert": {"to": "USD"}})),
                       "eur": skill(json!({"convert": {"to": "EUR"}})),
                       "off": {"enabled": false, "title": "t", "tools": ["convert"]}}}}),
        );
        validate(&p).unwrap();
        let plan = Plan::new(&p);
        let offered = plan.offered(|_| true);
        let fx: Vec<_> = offered
            .keys()
            .filter(|k| k.starts_with("convert"))
            .collect();
        assert_eq!(fx, ["convert__eur", "convert__usd"]);
        assert_eq!(offered["convert__usd"].tool, "convert");
        assert_eq!(offered["convert__usd"].pinned["to"], "USD");
        assert!(
            plan.offered(|c| c != "rates")
                .keys()
                .all(|k| !k.starts_with("convert"))
        );

        let same = plugins(
            json!({"fx": {"title": "fx", "connections": {"rates": rates()},
            "tools": {"convert": convert(json!({"kind": "http", "url": "/x"}))},
            "skills": {"a": skill(json!({"convert": {"to": "USD"}})),
                       "b": skill(json!({"convert": {"to": "USD"}}))}}}),
        );
        let offered = Plan::new(&same).offered(|_| true);
        assert!(offered.contains_key("convert") && !offered.contains_key("convert__a"));
    }

    #[test]
    fn instruction_only_skills_hint_only_while_enabled() {
        let p = plugins(json!({"x": {"title": "x", "skills": {
            "on": {"title": "a", "prompt": "Включён."},
            "off": {"title": "b", "prompt": "Выключен.", "enabled": false}}}}));
        validate(&p).unwrap();
        assert_eq!(Plan::new(&p).prompts(&BTreeMap::new()), ["Включён."]);
    }

    #[test]
    fn connections_are_checked() {
        let cases = [
            (
                json!({"type": "home_assistant", "base_url": "ftp://x", "token_file": "t"}),
                "http(s)",
            ),
            (
                json!({"type": "open_meteo", "name": "x", "latitude": 91.0, "longitude": 0.0}),
                "coordinates",
            ),
            (json!({"type": "rss", "feeds": []}), "at least one feed"),
            (
                json!({"type": "rss", "feeds": ["file:///etc/passwd"]}),
                "must be http(s)",
            ),
            (
                json!({"type": "radio", "stations": {}}),
                "at least one station",
            ),
            (
                json!({"type": "radio", "stations": {"a": "rtsp://cam"}}),
                "must be http(s)",
            ),
            (
                json!({"type": "radio", "default": "Европа Плюс"}),
                "not a station",
            ),
        ];
        for (value, expected) in cases {
            let c: Connection = serde_json::from_value(value.clone()).unwrap();
            let err = validate_connection(&c).unwrap_err();
            assert!(err.contains(expected), "{value}: {err}");
        }
        let rss: Connection = serde_json::from_value(json!({"type": "rss"})).unwrap();
        assert!(matches!(&rss, Connection::Rss(r) if r.feeds.len() >= 2));
        let radio: Connection = serde_json::from_value(json!({"type": "radio"})).unwrap();
        assert!(
            matches!(&radio, Connection::Radio(r) if r.stations.values().all(|u| u.contains(".m3u8")))
        );
        assert!(serde_json::from_value::<Connection>(json!({"type": "rss", "x": 1})).is_err());
    }

    #[test]
    fn instruction_only_skills_and_pins_are_kept() {
        let p = plugins(json!({"x": {"title": "x", "skills": {
            "polite": {"title": "Вежливость", "prompt": "Говори «пожалуйста»."},
            "home": {"title": "Дом", "tools": ["get_weather"],
                     "pinned": {"get_weather": {"city": "Москва"}}}}}}));
        validate(&p).unwrap();
        let back: BTreeMap<String, Plugin> =
            serde_json::from_value(serde_json::to_value(&p).unwrap()).unwrap();
        assert_eq!(back, p);
        assert_eq!(
            p["x"].skills["home"].pinned["get_weather"]["city"],
            "Москва"
        );
        let plan = Plan::new(&p);
        assert_eq!(plan.prompts(&BTreeMap::new()), ["Говори «пожалуйста»."]);
    }

    #[test]
    fn manifests_need_an_id_that_is_not_built_in() {
        let (id, plugin) = parse_manifest(json!({"id": "climate", "title": "Климат"})).unwrap();
        assert_eq!(
            (id.as_str(), plugin.title.as_deref()),
            ("climate", Some("Климат"))
        );
        assert!(
            parse_manifest(json!({"title": "x"}))
                .unwrap_err()
                .contains("id is required")
        );
        assert!(
            parse_manifest(json!({"id": "weather"}))
                .unwrap_err()
                .contains("built-in")
        );
        assert!(
            parse_manifest(json!({"id": "x", "bogus": 1}))
                .unwrap_err()
                .contains("bogus")
        );
    }

    fn script_tool(implementation: Value) -> Value {
        json!({"scripts": {"title": "Скрипты", "tools": {"morning": {
            "description": "Утро", "uses": ["home_assistant"],
            "implementation": implementation}}}})
    }

    #[test]
    fn ha_script_tools_are_validated() {
        validate(&plugins(script_tool(
            json!({"kind": "ha_script", "script": "morning"}),
        )))
        .unwrap();
        let cases = [
            (
                json!({"kind": "ha_script", "script": "light.hall"}),
                "script must be a script object id",
            ),
            (json!({"kind": "ha_script", "script": ""}), "script must be"),
            (json!({"kind": "ha_script"}), "missing field `script`"),
        ];
        for (implementation, expected) in cases {
            let err = invalid(script_tool(implementation.clone()));
            assert!(err.contains(expected), "{implementation}: {err}");
        }
        let mut other = script_tool(json!({"kind": "ha_script", "script": "morning"}));
        other["scripts"]["tools"]["morning"]["uses"] = json!(["rates"]);
        assert!(invalid(other).contains("uses must be [home_assistant]"));
    }

    #[test]
    fn scripts_need_an_enabled_skill_with_the_script_domain() {
        assert!(Plan::new(&BTreeMap::new()).scripts_allowed());
        let off = plugins(json!({"home_assistant": {"skills": {"scene": {"enabled": false}}}}));
        assert!(!Plan::new(&off).scripts_allowed());
        let mut own = off.clone();
        own.extend(plugins(
            json!({"scripts": {"title": "s", "skills": {"scripts": {
            "title": "s", "ha_domains": ["script"]}}}}),
        ));
        validate(&own).unwrap();
        assert!(Plan::new(&own).scripts_allowed());
    }

    #[test]
    fn tool_implementations_roundtrip() {
        let tool: Tool = serde_json::from_value(json!({"description": "d",
            "implementation": {"kind": "http", "url": "https://x/{q}"}, "uses": ["api"]}))
        .unwrap();
        assert!(
            matches!(&tool.implementation, Implementation::Http(s) if s.url == "https://x/{q}")
        );
        let back: Tool = serde_json::from_value(serde_json::to_value(&tool).unwrap()).unwrap();
        assert_eq!(back, tool);
    }
}
