//! Home Assistant over its REST and websocket APIs: the entities voice may see,
//! their states, and service calls with their safety checks.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Result, bail};
use futures_util::{SinkExt, StreamExt};
use serde::Serialize;
use serde_json::{Map, Value, json};
use stationd_helpers::journal::log;
use stationd_helpers::text::cut;
use stationd_helpers::web::Guarded;
use tokio::sync::Mutex;
use tokio::time::Instant;
use tokio_tungstenite::tungstenite::Message;

/// Domains voice must never call, whatever a skill says: they restart,
/// reconfigure or run arbitrary commands.
const FORBIDDEN_HA_DOMAINS: [&str; 10] = [
    "homeassistant",
    "hassio",
    "backup",
    "recorder",
    "logger",
    "system_log",
    "shell_command",
    "python_script",
    "pyscript",
    "rest_command",
];
/// Keys in service data that would retarget the call past `entity_id`.
const TARGET_KEYS: [&str; 5] = ["entity_id", "area_id", "device_id", "floor_id", "label_id"];
/// Entity categories live only in the entity registry, which neither the
/// REST nor the template API exposes; this websocket command does, and needs
/// no admin token.
const REGISTRY_LIST: &str = "config/entity_registry/list_for_display";
/// The entities exposed to Assist, the user's own choice of what voice may
/// reach; it needs an admin token.
const EXPOSED_LIST: &str = "homeassistant/expose_entity/list";
/// Settings and diagnostics of devices, such as Zigbee permit-join switches.
const INTERNAL_CATEGORIES: [&str; 2] = ["config", "diagnostic"];
/// Device settings by id: Zigbee2MQTT leaves its permit-join switch without a
/// category, and these still hold while the registry cannot be read.
const INTERNAL_ID_PARTS: [&str; 5] = [
    "permit_join",
    "do_not_disturb",
    "child_lock",
    "led_indication",
    "led_enable",
];
/// A dead websocket must not eat the whole tool timeout on every call.
const REGISTRY_TIMEOUT: Duration = Duration::from_secs(2);
const ENTITIES_KEPT: Duration = Duration::from_secs(30);
/// The answer is a megabyte or more and changes only with the setup.
const SERVICES_KEPT: Duration = Duration::from_secs(600);
/// A large home has megabytes of states.
const MAX_BYTES: usize = 16 << 20;
const AREAS_TEMPLATE: &str = "{% for s in states %}{{ s.entity_id }}\t\
                              {{ area_name(s.entity_id) or '' }}\n{% endfor %}";

#[derive(Debug, PartialEq, Serialize)]
pub struct Entity {
    pub id: String,
    pub name: String,
    pub state: String,
    pub area: String,
}

pub struct Service<'a> {
    pub domain: &'a str,
    pub name: &'a str,
    /// `None` for a service that acts on no entity.
    pub targets: Option<Vec<String>>,
    pub data: Map<String, Value>,
    /// Waits for the service to end and gives what it returns.
    pub answer: bool,
}

type Kept<T> = Mutex<Option<(Instant, T)>>;

pub struct Home {
    api: Guarded,
    token: String,
    socket: String,
    /// Domains any skill may act on: what the exposure to Assist is about.
    controllable: Vec<String>,
    entities: Kept<Arc<Vec<Entity>>>,
    /// Kept apart from `entities`, which every call clears: categories do not
    /// change when a light is switched.
    registry: Kept<Arc<Registry>>,
    services: Mutex<BTreeMap<String, (Instant, Value)>>,
}

/// What the entity registry says about voice.
#[derive(Debug, Default)]
struct Registry {
    /// Config and diagnostic entities, which voice must not touch.
    internal: HashSet<String>,
    /// Entities the user keeps out of sight: hidden in Home Assistant, or
    /// controllable and not exposed to Assist. Left out of lists only.
    unseen: HashSet<String>,
}

impl Registry {
    /// Without the registry only [`INTERNAL_ID_PARTS`] guard the settings:
    /// refusing every command would leave voice control dead.
    fn is_internal(&self, id: &str) -> bool {
        self.internal.contains(id) || INTERNAL_ID_PARTS.iter().any(|part| id.contains(part))
    }
}

