// Says «Напоминаю: …» at a local date and time.
fn text(value) {
    if type_of(value) == "string" { value } else { "" }
}

schedule_reminder(text(args.at), text(args.text))
