//! Current weather and daily forecast from Open-Meteo, which needs no key.

use anyhow::{Context, bail};
use reqwest::{Client, Url};
use serde_json::{Value, json};

use crate::config::OpenMeteoConnection;

const FORECAST_URL: &str = "https://api.open-meteo.com/v1/forecast";
const GEOCODING_URL: &str = "https://geocoding-api.open-meteo.com/v1/search";
const DEFAULT_DAYS: u64 = 3;
const MAX_DAYS: u64 = 7;

pub struct Weather {
    http: Client,
    home: OpenMeteoConnection,
    forecast_url: String,
    geocoding_url: String,
}

struct Place {
    name: String,
    latitude: f64,
    longitude: f64,
}

impl Weather {
    pub fn new(http: Client, home: OpenMeteoConnection) -> Self {
        Self {
            http,
            home,
            forecast_url: FORECAST_URL.into(),
            geocoding_url: GEOCODING_URL.into(),
        }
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

    pub async fn get(&self, args: &Value) -> anyhow::Result<Value> {
        let city = args
            .get("city")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|c| !c.is_empty() && c.to_lowercase() != self.home.name.to_lowercase());
        let days = args
            .get("days")
            .and_then(Value::as_u64)
            .unwrap_or(DEFAULT_DAYS)
            .clamp(1, MAX_DAYS);
        let place = match city {
            Some(city) => self.find(city).await?,
            None => Place {
                name: self.home.name.clone(),
                latitude: self.home.latitude,
                longitude: self.home.longitude,
            },
        };
        let url = Url::parse_with_params(
            &self.forecast_url,
            [
                ("latitude", place.latitude.to_string()),
                ("longitude", place.longitude.to_string()),
                (
                    "current",
                    "temperature_2m,apparent_temperature,relative_humidity_2m,weather_code,\
                     wind_speed_10m,precipitation"
                        .into(),
                ),
                (
                    "daily",
                    "weather_code,temperature_2m_max,temperature_2m_min,\
                     precipitation_probability_max,precipitation_sum"
                        .into(),
                ),
                ("timezone", "auto".into()),
                ("forecast_days", days.to_string()),
                ("wind_speed_unit", "ms".into()),
            ],
        )?;
        let body: Value = self
            .http
            .get(url)
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        Ok(compact(&place.name, &body))
    }

    /// The smallest forecast request, to see that Open-Meteo answers.
    pub async fn probe(&self) -> anyhow::Result<()> {
        let url = Url::parse_with_params(
            &self.forecast_url,
            [
                ("latitude", self.home.latitude.to_string()),
                ("longitude", self.home.longitude.to_string()),
                ("current", "temperature_2m".into()),
            ],
        )?;
        self.http.get(url).send().await?.error_for_status()?;
        Ok(())
    }

    async fn find(&self, city: &str) -> anyhow::Result<Place> {
        let url = Url::parse_with_params(
            &self.geocoding_url,
            [("name", city), ("count", "1"), ("language", "ru")],
        )?;
        let body: Value = self
            .http
            .get(url)
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        let Some(found) = body.pointer("/results/0") else {
            bail!("city not found: {city}");
        };
        let text = |key: &str| found.get(key).and_then(Value::as_str);
        let coordinate = |key: &str| {
            found
                .get(key)
                .and_then(Value::as_f64)
                .with_context(|| format!("geocoding: no {key}"))
        };
        let name = [text("name"), text("admin1"), text("country")]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>()
            .join(", ");
        Ok(Place {
            name,
            latitude: coordinate("latitude")?,
            longitude: coordinate("longitude")?,
        })
    }
}

/// Keeps what the model needs to phrase an answer, with units in the keys.
fn compact(place: &str, body: &Value) -> Value {
    let current = body.get("current").unwrap_or(&Value::Null);
    let now = |key: &str| current.get(key).cloned().unwrap_or(Value::Null);
    let daily = body.get("daily").unwrap_or(&Value::Null);
    let column = |key: &str| {
        daily
            .get(key)
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default()
    };
    let at = |col: &[Value], i: usize| col.get(i).cloned().unwrap_or(Value::Null);
    let [dates, codes, max, min, chance, sum] = [
        "time",
        "weather_code",
        "temperature_2m_max",
        "temperature_2m_min",
        "precipitation_probability_max",
        "precipitation_sum",
    ]
    .map(column);
    let days: Vec<Value> = (0..dates.len())
        .map(|i| {
            json!({
                "date": at(&dates, i),
                "weather": describe(&at(&codes, i)),
                "min_c": at(&min, i),
                "max_c": at(&max, i),
                "precipitation_chance_pct": at(&chance, i),
                "precipitation_mm": at(&sum, i),
            })
        })
        .collect();
    json!({
        "place": place,
        "now": {
            "local_time": now("time"),
            "weather": describe(&now("weather_code")),
            "temperature_c": now("temperature_2m"),
            "feels_like_c": now("apparent_temperature"),
            "humidity_pct": now("relative_humidity_2m"),
            "wind_ms": now("wind_speed_10m"),
            "precipitation_mm": now("precipitation"),
        },
        "daily": days,
    })
}

