fn definition() {
    #{ parameters: #{ type: "object", properties: #{ entity: list_parameter() } } }
}

let list = args.entity ?? settings().todo_entity;
#{ list: list, items: open_items(list).map(|i| i.summary) }
