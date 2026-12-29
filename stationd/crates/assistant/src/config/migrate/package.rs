//! A package of the user's as a folder.

use std::path::PathBuf;

use serde_json::{Map, Value, json};

use super::{New, entries, list, script, set};

/// Folders that came after 0.4: a package of such a name would replace one.
const NEW_FOLDERS: [&str; 6] = ["player", "timers", "volume", "sounds", "night", "whisper"];
const MAX_ID: usize = 32;

/// Tools that are one now.
const RENAMED: [(&str, &str); 5] = [
    ("stop_radio", "stop_playback"),
    ("stop_music", "stop_playback"),
    ("stop_sound", "stop_playback"),
    ("pause_radio", "pause_playback"),
    ("pause_music", "pause_playback"),
];

/// Host functions a script of 0.4 could call that are gone.
const GONE: [&str; 11] = [
    "connection(",
    "connection_fail(",
    "skill_settings(",
    "rss_fetch(",
    "sound_noises(",
    "sound_url(",
    "ha_phones(",
    "ha_notify(",
    "ha_todo_",
    "set_timer(",
    "set_volume(",
];

/// `domains` are what every `ha_call` reached, `secret` tells where the secret
/// of a connection was.
pub(super) fn convert(
    id: &str,
    plugin: &Value,
    domains: &[Value],
    secret: &dyn Fn(&str) -> Vec<PathBuf>,
    new: &mut New,
) {
    let mut folder = Folder {
        id: folder_id(id),
        tools: Map::new(),
        scripts: Map::new(),
    };
    for (name, tool) in entries(&plugin["tools"]) {
        folder.tool(name, tool, new);
    }
    let mut skills = Map::new();
    for (skill, s) in entries(&plugin["skills"]) {
        if let Some(manifest) = folder.skill(skill, s, &plugin["tools"], domains, new) {
            skills.insert(skill.clone(), manifest);
        }
    }
    if skills.is_empty() && folder.tools.is_empty() {
        return;
    }
    let (fields, connections) = connections(&folder.id, &plugin["connections"], secret, new);
    let manifest = set([
        ("title", plugin["title"].clone()),
        ("description", plugin["description"].clone()),
        ("fields", fields.into()),
        ("connections", connections.into()),
        ("tools", Value::from(folder.tools.clone())),
        ("skills", skills.into()),
    ]);
    folder.write("manifest.json", format!("{manifest:#}\n"), new);
    for (name, script) in &folder.scripts {
        let text = script.as_str().unwrap_or_default().to_owned();
        folder.write(&format!("{name}.rhai"), text, new);
    }
}

struct Folder {
    id: String,
    tools: Map<String, Value>,
    /// By tool.
    scripts: Map<String, Value>,
}

fn folder_id(id: &str) -> String {
    let usable = id.starts_with(|c: char| c.is_ascii_lowercase()) && !NEW_FOLDERS.contains(&id);
    let id = if usable {
        id.to_owned()
    } else {
        format!("my_{id}")
    };
    id.chars().take(MAX_ID).collect()
}

impl Folder {
    fn write(&self, name: &str, text: String, new: &mut New) {
        let path = format!("skills/{}/{name}", self.id);
        new.files.insert(path, text);
    }

    fn tool(&mut self, name: &str, tool: &Value, new: &mut New) {
        let how = &tool["implementation"];
        let script = match how["kind"].as_str() {
            Some("rhai") => how["script"].as_str().unwrap_or_default().to_owned(),
            Some("http") => script::of_request(&tool["uses"][0], how),
            _ => {
                self.ha_script(name, how, new);
                return;
            }
        };
        let gone: Vec<&str> = GONE.into_iter().filter(|f| script.contains(f)).collect();
        if !gone.is_empty() {
            let what = gone.join(", ").replace('(', "");
            new.lost
                .push(format!("скрипт «{name}» зовёт то, чего больше нет: {what}"));
        }
        let seconds = |ms: u64| ms.div_ceil(1000).clamp(1, 30);
        let filler = tool["filler"].as_str().filter(|f| *f != "generic");
        let manifest = set([
            ("description", tool["description"].clone()),
            ("parameters", parameters(&tool["parameters"])),
            ("uses", tool["uses"].clone()),
            ("timeout_s", how["timeout_ms"].as_u64().map(seconds).into()),
            ("filler", filler.into()),
        ]);
        self.tools.insert(name.into(), manifest);
        self.scripts.insert(name.into(), script.into());
    }

    /// One built-in tool runs every script of Home Assistant now.
    fn ha_script(&self, name: &str, how: &Value, new: &mut New) {
        new.lost.push(format!(
            "инструмент «{name}»: сценарии Home Assistant теперь запускает навык «Сцены»"
        ));
        new.switch("scene", true);
        if how["response"] == true {
            let waited = &mut new.config["integrations"]["home_assistant"]["wait_for"];
            let mut ids: Vec<Value> = list(waited).cloned().collect();
            let id = how["script"].as_str().unwrap_or_default();
            ids.push(format!("script.{id}").into());
            *waited = ids.into();
        }
    }

