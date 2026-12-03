//! Home Assistant over its REST and websocket APIs: the entities voice may
//! see, their states, service calls with their safety checks, lists and
//! notifications. The scripts in `builtin/home_assistant` use them.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, bail};
use futures_util::{SinkExt, StreamExt};
use reqwest::{Client, RequestBuilder};
use serde_json::{Map, Value, json};
use tokio::sync::Mutex;
use tokio::time::Instant;
use tokio_tungstenite::tungstenite::Message;

use super::scripts::{self, Found};
use crate::config::{FORBIDDEN_HA_DOMAINS, HaScriptTool, HomeAssistantConnection};
use crate::journal::log;

/// Entities listed in the `ha_call` description; past this the list costs
/// more prompt than the `ha_find` round it saves.
const MAX_LISTED: usize = 60;
/// Keys in service data that would retarget the call past `entity_id`.
const TARGET_KEYS: [&str; 5] = ["entity_id", "area_id", "device_id", "floor_id", "label_id"];
/// Entity categories live only in the entity registry, which neither the
/// REST nor the template API exposes; this websocket command does, and needs
/// no admin token.
const REGISTRY_LIST: &str = "config/entity_registry/list_for_display";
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
const SCRIPT: &str = "script";
const AREAS_TEMPLATE: &str = "{% for s in states %}{{ s.entity_id }}\t\
                              {{ area_name(s.entity_id) or '' }}\n{% endfor %}";

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Entity {
    pub(crate) id: String,
    pub(crate) name: String,
    pub(crate) state: String,
    pub(crate) area: String,
}

pub struct Home {
    http: Client,
    config: HomeAssistantConnection,
    /// Domains whose services may be called by voice.
    domains: Vec<String>,
    registry_url: String,
    cache: Mutex<Option<(Instant, Arc<Vec<Entity>>)>>,
    /// Kept apart from `cache`, which every call clears: categories do not
    /// change when a light is switched.
    internal: Mutex<Option<(Instant, Arc<HashSet<String>>)>>,
}

impl Home {
    pub fn new(http: Client, config: HomeAssistantConnection, domains: Vec<String>) -> Self {
        Self {
            http,
            domains,
            registry_url: registry_url(&config.base_url),
            config,
            cache: Mutex::new(None),
            internal: Mutex::new(None),
        }
    }

    /// The access token, while its file exists and is not empty.
    fn token(&self) -> Option<String> {
        let token = std::fs::read_to_string(&self.config.token_file).ok()?;
        Some(token.trim().to_owned()).filter(|t| !t.is_empty())
    }

    pub fn available(&self) -> bool {
        self.token().is_some()
    }

    /// `catalog` lists controllable entities, so the model can usually call
    /// a service without searching first.
    pub fn definitions(&self, catalog: Option<&str>) -> [Value; 3] {
        let function = |name: &str, description: String, parameters: Value| {
            json!({"type": "function", "function": {
                "name": name, "description": description, "parameters": parameters
            }})
        };
        let entity = json!({"type": "string", "description": "e.g. light.kitchen"});
        let catalog = catalog
            .filter(|c| !c.is_empty())
            .map(|c| format!("\nControllable entities (entity_id | name | area):\n{c}"))
            .unwrap_or_default();
        [
            function(
                "ha_find",
                "Find smart home devices and sensors by room or name words and/or domain. \
                 Returns entity_id | name | state | area."
                    .into(),
                json!({"type": "object", "properties": {
                    "query": {"type": "string", "description": "Room or device words, Russian"},
                    "domain": {"type": "string", "description": "e.g. light, switch, sensor"}
                }}),
            ),
            function(
                "ha_state",
                "Full state and attributes of one entity.".into(),
                json!({"type": "object", "properties": {"entity_id": entity},
                       "required": ["entity_id"]}),
            ),
            function(
                "ha_call",
                format!(
                    "Call a Home Assistant service, e.g. light turn_on with data \
                     {{\"brightness_pct\": 50}}, climate set_temperature with \
                     {{\"temperature\": 22}}. Put every target of one command into a \
                     single call's entity_id list, e.g. all lights at once. Scenes and \
                     scripts are the user's presets: run them with scene turn_on or \
                     script turn_on. Allowed domains: {}.{catalog}",
                    self.domains.join(", ")
                ),
                json!({"type": "object", "properties": {
                    "domain": {"type": "string"},
                    "service": {"type": "string", "description": "e.g. turn_on, turn_off, toggle"},
                    "entity_id": {"type": "array", "items": {"type": "string"},
                                  "description": "e.g. [\"light.kitchen\", \"light.hall\"]"},
                    "data": {"type": "object", "description": "Extra service fields"}
                }, "required": ["domain", "service", "entity_id"]}),
            ),
        ]
    }

