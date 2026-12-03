// Whispers every reply until switched off, or only this one.
let on = args.on;
if type_of(on) != "bool" {
    throw "on is required";
}
if on && type_of(args.once) == "bool" && args.once {
    whisper_once();
    return #{ whisper: "this reply" };
}
whisper_set(on);
#{ whisper: on }
