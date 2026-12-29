let track = store_get("track");
if track == () {
    return #{ playing: () };
}
let player = device_player();
let state = if player == () || player.stream_id != track.id { "stopped" } else { player.state };
#{ title: track.title, artist: track.artist, state: state }