impl Home {
    /// `api` sends the token by itself; `token` is for the websocket.
    pub fn new(api: Guarded, base: &str, token: &str, controllable: Vec<String>) -> Self {
        Self {
            api,
            token: token.to_owned(),
            socket: socket_url(base),
            controllable,
            entities: Mutex::default(),
            registry: Mutex::default(),
            services: Mutex::default(),
        }
    }

    /// Whether Home Assistant answers its API root with this token.
    pub async fn check(&self) -> Result<()> {
        self.request("GET", "/api/", None).await.map(drop)
    }

    /// An entity's state and attributes as Home Assistant gives them.
    pub async fn state(&self, entity: &str) -> Result<Value, String> {
        let asked = async {
            check_entity(entity)?;
            let path = format!("/api/states/{entity}");
            let state = self.request("GET", &path, None).await?;
            Ok(json!({"state": state["state"], "attributes": state["attributes"]}))
        };
        told(asked.await)
    }

    /// Calls a service of one of `domains`, only on entities of theirs.
    pub async fn call(&self, domains: &[String], call: Service<'_>) -> Result<Value, String> {
        told(self.try_call(domains, call).await)
    }

    async fn try_call(&self, domains: &[String], call: Service<'_>) -> Result<Value> {
        let Service { domain, name, .. } = call;
        check_domain(domains, domain)?;
        if !is_slug(name) {
            bail!("bad service name {name:?}");
        }
        let registry = self.registry().await;
        // `script.<id>` is also a service of that name.
        let itself = (domain == "script").then(|| format!("script.{name}"));
        for id in call.targets.iter().flatten().chain(&itself) {
            check_entity(id)?;
            check_domain(domains, id.split('.').next().unwrap_or_default())?;
            if registry.is_internal(id) {
                bail!("{id} is a device setting and may not be changed by voice");
            }
        }
        let mut body = call.data;
        body.retain(|key, _| !TARGET_KEYS.contains(&key.as_str()));
        let targets = call.targets.as_ref().map_or(0, Vec::len);
        if let Some(ids) = call.targets {
            if ids.is_empty() {
                bail!("no entity_id");
            }
            body.insert("entity_id".into(), json!(ids));
        }
        let wait = if call.answer { "?return_response" } else { "" };
        let path = format!("/api/services/{domain}/{name}{wait}");
        let mut answer = self.request("POST", &path, Some(body.into())).await?;
        *self.entities.lock().await = None;
        if call.answer {
            return Ok(answer["service_response"].take());
        }
        let changed = answer.as_array().into_iter().flatten();
        let changed: Vec<Value> = changed
            .map(|s| json!({"entity_id": s["entity_id"], "state": s["state"]}))
            .collect();
        // HA lists only states that changed before it answered, often none
        // for Zigbee lights, so the target count is what confirms the call.
        Ok(json!({"ok": true, "targets": targets, "changed": changed}))
    }

    /// The services of a domain, by name, as Home Assistant describes them.
    pub async fn services(&self, domain: &str) -> Result<Value, String> {
        let mut kept = self.services.lock().await;
        if let Some((at, services)) = kept.get(domain)
            && at.elapsed() < SERVICES_KEPT
        {
            return Ok(services.clone());
        }
        let mut all = told(self.request("GET", "/api/services", None).await)?;
        let mut domains = all.as_array_mut().into_iter().flatten();
        let found = domains.find(|d| d["domain"] == domain);
        let services = found.map_or_else(|| json!({}), |d| d["services"].take());
        kept.insert(domain.to_owned(), (Instant::now(), services.clone()));
        Ok(services)
    }

    /// The entities voice may see.
    pub async fn entities(&self) -> Result<Arc<Vec<Entity>>, String> {
        let mut kept = self.entities.lock().await;
        if let Some((at, entities)) = kept.as_ref()
            && at.elapsed() < ENTITIES_KEPT
        {
            return Ok(entities.clone());
        }
        let states = self.request("GET", "/api/states", None);
        let (states, areas, registry) = tokio::join!(states, self.areas(), self.registry());
        // Areas need an admin token; without it they stay empty.
        let entities = Arc::new(visible(
            &told(states)?,
            &areas.unwrap_or_default(),
            &registry,
        ));
        *kept = Some((Instant::now(), entities.clone()));
        Ok(entities)
    }

