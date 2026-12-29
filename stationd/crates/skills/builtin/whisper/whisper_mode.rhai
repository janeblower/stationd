if args.on && args.once == true {
    whisper_once();
    return #{ whisper: "this reply" };
}
whisper_set(args.on);
#{ whisper: args.on }
