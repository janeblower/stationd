// Current weather and the daily forecast from Open-Meteo, at home or in a
// named city, with units in the keys.

// What the model reads: the home place is the one meant without a city.
fn definition() {
    #{
        description: `Current weather and daily forecast (today first). Without city: ${connection("open_meteo").name}.`,
    }
}

// WMO weather interpretation codes as Open-Meteo reports them.
fn describe(code) {
    if type_of(code) != "i64" {
        return "нет данных";
    }
    switch code {
        0 => "ясно",
        1 => "преимущественно ясно",
        2 => "переменная облачность",
        3 => "пасмурно",
        45 | 48 => "туман",
        51 | 53 | 55 => "морось",
        56 | 57 => "ледяная морось",
        61 => "небольшой дождь",
        63 => "дождь",
        65 => "сильный дождь",
        66 | 67 => "ледяной дождь",
        71 => "небольшой снег",
        73 => "снег",
        75 => "сильный снег",
        77 => "снежная крупа",
        80 => "небольшой ливень",
        81 => "ливень",
        82 => "сильный ливень",
        85 => "небольшой снегопад",
        86 => "сильный снегопад",
        95 => "гроза",
        96 | 99 => "гроза с градом",
        _ => "нет данных",
    }
}

fn field(map, key) {
    if type_of(map) == "map" { map[key] } else { () }
}

fn column(daily, key) {
    let col = field(daily, key);
    if type_of(col) == "array" { col } else { [] }
}

fn at(col, i) {
    if i < col.len() { col[i] } else { () }
}

// Coordinates as Open-Meteo expects them: 73, not 73.0.
fn number(x) {
    if type_of(x) == "f64" && x == x.floor() && x.abs() < 1e15 {
        x.to_int().to_string()
    } else {
        x.to_string()
    }
}

fn get(url, query) {
    let answer = http("open_meteo", "GET", url, query, ());
    if answer.status < 200 || answer.status > 299 {
        throw `Open-Meteo answered HTTP ${answer.status}`;
    }
    if type_of(answer.body) == "string" {
        throw "Open-Meteo did not answer with JSON";
    }
    answer.body
}

let api = connection("open_meteo");
// The public API, unless the connection's settings name other addresses.
let forecast_url = api.forecast_url ?? "https://api.open-meteo.com/v1/forecast";
let geocoding_url = api.geocoding_url ?? "https://geocoding-api.open-meteo.com/v1/search";
let city = if type_of(args.city) == "string" { args.city } else { "" };
city.trim();
let days = if type_of(args.days) == "i64" && args.days >= 0 { args.days } else { 3 };
days = days.max(1).min(7);
let place = #{ name: api.name, latitude: api.latitude, longitude: api.longitude };
if city != "" && city.to_lower() != api.name.to_lower() {
    let body = get(geocoding_url, #{ name: city, count: "1", language: "ru" });
    let results = field(body, "results");
    if type_of(results) != "array" || results.is_empty() {
        throw `city not found: ${city}`;
    }
    let found = results[0];
    let parts = [];
    for key in ["name", "admin1", "country"] {
        let part = field(found, key);
        if type_of(part) == "string" {
            parts.push(part);
        }
    }
    let name = "";
    for part in parts {
        name += if name == "" { part } else { ", " + part };
    }
    for key in ["latitude", "longitude"] {
        let x = field(found, key);
        if type_of(x) != "f64" && type_of(x) != "i64" {
            throw `geocoding: no ${key}`;
        }
    }
    place = #{ name: name, latitude: found.latitude, longitude: found.longitude };
}
let body = get(forecast_url, #{
    latitude: number(place.latitude),
    longitude: number(place.longitude),
    current: "temperature_2m,apparent_temperature,relative_humidity_2m,weather_code,wind_speed_10m,precipitation",
    daily: "weather_code,temperature_2m_max,temperature_2m_min,precipitation_probability_max,precipitation_sum",
    timezone: "auto",
    forecast_days: `${days}`,
    wind_speed_unit: "ms",
});
let current = field(body, "current");
let daily = field(body, "daily");
let dates = column(daily, "time");
let codes = column(daily, "weather_code");
let max = column(daily, "temperature_2m_max");
let min = column(daily, "temperature_2m_min");
let chance = column(daily, "precipitation_probability_max");
let sum = column(daily, "precipitation_sum");
let forecast = [];
for i in 0..dates.len() {
    forecast.push(#{
        date: at(dates, i),
        weather: describe(at(codes, i)),
        min_c: at(min, i),
        max_c: at(max, i),
        precipitation_chance_pct: at(chance, i),
        precipitation_mm: at(sum, i),
    });
}
#{
    place: place.name,
    now: #{
        local_time: field(current, "time"),
        weather: describe(field(current, "weather_code")),
        temperature_c: field(current, "temperature_2m"),
        feels_like_c: field(current, "apparent_temperature"),
        humidity_pct: field(current, "relative_humidity_2m"),
        wind_ms: field(current, "wind_speed_10m"),
        precipitation_mm: field(current, "precipitation"),
    },
    daily: forecast,
}