/// WMO weather interpretation codes as Open-Meteo reports them.
fn describe(code: &Value) -> &'static str {
    match code.as_u64() {
        Some(0) => "ясно",
        Some(1) => "преимущественно ясно",
        Some(2) => "переменная облачность",
        Some(3) => "пасмурно",
        Some(45 | 48) => "туман",
        Some(51 | 53 | 55) => "морось",
        Some(56 | 57) => "ледяная морось",
        Some(61) => "небольшой дождь",
        Some(63) => "дождь",
        Some(65) => "сильный дождь",
        Some(66 | 67) => "ледяной дождь",
        Some(71) => "небольшой снег",
        Some(73) => "снег",
        Some(75) => "сильный снег",
        Some(77) => "снежная крупа",
        Some(80) => "небольшой ливень",
        Some(81) => "ливень",
        Some(82) => "сильный ливень",
        Some(85) => "небольшой снегопад",
        Some(86) => "сильный снегопад",
        Some(95) => "гроза",
        Some(96 | 99) => "гроза с градом",
        _ => "нет данных",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use wiremock::matchers::{method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    fn weather(server: &MockServer) -> Weather {
        Weather {
            forecast_url: format!("{}/v1/forecast", server.uri()),
            geocoding_url: format!("{}/v1/search", server.uri()),
            ..Weather::new(
                Client::new(),
                OpenMeteoConnection {
                    name: "Москва".into(),
                    latitude: 55.75,
                    longitude: 37.62,
                },
            )
        }
    }

    fn forecast() -> Value {
        json!({
            "current": {"time": "2026-12-02T22:15", "temperature_2m": -9.8,
                        "apparent_temperature": -13.6, "relative_humidity_2m": 83,
                        "weather_code": 73, "wind_speed_10m": 0.85, "precipitation": 0.08},
            "daily": {"time": ["2026-12-02", "2026-12-03"], "weather_code": [73, 0],
                      "temperature_2m_max": [-7.0, -10.3], "temperature_2m_min": [-11.2, -19.4],
                      "precipitation_probability_max": [100, 5],
                      "precipitation_sum": [1.6, 0.0]}
        })
    }

    #[tokio::test]
    async fn home_forecast_is_compact() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/v1/forecast"))
            .and(query_param("latitude", "55.75"))
            .and(query_param("forecast_days", "2"))
            .respond_with(ResponseTemplate::new(200).set_body_json(forecast()))
            .expect(1)
            .mount(&server)
            .await;
        let got = weather(&server).get(&json!({"days": 2})).await.unwrap();
        assert_eq!(got["place"], "Москва");
        assert_eq!(got["now"]["weather"], "снег");
        assert_eq!(got["now"]["temperature_c"], -9.8);
        assert_eq!(got["daily"][1]["weather"], "ясно");
        assert_eq!(got["daily"][1]["min_c"], -19.4);
        assert_eq!(got["daily"].as_array().unwrap().len(), 2);
    }

    #[tokio::test]
    async fn named_city_is_geocoded_first() {
        let server = MockServer::start().await;
        Mock::given(path("/v1/search"))
            .and(query_param("name", "Омск"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"results": [
                {"name": "Омск", "latitude": 54.99, "longitude": 73.37,
                 "country": "Россия", "admin1": "Омская Область"}
            ]})))
            .mount(&server)
            .await;
        Mock::given(path("/v1/forecast"))
            .and(query_param("latitude", "54.99"))
            .respond_with(ResponseTemplate::new(200).set_body_json(forecast()))
            .mount(&server)
            .await;
        let got = weather(&server)
            .get(&json!({"city": "Омск"}))
            .await
            .unwrap();
        assert_eq!(got["place"], "Омск, Омская Область, Россия");
    }

    #[tokio::test]
    async fn unknown_city_is_an_error() {
        let server = MockServer::start().await;
        Mock::given(path("/v1/search"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({})))
            .mount(&server)
            .await;
        let err = weather(&server)
            .get(&json!({"city": "Нетакого"}))
            .await
            .unwrap_err();
        assert!(err.to_string().contains("not found"), "{err}");
    }
}
