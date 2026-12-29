let s = ha_state(args.entity_id);
let text = `state: ${json_encode(s.state)}; attributes: ${json_encode(s.attributes)}`;
text.sub_string(0, 1500)
