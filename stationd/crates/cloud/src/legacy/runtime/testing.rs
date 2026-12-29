//! A runtime with fake hardware.

use std::io;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicU8, Ordering};

use anyhow::Result;
use stationd_core::legacy::schedule::Schedule;
use stationd_core::legacy::{Event, Sounding};
use stationd_hw::legacy::buttons::MicMute;
use stationd_hw::legacy::ring::Ring;
use stationd_player::legacy::bluetooth::{BluetoothController, BluezBus};
use stationd_player::legacy::duck::{Ducker, Mixer};
use stationd_player::legacy::volume::Volume;
use stationd_providers::legacy::config::AliceProvider;
use tokio::sync::{broadcast, mpsc, watch};

use super::state::SharedState;
use super::{Native, YandexDeps};
use crate::glagol::GlagolState;
use crate::keymaster::Signer;
use crate::legacy::YandexConfig;
use crate::legacy::alice::Alice;
use crate::legacy::auth::{AccountInfo, AccountStorage, AccountType, AuthEndpoints, AuthManager};
use crate::legacy::backend::BackendClient;
use crate::legacy::identity::DeviceIdentity;
use crate::legacy::testing::uniproxy;
use crate::legacy::uniproxy::{UniProxyHandle, UniProxySettings};
use crate::proto::client_event::Event as C;

// The assistant's own: a crate cannot depend on one above it.
#[allow(dead_code)]
#[path = "../../../../assistant/src/legacy/station.rs"]
mod station;

struct FakeMixer(Arc<AtomicU8>);
impl Mixer for FakeMixer {
    fn get(&self) -> io::Result<u8> {
        Ok(self.0.load(Ordering::SeqCst))
    }
    fn set(&self, value: u8) -> io::Result<()> {
        self.0.store(value, Ordering::SeqCst);
        Ok(())
    }
}

struct FakeSigner;
impl Signer for FakeSigner {
    fn sign<'a>(
        &'a self,
        _data: &'a [u8],
    ) -> Pin<Box<dyn Future<Output = Result<Vec<u8>>> + Send + 'a>> {
        Box::pin(async { Ok(b"fake-sig".to_vec()) })
    }
}

struct FakeBus;
impl BluezBus for FakeBus {
    fn set_property(&self, _: &str, _: &str, _: &str, _: &str) -> Result<()> {
        Ok(())
    }
    fn call(&self, _: &str, _: &str, _: &str, _: &[&str]) -> Result<String> {
        Ok(String::new())
    }
}

/// A runtime with fake hardware and no session yet.
pub struct Station {
    pub dir: PathBuf,
    pub(super) shared: Arc<SharedState>,
    pub events: broadcast::Receiver<Event>,
    pub follow_up: mpsc::UnboundedReceiver<()>,
}

impl Station {
    #[cfg(test)]
    pub(super) fn new() -> Self {
        Self::at(std::env::temp_dir().join(format!("stationd-rt-{}", uuid::Uuid::new_v4())))
    }

    #[cfg(test)]
    pub(super) fn at(dir: PathBuf) -> Self {
        Self::answering(dir, false)
    }

    pub fn answering(dir: PathBuf, pipeline: bool) -> Self {
        let _ = rustls::crypto::ring::default_provider().install_default();
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("last_vendor_volume"), "6").unwrap();
        std::fs::write(dir.join("is_speaker_muted"), "0").unwrap();
        let acct_path = dir.join("account_storage.dat");
        let storage = AccountStorage {
            accounts: vec![AccountInfo {
                id: 42,
                x_token: "x-rt".into(),
                auth_token: "y0_test".into(),
                refresh_token: "r-rt".into(),
                x_token_expires_at: u64::MAX,
                account_type: AccountType::Owner as i32,
            }],
            active_uid: 42,
        };
        storage.save_atomic(&acct_path).unwrap();