    async fn registry(&self) -> Arc<Registry> {
        let mut kept = self.registry.lock().await;
        if let Some((at, registry)) = kept.as_ref()
            && at.elapsed() < ENTITIES_KEPT
        {
            return registry.clone();
        }
        let fetched = tokio::time::timeout(REGISTRY_TIMEOUT, self.fetch_registry());
        let fetched = fetched
            .await
            .unwrap_or_else(|_| Err(anyhow::anyhow!("timed out")));
        let registry = Arc::new(fetched.unwrap_or_else(|err| {
            log(format_args!("ha: entity registry: {err:#}"));
            Registry::default()
        }));
        *kept = Some((Instant::now(), registry.clone()));
        registry
    }

    async fn fetch_registry(&self) -> Result<Registry> {
        let (mut ws, _) = tokio_tungstenite::connect_async(self.socket.as_str()).await?;
        let mut entities = None;
        let mut exposed = None;
        while let Some(message) = ws.next().await {
            let Message::Text(text) = message? else {
                continue;
            };
            let mut message: Value = serde_json::from_str(&text)?;
            let asks = match message["type"].as_str() {
                Some("auth_required") => {
                    vec![json!({"type": "auth", "access_token": self.token})]
                }
                Some("auth_ok") => vec![
                    json!({"id": 1, "type": REGISTRY_LIST}),
                    json!({"id": 2, "type": EXPOSED_LIST}),
                ],
                Some("auth_invalid") => bail!("Home Assistant refused the token"),
                Some("result") if message["id"] == 1 => {
                    if message["success"] != true {
                        bail!("Home Assistant answered {}", message["error"]);
                    }
                    entities = Some(message["result"].take());
                    Vec::new()
                }
                // Without an admin token the exposure stays unknown.
                Some("result") => {
                    exposed = Some(message["result"].take());
                    Vec::new()
                }
                _ => Vec::new(),
            };
            for ask in asks {
                ws.send(Message::text(ask.to_string())).await?;
            }
            if let (Some(entities), Some(exposed)) = (&entities, &exposed) {
                let _ = ws.close(None).await;
                return Ok(Registry {
                    internal: internal_ids(entities),
                    unseen: unseen_ids(entities, exposed, &self.controllable),
                });
            }
        }
        bail!("Home Assistant closed the connection")
    }

    /// Each entity's area, which `/api/states` does not carry.
    async fn areas(&self) -> Result<HashMap<String, String>> {
        let ask = json!({ "template": AREAS_TEMPLATE });
        let answer = self.request("POST", "/api/template", Some(ask)).await?;
        Ok(answer
            .as_str()
            .unwrap_or_default()
            .lines()
            .filter_map(|line| line.split_once('\t'))
            .filter(|(_, area)| !area.trim().is_empty())
            .map(|(id, area)| (id.trim().to_owned(), area.trim().to_owned()))
            .collect())
    }

    async fn request(&self, method: &str, path: &str, body: Option<Value>) -> Result<Value> {
        let call = self.api.call(method, path, &[], &[], body, MAX_BYTES);
        match call.await? {
            (200..=299, answer) => Ok(answer),
            (401, _) => bail!("Home Assistant не принял токен"),
            (status, answer) => {
                let said = answer["message"].as_str().or(answer.as_str());
                let said = said.map_or_else(|| answer.to_string(), str::to_owned);
                bail!("Home Assistant ответил {status}: {}", cut(&said, 200))
            }
        }
    }
}

fn told<T>(result: Result<T>) -> Result<T, String> {
    result.map_err(|e| format!("{e:#}"))
}

