//! Whether settings suit the folders, for the config before it is saved.

use std::path::Path;

use serde_json::Value;

use crate::Values;
use crate::catalog::Catalog;
use crate::connection::Address;
use crate::values::settings;

/// The folders as they are on the disk now.
pub struct Folders(Catalog);

impl Folders {
    pub fn load(dir: &Path) -> Self {
        Self(Catalog::load(dir))
    }

    /// The first of the values and switches `new` changes that no folder takes:
    /// its path in the config and why. What is there already may stay, as a
    /// folder may be gone or broken for a while.
    pub fn refuse(&self, old: &Values, new: &Values) -> Option<(String, String)> {
        for (id, values) in &new.integrations {
            let before = old.integrations.get(id);
            for (key, value) in values {
                if before.and_then(|b| b.get(key)) != Some(value)
                    && let Some(why) = self.refuse_value(id, key, value)
                {
                    return Some((format!("integrations.{id}.{key}"), why));
                }
            }
        }
        let known = |id: &String| {
            let mut skills = self.0.folders.iter().flat_map(|f| &f.manifest.skills);
            self.0.left_out().next().is_some() || skills.any(|(skill, _)| skill == id)
        };
        let mut switched = new.skills.keys().filter(|id| !old.skills.contains_key(*id));
        let lost = switched.find(|id| !known(id))?;
        Some((format!("skills.{lost}"), "нет такого навыка".into()))
    }

    fn refuse_value(&self, id: &str, key: &str, value: &Value) -> Option<String> {
        let Some(folder) = self.0.folder(id) else {
            return (!self.0.is_users(id)).then(|| format!("нет папки {id}"));
        };
        let field = folder.manifest.fields.iter().find(|f| f.key == key);
        match field {
            None => Some("нет такого поля".into()),
            Some(_) if value.is_null() || value == "" => None,
            Some(field) => field
                .refuse(value)
                .map(|why| format!("{}: {why}", field.title)),
        }
    }

    /// Where the secret `key` of the folder `id` is sent with these values.
    pub fn addresses(&self, id: &str, key: &str, values: &Values) -> Vec<String> {
        let given = values.integrations.get(id);
        let Some(folder) = self.0.folder(id) else {
            let values = given.into_iter().flat_map(|v| v.values());
            return values.map(Value::to_string).collect();
        };
        let settings = settings(folder, given);
        let connections = folder.manifest.connections.iter();
        connections
            .filter(|(_, c)| c.auth.as_ref().is_some_and(|auth| auth.secret == key))
            .filter_map(|(_, c)| Address::new(c, &settings).ok())
            .flat_map(Address::parts)
            .collect()
    }
}
