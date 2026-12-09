// Stops whatever the speaker's player plays in minutes; 0 drops the timer.
let minutes = args.minutes;
if type_of(minutes) != "i64" {
    throw "minutes is required";
}
if minutes == 0 {
    schedule_sleep_clear();
    return #{ cancelled: true };
}
schedule_sleep(minutes, "")
