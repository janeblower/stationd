// Stops the music and forgets the track.
player_stop();
store_set("track", ());
#{ stopped: true }
