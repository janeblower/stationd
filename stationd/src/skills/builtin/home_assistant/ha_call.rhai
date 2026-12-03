// Calls a Home Assistant service on one or more entities. stationd checks
// the domain, the entities and the data, and drops keys that would
// retarget the call.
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
