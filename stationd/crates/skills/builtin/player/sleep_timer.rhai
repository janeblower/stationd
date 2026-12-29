let seconds = args.seconds ?? if args.minutes == () {
    throw "seconds or minutes is required";
} else {
    (args.minutes * 60.0).round().to_int()
};
if seconds == 0 {
    schedule_sleep_clear();
    return #{ cancelled: true };
}
schedule_stop(seconds, "")
