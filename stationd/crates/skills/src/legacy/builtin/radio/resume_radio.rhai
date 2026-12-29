// Plays the station paused here again, live from now: a live stream has
// no position to go back to.
let last = store_get("station");
if last == () {
    throw "no station was played";
}
let player = device_player();
let ours = player != () && player.stream_id == last.id;
if ours && (player.state == "playing" || player.state == "buffering") {
    // «Включи радио» while it plays: nothing to do.
    if args.if_paused != true {
        return #{ playing: last.name };
    }
    throw "the radio already plays";
}
// A bare «продолжи» may be about anything else.
let resting = ours && (player.state == "paused" || player.state == "stopped");
if args.if_paused == true && !resting {
    throw "the radio is not paused";
}
let stations = connection("radio").stations;
if !(last.name in stations) {
    throw `no station ${last.name.to_debug()} any more`;
}
let id = `stationd-radio-${now().unix_ms}`;
player_play(id, stations[last.name], last.name);
store_set("station", #{ id: id, name: last.name });
#{ playing: last.name }
