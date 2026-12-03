// Sets a speaker alarm: once, or every week on the days given.
fn text(value) {
    if type_of(value) == "string" { value } else { "" }
}

let days = [];
if type_of(args.days) == "array" {
    for day in args.days {
        if type_of(day) != "i64" || day < 0 || day > 255 {
            throw "days are numbers 1 to 7";
        }
        days.push(day);
    }
}
let date = text(args.date);
schedule_alarm(text(args.time), if date == "" { () } else { date }, days, text(args.title))
