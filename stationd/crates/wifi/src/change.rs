//! A change of the known networks asked for in the panel or on the setup
//! page.

use anyhow::{Context, Result};
use serde::Deserialize;

use crate::system::System;
use crate::wpa::{Network, Supplicant};

const PRIORITY_RANGE: std::ops::RangeInclusive<i32> = -100_000..=100_000;
/// A WPA passphrase: 8 to 63 printable ASCII characters.
const PASSPHRASE: std::ops::RangeInclusive<usize> = 8..=63;
const SSID_MAX: usize = 32;

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum Change {
    /// Adds a network, or changes the one `id`; without `id` a network of
    /// the same name is changed rather than added twice. A password left
    /// out stays as it was; an empty one makes the network open.
    Save {
        #[serde(default)]
        id: Option<u32>,
        ssid: String,
        #[serde(default)]
        password: Option<String>,
        #[serde(default)]
        priority: Option<i32>,
        /// Switch to it now, and take it all back if that fails. Of no
        /// effect on the network joined: a new name or password of that
        /// one is always tried.
        #[serde(default)]
        connect: bool,
    },
    Remove {
        id: u32,
    },
    Connect {
        id: u32,
    },
}

impl Change {
    /// Refuses what wpa_supplicant would refuse, or what would break the
    /// line a request is.
    pub fn check(&self) -> Result<(), String> {
        let Self::Save {
            ssid,
            password,
            priority,
            ..
        } = self
        else {
            return Ok(());
        };
        if ssid.is_empty() || ssid.len() > SSID_MAX {
            return Err(format!("имя сети — от 1 до {SSID_MAX} байт"));
        }
        if let Some(p) = password
            && !p.is_empty()
            && !(PASSPHRASE.contains(&p.len()) && p.bytes().all(|b| (0x20..0x7f).contains(&b)))
        {
            return Err("пароль — от 8 до 63 латинских букв, цифр и знаков".into());
        }
        if priority.is_some_and(|p| !PRIORITY_RANGE.contains(&p)) {
            return Err("приоритет вне пределов".into());
        }
        Ok(())
    }

    /// The network it is about, none for one to add.
    pub fn target<'a>(&self, networks: &'a [Network]) -> Result<Option<&'a Network>, String> {
        let id = match self {
            Self::Save { id: None, ssid, .. } => {
                let same = |n: &&Network| n.ssid == *ssid && n.bssid.is_none();
                return Ok(networks.iter().find(same));
            }
            Self::Save { id: Some(id), .. } | Self::Remove { id } | Self::Connect { id } => *id,
        };
        match networks.iter().find(|n| n.id == id) {
            Some(target) => Ok(Some(target)),
            None => Err(format!("нет сети {id}")),
        }
    }
}

/// What a change must be tried for before it is saved.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Trial {
    /// Nothing to wait for: saved at once.
    None,
    /// Any known network.
    Any,
    Network(u32),
}

impl<S: System> Supplicant<S> {
    /// Makes `change` of `target` in wpa_supplicant's memory and says what
    /// to wait for.
    pub async fn apply(
        &self,
        change: &Change,
        target: Option<&Network>,
        networks: &[Network],
    ) -> Result<Trial> {
        match change {
            Change::Save {
                ssid,
                password,
                priority,
                connect,
                ..
            } => {
                let id = match target {
                    Some(n) => n.id,
                    None => self.add().await?,
                };
                let open = target.is_none().then_some("");
                let edited = self
                    .edit(id, target, ssid, password.as_deref().or(open))
                    .await?;
                let new = || target.is_none().then(|| place(networks, *connect));
                if let Some(priority) = priority.or_else(new) {
                    self.set(id, "priority", &priority.to_string()).await?;
                }
                self.ok(&format!("ENABLE_NETWORK {id} no-connect")).await?;
                if !target.is_some_and(|n| n.current) {
                    return if *connect {
                        self.select(id).await
                    } else {
                        Ok(Trial::None)
                    };
                }
                if !edited {
                    return Ok(Trial::None);
                }
                // SELECT_NETWORK does nothing while it is joined: the old
                // password would pass for the new one.
                self.ok(&format!("DISABLE_NETWORK {id}")).await?;
                self.select(id).await
            }
            Change::Remove { id } => {
                self.ok(&format!("REMOVE_NETWORK {id}")).await?;
                let current = target.is_some_and(|n| n.current);
                Ok(if current { Trial::Any } else { Trial::None })
            }
            Change::Connect { id } => self.select(*id).await,
        }
    }

    async fn add(&self) -> Result<u32> {
        let reply = self.system.request("ADD_NETWORK").await?;
        let id = reply.trim().parse().context("ADD_NETWORK")?;
        // Else a hidden network is never found.
        self.set(id, "scan_ssid", "1").await?;
        Ok(id)
    }

    /// Sets a new name or password; whether there was one.
    async fn edit(
        &self,
        id: u32,
        target: Option<&Network>,
        ssid: &str,
        password: Option<&str>,
    ) -> Result<bool> {
        let renamed = target.is_none_or(|n| n.ssid != ssid);
        if renamed {
            self.set(id, "ssid", &hex(ssid.as_bytes())).await?;
        }
        if let Some(password) = password {
            self.set_password(id, password).await?;
        }
        Ok(renamed || password.is_some())
    }

