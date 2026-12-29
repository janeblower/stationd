fn get(url, query) {
    let answer = http("open_meteo", "GET", url, query, ());
    if answer.status < 200 || answer.status > 299 {
        throw `Open-Meteo answered HTTP ${answer.status}`;
    }
    if type_of(answer.body) != "map" {
        throw "Open-Meteo did not answer with JSON";
    }
    answer.body
}

// Places by name, the likeliest first.
fn find(name, count) {
    let query = #{ name: name, count: count, language: "ru" };
    let found = [];
    for place in get("https://geocoding-api.open-meteo.com/v1/search", query).results ?? [] {
        let full = "";
        for part in [place.name, place.admin1, place.country] {
            if part != () {
                full += if full == "" { part } else { ", " + part };
            }
        }
        if place.latitude != () && place.longitude != () {
            found.push(#{ name: full, latitude: place.latitude, longitude: place.longitude });
        }
    }
    found
}

// For the form.
fn places(query) {
    if query == "" { [] } else { find(query, 8).map(|p| #{ value: p, title: p.name }) }
}
