let last = store_get("station");
if last == () {
    throw "no station was played";
}
let player = device_player();
let ours = player != () && player.stream_id == last.id;
if ours && player.state == "playing" {
    // «Включи радио» while it plays: nothing to do.
    if args.if_paused != true {
        return #{ playing: last.name };
    }
    throw "the radio already plays";
}
// A bare «продолжи» may be about anything else.
if args.if_paused == true && !ours {
    throw "the radio is not paused";
}
if !(last.name in settings().stations) {
    throw `no station ${last.name.to_debug()} any more`;
}
play(last.name)
