// The open items of a Home Assistant todo list; the shopping list unless
// the skill or the request names another.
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