    /// An entity's state and attributes as Home Assistant gives them.
    pub(crate) async fn state_value(&self, entity_id: &str) -> anyhow::Result<Value> {
        check_entity_id(entity_id)?;
        let state: Value = self
            .request(self.http.get(self.url(&format!("states/{entity_id}"))))
            .await?;
        Ok(json!({"state": state.get("state"), "attributes": state.get("attributes")}))
    }

    pub(crate) async fn call_service(
        &self,
        domain: &str,
        service: &str,
        entity_ids: &[&str],
        data: Option<&Map<String, Value>>,
    ) -> anyhow::Result<Value> {
        self.check_callable(domain)?;
        if service.is_empty() || !service.chars().all(is_slug_char) {
            bail!("bad service name {service:?}");
        }
        if entity_ids.is_empty() {
            bail!("no entity_id");
        }
        for id in entity_ids {
            check_entity_id(id)?;
            self.check_callable(id.split('.').next().unwrap_or_default())?;
        }
        let internal = self.internal_entities().await;
        if let Some(id) = entity_ids.iter().find(|id| is_internal(&internal, id)) {
            bail!("{id} is a device setting and may not be changed by voice");
        }
        let mut body = data.cloned().unwrap_or_default();
        body.retain(|key, _| !TARGET_KEYS.contains(&key.as_str()));
        body.insert("entity_id".into(), json!(entity_ids));
        let path = format!("services/{domain}/{service}");
        let changed: Value = self
            .request(self.http.post(self.url(&path)).json(&body))
            .await?;
        *self.cache.lock().await = None;
        let states: Vec<Value> = changed
            .as_array()
            .into_iter()
            .flatten()
            .map(|s| json!({"entity_id": s.get("entity_id"), "state": s.get("state")}))
            .collect();
        // HA lists only states that changed before it answered, often none
        // for Zigbee lights, so the target count is what confirms the call.
        Ok(json!({"ok": true, "targets": entity_ids.len(), "changed": states}))
    }

    /// Runs a script tool. `allowed` says whether voice may reach the
    /// `script` domain at all; the entity filters apply as for `ha_call`.
    pub async fn run_script(
        &self,
        tool: &HaScriptTool,
        args: &Value,
        allowed: bool,
    ) -> anyhow::Result<Value> {
        if !allowed || FORBIDDEN_HA_DOMAINS.contains(&SCRIPT) {
            bail!("domain \"script\" may not be controlled by voice");
        }
        let id = format!("{SCRIPT}.{}", tool.script);
        check_entity_id(&id)?;
        if is_internal(&*self.internal_entities().await, &id) {
            bail!("{id} is a device setting and may not be changed by voice");
        }
        let (path, body) = scripts::request(tool, args)?;
        let answer: Value = self
            .request(self.http.post(self.url(&path)).json(&body))
            .await?;
        *self.cache.lock().await = None;
        Ok(scripts::result(tool, &answer))
    }

    /// The scripts Home Assistant has, with their fields as parameters.
    pub async fn scripts(&self) -> anyhow::Result<Vec<Found>> {
        let services = self.request::<Value>(self.http.get(self.url("services")));
        let states = self.request::<Value>(self.http.get(self.url("states")));
        let internal = self.internal_entities();
        let (services, states, internal) = tokio::join!(services, states, internal);
        let mut found = scripts::found(&services?, &states?);
        found.retain(|f| !is_internal(&internal, &format!("{SCRIPT}.{}", f.id)));
        Ok(found)
    }

