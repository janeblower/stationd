// Sets the volume 0–10, by level or by percent; anything else is refused
// so the model asks again.
let level = if "percent" in args {
    let percent = args.percent;
    if type_of(percent) != "i64" {
        throw "percent is a whole number";
    }
    if percent < 0 || percent > 100 {
        throw `${percent} percent is not 0 to 100; ask the user again`;
    }
    (percent + 5) / 10
} else if "level" in args {
    let level = args.level;
    if type_of(level) != "i64" {
        throw "level is a whole number";
    }
    level
} else if "change" in args {
    // Not offered to the model: the router's «громче на два» passes it.
    let change = args.change;
    if type_of(change) != "i64" {
        throw "change is a whole number";
    }
    let level = volume_get().level + change;
    if level < 0 { 0 } else if level > 10 { 10 } else { level }
} else {
    throw "give a level or a percent";
};
if level < 0 || level > 10 {
    throw `volume goes from 0 to 10, not ${level}; ask the user again`;
}
volume_set(level)
