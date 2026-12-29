fn noises() {
    #{ "дождь": "rain", "море": "sea", "белый шум": "white", "розовый шум": "pink", "коричневый шум": "brown" }
}

fn definition() {
    let sound = #{ type: "string", enum: noises().keys() + settings().sounds.keys() };
    let minutes = #{ type: "integer", description: "Stop after this many minutes, if said" };
    let properties = #{ sound: sound, minutes: minutes };
    #{ parameters: #{ type: "object", properties: properties, required: ["sound"] } }
}

let own = settings().sounds;
let noises = noises();
let asked = normalize(args.sound);
let title = ();
for name in own.keys() + noises.keys() {
    if normalize(name) == asked || noises[name] == asked {
        title = name;
        break;
    }
}
if title == () && asked == "шум" {
    title = "белый шум";
}
if title == () {
    // «шум дождя», «звуки моря»: the stem of the first word is enough.
    for name in noises.keys() {
        if asked.contains(name.sub_string(0, 3)) {
            title = name;
            break;
        }
    }
}
if title == () {
    throw `no sound ${args.sound.to_debug()}; known: ${(noises.keys() + own.keys()).to_debug()}`;
}
if title in own {
    player_play(`stationd-sound-${now().unix_ms}`, own[title], title);
} else {
    player_noise(noises[title], title);
}
if args.minutes == () {
    schedule_sleep_clear();
} else {
    schedule_sleep(args.minutes, title);
}
#{ playing: title, minutes: args.minutes }