    /// `entity_id | name | area` of every entity the model may control.
    pub async fn catalog(&self) -> anyhow::Result<String> {
        let entities = self.entities().await?;
        let lines: Vec<String> = entities
            .iter()
            .filter(|e| {
                self.check_callable(e.id.split('.').next().unwrap_or_default())
                    .is_ok()
            })
            .take(MAX_LISTED)
            .map(|e| match e.area.as_str() {
                "" => format!("{} | {}", e.id, e.name),
                area => format!("{} | {} | {area}", e.id, e.name),
            })
            .collect();
        Ok(lines.join("\n"))
    }

    fn check_callable(&self, domain: &str) -> anyhow::Result<()> {
        let allowed =
            self.domains.iter().any(|d| d == domain) && !FORBIDDEN_HA_DOMAINS.contains(&domain);
        if !allowed {
            bail!("domain {domain:?} may not be controlled by voice");
        }
        Ok(())
    }

    pub(crate) async fn entities(&self) -> anyhow::Result<Arc<Vec<Entity>>> {
        let mut cache = self.cache.lock().await;
        let ttl = Duration::from_secs(self.config.cache_s);
        if let Some((at, entities)) = cache.as_ref()
            && at.elapsed() < ttl
        {
            return Ok(entities.clone());
        }
        let states = self.request::<Vec<Value>>(self.http.get(self.url("states")));
        let areas = self.areas();
        let internal = self.internal_entities();
        let (states, areas, internal) = tokio::join!(states, areas, internal);
        let states = states?;
        let areas = areas.unwrap_or_default();
        let text = |s: &Value, pointer: &str| {
            s.pointer(pointer)
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned()
        };
        let entities: Vec<Entity> = states
            .iter()
            .filter(|s| !is_internal(&internal, &text(s, "/entity_id")))
            .map(|s| {
                let id = text(s, "/entity_id");
                Entity {
                    name: text(s, "/attributes/friendly_name"),
                    state: text(s, "/state"),
                    area: areas.get(&id).cloned().unwrap_or_default(),
                    id,
                }
            })
            .collect();
        let entities = Arc::new(entities);
        *cache = Some((Instant::now(), entities.clone()));
        Ok(entities)
    }

    /// Ids of config and diagnostic entities, which voice must not touch.
    /// Without the registry only [`INTERNAL_ID_PARTS`] guard them: refusing
    /// every command would leave voice control dead while the allowed
    /// domains already keep it away from anything worse than a setting.
    async fn internal_entities(&self) -> Arc<HashSet<String>> {
        let mut cache = self.internal.lock().await;
        let ttl = Duration::from_secs(self.config.cache_s);
        if let Some((at, ids)) = cache.as_ref()
            && at.elapsed() < ttl
        {
            return ids.clone();
        }
        let fetched = tokio::time::timeout(REGISTRY_TIMEOUT, self.fetch_internal())
            .await
            .unwrap_or_else(|_| Err(anyhow::anyhow!("timed out")));
        let ids = Arc::new(fetched.unwrap_or_else(|err| {
            log(format_args!("ha: entity registry: {err:#}"));
            HashSet::new()
        }));
        *cache = Some((Instant::now(), ids.clone()));
        ids
    }

    async fn fetch_internal(&self) -> anyhow::Result<HashSet<String>> {
        let token = self
            .token()
            .context("Home Assistant token is not set up yet")?;
        let (mut ws, _) = tokio_tungstenite::connect_async(self.registry_url.as_str()).await?;
        let send = |v: Value| Message::text(v.to_string());
        while let Some(msg) = ws.next().await {
            let Message::Text(text) = msg? else {
                continue;
            };
            let msg: Value = serde_json::from_str(&text)?;
            match msg["type"].as_str() {
                Some("auth_required") => {
                    ws.send(send(json!({"type": "auth", "access_token": token})))
                        .await?;
                }
                Some("auth_ok") => {
                    ws.send(send(json!({"id": 1, "type": REGISTRY_LIST})))
                        .await?;
                }
                Some("auth_invalid") => bail!("Home Assistant refused the token"),
                Some("result") if msg["success"] == true => {
                    let _ = ws.close(None).await;
                    return Ok(internal_ids(&msg["result"]));
                }
                Some("result") => bail!("Home Assistant answered {}", msg["error"]),
                _ => {}
            }
        }
        bail!("Home Assistant closed the connection")
    }

