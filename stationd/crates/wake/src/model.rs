//! The files of a stock model.

use std::path::{Path, PathBuf};
use std::str::FromStr;

use anyhow::{Context, Result};

const STOCK: &str = "/system/vendor/quasar/spotter_models";
/// The models the stock firmware has downloaded since.
const NEWER: &str = "/data/quasar/data/spotter.json";
pub const NET: &str = "acoustic_model.nnet";

/// The folder of the model `kind`, `activation/alisa` or `command`.
pub fn folder(kind: &str) -> PathBuf {
    newer(Path::new(NEWER), kind).unwrap_or_else(|| Path::new(STOCK).join(kind))
}

fn newer(list: &Path, kind: &str) -> Option<PathBuf> {
    #[derive(serde::Deserialize)]
    struct List {
        models: Vec<Entry>,
    }
    #[derive(serde::Deserialize)]
    struct Entry {
        #[serde(default, rename = "type")]
        kind: String,
        #[serde(default)]
        path: PathBuf,
    }
    let list: List = serde_json::from_slice(&std::fs::read(list).ok()?).ok()?;
    list.models
        .into_iter()
        .find_map(|m| (m.kind == kind && m.path.join(NET).is_file()).then_some(m.path))
}

pub fn read(dir: &Path, name: &str) -> Result<Vec<u8>> {
    let path = dir.join(name);
    std::fs::read(&path).with_context(|| path.display().to_string())
}

/// `flags.txt`: a key and its value on each line.
pub struct Flags(String);

impl Flags {
    pub fn read(dir: &Path) -> Result<Self> {
        let text = read(dir, "flags.txt")?;
        Ok(Self(String::from_utf8_lossy(&text).into_owned()))
    }

    pub fn text(&self, key: &str) -> Result<&str> {
        self.0
            .lines()
            .find_map(|l| l.strip_prefix(key)?.strip_prefix(' '))
            .map(str::trim)
            .with_context(|| format!("no {key} in flags.txt"))
    }

    /// The first of the values that colons separate.
    pub fn get<T: FromStr>(&self, key: &str) -> Result<T> {
        let value = self.text(key)?;
        value
            .split(':')
            .next()
            .and_then(|v| v.parse().ok())
            .with_context(|| format!("bad {key} in flags.txt: {value}"))
    }
}

#[cfg(test)]
impl From<&str> for Flags {
    fn from(text: &str) -> Self {
        Self(text.to_owned())
    }
}

#[cfg(test)]
mod tests {
    use stationd_helpers::testing::temp_dir;

    use super::*;

    #[test]
    fn a_downloaded_model_replaces_the_stock_one() {
        let dir = temp_dir("spotter");
        let list = dir.join("spotter.json");
        assert_eq!(newer(&list, "activation/alisa"), None);
        let (here, gone) = (dir.join("here"), dir.join("gone"));
        std::fs::create_dir(&here).unwrap();
        std::fs::write(here.join(NET), b"").unwrap();
        let models = serde_json::json!({"models": [
            {"type": "activation/alisa", "path": gone},
            {"type": "activation/alisa", "path": here},
            {"type": "command", "path": gone},
        ]});
        std::fs::write(&list, models.to_string()).unwrap();
        assert_eq!(newer(&list, "activation/alisa"), Some(here));
        assert_eq!(newer(&list, "activation/yandex"), None);
        assert_eq!(newer(&list, "command"), None, "its folder is gone");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn flags_are_told_by_the_whole_key() {
        let flags =
            Flags::from("subthresholds 0.45\nthresholds 0.74 \nfeat-pipeline\nw-smooth 8:4\n");
        assert_eq!(flags.text("thresholds").unwrap(), "0.74");
        assert_eq!(flags.get::<f32>("thresholds").unwrap(), 0.74);
        assert_eq!(flags.get::<usize>("w-smooth").unwrap(), 8);
        assert!(flags.get::<usize>("thresholds").is_err());
        assert!(flags.text("feat").is_err());
    }
}
