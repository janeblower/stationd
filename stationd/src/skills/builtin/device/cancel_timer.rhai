// Cancels a timer, alarm, reminder or sleep timer by its id from list_timers.
let id = args.id;
if type_of(id) != "i64" || id < 0 || id > 4294967295 {
    throw "id is required";
}
schedule_cancel(id)
