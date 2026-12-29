//! What the panel shows of the folders.

use serde_json::{Map, Value, json};

use crate::connection::mcp_tools;
use crate::folder::{Folder, builtin_revision};
use crate::manifest::FieldKind;
use crate::set::{ToolSet, reaches};
use crate::values::secret;
use crate::{FileError, Origin};

/// `GET /api/integrations`.
pub fn view(set: &ToolSet) -> Value {
    let folders = &set.catalog.folders;
    let broken = set.catalog.left_out();
    let broken = broken.filter(|(id, _)| set.catalog.folder(id).is_none());
    let mut all: Vec<Value> = folders.iter().map(|f| integration(set, f)).collect();
    all.extend(broken.map(|(id, errors)| lost(id, errors)));
    let routes: Vec<Value> = folders.iter().flat_map(|f| routes(f)).collect();
    json!({ "integrations": all, "routes": routes })
}

fn routes(folder: &Folder) -> impl Iterator<Item = Value> {
    folder.routes.iter().map(|(id, r)| {
        let written = folder.manifest.routes.iter().find(|(name, _)| name == id);
        let rules = written.map_or(&[][..], |(_, spec)| &spec.rules);
        json!({"id": id, "about": r.about, "folder": folder.id, "skills": r.skills,
            "rules": rules})
    })
}

/// A user's folder that does not load and stands in for nothing.
fn lost(id: &str, errors: &[FileError]) -> Value {
    json!({"id": id, "title": id, "about": "", "source": Origin::User, "newer_builtin": false,
        "state": "error", "text": first(errors), "errors": errors, "fields": [], "values": {},
        "secrets": {}, "skills": [], "tools": [], "uses": []})
}

fn integration(set: &ToolSet, folder: &Folder) -> Value {
    let id = &folder.id;
    let m = &folder.manifest;
    let is_secret = |kind: FieldKind| kind == FieldKind::Secret;
    let dir = set.deps.as_ref().map(|d| d.dir.as_path());
    let secrets = m.fields.iter().filter(|f| is_secret(f.kind));
    let secrets: Map<String, Value> = secrets
        .map(|f| {
            let saved = dir.and_then(|dir| secret(dir, id, &f.key));
            (f.key.clone(), saved.is_some().into())
        })
        .collect();
    let skills = m.skills.iter().map(|(id, s)| {
        json!({"id": id, "title": s.title, "about": s.description, "examples": s.examples,
            "on": set.values.is_on(id, s)})
    });
    let skills: Vec<Value> = skills.collect();
    let (state, text) = state(set, folder);
    let users = set.catalog.is_users(id);
    let source = match folder.origin {
        Origin::Builtin if users => Origin::Override,
        origin => origin,
    };
    let newer = folder.origin == Origin::Override && m.copied_from != builtin_revision(id);
    json!({
        "id": id,
        "title": m.title,
        "about": m.description,
        "source": source,
        "newer_builtin": newer,
        "state": state,
        "text": text,
        "errors": set.catalog.errors.get(id).map_or(&[][..], Vec::as_slice),
        "fields": m.fields,
        "values": set.values.integrations.get(id).cloned().unwrap_or_default(),
        "secrets": secrets,
        "skills": skills,
        "tools": tools(set, folder),
        "uses": reaches(folder),
    })
}

/// The folder's own tools and those its MCP servers list.
pub fn tools(set: &ToolSet, folder: &Folder) -> Vec<Value> {
    let m = &folder.manifest;
    let own = m.tools.iter().map(|(name, t)| {
        let mut tool = json!({"name": name, "about": t.description});
        if let Some(why) = set.withheld(name) {
            tool["held"] = why.into();
        }
        tool
    });
    let servers = m.connections.iter().filter_map(|(id, _)| {
        let link = set.connection(id)?.link().ok()?;
        mcp_tools(link)
    });
    own.chain(servers.flatten()).collect()
}

/// `state` and `text` of the panel's API.
pub fn state(set: &ToolSet, folder: &Folder) -> (&'static str, String) {
    if folder.origin == Origin::Builtin && set.catalog.is_users(&folder.id) {
        let errors = set.catalog.errors.get(&folder.id);
        let why = first(errors.map_or(&[], Vec::as_slice));
        return ("error", format!("Работает встроенная папка: {why}"));
    }
    if let Some(field) = set.missing(&folder.id) {
        return ("setup", format!("Не заполнено: {field}"));
    }
    let m = &folder.manifest;
    let needed = |id: &str| {
        m.tools
            .iter()
            .any(|(_, t)| t.uses.iter().any(|used| used == id))
    };
    for (id, _) in &m.connections {
        let Some(connection) = set.connection(id) else {
            continue;
        };
        match (connection.link(), connection.down()) {
            (Err(why), _) if needed(id) || m.tools.is_empty() => return ("setup", why),
            (Ok(_), Some(why)) => return ("down", why),
            _ => {}
        }
    }
    ("ok", String::new())
}

fn first(errors: &[FileError]) -> String {
    let first = errors.first();
    first.map_or_else(String::new, |e| match e.file.as_str() {
        "" => e.error.clone(),
        file => format!("{file}: {}", e.error),
    })
}
