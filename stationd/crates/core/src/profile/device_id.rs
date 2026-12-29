//! The speaker's serial number, by which the cloud knows it.

use std::path::Path;

use anyhow::{Context, Result, bail};

pub(super) fn read(cmdline: &Path, unifykeys: &Path) -> Result<String> {
    if let Ok(line) = std::fs::read_to_string(cmdline)
        && let Some(id) = in_cmdline(&line)
    {
        return Ok(id.to_owned());
    }
    let raw = unifykey(unifykeys, "deviceid")?;
    let id = String::from_utf8_lossy(&raw)
        .trim_matches(|c: char| c.is_ascii_control() || c.is_whitespace())
        .to_owned();
    if id.is_empty() {
        bail!("unifykeys deviceid is empty");
    }
    Ok(id)
}

fn in_cmdline(line: &str) -> Option<&str> {
    ["deviceid=", "androidboot.serialno=", "quasar.device_id="]
        .into_iter()
        .flat_map(|name| line.split_whitespace().map(move |t| t.strip_prefix(name)))
        .flatten()
        .find(|id| !id.is_empty())
}

/// Writes `1` to the lock and always `0` again: left locked, the key store
/// refuses every other program.
struct Lock<'a>(&'a Path);

impl Drop for Lock<'_> {
    fn drop(&mut self) {
        let _ = std::fs::write(self.0.join("lock"), "0");
    }
}

/// Reads a key by the kernel's protocol; never writes to the store itself.
fn unifykey(dir: &Path, key: &str) -> Result<Vec<u8>> {
    std::fs::write(dir.join("lock"), "1").with_context(|| format!("lock {}", dir.display()))?;
    let _lock = Lock(dir);
    std::fs::write(dir.join("name"), key).with_context(|| format!("select unifykey {key}"))?;
    let exist = std::fs::read_to_string(dir.join("exist"))
        .with_context(|| format!("look for unifykey {key}"))?;
    if exist.trim() != "exist" {
        bail!("no unifykey {key}: {}", exist.trim());
    }
    std::fs::read(dir.join("read")).with_context(|| format!("read unifykey {key}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use stationd_helpers::testing::temp_dir;

    #[test]
    fn the_serial_number_comes_from_the_cmdline_or_the_key_store() {
        let dir = temp_dir("device-id");
        let cmdline = dir.join("cmdline");
        std::fs::write(&cmdline, "ro androidboot.serialno=L00TEST quiet").unwrap();
        assert_eq!(read(&cmdline, &dir).unwrap(), "L00TEST");

        std::fs::write(&cmdline, "ro androidboot.serialno= quiet").unwrap();
        assert!(read(&cmdline, &dir).is_err());
        assert_eq!(std::fs::read_to_string(dir.join("lock")).unwrap(), "0");

        std::fs::write(dir.join("exist"), "exist\n").unwrap();
        std::fs::write(dir.join("read"), "L01TEST\0\n").unwrap();
        assert_eq!(read(&cmdline, &dir).unwrap(), "L01TEST");
        assert_eq!(
            std::fs::read_to_string(dir.join("name")).unwrap(),
            "deviceid"
        );
        assert_eq!(std::fs::read_to_string(dir.join("lock")).unwrap(), "0");
        std::fs::remove_dir_all(dir).unwrap();
    }
}
