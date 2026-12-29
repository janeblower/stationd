// The entities voice may control, one line per area. Past 60 the list costs
// more prompt than the ha_find round it saves.
fn catalog(domains) {
    let kept = ha_entities().filter(|e| domains.contains(e.id.split(".")[0])).extract(0, 60);
    let areas = [];
    for e in kept {
        if !areas.contains(e.area) {
            areas.push(e.area);
        }
    }
    let lines = "";
    for area in areas {
        let items = join(kept.filter(|e| e.area == area).map(|e| `${e.id} (${e.name})`), ", ");
        lines += "\n" + if area == "" { items } else { `${area}: ${items}` };
    }
    if lines == "" { "" } else { "\nControllable entities by area, entity_id (name):" + lines }
}

// The domains voice may reach and the entities in them, so that the model can
// usually call a service without searching first. An example or a hint for a
// domain that is not there would invite a call that is refused.
fn definition() {
    let domains = ha_domains();
    let examples = "";
    if domains.contains("light") {
        examples += ", e.g. light turn_on with data {\"brightness_pct\": 50}";
    }
    if domains.contains("climate") {
        examples += if examples == "" { ", e.g. " } else { ", " };
        examples += "climate set_temperature with {\"temperature\": 22}";
    }
    let presets = if domains.contains("scene") || domains.contains("script") {
        " Scenes and scripts are the user's presets: run them with scene turn_on or script turn_on."
    } else {
        ""
    };
    #{
        description: `Call a Home Assistant service${examples}. Put every target of one command ` +
            "into a single call's entity_id list, e.g. all lights at once." +
            `${presets} Allowed domains: ${join(domains, ", ")}.${catalog(domains)}`,
    }
}

ha_call(args.domain, args.service, args.entity_id, args.data)
