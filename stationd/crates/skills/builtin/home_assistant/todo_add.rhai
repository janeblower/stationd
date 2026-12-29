fn definition() {
    let item = #{ type: "string", description: "One item, as said" };
    let properties = #{ entity: list_parameter(), item: item };
    #{ parameters: #{ type: "object", properties: properties, required: ["item"] } }
}

if args.item.len() > 200 {
    throw "the item is longer than 200 characters";
}
let list = args.entity ?? settings().todo_entity;
ha_call("todo", "add_item", list, #{ item: args.item });
#{ added: args.item, list: list }
