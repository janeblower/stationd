fn definition() {
    let home = settings().place;
    if home != () {
        return #{
            description: `Current weather and daily forecast (today first). Without city: ${home.name}.`,
        };
    }
    #{
        parameters: #{
            type: "object",
            properties: #{
                city: #{ type: "string", description: "City name" },
                days: #{ type: "integer", description: "Forecast days, 1-7, default 3" },
            },
            required: ["city"],
        },
    }
}

// WMO weather interpretation codes.
fn describe(code) {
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

fn at(daily, key, i) {
    let column = daily[key];
    if type_of(column) == "array" && i < column.len() { column[i] } else { () }
}

let place = settings().place;
let city = args.city;
if city != () && (place == () || normalize(city) != normalize(place.name)) {
    let found = find(city, 1);
    if found.is_empty() {
        throw `city not found: ${city}`;
    }
    place = found[0];
}
if place == () {
    throw "the speaker's place is not set; ask the user for a city";
}
let body = get("/v1/forecast", #{
    latitude: place.latitude,
    longitude: place.longitude,
    current: "temperature_2m,apparent_temperature,relative_humidity_2m,weather_code,wind_speed_10m,precipitation",
    daily: "weather_code,temperature_2m_max,temperature_2m_min,precipitation_probability_max,precipitation_sum",
    timezone: "auto",
    forecast_days: (args.days ?? 3).max(1).min(7),
    wind_speed_unit: "ms",
});
let current = body.current ?? #{};
let daily = body.daily ?? #{};
let forecast = [];
for i in 0..(daily.time ?? []).len() {
    forecast.push(#{
        date: daily.time[i],
        weather: describe(at(daily, "weather_code", i)),
        min_c: at(daily, "temperature_2m_min", i),
        max_c: at(daily, "temperature_2m_max", i),
        precipitation_chance_pct: at(daily, "precipitation_probability_max", i),
        precipitation_mm: at(daily, "precipitation_sum", i),
    });
}
#{
    place: place.name,
    now: #{
        local_time: current.time,
        weather: describe(current.weather_code),
        temperature_c: current.temperature_2m,
        feels_like_c: current.apparent_temperature,
        humidity_pct: current.relative_humidity_2m,
        wind_ms: current.wind_speed_10m,
        precipitation_mm: current.precipitation,
    },
    daily: forecast,
}
