// Starts a speaker timer; the speaker rings by itself when it runs out.
let seconds = args.seconds;
if type_of(seconds) != "i64" {
    throw "seconds is required";
}
let title = if type_of(args.title) == "string" { args.title } else { "" };
schedule_timer(seconds, title)
