// One entity's state and attributes, cut to 1500 bytes.
let id = if type_of(args.entity_id) == "string" { args.entity_id } else { "" };
let s = ha_state(id);
let text = `state: ${json_encode(s.state)}; attributes: ${json_encode(s.attributes)}`;
if text.bytes > 1500 {
    text.truncate(1500);
    while text.bytes > 1500 {
        text.pop();
    }
}
text
