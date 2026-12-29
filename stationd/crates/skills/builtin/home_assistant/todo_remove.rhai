fn definition() {
    let item = #{ type: "string", description: "One item, as said" };
    let properties = #{ entity: list_parameter(), item: item };
    #{ parameters: #{ type: "object", properties: properties, required: ["item"] } }
}

let list = args.entity ?? settings().todo_entity;
let items = open_items(list);
let wanted = normalize(args.item);
// The item so named, else one that holds the name or is held by it.
let found = items.filter(|i| normalize(i.summary) == wanted);
if found.is_empty() {
    found = items.filter(|i| {
        let name = normalize(i.summary);
        name != "" && (name.contains(wanted) || wanted.contains(name))
    });
}
if found.is_empty() {
    let names = items.map(|i| i.summary);
    throw `no item ${args.item.to_debug()} in ${list}; it has ${names.to_debug()}`;
}
let item = found[0];
ha_call("todo", "remove_item", list, #{ item: item.uid ?? item.summary });
#{ removed: item.summary, list: list }
