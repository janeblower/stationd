// Stops whatever the speaker's player plays after seconds or minutes;
// 0 drops the timer.
let seconds = if type_of(args.seconds) == "i64" {
    args.seconds
} else if type_of(args.minutes) == "i64" {
    args.minutes * 60
} else if type_of(args.minutes) == "f64" {
    (args.minutes * 60.0).round().to_int()
} else {
    throw "seconds or minutes is required";
};
if seconds == 0 {
    schedule_sleep_clear();
    return #{ cancelled: true };
}
schedule_stop(seconds, "")
