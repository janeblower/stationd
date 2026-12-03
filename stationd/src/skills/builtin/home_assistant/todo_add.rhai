// Adds one item to a Home Assistant todo list.
fn text(value) {
    let out = if type_of(value) == "string" { value } else { "" };
    out.trim();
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
let item = text(args.item);
if item == "" {
    throw "item is required";
}
if item.len() > 200 {
    throw "the item is longer than 200 characters";
}
ha_todo_add(entity, item);
#{ added: item, list: entity }
