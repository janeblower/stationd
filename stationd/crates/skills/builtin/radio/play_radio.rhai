fn definition() {
    let names = settings().stations.keys();
    if names.is_empty() {
        throw "в настройках нет станций";
    }
    let station = #{ type: "string", enum: names };
    #{
        description: `Play an internet radio station on the speaker. Without a station, plays ${default_station()}.`,
        parameters: #{ type: "object", properties: #{ station: station } },
    }
}

play(if args.station == () { default_station() } else { find_station(args.station) })
