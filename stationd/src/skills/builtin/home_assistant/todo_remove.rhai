// Removes one item from a Home Assistant todo list: the item named exactly,
// else the one that contains the name or that it contains, ignoring case
// and ё.
// The list parameter names the default list and every list Home Assistant has.
fn entity_parameter() {
    let settings = skill_settings("lists");
    let fallback = if type_of(settings) == "map" && type_of(settings.todo_entity) == "string" {
        settings.todo_entity
    } else {
        "todo.shopping_list"
    };
    let known = "";
    let entities = [];
    try {
        entities = ha_entities();
    } catch {
    }
    for e in entities {
        if e.id.starts_with("todo.") {
            known += if known == "" { "" } else { ", " };
            known += `${e.id} (${e.name})`;
        }
    }
    #{
        type: "string",
        description: `A todo.* list; without it ${fallback}, the shopping list. Lists: ${known}`,
    }
}

fn definition() {
    let item = #{ type: "string", description: "One item, as said" };
    let properties = #{ entity: entity_parameter(), item: item };
    #{ parameters: #{ type: "object", properties: properties, required: ["item"] } }
}

fn text(value) {
    let out = if type_of(value) == "string" { value } else { "" };
    out.trim();
    out
}

fn norm(text) {
    let out = text;
    out.trim();
    out = out.to_lower();
    out.replace("ё", "е");
    out
}

fn is_list(entity) {
    if !entity.starts_with("todo.") || entity.len() == 5 {
        return false;
    }
    for c in entity.sub_string(5).chars() {
        if !is_word(c) {
            return false;
        }
    }
    true
}

fn is_word(c) {
    if c >= 'a' && c <= 'z' || c >= 'A' && c <= 'Z' {
        return true;
    }
    c >= '0' && c <= '9' || c == '_'
}

let settings = skill_settings("lists");
let fallback = if type_of(settings) == "map" && type_of(settings.todo_entity) == "string" {
    settings.todo_entity
} else {
    "todo.shopping_list"
};
let entity = text(args.entity);
if entity == "" {
    entity = fallback;
}
if !is_list(entity) {
    throw `${entity.to_debug()} is not a todo.* list`;
}
let asked = text(args.item);
if asked == "" {
    throw "item is required";
}
if asked.len() > 200 {
    throw "the item is longer than 200 characters";
}
let items = ha_todo_items(entity);
let wanted = norm(asked);
let found = ();
for item in items {
    if norm(item.summary) == wanted {
        found = item;
        break;
    }
}
if found == () {
    for item in items {
        let s = norm(item.summary);
        if s != "" && (s.contains(wanted) || wanted.contains(s)) {
            found = item;
            break;
        }
    }
}
if found == () {
    let names = [];
    for item in items {
        names.push(item.summary);
    }
    throw `no item ${asked.to_debug()} in ${entity}; it has ${names.to_debug()}`;
}
ha_todo_remove(entity, found.uid);
#{ removed: found.summary, list: entity }