    async fn select(&self, id: u32) -> Result<Trial> {
        self.ok(&format!("SELECT_NETWORK {id}")).await?;
        Ok(Trial::Network(id))
    }

    /// Enables again what `SELECT_NETWORK` disabled of `networks`.
    pub async fn enable(&self, networks: &[Network]) {
        for n in networks.iter().filter(|n| !n.disabled) {
            // One that cannot be is left out; the change itself stands.
            let _ = self
                .ok(&format!("ENABLE_NETWORK {} no-connect", n.id))
                .await;
        }
    }

    async fn set(&self, id: u32, field: &str, value: &str) -> Result<()> {
        self.ok(&format!("SET_NETWORK {id} {field} {value}")).await
    }

    async fn set_password(&self, id: u32, password: &str) -> Result<()> {
        if password.is_empty() {
            return self.set(id, "key_mgmt", "NONE").await;
        }
        // As the stock setup saved them: WPA2 and WPA3 alike.
        self.set(id, "psk", &format!("\"{password}\"")).await?;
        self.set(id, "key_mgmt", "WPA-PSK SAE").await?;
        self.set(id, "ieee80211w", "1").await
    }
}

/// The priority of a new network. One that is not tried now goes last:
/// preferred at the next boot, it could take the speaker away for good.
fn place(known: &[Network], tried: bool) -> i32 {
    let known = known.iter().map(|n| n.priority);
    if tried {
        known.max().unwrap_or(0).saturating_add(1)
    } else {
        known.min().unwrap_or(0).saturating_sub(1)
    }
}

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
pub fn save(ssid: &str, password: Option<&str>) -> Change {
    Change::Save {
        id: None,
        ssid: ssid.into(),
        password: password.map(String::from),
        priority: None,
        connect: false,
    }
}

#[cfg(test)]
mod tests {
    use stationd_helpers::lock;

    use super::*;
    use crate::fake;

    async fn apply(wpa: &Supplicant<fake::Fake>, change: &Change) -> Trial {
        let networks = wpa.networks().await.unwrap();
        let target = change.target(&networks).unwrap();
        wpa.apply(change, target, &networks).await.unwrap()
    }

    #[test]
    fn refuses_what_would_break_a_request() {
        assert!(save("Дом", Some("12345678")).check().is_ok());
        assert!(save("Дом", Some("")).check().is_ok());
        assert!(save("Дом", Some("1234567")).check().is_err());
        assert!(save("Дом", Some("12345678\nSAVE_CONFIG")).check().is_err());
        assert!(save("", None).check().is_err());
        assert!(save(&"x".repeat(33), None).check().is_err());
    }

    #[tokio::test]
    async fn a_new_network_goes_first_once_tried_and_may_be_hidden() {
        let wpa = fake::wpa(&[("Old", "oldpass1")], &[("Old", "oldpass1")]);
        assert_eq!(
            apply(&wpa, &save("New", Some("newpass1"))).await,
            Trial::None
        );
        let new = lock(&wpa.system).held[&1].clone();
        for (field, value) in [
            ("ssid", "4e6577"),
            ("scan_ssid", "1"),
            ("priority", "-1"),
            ("key_mgmt", "WPA-PSK SAE"),
        ] {
            assert_eq!(new.fields[field], value);
        }
        assert!(!new.disabled);

        let mut now = save("Now", Some("newpass1"));
        if let Change::Save { connect, .. } = &mut now {
            *connect = true;
        }
        assert_eq!(apply(&wpa, &now).await, Trial::Network(2));
        assert_eq!(lock(&wpa.system).held[&2].fields["priority"], "1");
    }

    #[tokio::test]
    async fn the_same_name_is_changed_not_added() {
        let wpa = fake::wpa(&[("Home", "oldpass1")], &[("Home", "newpass1")]);
        let change = save("Home", Some("newpass1"));
        assert_eq!(apply(&wpa, &change).await, Trial::None, "not joined");
        assert_eq!(wpa.networks().await.unwrap().len(), 1);
        assert!(wpa.status().await.unwrap().connected());
    }

    #[tokio::test]
    async fn the_network_joined_is_tried_only_with_a_new_name_or_password() {
        let known = [("Home", "homepass")];
        let edit = |ssid: &str, password: Option<&str>| Change::Save {
            id: Some(0),
            ssid: ssid.into(),
            password: password.map(String::from),
            priority: Some(5),
            connect: true,
        };
        for (change, trial) in [
            (edit("Home", None), Trial::None),
            (edit("Home", Some("otherpass")), Trial::Network(0)),
            (edit("House", None), Trial::Network(0)),
        ] {
            let wpa = fake::wpa(&known, &known);
            assert_eq!(apply(&wpa, &change).await, trial, "{change:?}");
            let joined = wpa.status().await.unwrap().connected();
            assert_eq!(joined, trial == Trial::None);
        }
    }

    #[tokio::test]
    async fn removing_is_tried_only_for_the_network_joined() {
        let wpa = fake::wpa(
            &[("A", "password"), ("B", "password")],
            &[("A", "password")],
        );
        assert_eq!(apply(&wpa, &Change::Remove { id: 0 }).await, Trial::Any);
        assert!(!wpa.status().await.unwrap().associated());
        wpa.revert().await.unwrap();
        assert_eq!(wpa.status().await.unwrap().id, Some(0));
        assert_eq!(apply(&wpa, &Change::Remove { id: 1 }).await, Trial::None);
    }
}
