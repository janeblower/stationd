// Calls a Home Assistant service on one or more entities. stationd checks
// the domain, the entities and the data, and drops keys that would
// retarget the call.

// One line of the entity list: entity_id | name | area.
fn entity_line(e) {
    if e.area == "" { `${e.id} | ${e.name}` } else { `${e.id} | ${e.name} | ${e.area}` }
}

// The entities voice may control, one per line.
fn catalog(domains) {
    let entities = [];
    try {
        entities = ha_entities();
    } catch {
    }
    // Devices outside any area, such as the bulbs of a grouped chandelier,
    // are rarely named by voice; ha_find still reaches them. Without areas
    // known (no admin token) every device stays.
    let placed = entities.some(|e| e.area != "");
    let lines = [];
    for e in entities {
        let domain = e.id.split(".")[0];
        let preset = domain == "scene" || domain == "script";
        // Past this the list costs more prompt than the ha_find round it saves.
        if lines.len() < 60 && domains.contains(domain) && (preset || !placed || e.area != "") {
            lines.push(entity_line(e));
        }
    }
    lines
}

// The domains voice may reach and the entities in them, so the model can
// usually call a service without searching first.
fn definition() {
    let domains = ha_domains();
    let allowed = "";
    for d in domains {
        allowed += if allowed == "" { d } else { ", " + d };
    }
    let listed = "";
    for line in catalog(domains) {
        listed += "\n" + line;
    }
    if listed != "" {
        listed = "\nControllable entities (entity_id | name | area):" + listed;
    }
    #{
        description: "Call a Home Assistant service, e.g. light turn_on with data " +
            "{\"brightness_pct\": 50}, climate set_temperature with {\"temperature\": 22}. " +
            "Put every target of one command into a single call's entity_id list, e.g. all " +
            "lights at once. Scenes and scripts are the user's presets: run them with scene " +
            `turn_on or script turn_on. Allowed domains: ${allowed}.${listed}`,
    }
}

fn text(value) {
    if type_of(value) == "string" { value } else { "" }
}

let ids = [];
if type_of(args.entity_id) == "array" {
    for id in args.entity_id {
        ids.push(text(id));
    }
} else {
    ids.push(text(args.entity_id));
}
let data = if type_of(args.data) == "map" { args.data } else { () };
ha_call(text(args.domain), text(args.service), ids, data)
