// The open items of a Home Assistant todo list; the shopping list unless
// the skill or the request names another.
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
    let properties = #{ entity: entity_parameter() };
    #{ parameters: #{ type: "object", properties: properties, required: [] } }
}

let settings = skill_settings("lists");
let fallback = if type_of(settings) == "map" && type_of(settings.todo_entity) == "string" {
    settings.todo_entity
} else {
    "todo.shopping_list"
};
let entity = if type_of(args.entity) == "string" { args.entity } else { "" };
entity.trim();
if entity == "" {
    entity = fallback;
}
let items = [];
for item in ha_todo_items(entity) {
    items.push(item.summary);
}
#{ list: entity, items: items }
