// Each script with its fields, those that must be given marked with `*`.
fn describe(id, script, name) {
    let title = if (script.name ?? "") == "" { name } else { script.name };
    let about = script.description ?? "";
    let fields = [];
    for name in (script.fields ?? #{}).keys() {
        let field = script.fields[name];
        let must = if type_of(field) == "map" && field.required == true { "*" } else { "" };
        let hint = if type_of(field) == "map" { field.description ?? field.name ?? "" } else { "" };
        fields.push(name + must + if hint == "" { "" } else { ` (${hint})` });
    }
    `${id}: ${title}` + if about == "" || about == title { "" } else { `. ${about}` }
        + if fields.is_empty() { "" } else { `; fields: ${join(fields, ", ")}` }
}

fn definition() {
    let services = ha_services("script");
    let ids = [];
    let lines = "";
    for e in entities_of("script") {
        let id = e.id.sub_string(7);
        if id in services && ids.len() < 40 {
            ids.push(id);
            lines += "\n" + describe(id, services[id], e.name);
        }
    }
    if ids.is_empty() {
        throw "в Home Assistant нет скриптов";
    }
    #{
        description: "Run a Home Assistant script, a preset the user made. Fields with * must be given. Scripts:" + lines,
        parameters: #{
            type: "object",
            properties: #{
                script: #{ type: "string", enum: ids },
                fields: #{ type: "object", description: "The script's fields" },
            },
            required: ["script"],
        },
    }
}

// Home Assistant starts a script it does not have without a word.
if !(args.script in ha_services("script")) {
    throw `Home Assistant has no script ${args.script}`;
}
let entity = "script." + args.script;
let fields = args.fields ?? #{};
if settings().wait_for.contains(entity) {
    return #{ ok: true, response: ha_ask("script", args.script, (), fields) };
}
ha_call("script", "turn_on", entity, #{ variables: fields });
#{ ok: true, started: entity }
