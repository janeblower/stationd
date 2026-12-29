if args.percent != () {
    if args.percent < 0 || args.percent > 100 {
        throw `${args.percent} percent is not 0 to 100; ask the user again`;
    }
    return volume_set((args.percent + 5) / 10);
}
if args.level != () {
    return volume_set(args.level);
}
// Not offered to the model: the rules of «громче на два» pass it.
if type_of(args.change) != "i64" {
    throw "give a level or a percent";
}
if args.change.abs() > 10 {
    throw "a change goes up to 10";
}
volume_set((volume_get().level + args.change).max(0).min(10))