    /// Each entity's area. `/api/states` does not carry areas; the template
    /// API does, but needs an admin token, so without it areas stay empty.
    async fn areas(&self) -> anyhow::Result<HashMap<String, String>> {
        let token = self.token().context("no Home Assistant token")?;
        let resp = self
            .http
            .post(self.url("template"))
            .bearer_auth(token)
            .json(&json!({"template": AREAS_TEMPLATE}))
            .send()
            .await?
            .error_for_status()?;
        let text = resp.text().await?;
        Ok(text
            .lines()
            .filter_map(|line| line.split_once('\t'))
            .filter(|(_, area)| !area.trim().is_empty())
            .map(|(id, area)| (id.trim().to_owned(), area.trim().to_owned()))
            .collect())
    }

    async fn request<T: serde::de::DeserializeOwned>(
        &self,
        req: RequestBuilder,
    ) -> anyhow::Result<T> {
        let token = self
            .token()
            .context("Home Assistant token is not set up yet")?;
        let resp = req.bearer_auth(token).send().await?;
        let status = resp.status();
        if !status.is_success() {
            let body = resp.text().await.unwrap_or_default();
            bail!(
                "Home Assistant answered {status}: {}",
                body.chars().take(200).collect::<String>()
            );
        }
        Ok(resp.json().await?)
    }

    pub(crate) async fn get(&self, path: &str) -> anyhow::Result<Value> {
        self.request(self.http.get(self.url(path))).await
    }

    pub(super) async fn post(&self, path: &str, body: &Value) -> anyhow::Result<Value> {
        self.request(self.http.post(self.url(path)).json(body))
            .await
    }

    /// Sends `data` to a `notify` service, such as a phone's `mobile_app_*`.
    pub(crate) async fn notify(&self, service: &str, data: &Value) -> anyhow::Result<Value> {
        if service.is_empty() || !service.chars().all(is_slug_char) {
            bail!("bad notify service {service:?}");
        }
        self.post(&format!("services/notify/{service}"), data).await
    }

    /// Open items of todo list `entity` as `(summary, uid)`; an item
    /// without a uid is named by its summary.
    pub(crate) async fn todo_items(&self, entity: &str) -> anyhow::Result<Vec<(String, String)>> {
        check_todo(entity)?;
        let answer = self
            .post(
                "services/todo/get_items?return_response",
                &json!({"entity_id": entity, "status": ["needs_action"]}),
            )
            .await?;
        let items = answer["service_response"][entity]["items"]
            .as_array()
            .with_context(|| format!("Home Assistant has no list {entity}"))?;
        Ok(items
            .iter()
            .map(|i| {
                let field = |k: &str| {
                    i.get(k)
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_owned()
                };
                let uid = field("uid");
                (
                    field("summary"),
                    if uid.is_empty() {
                        field("summary")
                    } else {
                        uid
                    },
                )
            })
            .collect())
    }

    pub(crate) async fn todo_add(&self, entity: &str, item: &str) -> anyhow::Result<Value> {
        check_todo(entity)?;
        self.post(
            "services/todo/add_item",
            &json!({"entity_id": entity, "item": item}),
        )
        .await
    }

    /// Removes the item `uid` names, or the item so summarized.
    pub(crate) async fn todo_remove(&self, entity: &str, uid: &str) -> anyhow::Result<Value> {
        check_todo(entity)?;
        self.post(
            "services/todo/remove_item",
            &json!({"entity_id": entity, "item": uid}),
        )
        .await
    }

