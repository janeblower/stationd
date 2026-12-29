//! Finds what keeps Alice from working, without touching anything.

use std::path::Path;
use std::sync::Arc;

use anyhow::Context;
use stationd_core::Profile;
use stationd_helpers::gate::{Gate, HOSTS};

use crate::Report;
use crate::auth::{STORAGE, Storage};
use crate::backend::Backend;
use crate::identity::{Identity, Net};
use crate::keymaster;
use crate::session::Session;

/// Each step is tried even if an earlier one failed, as long as it can be.
pub async fn run(p: &Profile, gate: &Gate) -> Report {
    let mut checks = Vec::new();
    let mut note = |what: &str, result: anyhow::Result<String>| {
        checks.push((what.to_owned(), result.map_err(|err| format!("{err:#}"))));
    };
    for host in HOSTS {
        let dialed = gate.dial(host).await;
        note(
            host,
            dialed.map(|_| "есть соединение".into()).map_err(Into::into),
        );
    }
    let signed = keymaster::sign(Path::new(keymaster::SOCKET), "probe=1").await;
    note("keymaster", signed.map(|_| "подписывает".into()));

    let identity = Identity::of(p);
    note(
        "колонка",
        match &identity {
            Ok(id) => Ok(format!("{}, прошивка {}", id.model, id.firmware)),
            Err(err) => Err(anyhow::anyhow!("{err:#}")),
        },
    );
    let credentials = Storage::load(Path::new(STORAGE))
        .and_then(|s| s.credentials().context("колонка не привязана к аккаунту"));
    note(
        "аккаунт",
        match &credentials {
            Ok(_) => Ok("есть".into()),
            Err(err) => Err(anyhow::anyhow!("{err:#}")),
        },
    );
    if let (Ok(identity), Ok(credentials)) = (identity, credentials) {
        let net = Net::new(gate.clone());
        let session = Session::connect(&net, &identity, &credentials, "UTC").await;
        note("Алиса", session.map(|_| "отвечает".into()));
        let backend = Backend::new(net, Arc::new(identity));
        let config = backend.device_config(&credentials.token).await;
        note("настройки из приложения", config.map(|_| "есть".into()));
    }
    Report { checks }
}
