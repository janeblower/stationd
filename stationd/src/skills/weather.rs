//! Current weather and daily forecast from Open-Meteo, which needs no key:
//! the tool definition, the health check and what the script in
//! `builtin/weather` reaches.

use reqwest::{Client, Url};
use serde_json::{Value, json};

use crate::config::OpenMeteoConnection;

pub const CONNECTION: &str = "open_meteo";
const FORECAST_URL: &str = "https://api.open-meteo.com/v1/forecast";
const GEOCODING_URL: &str = "https://geocoding-api.open-meteo.com/v1/search";

pub struct Weather {
    http: Client,
    home: OpenMeteoConnection,
}

impl Weather {
    pub fn new(http: Client, home: OpenMeteoConnection) -> Self {
        Self { http, home }
    }

    pub fn definition(&self) -> Value {
        json!({
            "type": "function",
            "function": {
                "name": "get_weather",
                "description": format!(
                    "Current weather and daily forecast (today first). Without city: {}.",
                    self.home.name
                ),
                "parameters": {
                    "type": "object",
                    "properties": {
                        "city": {"type": "string", "description": "City name, if not home"},
                        "days": {"type": "integer", "description": "Forecast days, 1-7, default 3"}
                    }
                }
            }
        })
    }

    /// The smallest forecast request, to see that Open-Meteo answers.
    pub async fn probe(&self) -> anyhow::Result<()> {
        let url = Url::parse_with_params(
            FORECAST_URL,
            [
                ("latitude", self.home.latitude.to_string()),
                ("longitude", self.home.longitude.to_string()),
                ("current", "temperature_2m".into()),
            ],
        )?;
        self.http.get(url).send().await?.error_for_status()?;
        Ok(())
    }
}

/// What the script reads of the connection: the home place and the API.
pub fn view(home: &OpenMeteoConnection) -> Value {
    json!({"name": home.name, "latitude": home.latitude, "longitude": home.longitude,
           "forecast_url": FORECAST_URL, "geocoding_url": GEOCODING_URL})
}

/// The keyless Open-Meteo API as a connection scripts reach through `http`.
pub fn api() -> super::web::Api {
    let host = |url: &str| url.split('/').nth(2).unwrap_or_default().to_owned();
    let conn = crate::config::HttpConnection {
        base_url: FORECAST_URL.into(),
        auth: None,
        allowed_hosts: vec![host(FORECAST_URL), host(GEOCODING_URL)],
        health_path: None,
        allow_private: false,
    };
    super::web::Api::new(conn, std::path::PathBuf::new())
}