    /// Whether Home Assistant answers its API root with this token.
    pub async fn probe(&self) -> anyhow::Result<()> {
        self.request::<Value>(self.http.get(self.url(""))).await?;
        Ok(())
    }

    fn url(&self, path: &str) -> String {
        format!("{}/api/{path}", self.config.base_url.trim_end_matches('/'))
    }
}

fn registry_url(base_url: &str) -> String {
    let base = base_url.trim_end_matches('/');
    let base = match base.split_once("://") {
        Some(("https", rest)) => format!("wss://{rest}"),
        Some((_, rest)) => format!("ws://{rest}"),
        None => base.to_owned(),
    };
    format!("{base}/api/websocket")
}

/// Ids whose `ec` index names a config or diagnostic category.
fn internal_ids(registry: &Value) -> HashSet<String> {
    let categories = &registry["entity_categories"];
    registry["entities"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|e| {
            let category = categories[e["ec"].to_string()].as_str();
            category.is_some_and(|c| INTERNAL_CATEGORIES.contains(&c))
        })
        .filter_map(|e| e["ei"].as_str().map(str::to_owned))
        .collect()
}

fn is_internal(registry: &HashSet<String>, id: &str) -> bool {
    registry.contains(id) || INTERNAL_ID_PARTS.iter().any(|part| id.contains(part))
}

fn is_slug_char(c: char) -> bool {
    c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_'
}

fn check_entity_id(id: &str) -> anyhow::Result<()> {
    match id.split_once('.') {
        Some((domain, object))
            if !domain.is_empty()
                && !object.is_empty()
                && domain.chars().all(is_slug_char)
                && object.chars().all(is_slug_char) =>
        {
            Ok(())
        }
        _ => bail!("bad entity_id {id:?}"),
    }
}

