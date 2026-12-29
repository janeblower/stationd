fn join(items, separator) {
    let text = "";
    for item in items {
        text += if text == "" { item } else { separator + item };
    }
    text
}

fn entities_of(domain) {
    ha_entities().filter(|e| e.id.starts_with(domain + "."))
}

fn choices(entities) {
    entities.map(|e| #{ value: e.id, title: if e.name == "" { e.id } else { e.name } })
}

// For the form: the lists to choose from.
fn lists(query) {
    choices(entities_of("todo"))
}

// For the form: the scripts to choose from.
fn scripts(query) {
    choices(entities_of("script"))
}

// What the model reads of the list to name, and of the lists there are.
fn list_parameter() {
    let known = entities_of("todo").map(|e| `${e.id} (${e.name})`);
    #{
        type: "string",
        description: `A todo.* list; without it ${settings().todo_entity}, the shopping list. Lists: ${join(known, ", ")}`,
    }
}

fn open_items(list) {
    let answer = ha_ask("todo", "get_items", list, #{ status: ["needs_action"] });
    if !(list in answer) {
        throw `Home Assistant has no list ${list}`;
    }
    answer[list].items
}

// The phones the companion app can ring.
fn phones() {
    ha_services("notify").keys().filter(|name| name.starts_with("mobile_app_"))
}
