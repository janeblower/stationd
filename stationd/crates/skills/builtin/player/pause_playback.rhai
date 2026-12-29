let player = device_player();
if player == () || player.state != "playing" {
    throw "nothing is playing";
}
player_pause();
#{ paused: player.title }
