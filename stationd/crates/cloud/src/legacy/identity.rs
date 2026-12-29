//! Hardware identity for Yandex Station devices: `device_id`,
//! `device_type`, `software_version`, `uuid`, and read-only access to Amlogic
//! `unifykeys` (`deviceid`).

use std::io;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use ring::digest::{SHA256, digest};

use crate::legacy::YandexConfig;
use crate::legacy::uniproxy_proto::{YANDEXMICRO_EXPERIMENTS, YANDEXMICRO_SUPPORTED_FEATURES};
use stationd_core::legacy::profile::{self, HardwareSpec, ResolvedModel};

pub const CMDLINE_PATH: &str = "/proc/cmdline";
pub const UNIFYKEYS_DIR: &str = "/sys/class/unifykeys";
const YANDEXMICRO_SOFTWARE_VERSION: &str = "0.369.1.46.4778262442.20261013.297";
const YANDEXMICRO_DEVICE_NAME: &str = "Яндекс.Станция Лайт";

/// Resolved device identity used across `auth`, `backend`, `uniproxy`, and `glagol`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DeviceIdentity {
    pub device_id: String,
    pub device_type: String,
    pub manufacturer: String,
    pub software_version: String,
    pub os: String,
    pub os_version: String,
    pub app_id: String,
    pub app_version: String,
    pub uuid: String,
    pub device_name: String,
    pub supported_features: Vec<String>,
    pub experiments: Vec<String>,
}

impl DeviceIdentity {
    /// Loads hardware identity from standard system paths and `cfg`.
    pub fn load(cfg: &YandexConfig, data_dir: &Path) -> Result<Self> {
        Self::load_from(
            Path::new(CMDLINE_PATH),
            Path::new(UNIFYKEYS_DIR),
            data_dir,
            profile::active(),
            cfg,
        )
    }

    pub fn load_from(
        cmdline_path: &Path,
        unifykeys_dir: &Path,
        data_dir: &Path,
        hw: &HardwareSpec,
        cfg: &YandexConfig,
    ) -> Result<Self> {
        let owned = |list: &[&str]| list.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        let software_version = known(hw, "software_version", &cfg.software_version, || {
            YANDEXMICRO_SOFTWARE_VERSION.into()
        })?;
        let device_name = known(hw, "device_name", &cfg.device_name, || {
            YANDEXMICRO_DEVICE_NAME.into()
        })?;
        let supported_features = known(hw, "supported_features", &cfg.supported_features, || {
            owned(YANDEXMICRO_SUPPORTED_FEATURES)
        })?;
        let experiments = known(hw, "experiments", &cfg.experiments, || {
            owned(YANDEXMICRO_EXPERIMENTS)
        })?;
        let device_id = read_device_id(cmdline_path, unifykeys_dir)
            .context("cannot determine Yandex device_id")?;
        let uuid = load_or_derive_uuid(data_dir, &device_id);
        Ok(Self {
            device_id,
            device_type: hw.device_type.to_owned(),
            manufacturer: "Yandex".into(),
            software_version,
            os: "Linux".into(),
            os_version: "1.0".into(),
            app_id: "aliced".into(),
            app_version: "1.0".into(),
            uuid,
            device_name,
            supported_features,
            experiments,
        })
    }
}

/// The configured value, else the one Station Lite's firmware reports; for
/// other speakers none is known, and a wrong one would misname the device.
fn known<T: Clone>(
    hw: &HardwareSpec,
    field: &str,
    configured: &Option<T>,
    lite: impl FnOnce() -> T,
) -> Result<T> {
    match (configured, hw.model) {
        (Some(value), _) => Ok(value.clone()),
        (None, ResolvedModel::YandexMicro) => Ok(lite()),
        (None, ResolvedModel::Cucumber) => bail!(
            "yandex.{field}: no default for {}, set it in the config",
            hw.device_type
        ),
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
            "root=/dev/ubiblock0_0 console=ttyS0,115200 androidboot.serialno=L00TEST0000001 quiet";
        assert_eq!(
            parse_cmdline_device_id(cmdline).as_deref(),
            Some("L00TEST0000001")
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
        std::fs::write(dir.join("read"), b"L00TEST0000001\0").unwrap();

        let bytes = read_unifykey(&dir, "deviceid").unwrap();
        assert_eq!(bytes, b"L00TEST0000001\0");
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
        std::fs::write(&cmdline, "androidboot.serialno=L00TEST0000001").unwrap();

        let id = DeviceIdentity::load_from(
            &cmdline,
            &dir.join("no-uk"),
            &dir,
            &profile::YANDEXMICRO,
            &YandexConfig::default(),
        )
        .unwrap();
        assert_eq!(id.device_id, "L00TEST0000001");
        assert_eq!(id.device_type, "yandexmicro");
        assert_eq!(id.uuid.len(), 32);
        assert_eq!(id.uuid, derive_uuid("L00TEST0000001"));
        assert_eq!(id.device_name, YANDEXMICRO_DEVICE_NAME);

        let midi = |cfg: &YandexConfig| {
            let hw = &profile::CUCUMBER;
            DeviceIdentity::load_from(&cmdline, &dir.join("no-uk"), &dir, hw, cfg)
        };
        let err = midi(&YandexConfig::default()).unwrap_err().to_string();
        assert!(err.contains("yandex.software_version"), "{err}");
        let id = midi(&YandexConfig {
            software_version: Some("1.2".into()),
            device_name: Some("Миди".into()),
            supported_features: Some(vec!["audio_client".into()]),
            experiments: Some(Vec::new()),
            ..YandexConfig::default()
        })
        .unwrap();
        assert_eq!(id.device_type, "cucumber");
        assert_eq!(id.software_version, "1.2");
        let _ = std::fs::remove_dir_all(dir);
    }
}