fn visible(states: &Value, areas: &HashMap<String, String>, registry: &Registry) -> Vec<Entity> {
    let text = |v: &Value| v.as_str().unwrap_or_default().to_owned();
    let states = states.as_array().into_iter().flatten();
    states
        .filter_map(|s| Some((s["entity_id"].as_str()?, s)))
        .filter(|(id, _)| !registry.is_internal(id) && !registry.unseen.contains(*id))
        .map(|(id, s)| Entity {
            id: id.to_owned(),
            name: text(&s["attributes"]["friendly_name"]),
            state: text(&s["state"]),
            area: areas.get(id).cloned().unwrap_or_default(),
        })
        .collect()
}

fn socket_url(base: &str) -> String {
    let base = base.trim_end_matches('/');
    // `http` becomes `ws` and `https` becomes `wss`.
    format!("{}/api/websocket", base.replacen("http", "ws", 1))
}

/// Ids whose `ec` index names a config or diagnostic category.
fn internal_ids(registry: &Value) -> HashSet<String> {
    let categories = &registry["entity_categories"];
    let entities = registry["entities"].as_array().into_iter().flatten();
    entities
        .filter(|e| {
            let category = categories[e["ec"].to_string()].as_str();
            category.is_some_and(|c| INTERNAL_CATEGORIES.contains(&c))
        })
        .filter_map(|e| e["ei"].as_str().map(str::to_owned))
        .collect()
}

/// Hidden entities, and controllable ones not exposed to Assist. Exposure
/// counts only while it exposes some controllable entity: a user who never
/// set up Assist would otherwise lose every device.
fn unseen_ids(registry: &Value, exposed: &Value, controllable: &[String]) -> HashSet<String> {
    let entities = || registry["entities"].as_array().into_iter().flatten();
    let controllable = |id: &str| {
        let domain = id.split('.').next().unwrap_or_default();
        controllable.iter().any(|d| d == domain)
    };
    let to_assist = |id: &str| exposed["exposed_entities"][id]["conversation"] == true;
    let uses_assist = entities()
        .filter_map(|e| e["ei"].as_str())
        .any(|id| controllable(id) && to_assist(id));
    entities()
        .filter_map(|e| {
            let id = e["ei"].as_str()?;
            let unexposed = uses_assist && controllable(id) && !to_assist(id);
            (e["hb"] == true || unexposed).then(|| id.to_owned())
        })
        .collect()
}

fn check_domain(domains: &[String], domain: &str) -> Result<()> {
    if !domains.iter().any(|d| d == domain) || FORBIDDEN_HA_DOMAINS.contains(&domain) {
        bail!("domain {domain:?} may not be controlled by voice");
    }
    Ok(())
}

fn is_slug(text: &str) -> bool {
    let fits = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_';
    !text.is_empty() && text.chars().all(fits)
}

fn check_entity(id: &str) -> Result<()> {
    match id.split_once('.') {
        Some((domain, object)) if is_slug(domain) && is_slug(object) => Ok(()),
        _ => bail!("bad entity_id {id:?}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exposure_counts_only_once_assist_is_in_use() {
        let registry = json!({"entities": [
            {"ei": "light.a"}, {"ei": "light.b"}, {"ei": "switch.c", "hb": true},
            {"ei": "sensor.t"}
        ]});
        let domains = ["light".to_owned(), "switch".to_owned()];
        let unseen = |exposed: Value| {
            let ids = unseen_ids(&registry, &json!({ "exposed_entities": exposed }), &domains);
            let mut ids: Vec<_> = ids.into_iter().collect();
            ids.sort();
            ids
        };
        let some = json!({"light.a": {"conversation": true}});
        assert_eq!(unseen(some), ["light.b", "switch.c"]);
        let none = json!({"sensor.t": {"conversation": true}});
        assert_eq!(unseen(none), ["switch.c"], "no controllable entity exposed");
        assert_eq!(unseen(Value::Null), ["switch.c"], "exposure unknown");
    }

    #[test]
    fn the_websocket_follows_the_base_url() {
        for (base, socket) in [
            ("https://ha.example/", "wss://ha.example/api/websocket"),
            ("http://10.0.0.2:8123", "ws://10.0.0.2:8123/api/websocket"),
        ] {
            assert_eq!(socket_url(base), socket);
        }
    }
}