        let mixer_val = Arc::new(AtomicU8::new(100));
        let volume = Arc::new(Volume::new(Box::new(FakeMixer(mixer_val.clone())), &dir));
        let tz = jiff::tz::TimeZone::get("UTC").unwrap();
        let path = Some(dir.join("schedule.json"));
        let schedule = Arc::new(Schedule::load(path, tz).unwrap());
        let speaker = Arc::new(station::Station::new(volume.clone(), schedule.clone()).unwrap());
        let events = speaker.events();
        let ring = Ring::spawn(&dir.join("fb"), &dir, &dir.join("left"), true);
        let ducker = Arc::new(Ducker::new(
            Box::new(FakeMixer(mixer_val.clone())),
            dir.join("duck"),
        ));
        let sounding = Arc::new(Sounding::default());
        let bluetooth = Arc::new(BluetoothController::new(
            Box::new(FakeBus),
            "/org/bluez/hci0",
        ));

        let identity = DeviceIdentity {
            device_id: "L00TEST0000001".into(),
            device_type: "yandexmicro".into(),
            manufacturer: "Yandex".into(),
            software_version: "0.369.1".into(),
            os: "Linux".into(),
            os_version: "1.0".into(),
            app_id: "aliced".into(),
            app_version: "1.0".into(),
            uuid: "0123456789abcdef0123456789abcdef".into(),
            ..DeviceIdentity::default()
        };
        let http = reqwest::Client::new();
        let auth = Arc::new(
            AuthManager::new(
                http.clone(),
                AuthEndpoints::new("Лайт"),
                &identity.device_id,
                &acct_path,
            )
            .unwrap(),
        );
        let backend = Arc::new(BackendClient::new(
            http,
            "http://127.0.0.1:1",
            identity.clone(),
            Arc::new(FakeSigner),
        ));
        let (follow_tx, follow_up) = mpsc::unbounded_channel();
        let mute = Arc::new(MicMute::default());
        let deps = YandexDeps {
            voice: Arc::new(|_| Box::pin(async { Err("no voice".to_owned()) })),
            volume,
            player: speaker.player.clone(),
            speaker,
            schedule,
            ring,
            ducker,
            sounding,
            bluetooth,
            mute,
            follow_up: Some(follow_tx),
            lang: "ru-RU".into(),
            timezone: "UTC".into(),
            schedule_ids: dir.join("yandex-schedule.json"),
            pipeline,
        };
        let shared = SharedState::new(
            YandexConfig::default(),
            identity,
            auth,
            backend,
            deps,
            watch::channel(GlagolState::default()).0,
        );
        Self {
            dir,
            shared: Arc::new(shared),
            events,
            follow_up,
        }
    }

    #[cfg(test)]
    pub(super) async fn connect(&self, addr: std::net::SocketAddr) {
        self.connect_to(format!("ws://{addr}/uni.ws")).await;
    }

    pub async fn connect_to(&self, url: String) {
        let settings = UniProxySettings {
            url,
            ..UniProxySettings::default()
        };
        let (handle, _, _) = UniProxyHandle::connect(
            settings,
            self.shared.identity.clone(),
            self.shared.auth.credentials().unwrap(),
        )
        .await
        .unwrap();
        *self.shared.session.write().await = Some(handle);
    }
}

impl Drop for Station {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// A station whose phrases go along the pipeline, at a cloud that answers
/// each event with `answer`, and the provider that uses its session.
pub async fn pipeline<F>(answer: F) -> (Station, Alice)
where
    F: Fn(&str, &str, &C) -> Vec<Vec<u8>> + Send + Sync + 'static,
{
    let dir = std::env::temp_dir().join(format!("stationd-rt-{}", uuid::Uuid::new_v4()));
    let station = Station::answering(dir, true);
    station.connect_to(uniproxy(answer).await).await;
    let native = Native::default();
    native.started(station.shared.clone());
    let settings = AliceProvider {
        enabled: true,
        ..AliceProvider::new()
    };
    (station, Alice { settings, native })
}
