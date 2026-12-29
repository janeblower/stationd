fn definition() {
    for source in settings().sources {
        if connection_error(source) == () {
            return #{};
        }
    }
    throw "нет ни одного источника поиска";
}

let query = args.query.sub_string(0, 400);
let failed = [];
for source in settings().sources {
    let down = connection_error(source);
    if down != () {
        failed.push(`${source}: ${down}`);
        continue;
    }
    try {
        return ask(source, query);
    } catch (e) {
        failed.push(`${source}: ${e}`);
    }
}
throw failed.to_debug();
