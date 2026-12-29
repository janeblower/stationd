let track = store_get("track");
if track == () {
    throw "nothing was played";
}
let player = device_player();
let ours = player != () && player.stream_id == track.id;
if ours && player.state == "playing" {
    throw "Музыка уже играет";
}
// A bare «продолжи» may be about anything else.
if args.if_paused == true && !ours {
    throw "the music is not paused";
}
// The link is bound to the home's address and expires.
let stale = track.expires_at != () && track.expires_at - 120 <= now().unix;
let id = if ours && !stale { track.id } else { fresh_id() };
if stale {
    track = resolve(track.query);
}
track.id = id;
start(track, if ours { player.offset_ms } else { 0 });
#{ playing: track.title }
