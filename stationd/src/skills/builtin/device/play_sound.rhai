// Plays a sleep sound: the user's own by name, else noise stationd makes;
// with minutes, a sleep timer stops it.
fn norm(text) {
    let out = text;
    out.trim();
    out = out.to_lower();
    out.replace("ё", "е");
    out
}

// The sounds to pick from: the noises stationd makes, then the user's own.
fn definition() {
    let names = [];
    for n in sound_noises() {
        names.push(n.name);
    }
    let settings = skill_settings("sounds");
    if type_of(settings) == "map" && type_of(settings.sounds) == "map" {
        names += settings.sounds.keys();
    }
    let sound = #{ type: "string", enum: names };
    let minutes = #{ type: "integer", description: "Stop after this many minutes, if said" };
    let properties = #{ sound: sound, minutes: minutes };
    #{ parameters: #{ type: "object", properties: properties, required: ["sound"] } }
}

let asked = norm(if type_of(args.sound) == "string" { args.sound } else { "" });
let settings = skill_settings("sounds");
let own = if type_of(settings) == "map" && type_of(settings.sounds) == "map" {
    settings.sounds
} else {
    #{}
};
let title = ();
let url = ();
for name in own.keys() {
    if norm(name) == asked {
        title = name;
        url = own[name];
        break;
    }
}
if type_of(title) == "()" {
    let noises = sound_noises();
    let found = ();
    for n in noises {
        if norm(n.name) == asked || n.key == asked {
            found = n;
            break;
        }
    }
    if type_of(found) == "()" {
        for n in noises {
            // «шум дождя», «звуки моря»: the stem of the first word is enough.
            let fits = if asked == "шум" || asked == "" {
                n.key == "white"
            } else {
                asked.contains(n.name.sub_string(0, 3))
            };
            if fits {
                found = n;
                break;
            }
        }
    }
    if type_of(found) == "()" {
        let known = [];
        for n in noises {
            known.push(n.name);
        }
        known += own.keys();
        throw `no sound ${asked.to_debug()}; known: ${known.to_debug()}`;
    }
    title = found.name;
    url = sound_url(found.key);
}
let minutes = if type_of(args.minutes) == "i64" { args.minutes } else { () };
// A fresh stream id: a repeated one makes the player resume, not restart.
player_play(`stationd-sound-${now().unix_ms}`, url, title);
if type_of(minutes) == "i64" {
    schedule_sleep(minutes, title);
} else {
    schedule_sleep_clear();
}
#{ playing: title, minutes: minutes }
