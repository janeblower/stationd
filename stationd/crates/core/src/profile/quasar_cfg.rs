//! What the stock firmware's `quasar.cfg` says of the speaker.

use std::collections::BTreeMap;

use serde_json::{Value, json};
use stationd_helpers::json::merge;

/// Paths in a profile and in the file. What the file does not have stays as
/// it is in the profile.
const KEYS: [(&str, &str); 10] = [
    ("name", "/patterns/DEVICE_NAME"),
    ("firmware", "/common/softwareVersion"),
    ("mic.preset", "/audiod/audioDevice/vqe/preset"),
    ("stock.app_id", "/aliced/app_id"),
    ("stock.app_version", "/aliced/app_version"),
    ("stock.manufacturer", "/common/device_manufacturer"),
    ("stock.os", "/common/os"),
    ("stock.os_version", "/common/os_version"),
    ("stock.experiments", "/aliced/experiments"),
    ("stock.api_key", "/aliced/apiKey"),
];

pub(super) fn model(cfg: &Value) -> Option<&str> {
    cfg.pointer("/common/deviceType")?.as_str()
}

/// The layer of a profile the file makes.
pub(super) fn patch(cfg: &Value) -> Value {
    let known = KEYS
        .iter()
        .filter_map(|(to, from)| Some((*to, cfg.pointer(from)?.clone())));
    let made = [
        ("stock.x_client", client(cfg, "xToken")),
        ("stock.auth_client", client(cfg, "authToken")),
        ("volume_map", volume_map(cfg)),
        ("smart_volume", smart_volume(cfg)),
    ];
    let made = made.into_iter().filter_map(|(to, v)| Some((to, v?)));
    let mut patch = json!({});
    for (to, value) in known.chain(made).filter(|(_, v)| !v.is_null()) {
        merge(&mut patch, &nest(to, value));
    }
    patch
}

/// The wiring of a model nobody described: every channel the firmware
/// records, from the default device.
pub(super) fn guess(cfg: &Value, streams: &Value) -> Value {
    let mut patch = json!({});
    if let Some(name) = cfg.pointer("/patterns/DEVICE_NAME") {
        merge(&mut patch, &nest("title", name.clone()));
    }
    let count = |key| cfg.pointer("/audiod/audioDevice")?.get(key)?.as_u64();
    if let (Some(mics), Some(speakers)) = (count("micChannels"), count("spkChannels")) {
        let channels = mics + speakers;
        let mut streams = streams.clone();
        streams[0]["channels"] = channels.into();
        streams[0]["take"] = (0..channels).collect();
        merge(&mut patch, &nest("mic.streams", streams));
    }
    patch
}

fn nest(path: &str, value: Value) -> Value {
    path.rsplit('.').fold(value, |v, key| json!({ key: v }))
}

fn client(cfg: &Value, token: &str) -> Option<Value> {
    let part = |what| cfg.pointer(&format!("/authd/{token}Client{what}"));
    Some(json!([part("Id")?, part("Secret")?]))
}

/// `platformToAlsaMap` is JSON inside a string.
fn volume_map(cfg: &Value) -> Option<Value> {
    let map = cfg.pointer("/volume_capability/volume_manager_settings/platformToAlsaMap")?;
    let points: BTreeMap<u32, u32> = match map {
        Value::String(text) => serde_json::from_str(text).ok()?,
        map => serde_json::from_value(map.clone()).ok()?,
    };
    (points.len() > 1).then(|| {
        points
            .into_iter()
            .map(|(v, alsa)| json!([v, alsa]))
            .collect()
    })
}

fn smart_volume(cfg: &Value) -> Option<Value> {
    let smart = cfg.get("smart_volume")?;
    let rules = |step: &Value| -> Option<Value> {
        let to = step.get("to")?.as_array()?;
        let rules: Vec<Value> = to
            .iter()
            .map(|rule| json!([rule["upperThresh"], rule["vol"]]))
            .collect();
        Some(json!([step.get("from")?, rules]))
    };
    let steps = smart.get("percentThresholds")?.as_array()?;
    let thresholds: Option<Vec<Value>> = steps.iter().map(rules).collect();
    Some(json!({"spl_shift": smart.get("splCalibShift")?, "thresholds": thresholds?}))
}
