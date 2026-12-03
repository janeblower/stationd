// Plays a station on the speaker's player: named exactly or in part, or
// the default one when none is named.
fn norm(text) {
    let out = text;
    out.trim();
    out = out.to_lower();
    out.replace("ё", "е");
    out
}

let radio = connection("radio");
let stations = radio.stations;
let named = if type_of(args.station) == "string" { args.station } else { "" };
let asked = norm(named);
let station = ();
if asked == "" {
    station = radio["default"];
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
player_play(`stationd-radio-${now().unix_ms}`, stations[station], station);
#{ playing: station }
