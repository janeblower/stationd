use super::*;
use crate::legacy::config::{Connection, OpenMeteoConnection};
use stationd_helpers::legacy::web::HttpConnection;
use wiremock::matchers::{method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn host(server: &MockServer) -> Host {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let home = OpenMeteoConnection {
        name: "Москва".into(),
        latitude: 55.75,
        longitude: 37.62,
    };
    let mut view = view(&Connection::OpenMeteo(home));
    view["forecast_url"] = json!(format!("{}/v1/forecast", server.uri()));
    view["geocoding_url"] = json!(format!("{}/v1/search", server.uri()));
    let conn = HttpConnection {
        base_url: server.uri(),
        auth: None,
        allowed_hosts: Vec::new(),
        health_path: None,
        allow_private: true,
    };
    Host {
        apis: [(
            "open_meteo".to_owned(),
            stationd_helpers::legacy::web::Api::new(conn, "".into()),
        )]
        .into(),
        connections: [("open_meteo".to_owned(), view)].into(),
        ..Host::default()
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

#[tokio::test(flavor = "multi_thread")]
async fn home_forecast_is_compact() {
    let server = MockServer::start().await;
    let current = "temperature_2m,apparent_temperature,relative_humidity_2m,weather_code,\
                   wind_speed_10m,precipitation";
    let daily = "weather_code,temperature_2m_max,temperature_2m_min,\
                 precipitation_probability_max,precipitation_sum";
    Mock::given(method("GET"))
        .and(path("/v1/forecast"))
        .and(query_param("latitude", "55.75"))
        .and(query_param("longitude", "37.62"))
        .and(query_param("forecast_days", "2"))
        .and(query_param("timezone", "auto"))
        .and(query_param("wind_speed_unit", "ms"))
        .and(query_param("current", current))
        .and(query_param("daily", daily))
        .respond_with(ResponseTemplate::new(200).set_body_json(forecast()))
        .expect(1)
        .mount(&server)
        .await;
    let args = json!({"days": 2, "city": " москва "});
    let got = call("get_weather", host(&server), args).await.unwrap();
    assert_eq!(
        got,
        json!({
            "place": "Москва",
            "now": {"local_time": "2026-12-02T22:15", "weather": "снег", "temperature_c": -9.8,
                    "feels_like_c": -13.6, "humidity_pct": 83, "wind_ms": 0.85,
                    "precipitation_mm": 0.08},
            "daily": [
                {"date": "2026-12-02", "weather": "снег", "min_c": -11.2, "max_c": -7.0,
                 "precipitation_chance_pct": 100, "precipitation_mm": 1.6},
                {"date": "2026-12-03", "weather": "ясно", "min_c": -19.4, "max_c": -10.3,
                 "precipitation_chance_pct": 5, "precipitation_mm": 0.0}
            ]
        })
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn days_are_clamped_and_gaps_are_null() {
    let server = MockServer::start().await;
    for (days, sent) in [(0, "1"), (30, "7")] {
        Mock::given(path("/v1/forecast"))
            .and(query_param("forecast_days", sent))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"current": 5})))
            .expect(1)
            .mount(&server)
            .await;
        let got = call("get_weather", host(&server), json!({ "days": days }))
            .await
            .unwrap();
        assert_eq!(got["now"]["weather"], "нет данных");
        assert_eq!(got["now"]["temperature_c"], Value::Null);
        assert_eq!(got["daily"], json!([]));
    }
    let gaps = json!({
        "current": {"weather_code": 99},
        "daily": {"time": ["d1", "d2"], "weather_code": [45.0], "precipitation_sum": "x"}});
    Mock::given(path("/v1/forecast"))
        .and(query_param("forecast_days", "3"))
        .respond_with(ResponseTemplate::new(200).set_body_json(gaps))
        .expect(1)
        .mount(&server)
        .await;
    let got = call("get_weather", host(&server), json!({"days": 2.5}))
        .await
        .unwrap();
    assert_eq!(got["now"]["weather"], "гроза с градом");
    let day = |date: &str| {
        json!({"date": date, "weather": "нет данных", "min_c": null, "max_c": null,
               "precipitation_chance_pct": null, "precipitation_mm": null})
    };
    assert_eq!(got["daily"], json!([day("d1"), day("d2")]));
}

#[tokio::test(flavor = "multi_thread")]
async fn named_city_is_geocoded_first() {
    let server = MockServer::start().await;
    let omsk = json!({"results": [
        {"name": "Омск", "latitude": 54.99, "longitude": 73,
         "country": "Россия", "admin1": "Омская Область"}
    ]});
    Mock::given(path("/v1/search"))
        .and(query_param("name", "Омск"))
        .and(query_param("count", "1"))
        .and(query_param("language", "ru"))
        .respond_with(ResponseTemplate::new(200).set_body_json(omsk))
        .mount(&server)
        .await;
    Mock::given(path("/v1/forecast"))
        .and(query_param("latitude", "54.99"))
        .and(query_param("longitude", "73"))
        .respond_with(ResponseTemplate::new(200).set_body_json(forecast()))
        .mount(&server)
        .await;
    let got = call("get_weather", host(&server), json!({"city": "Омск"}))
        .await
        .unwrap();
    assert_eq!(got["place"], "Омск, Омская Область, Россия");
}

#[tokio::test(flavor = "multi_thread")]
async fn unknown_city_is_an_error() {
    let server = MockServer::start().await;
    Mock::given(path("/v1/search"))
        .and(query_param("name", "Нетакого"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({})))
        .mount(&server)
        .await;
    let nowhere = json!({"results": [{"name": "Б", "longitude": 1.0}]});
    Mock::given(path("/v1/search"))
        .and(query_param("name", "Безкоординат"))
        .respond_with(ResponseTemplate::new(200).set_body_json(nowhere))
        .mount(&server)
        .await;
    let err = call("get_weather", host(&server), json!({"city": "Нетакого"}))
        .await
        .unwrap_err();
    assert_eq!(err, "city not found: Нетакого");
    let err = call(
        "get_weather",
        host(&server),
        json!({"city": "Безкоординат"}),
    )
    .await
    .unwrap_err();
    assert_eq!(err, "geocoding: no latitude");
}
