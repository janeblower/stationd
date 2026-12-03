// The track last started here, and what the speaker's player does with it:
// the speaker's own «пауза» or «стоп» do not go through stationd.
let track = store_get("track");
if track == () {
    return #{ playing: () };
}
let player = device_player();
let state = if player == () {
    "unknown"
} else if player.stream_id != track.id {
    "stopped"
} else if player.state == "buffering" {
    "playing"
} else {
    player.state
};
#{ title: track.title, artist: track.artist, state: state }
