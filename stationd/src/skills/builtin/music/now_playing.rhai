// The track last started here. The speaker's own «стоп» and the radio do
// not tell stationd, so it may be stale.
let track = store_get("track");
if track == () {
    #{ playing: () }
} else {
    #{ title: track.title, artist: track.artist, paused: track.paused }
}