fn check_todo(entity: &str) -> anyhow::Result<()> {
    let ok = entity.strip_prefix("todo.").is_some_and(|id| {
        !id.is_empty() && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
    });
    if !ok {
        bail!("{entity:?} is not a todo.* list");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures_util::{SinkExt, StreamExt};
    use tokio_tungstenite::tungstenite::Message;
    use wiremock::matchers::{body_json, header, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    fn token_file(token: Option<&str>) -> String {
        let path = std::env::temp_dir().join(format!("stationd-ha-{}", uuid::Uuid::new_v4()));
        if let Some(token) = token {
            std::fs::write(&path, format!("{token}\n")).unwrap();
        }
        path.display().to_string()
    }

    /// Runs the tools the way stationd does, as their scripts.
    trait Tools {
        async fn call(&self, name: &str, args: &Value) -> Result<Value, String>;
    }

    impl Tools for Arc<Home> {
        async fn call(&self, name: &str, args: &Value) -> Result<Value, String> {
            let host = crate::skills::rhai_tool::Host {
                home: Some(self.clone()),
                ..Default::default()
            };
            crate::skills::builtin::call(name, host, args.clone()).await
        }
    }

    async fn home(server: &MockServer, token: Option<&str>) -> Arc<Home> {
        Arc::new(bare(server, token).await)
    }

    async fn bare(server: &MockServer, token: Option<&str>) -> Home {
        let _ = rustls::crypto::ring::default_provider().install_default();
        Home {
            registry_url: registry().await,
            ..Home::new(
                Client::new(),
                HomeAssistantConnection {
                    base_url: server.uri(),
                    token_file: token_file(token),
                    cache_s: 30,
                },
                vec!["light".into(), "switch".into(), "script".into()],
            )
        }
    }

    /// A Home Assistant websocket that accepts token `t0k` and lists the
    /// permit-join switch as a config entity and a sensor as diagnostic.
    async fn registry() -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("ws://{}/api/websocket", listener.local_addr().unwrap());
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                tokio::spawn(answer_registry(stream));
            }
        });
        url
    }

    async fn next(ws: &mut tokio_tungstenite::WebSocketStream<tokio::net::TcpStream>) -> Value {
        let msg = ws.next().await.unwrap().unwrap();
        serde_json::from_str(msg.to_text().unwrap()).unwrap()
    }

    async fn answer_registry(stream: tokio::net::TcpStream) {
        let mut ws = tokio_tungstenite::accept_async(stream).await.unwrap();
        let send = |v: Value| Message::text(v.to_string());
        ws.send(send(json!({"type": "auth_required"})))
            .await
            .unwrap();

        let auth = next(&mut ws).await;
        if auth != json!({"type": "auth", "access_token": "t0k"}) {
            ws.send(send(json!({"type": "auth_invalid"})))
                .await
                .unwrap();
            return;
        }
        ws.send(send(json!({"type": "auth_ok"}))).await.unwrap();
        let request = next(&mut ws).await;
        assert_eq!(request["type"], "config/entity_registry/list_for_display");
        let result = json!({
            "entity_categories": {"0": "config", "1": "diagnostic"},
            "entities": [
                {"ei": "light.bedroom"},
                {"ei": "switch.zigbee2mqtt_bridge_permit_join", "ec": 0},
                {"ei": "sensor.bedroom_t_battery", "ec": 1}
            ]
        });
        let reply =
            json!({"id": request["id"], "type": "result", "success": true, "result": result});
        ws.send(send(reply)).await.unwrap();
    }

    async fn mount_states(server: &MockServer) {
        Mock::given(method("GET"))
            .and(path("/api/states"))
            .and(header("authorization", "Bearer t0k"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!([
                {"entity_id": "light.bedroom", "state": "off",
                 "attributes": {"friendly_name": "Люстра"}},
                {"entity_id": "light.kitchen", "state": "on",
                 "attributes": {"friendly_name": "Свет на кухне"}},
                {"entity_id": "sensor.bedroom_t", "state": "21.5",
                 "attributes": {"friendly_name": "Температура"}},
                {"entity_id": "script.movie", "state": "off",
                 "attributes": {"friendly_name": "Кино"}},
                {"entity_id": "switch.zigbee2mqtt_bridge_permit_join", "state": "off",
                 "attributes": {"friendly_name": "Bridge Permit join"}},
                {"entity_id": "sensor.bedroom_t_battery", "state": "90",
                 "attributes": {"friendly_name": "Температура батарея"}}
            ])))
            .expect(1)
            .mount(server)
            .await;
        Mock::given(method("POST"))
            .and(path("/api/template"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_string("light.bedroom\tСпальня\nlight.kitchen\t\n"),
            )
            .mount(server)
            .await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn find_matches_room_words_and_caches_the_list() {
        let server = MockServer::start().await;
        mount_states(&server).await;
        let h = home(&server, Some("t0k")).await;
        let found = h
            .call("ha_find", &json!({"query": "свет в спальне"}))
            .await
            .unwrap();
        assert_eq!(found["found"], 2, "{found}");
        assert_eq!(
            found["entities"][0],
            "light.bedroom | Люстра | off | Спальня"
        );
        let lights = h
            .call("ha_find", &json!({"domain": "light"}))
            .await
            .unwrap();
        assert_eq!(lights["found"], 2);
        let none = h.call("ha_find", &json!({"query": "гараж"})).await.unwrap();
        assert_eq!(none["found"], 0);
        let internal = h
            .call("ha_find", &json!({"query": "permit батарея"}))
            .await
            .unwrap();
        assert_eq!(
            internal["found"], 0,
            "config and diagnostic entities are hidden"
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn config_entities_are_refused() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!([])))
            .expect(0)
            .mount(&server)
            .await;
        let permit = json!({"domain": "switch", "service": "turn_on",
                            "entity_id": ["light.bedroom", "switch.zigbee2mqtt_bridge_permit_join"]});
        let err = home(&server, Some("t0k"))
            .await
            .call("ha_call", &permit)
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("permit_join"), "{err}");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn unreadable_registry_falls_back_to_setting_ids() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/services/light/turn_on"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!([])))
            .expect(1)
            .mount(&server)
            .await;
        let mut h = bare(&server, Some("t0k")).await;
        h.registry_url = "ws://127.0.0.1:9/api/websocket".into();
        let h = Arc::new(h);
        let light = json!({"domain": "light", "service": "turn_on", "entity_id": "light.bedroom"});
        h.call("ha_call", &light).await.unwrap();
        for id in [
            "switch.zigbee2mqtt_bridge_permit_join",
            "switch.lamp_do_not_disturb",
        ] {
            let call = json!({"domain": "switch", "service": "turn_on", "entity_id": id});
            assert!(h.call("ha_call", &call).await.is_err(), "{id}");
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn registry_refuses_a_wrong_token() {
        let server = MockServer::start().await;
        let h = home(&server, Some("wrong")).await;
        let err = format!("{:#}", h.fetch_internal().await.unwrap_err());
        assert!(err.contains("token"), "{err}");
    }

    #[test]
    fn registry_url_follows_the_base_url() {
        assert_eq!(
            registry_url("https://ha.example/"),
            "wss://ha.example/api/websocket"
        );
        assert_eq!(
            registry_url("http://10.0.0.2:8123"),
            "ws://10.0.0.2:8123/api/websocket"
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn call_sends_service_with_entity_and_data() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/services/light/turn_on"))
            .and(header("authorization", "Bearer t0k"))
            .and(body_json(
                json!({"entity_id": ["light.kitchen"], "brightness_pct": 40}),
            ))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!([
                {"entity_id": "light.kitchen", "state": "on", "attributes": {}}
            ])))
            .expect(1)
            .mount(&server)
            .await;
        let got = home(&server, Some("t0k"))
            .await
            .call(
                "ha_call",
                &json!({"domain": "light", "service": "turn_on", "entity_id": "light.kitchen",
                        "data": {"brightness_pct": 40, "area_id": "everything"}}),
            )
            .await
            .unwrap();
        assert_eq!(got["changed"][0]["state"], "on");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn one_call_switches_many_entities() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/services/light/turn_on"))
            .and(body_json(json!({
                "entity_id": ["light.bedroom", "light.kitchen"], "rgb_color": [255, 0, 0]
            })))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!([])))
            .expect(1)
            .mount(&server)
            .await;
        let got = home(&server, Some("t0k"))
            .await
            .call(
                "ha_call",
                &json!({"domain": "light", "service": "turn_on",
                        "entity_id": ["light.bedroom", "light.kitchen"],
                        "data": {"rgb_color": [255, 0, 0]}}),
            )
            .await
            .unwrap();
        assert_eq!(got["targets"], 2, "{got}");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn catalog_lists_controllable_entities_and_presets() {
        let server = MockServer::start().await;
        mount_states(&server).await;
        let h = home(&server, Some("t0k")).await;
        let catalog = h.catalog().await.unwrap();
        assert_eq!(
            catalog,
            "light.bedroom | Люстра | Спальня\nlight.kitchen | Свет на кухне\nscript.movie | Кино"
        );
        let call = &h.definitions(Some(&catalog))[2]["function"]["description"];
        assert!(
            call.as_str().unwrap().contains("script.movie | Кино"),
            "{call}"
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn disallowed_domains_and_bad_names_are_refused() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!([])))
            .expect(0)
            .mount(&server)
            .await;
        let h = home(&server, Some("t0k")).await;
        for args in [
            json!({"domain": "homeassistant", "service": "restart", "entity_id": "light.a"}),
            json!({"domain": "lock", "service": "unlock", "entity_id": "lock.door"}),
            json!({"domain": "light", "service": "turn_on", "entity_id": "lock.door"}),
            json!({"domain": "light", "service": "../../config", "entity_id": "light.a"}),
            json!({"domain": "light", "service": "turn_on", "entity_id": "light/../x"}),
            json!({"domain": "light", "service": "turn_on", "entity_id": ["light.a", "lock.door"]}),
            json!({"domain": "light", "service": "turn_on", "entity_id": []}),
        ] {
            assert!(h.call("ha_call", &args).await.is_err(), "{args}");
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn missing_token_is_reported_not_sent() {
        let server = MockServer::start().await;
        let h = home(&server, None).await;
        assert!(!h.available());
        let err = h.call("ha_find", &json!({})).await.unwrap_err().to_string();
        assert!(err.contains("token"), "{err}");
        assert!(server.received_requests().await.unwrap().is_empty());

        std::fs::write(&h.config.token_file, "t0k").unwrap();
        assert!(h.available(), "picked up without restart");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn tools_answer_exactly() {
        let server = MockServer::start().await;
        mount_states(&server).await;
        Mock::given(path("/api/states/light.kitchen"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "entity_id": "light.kitchen", "state": "on",
                "attributes": {"friendly_name": "Свет", "brightness": 128, "rgb": [1.5, 2]}
            })))
            .mount(&server)
            .await;
        Mock::given(path("/api/states/light.bare"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({})))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/api/services/light/toggle"))
            .and(body_json(json!({"entity_id": ["", "light.kitchen"]})))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!([])))
            .expect(0)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/api/services/light/turn_off"))
            .and(body_json(json!({"entity_id": ["light.kitchen"]})))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!([
                {"entity_id": "light.kitchen", "state": "off", "attributes": {}},
                {"entity_id": "light.other"}
            ])))
            .expect(1)
            .mount(&server)
            .await;
        let h = home(&server, Some("t0k")).await;
        let found = json!({"query": "Свет на КУХНЕ", "domain": "light"});
        assert_eq!(
            h.call("ha_find", &found).await.unwrap(),
            json!({"found": 1, "entities": ["light.kitchen | Свет на кухне | on | "]})
        );
        let found = json!({"query": "в", "domain": 5});
        assert_eq!(
            h.call("ha_find", &found).await.unwrap(),
            json!({"found": 4, "entities": [
                "light.bedroom | Люстра | off | Спальня",
                "light.kitchen | Свет на кухне | on | ",
                "sensor.bedroom_t | Температура | 21.5 | ",
                "script.movie | Кино | off | "
            ]})
        );
        let state = json!({"entity_id": "light.kitchen"});
        assert_eq!(
            h.call("ha_state", &state).await.unwrap(),
            json!(
                "state: \"on\"; attributes: {\"brightness\":128,\"friendly_name\":\"Свет\",\"rgb\":[1.5,2]}"
            )
        );
        let bare = json!({"entity_id": "light.bare"});
        assert_eq!(
            h.call("ha_state", &bare).await.unwrap(),
            json!("state: null; attributes: null")
        );
        let err = h.call("ha_state", &json!({})).await.unwrap_err();
        assert_eq!(err, "bad entity_id \"\"");
        let off = json!({"domain": "light", "service": "turn_off", "entity_id": ["light.kitchen"],
                         "data": "x"});
        assert_eq!(
            h.call("ha_call", &off).await.unwrap(),
            json!({"ok": true, "targets": 1, "changed": [
                {"entity_id": "light.kitchen", "state": "off"},
                {"entity_id": "light.other", "state": null}
            ]})
        );
        let odd =
            json!({"domain": "light", "service": "toggle", "entity_id": [5, "light.kitchen"]});
        assert_eq!(
            h.call("ha_call", &odd).await.unwrap_err(),
            "bad entity_id \"\""
        );
        let none = json!({"service": "turn_on", "entity_id": "light.kitchen"});
        assert_eq!(
            h.call("ha_call", &none).await.unwrap_err(),
            "domain \"\" may not be controlled by voice"
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn state_is_fetched_and_bounded() {
        let server = MockServer::start().await;
        Mock::given(path("/api/states/sensor.bedroom_t"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "entity_id": "sensor.bedroom_t", "state": "21.5",
                "attributes": {"long": "я".repeat(2_000)}
            })))
            .mount(&server)
            .await;
        let got = home(&server, Some("t0k"))
            .await
            .call("ha_state", &json!({"entity_id": "sensor.bedroom_t"}))
            .await
            .unwrap();
        let text = got.as_str().unwrap();
        assert!(text.contains("21.5") && text.len() <= 1_500);
    }
}
