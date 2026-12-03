//! «Найди телефон»: a critical notification through the Home Assistant
//! companion app, which rings even when the phone is silenced.

use anyhow::bail;
use serde_json::{Value, json};

use super::home::Home;

const PREFIX: &str = "mobile_app_";

/// The `notify.mobile_app_*` services Home Assistant has now.
pub async fn phones(home: &Home) -> anyhow::Result<Vec<String>> {
    Ok(mobile_apps(&home.get("services").await?))
}

fn mobile_apps(services: &Value) -> Vec<String> {
    services
        .as_array()
        .into_iter()
        .flatten()
        .filter(|d| d["domain"] == "notify")
        .filter_map(|d| d["services"].as_object())
        .flat_map(|s| s.keys())
        .filter(|name| name.starts_with(PREFIX))
        .cloned()
        .collect()
}

pub fn definition(phones: &[String]) -> Value {
    json!({"type": "function", "function": {
        "name": "find_phone",
        "description": "Ring the user's phone loudly, even when it is silenced, to find it. \
                        Without a phone named, rings the only one or asks which.",
        "parameters": {"type": "object", "properties": {
            "phone": {"type": "string", "enum": phones}
        }, "required": []}
    }})
}

pub async fn call(home: &Home, phones: &[String], args: &Value) -> anyhow::Result<Value> {
    let asked = args
        .get("phone")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let phone = match (asked, phones) {
        ("", [only]) => only,
        ("", _) => bail!("several phones: {phones:?}; ask the user which"),
        (asked, _) => match phones.iter().find(|p| *p == asked) {
            Some(p) => p,
            None => bail!("no phone {asked:?}; known: {phones:?}"),
        },
    };
    home.post(&format!("services/notify/{phone}"), &notification())
        .await?;
    Ok(json!({"ringing": phone}))
}

/// Android plays `alarm_stream` past silent mode; iOS needs a critical sound.
fn notification() -> Value {
    json!({
        "title": "Найди телефон",
        "message": "Колонка ищет этот телефон",
        "data": {
            "ttl": 0,
            "priority": "high",
            "channel": "alarm_stream",
            "push": {"sound": {"name": "default", "critical": 1, "volume": 1.0}}
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_mobile_app_notify_services_count() {
        let services = json!([
            {"domain": "notify", "services": {"mobile_app_phone": {}, "persistent_notification": {}}},
            {"domain": "light", "services": {"mobile_app_x": {}}}
        ]);
        assert_eq!(mobile_apps(&services), ["mobile_app_phone"]);
        assert!(mobile_apps(&json!({})).is_empty());
    }

    #[test]
    fn the_notification_rings_past_silent_mode() {
        let n = notification();
        assert_eq!(n["data"]["channel"], "alarm_stream");
        assert_eq!(n["data"]["push"]["sound"]["critical"], 1);
    }
}
