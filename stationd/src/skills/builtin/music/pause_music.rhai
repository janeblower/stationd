// Pauses the music this speaker last started.
let track = store_get("track");
if track == () {
    throw "nothing was played";
}
player_pause();
track.paused = true;
store_set("track", track);
#{ paused: track.title }
