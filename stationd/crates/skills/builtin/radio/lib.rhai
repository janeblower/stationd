// The station played when none is named: the chosen one, else the first of the
// shipped stations still listed, else the first by name.
fn default_station() {
    let settings = settings();
    let shipped = ["Радио Рекорд", "Рекорд Рок", "Максимум", "Русское радио", "DFM", "Шансон"];
    for name in [settings["default"]] + shipped {
        if name != () && name in settings.stations {
            return name;
        }
    }
    settings.stations.keys()[0]
}

// The station so named, else one that holds the name or is held by it.
fn find_station(asked) {
    let names = settings().stations.keys();
    let wanted = normalize(asked);
    for name in names {
        if normalize(name) == wanted {
            return name;
        }
    }
    for name in names {
        let known = normalize(name);
        if known.contains(wanted) || wanted.contains(known) {
            return name;
        }
    }
    throw `no station ${asked.to_debug()}; known: ${names.to_debug()}`;
}

// A live stream has no position to go back to, so it always starts anew.
fn play(station) {
    let id = `stationd-radio-${now().unix_ms}`;
    player_play(id, settings().stations[station], station);
    store_set("station", #{ id: id, name: station });
    #{ playing: station }
}

// For the form.
fn station_names(query) {
    settings().stations.keys().map(|name| #{ value: name, title: name })
}
