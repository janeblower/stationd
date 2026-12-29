// Mutes or unmutes the speaker.
let muted = args.muted;
if type_of(muted) != "bool" {
    throw "muted is required";
}
volume_mute(muted)
