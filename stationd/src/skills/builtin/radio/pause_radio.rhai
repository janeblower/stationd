// Pauses whatever the speaker's player plays, as aliced's «пауза» did.
let player = device_player();
if player == () || !(player.state == "playing" || player.state == "buffering") {
    throw "nothing is playing";
}
player_pause();
#{ paused: true }