    /// None for a skill all of whose tools are gone; `own` are those of the
    /// package before.
    fn skill(
        &mut self,
        id: &str,
        s: &Value,
        own: &Value,
        domains: &[Value],
        new: &mut New,
    ) -> Option<Value> {
        let mut tools: Vec<String> = Vec::new();
        for name in list(&s["tools"]).filter_map(Value::as_str) {
            let known = self.tools.contains_key(name) || own.get(name).is_none();
            let name = known.then(|| self.listed(id, name, &s["pinned"][name], new));
            tools.extend(name.filter(|n| !tools.contains(n)));
        }
        if tools.is_empty() && list(&s["tools"]).next().is_some() {
            return None;
        }
        if s["enabled"] == false {
            new.switch(id, false);
        }
        if let Some(prompt) = s["prompt"].as_str() {
            self.write(&format!("{id}.md"), prompt.to_owned(), new);
        }
        let calls = |t: &String| {
            let script = self.scripts.get(t).and_then(Value::as_str);
            script.is_some_and(|text| text.contains("ha_call("))
        };
        let mut reached = s["ha_domains"].clone();
        if reached.is_null() && tools.iter().any(calls) {
            reached = json!(domains);
        }
        Some(set([
            ("title", s["title"].clone()),
            ("description", s["description"].clone()),
            ("examples", s["examples"].clone()),
            ("tools", tools.into()),
            ("ha_domains", reached),
        ]))
    }

    /// The name of today for a tool in the list of a skill.
    fn listed(&mut self, skill: &str, name: &str, pinned: &Value, new: &mut New) -> String {
        if let Some(pinned) = pinned.as_object() {
            if self.tools.contains_key(name) {
                return self.pinned(skill, name, pinned);
            }
            new.lost.push(format!(
                "закреплённые аргументы «{name}» в навыке «{skill}»"
            ));
        }
        let renamed = RENAMED.iter().find(|(old, _)| *old == name);
        renamed.map_or(name, |(_, now)| now).to_owned()
    }

    /// The tool `name` with the arguments the skill fixes, as one of its own.
    fn pinned(&mut self, skill: &str, name: &str, pinned: &Map<String, Value>) -> String {
        let mut copy = format!("{skill}_{name}");
        if copy.len() > MAX_ID {
            copy = format!("{skill:.24}_{}", self.tools.len());
        }
        let mut tool = self.tools[name].clone();
        if let Some(Value::Object(properties)) = tool["parameters"].get_mut("properties") {
            properties.retain(|k, _| !pinned.contains_key(k));
        }
        if let Some(Value::Array(required)) = tool["parameters"].get_mut("required") {
            required.retain(|k| !pinned.contains_key(k.as_str().unwrap_or_default()));
        }
        let fixed = script::literal(&pinned.clone().into());
        let text = self.scripts[name].as_str().unwrap_or_default();
        let text = format!("let args = args + {fixed};\n{text}");
        self.tools.insert(copy.clone(), tool);
        self.scripts.insert(copy.clone(), text.into());
        copy
    }
}

fn connections(
    folder: &str,
    old: &Value,
    secret: &dyn Fn(&str) -> Vec<PathBuf>,
    new: &mut New,
) -> (Vec<Value>, Map<String, Value>) {
    let mut fields = Vec::new();
    let mut connections = Map::new();
    for (id, c) in entries(old) {
        let several = entries(old).count() > 1;
        let prefix = if several {
            format!("{id}_")
        } else {
            String::new()
        };
        let (own, connection) = connection(folder, &prefix, c, new);
        fields.extend(own);
        connections.insert(id.clone(), connection);
        let key = format!("integrations/{}/{prefix}token", folder);
        new.keys.push((key, secret(id)));
    }
    (fields, connections)
}

/// A connection with the fields for its address and secret, whose
/// values go to the config. `prefix` tells the keys of several apart.
fn connection(folder: &str, prefix: &str, c: &Value, new: &mut New) -> (Vec<Value>, Value) {
    let title = |name: &str| {
        format!("{name} {}", prefix.trim_end_matches('_'))
            .trim()
            .to_owned()
    };
    let (url, token) = (format!("{prefix}url"), format!("{prefix}token"));
    let mut fields = vec![json!({
        "key": url, "type": "url", "title": title("Адрес"), "required": true,
    })];
    new.integration(folder, &url, c["base_url"].clone());
    let mut auth = Value::Null;
    if c["auth"].is_object() {
        fields.push(json!({"key": token, "type": "secret", "title": title("Ключ")}));
        auth = set([
            ("secret", token.into()),
            ("header", c["auth"]["header"].clone()),
            ("scheme", c["auth"]["scheme"].clone()),
        ]);
    }
    let health = c["health_path"].as_str();
    let connection = set([
        ("type", c["type"].clone()),
        ("base_url", format!("{{{url}}}").into()),
        ("auth", auth),
        ("hosts", c["allowed_hosts"].clone()),
        ("health", health.map(|path| json!({"path": path})).into()),
        ("allow_private", c["allow_private"].clone()),
    ]);
    (fields, connection)
}

fn parameters(schema: &Value) -> Value {
    if schema.is_object() {
        schema.clone()
    } else {
        json!({"type": "object", "properties": {}})
    }
}
