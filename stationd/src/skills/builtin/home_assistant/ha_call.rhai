// Calls a Home Assistant service on one or more entities. stationd checks
// the domain, the entities and the data, and drops keys that would
// retarget the call.

// Devices outside any area, such as the bulbs of a grouped chandelier, are
// rarely named by voice; ha_find still reaches them. Without areas known (no
// admin token) every device stays.
fn listable(e, domains, placed) {
    let domain = e.id.split(".")[0];
    let preset = domain == "scene" || domain == "script";
    domains.contains(domain) && (preset || !placed || e.area != "")
}

// The entities of one area on one line, so the area is written once.
fn area_line(kept, area) {
    let items = "";
    for e in kept {
        if e.area == area {
            items += if items == "" { "" } else { ", " };
            items += `${e.id} (${e.name})`;
        }
    }
    if area == "" { items } else { `${area}: ${items}` }
}

// The entities voice may control, one line per area.
fn catalog(domains) {
    let entities = [];
    try {
        entities = ha_entities();
    } catch {
    }
    let placed = entities.some(|e| e.area != "");
    let kept = [];
    for e in entities {
        // Past this the list costs more prompt than the ha_find round it saves.
        if kept.len() < 60 && listable(e, domains, placed) {
            kept.push(e);
        }
    }
    let areas = [];
    for e in kept {
        if !areas.contains(e.area) {
            areas.push(e.area);
        }
    }
    let lines = [];
    for area in areas {
        lines.push(area_line(kept, area));
    }
    lines
}

// Examples only for domains on offer: one for a missing domain costs prompt
// and invites a call that is refused.
fn examples(domains) {
    let shown = [];
    if domains.contains("light") {
        shown.push("light turn_on with data {\"brightness_pct\": 50}");
    }
    if domains.contains("climate") {
        shown.push("climate set_temperature with {\"temperature\": 22}");
    }
    let text = "";
    for e in shown {
        text += if text == "" { ", e.g. " + e } else { ", " + e };
    }
    text
}

// The domains voice may reach and the entities in them, so the model can
// usually call a service without searching first.
fn definition() {
    let domains = ha_domains();
    let allowed = "";
    for d in domains {
        allowed += if allowed == "" { d } else { ", " + d };
    }
    let presets = if domains.contains("scene") || domains.contains("script") {
        " Scenes and scripts are the user's presets: run them with scene turn_on or " +
            "script turn_on."
    } else {
        ""
    };
    let listed = "";
    for line in catalog(domains) {
        listed += "\n" + line;
    }
    if listed != "" {
        listed = "\nControllable entities by area, entity_id (name):" + listed;
    }
    #{
        description: `Call a Home Assistant service${examples(domains)}. Put every target ` +
            "of one command into a single call's entity_id list, e.g. all lights at once." +
            `${presets} Allowed domains: ${allowed}.${listed}`,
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
