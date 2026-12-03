//! «Найди телефон»: the phones Home Assistant can ring through its companion
//! app. The script in `builtin/home_assistant` rings them.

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
}
