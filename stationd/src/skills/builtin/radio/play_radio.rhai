// Plays a station on the speaker's player: named exactly or in part, or
// the default one when none is named.
fn norm(text) {
    let out = text;
    out.trim();
    out = out.to_lower();
    out.replace("ё", "е");
    out
}

// The station played when none is named: the chosen one, else the first
// of the stock stations still listed, else the first by name.
fn default_station(radio) {
    let stations = radio.stations;
    let preferred = [
        radio["default"], "Радио Рекорд", "Рекорд Рок", "Максимум", "Русское радио", "DFM", "Шансон",
    ];
    for name in preferred {
        if type_of(name) == "string" && name in stations {
            return name;
        }
    }
    let names = stations.keys();
    if names.is_empty() { () } else { names[0] }
}

fn definition() {
    let radio = connection("radio");
    let station = default_station(radio) ?? "";
    let named = #{ type: "string", enum: radio.stations.keys() };
    let parameters = #{ type: "object", properties: #{ station: named }, required: [] };
    #{
        description: `Play an internet radio station on the speaker. Without a station, plays ${station}.`,
        parameters: parameters,
    }
}

let radio = connection("radio");
let stations = radio.stations;
let fallback = default_station(radio);
let named = if type_of(args.station) == "string" { args.station } else { "" };
let asked = norm(named);
let station = ();
if asked == "" {
    station = fallback;
} else {
    for name in stations.keys() {
        if norm(name) == asked {
            station = name;
            break;
        }
    }
    if type_of(station) == "()" {
        for name in stations.keys() {
            let n = norm(name);
            if n.contains(asked) || asked.contains(n) {
                station = name;
                break;
            }
        }
    }
}
if type_of(station) == "()" {
    throw `no station ${named.to_debug()}; known: ${stations.keys().to_debug()}`;
}
// A fresh stream id: a repeated one makes the player resume, not restart.
let id = `stationd-radio-${now().unix_ms}`;
player_play(id, stations[station], station);
// For «продолжи» after a pause.
store_set("station", #{ id: id, name: station });
#{ playing: station }
