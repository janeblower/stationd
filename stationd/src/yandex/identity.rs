//! Hardware identity for Yandex Station devices: `device_id`, `chip_id`,
//! `device_type`, `software_version`, `localization`, `uuid`, and read-only
//! access to Amlogic `unifykeys` (`deviceid`, `key_blob`).

use std::io;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use ring::digest::{SHA256, digest};

use crate::platform::profile;

pub const CMDLINE_PATH: &str = "/proc/cmdline";
pub const UNIFYKEYS_DIR: &str = "/sys/class/unifykeys";
pub const CHIPID_PATH: &str = "/sys/class/aml_info/chipid";
pub const DEFAULT_SOFTWARE_VERSION: &str = "0.369.1.46.4778262442.20261013.297";

/// Resolved device identity used across `auth`, `backend`, `uniproxy`, and `glagol`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceIdentity {
    pub device_id: String,
    pub device_type: String,
    pub manufacturer: String,
    pub software_version: String,
    pub os: String,
    pub os_version: String,
    pub app_id: String,
    pub app_version: String,
    pub localization: String,
    pub uuid: String,
    pub chip_id: Option<String>,
}

impl DeviceIdentity {
    /// Loads hardware identity from standard system paths, using `software_version`
    /// as fallback if `/etc/os-release` does not override it.
    pub fn load(software_version: &str, data_dir: &Path) -> Result<Self> {
        Self::load_from(
            Path::new(CMDLINE_PATH),
            Path::new(UNIFYKEYS_DIR),
            Path::new(CHIPID_PATH),
            data_dir,
            profile::active().device_type,
            software_version,
        )
    }

    pub fn load_from(
        cmdline_path: &Path,
        unifykeys_dir: &Path,
        chipid_path: &Path,
        data_dir: &Path,
        device_type: &str,
        software_version: &str,
    ) -> Result<Self> {
        let device_id = read_device_id(cmdline_path, unifykeys_dir)
            .context("cannot determine Yandex device_id")?;
        let chip_id = std::fs::read_to_string(chipid_path)
            .ok()
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty());
        let localization = std::fs::read_to_string(data_dir.join("localization"))
            .ok()
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "ru".into());
        let uuid = load_or_derive_uuid(data_dir, &device_id);
        Ok(Self {
            device_id,
            device_type: device_type.to_owned(),
            manufacturer: "Yandex".into(),
            software_version: software_version.to_owned(),
            os: "Linux".into(),
            os_version: "1.0".into(),
            app_id: "aliced".into(),
            app_version: "1.0".into(),
            localization,
            uuid,
            chip_id,
        })
    }
}

/// Parses `deviceid=` or `androidboot.serialno=` from kernel cmdline, falling
/// back to Amlogic `unifykeys/deviceid`.
pub fn read_device_id(cmdline_path: &Path, unifykeys_dir: &Path) -> Result<String> {
    if let Ok(cmdline) = std::fs::read_to_string(cmdline_path)
        && let Some(id) = parse_cmdline_device_id(&cmdline)
    {
        return Ok(id);
    }
    let raw = read_unifykey(unifykeys_dir, "deviceid")?;
    let id = String::from_utf8_lossy(&raw)
        .trim_matches(|c: char| c.is_ascii_control() || c.is_whitespace())
        .to_owned();
    if id.is_empty() {
        bail!("unifykeys deviceid is empty");
    }
    Ok(id)
}

pub fn parse_cmdline_device_id(cmdline: &str) -> Option<String> {
    for prefix in ["deviceid=", "androidboot.serialno=", "quasar.device_id="] {
        for token in cmdline.split_whitespace() {
            if let Some(val) = token.strip_prefix(prefix) {
                let val = val.trim();
                if !val.is_empty() {
                    return Some(val.to_owned());
                }
            }
        }
    }
    None
}

/// RAII guard for `/sys/class/unifykeys/lock`: writes `1` on creation and
/// always writes `0` on drop.
struct UnifyKeysLock {
    lock_path: PathBuf,
}

impl UnifyKeysLock {
    fn acquire(dir: &Path) -> io::Result<Self> {
        let lock_path = dir.join("lock");
        std::fs::write(&lock_path, "1")?;
        Ok(Self { lock_path })
    }
}

impl Drop for UnifyKeysLock {
    fn drop(&mut self) {
        let _ = std::fs::write(&self.lock_path, "0");
    }
}

