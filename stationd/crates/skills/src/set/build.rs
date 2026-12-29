//! A tool set made of the folders and of what the user has set for them.

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};

use stationd_helpers::lock;

use super::{Deps, Skill, Tool, ToolSet, Typed};
use crate::catalog::Catalog;
use crate::connection::{Address, Connection};
use crate::folder::Folder;
use crate::manifest::{Field, FieldKind};
use crate::values::{Values, fill, secret, settings};

impl Typed<'_> {
    fn secret(&self, folder: &Folder, key: &str) -> Option<String> {
        let own = self.secrets.get(key).filter(|_| self.folder == folder.id);
        own.map(|s| s.expose().trim().to_owned())
            .filter(|s| !s.is_empty())
    }
}

impl ToolSet {
    /// `old` is the set in use, whose sessions and stores live on. With `typed`
    /// the new set is only a trial: a saved secret does not go to an address it
    /// was not saved for.
    pub(crate) fn build(
        catalog: Arc<Catalog>,
        values: Values,
        deps: Deps,
        old: &Self,
        typed: Option<&Typed<'_>>,
    ) -> Self {
        let mut set = Self {
            settings: catalog
                .folders
                .iter()
                .map(|f| (f.id.clone(), settings(f, values.integrations.get(&f.id))))
                .collect(),
            stores: catalog
                .folders
                .iter()
                .map(|f| (f.id.clone(), old.store(&f.id)))
                .collect(),
            catalog,
            values,
            deps: Some(deps),
            ..Self::default()
        };
        set.find_missing(typed);
        set.add_skills();
        set.add_connections(old, typed);
        set.add_tools();
        set.add_routes();
        set.keep_definitions(old);
        set
    }

    fn find_missing(&mut self, typed: Option<&Typed<'_>>) {
        for folder in &self.catalog.folders {
            let settings = &self.settings[&folder.id];
            let empty = |f: &&Field| match f.kind {
                FieldKind::Secret => self.secret(folder, &f.key, typed).is_none(),
                _ => settings[&f.key].is_null() || settings[&f.key] == "",
            };
            let mut required = folder.manifest.fields.iter().filter(|f| f.required);
            if let Some(field) = required.find(empty) {
                self.missing.insert(folder.id.clone(), field.title.clone());
            }
        }
    }

    /// The secret being typed in, else the saved one.
    fn secret(&self, folder: &Folder, key: &str, typed: Option<&Typed<'_>>) -> Option<String> {
        let given = typed.and_then(|t| t.secret(folder, key));
        given.or_else(|| secret(&self.deps.as_ref()?.dir, &folder.id, key))
    }

    /// The switches that are on, of the folders that are filled in.
    fn add_skills(&mut self) {
        let ready = |f: &&Arc<Folder>| !self.missing.contains_key(&f.id);
        for folder in self.catalog.folders.iter().filter(ready) {
            for (id, s) in &folder.manifest.skills {
                if !self.values.is_on(id, s) {
                    continue;
                }
                let settings = &self.settings[&folder.id];
                let domains = s.ha_domains.iter().flat_map(|d| fill(d, settings));
                self.skills.push(Skill {
                    id: id.clone(),
                    tools: s.tools.clone(),
                    ha_domains: domains.collect(),
                    prompt: folder.prompt(id).map(str::to_owned),
                });
            }
        }
    }

    fn add_connections(&mut self, old: &Self, typed: Option<&Typed<'_>>) {
        // The exposure to Assist is about devices, not about lists or phones.
        let devices = self.skills.iter().filter(|s| s.lists("ha_call"));
        let domains: BTreeSet<&String> = devices.flat_map(|s| &s.ha_domains).collect();
        let domains: Vec<String> = domains.into_iter().cloned().collect();
        for folder in &self.catalog.folders {
            let settings = &self.settings[&folder.id];
            for (id, spec) in &folder.manifest.connections {
                let before = old.connections.get(id);
                let secret = spec.auth.as_ref().map(|auth| {
                    let key = &auth.secret;
                    let title = || title_of(folder, key);
                    let secret = self.secret(folder, key, typed);
                    let secret = secret.ok_or_else(|| format!("не заполнено: {}", title()))?;
                    let given = typed.is_none_or(|t| t.secret(folder, key).is_some());
                    let known = before.and_then(|c| c.address.as_ref());
                    if !given && known != Address::new(spec, settings).ok().as_ref() {
                        return Err(format!("адрес изменился, введите ещё раз: {}", title()));
                    }
                    Ok(secret)
                });
                let connection = Connection::open(id, spec, settings, secret, &domains, before);
                self.connections.insert(id.clone(), connection);
            }
        }
    }

    fn add_tools(&mut self) {
        for folder in &self.catalog.folders {
            for (name, t) in &folder.manifest.tools {
                self.tools.insert(name.clone(), Tool::new(name, t, folder));
            }
        }
    }

    /// Routes of the same name are one; what they are about is said once.
    fn add_routes(&mut self) {
        for folder in &self.catalog.folders {
            self.rules.extend(folder.rules.iter().cloned());
            for (id, part) in &folder.routes {
                let route = self.routes.entry(id.clone()).or_default();
                if route.about.is_empty() {
                    route.about.clone_from(&part.about);
                } else if !route.about.contains(&part.about) {
                    route.about = format!("{}; {}", route.about, part.about);
                }
                let new = part.skills.iter().filter(|s| !route.skills.contains(s));
                let new: Vec<String> = new.cloned().collect();
                route.skills.extend(new);
                route.call = route.call.take().or_else(|| part.call.clone());
            }
        }
    }

    /// Until they are asked for anew, for folders that are the same.
    fn keep_definitions(&mut self, old: &Self) {
        let same = |tool: &String| {
            let folder = self.tools.get(tool).and_then(Tool::folder)?;
            let before = old.catalog.folder(&folder.id)?;
            let settings = old.settings.get(&folder.id)?;
            (before.files == folder.files && *settings == self.settings[&folder.id]).then_some(())
        };
        let kept = lock(&old.definitions).clone();
        let kept = kept.into_iter().filter(|(tool, _)| same(tool).is_some());
        self.definitions = Mutex::new(kept.collect());
    }
}

fn title_of(folder: &Folder, key: &str) -> String {
    let field = folder.manifest.fields.iter().find(|f| f.key == key);
    field.map_or_else(|| key.to_owned(), |f| f.title.clone())
}