/// Safely reads a key from `/sys/class/unifykeys` using the kernel lock
/// protocol (`lock=1`, `name=<key>`, check `exist == "exist"`, read `read`,
/// `lock=0` via Drop). Never writes to key storage.
pub fn read_unifykey(unifykeys_dir: &Path, key_name: &str) -> Result<Vec<u8>> {
    let _guard = UnifyKeysLock::acquire(unifykeys_dir)
        .with_context(|| format!("acquire {}", unifykeys_dir.join("lock").display()))?;
    std::fs::write(unifykeys_dir.join("name"), key_name)
        .with_context(|| format!("select unifykey {key_name}"))?;
    let exist = std::fs::read_to_string(unifykeys_dir.join("exist"))
        .with_context(|| format!("check unifykey {key_name} existence"))?;
    if exist.trim() != "exist" {
        bail!(
            "unifykey {key_name} does not exist (status: {})",
            exist.trim()
        );
    }
    std::fs::read(unifykeys_dir.join("read")).with_context(|| format!("read unifykey {key_name}"))
}

/// Deterministic 32-hex SpeechKit UUID derived from `device_id`, or read from
/// `data_dir/stationd_uuid` if present.
pub fn load_or_derive_uuid(data_dir: &Path, device_id: &str) -> String {
    let path = data_dir.join("stationd_uuid");
    if let Ok(existing) = std::fs::read_to_string(&path) {
        let trimmed = existing.trim();
        if trimmed.len() == 32 && trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
            return trimmed.to_ascii_lowercase();
        }
    }
    derive_uuid(device_id)
}

pub fn derive_uuid(device_id: &str) -> String {
    let hash = digest(
        &SHA256,
        format!("yandex-stationd-uuid:{device_id}").as_bytes(),
    );
    let mut out = String::with_capacity(32);
    for b in &hash.as_ref()[..16] {
        use std::fmt::Write;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_device_id_from_kernel_cmdline() {
        let cmdline =
            "root=/dev/ubiblock0_0 console=ttyS0,115200 androidboot.serialno=L00TDT400B0VCB quiet";
        assert_eq!(
            parse_cmdline_device_id(cmdline).as_deref(),
            Some("L00TDT400B0VCB")
        );
        let cmdline2 = "deviceid=DEV12345 foo=bar";
        assert_eq!(
            parse_cmdline_device_id(cmdline2).as_deref(),
            Some("DEV12345")
        );
        assert_eq!(parse_cmdline_device_id("quiet splash"), None);
    }

    #[test]
    fn unifykeys_read_acquires_and_releases_lock_even_on_missing_key() {
        let dir = std::env::temp_dir().join(format!("stationd-uk-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("lock"), "0").unwrap();
        std::fs::write(dir.join("exist"), "exist\n").unwrap();
        std::fs::write(dir.join("read"), b"L00TDT400B0VCB\0").unwrap();

        let bytes = read_unifykey(&dir, "deviceid").unwrap();
        assert_eq!(bytes, b"L00TDT400B0VCB\0");
        assert_eq!(
            std::fs::read_to_string(dir.join("name")).unwrap(),
            "deviceid"
        );
        assert_eq!(std::fs::read_to_string(dir.join("lock")).unwrap(), "0");

        std::fs::write(dir.join("exist"), "none\n").unwrap();
        assert!(read_unifykey(&dir, "missing").is_err());
        assert_eq!(
            std::fs::read_to_string(dir.join("lock")).unwrap(),
            "0",
            "lock released on error"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn loads_full_identity_with_deterministic_uuid() {
        let dir = std::env::temp_dir().join(format!("stationd-id-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let cmdline = dir.join("cmdline");
        let chipid = dir.join("chipid");
        std::fs::write(&cmdline, "androidboot.serialno=L00TDT400B0VCB").unwrap();
        std::fs::write(&chipid, "250b0200deadbeef\n").unwrap();

        let id = DeviceIdentity::load_from(
            &cmdline,
            &dir.join("no-uk"),
            &chipid,
            &dir,
            "yandexmicro",
            DEFAULT_SOFTWARE_VERSION,
        )
        .unwrap();
        assert_eq!(id.device_id, "L00TDT400B0VCB");
        assert_eq!(id.device_type, "yandexmicro");
        assert_eq!(id.chip_id.as_deref(), Some("250b0200deadbeef"));
        assert_eq!(id.uuid.len(), 32);
        assert_eq!(id.uuid, derive_uuid("L00TDT400B0VCB"));
        let _ = std::fs::remove_dir_all(dir);
    }
}
