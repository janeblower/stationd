use super::*;

fn schema(fields: Value) -> Value {
    parameters(fields.as_object().unwrap())
}

#[test]
fn fields_become_a_schema() {
    let s = schema(json!({
        "temperature": {"name": "Температура", "description": "Желаемая температура",
            "required": true, "default": 21, "example": 22,
            "selector": {"number": {"min": 16, "max": 28, "step": 1, "unit_of_measurement": "°C"}}},
        "brightness": {"selector": {"number": {"min": 0, "max": 1, "step": 0.1}}},
        "loud": {"name": "Громко", "selector": {"boolean": {}}},
        "mode": {"description": "Режим", "selector": {"select": {"options": [
            {"value": "eco", "label": "Эко"}, {"value": "boost", "label": "boost"}]}}},
        "rooms": {"selector": {"select": {"multiple": true, "options": ["kitchen", "hall"]}}},
        "wake": {"selector": {"time": {}}},
        "lamp": {"selector": {"entity": {"filter": [{"domain": "light"}]}}},
        "rgb": {"selector": {"color_rgb": {}}},
        "note": {"description": "Текст"}
    }));
    assert_eq!(s["type"], "object");
    assert_eq!(s["required"], json!(["temperature"]));
    let p = &s["properties"];
    assert_eq!(
        p["temperature"],
        json!({"type": "integer", "minimum": 16, "maximum": 28, "default": 21,
               "description": "Желаемая температура. unit °C. e.g. 22"})
    );
    assert_eq!(p["brightness"]["type"], "number");
    assert_eq!(p["brightness"]["maximum"], 1);
    assert_eq!(
        p["loud"],
        json!({"type": "boolean", "description": "Громко"})
    );
    assert_eq!(p["mode"]["enum"], json!(["eco", "boost"]));
    assert_eq!(p["mode"]["description"], "Режим. eco = Эко");
    assert_eq!(
        p["rooms"],
        json!({"type": "array", "items": {"type": "string", "enum": ["kitchen", "hall"]},
               "description": "rooms"})
    );
    assert_eq!(p["wake"]["description"], "wake. HH:MM:SS");
    assert!(
        p["lamp"]["description"]
            .as_str()
            .unwrap()
            .contains("light.kitchen")
    );
    assert_eq!(p["rgb"]["maxItems"], 3);
    assert_eq!(p["note"], json!({"type": "string", "description": "Текст"}));
}

#[test]
fn fields_in_sections_are_flattened() {
    let s = schema(json!({
        "advanced": {"collapsed": true, "fields": {
            "delay": {"required": true, "selector": {"number": {}}}}}
    }));
    assert_eq!(s["required"], json!(["delay"]));
    assert_eq!(s["properties"]["delay"]["type"], "integer");
    assert!(s["properties"]["advanced"].is_null());
}

#[test]
fn custom_selects_take_any_text() {
    let s =
        schema(json!({"c": {"selector": {"select": {"custom_value": true, "options": ["a"]}}}}));
    assert_eq!(
        s["properties"]["c"],
        json!({"type": "string", "description": "c. e.g. a"})
    );
}

fn services() -> Value {
    json!([
        {"domain": "light", "services": {"turn_on": {}}},
        {"domain": "script", "services": {
            "turn_on": {"name": "Turn on", "fields": {}},
            "reload": {"name": "Reload"},
            "morning": {"name": "Утро", "description": "Включает утренний свет",
                        "fields": {"level": {"required": true, "selector": {"number": {}}}}},
            "away": {"name": "", "description": " "}
        }}
    ])
}

fn states() -> Value {
    json!([
        {"entity_id": "script.morning", "attributes": {"friendly_name": "Утро"}},
        {"entity_id": "script.away", "attributes": {"friendly_name": "Ухожу"}},
        {"entity_id": "light.hall", "attributes": {}}
    ])
}

#[test]
fn only_scripts_are_found_with_alias_as_fallback() {
    let found = found(&services(), &states());
    let ids: Vec<&str> = found.iter().map(|f| f.id.as_str()).collect();
    assert_eq!(ids, ["morning", "away"]);
    assert_eq!(found[0].description, "Включает утренний свет");
    assert_eq!(found[0].parameters["required"], json!(["level"]));
    assert_eq!(
        (found[1].title.as_str(), found[1].description.as_str()),
        ("Ухожу", "Ухожу")
    );
    assert_eq!(
        found[1].parameters,
        json!({"type": "object", "properties": {}})
    );
    assert!(super::found(&json!([]), &states()).is_empty());
}

fn tool(response: bool) -> HaScriptTool {
    HaScriptTool {
        script: "morning".into(),
        response,
        imported_description: None,
    }
}

#[test]
fn started_scripts_get_their_variables() {
    let (path, body) = request(&tool(false), &json!({"level": 3})).unwrap();
    assert_eq!(path, "services/script/turn_on");
    assert_eq!(
        body,
        json!({"entity_id": "script.morning", "variables": {"level": 3}})
    );
    let (_, empty) = request(&tool(false), &Value::Null).unwrap();
    assert_eq!(empty["variables"], json!({}));
    assert!(request(&tool(false), &json!([1])).is_err());
    assert_eq!(
        result(&tool(false), &json!([])),
        json!({"ok": true, "started": "script.morning"})
    );
}

#[test]
fn scripts_with_a_response_are_awaited() {
    let (path, body) = request(&tool(true), &json!({"level": 3})).unwrap();
    assert_eq!(path, "services/script/morning?return_response");
    assert_eq!(body, json!({"level": 3}));
    let answer = json!({"changed_states": [], "service_response": {"temp": 21}});
    assert_eq!(
        result(&tool(true), &answer),
        json!({"ok": true, "response": {"temp": 21}})
    );
    let long = json!({"service_response": {"t": "x".repeat(5000)}});
    let cut = result(&tool(true), &long);
    assert!(cut["response"].as_str().unwrap().ends_with('…'));
}

fn found_one(description: &str, fields: Value) -> Found {
    Found {
        id: "morning".into(),
        title: "Утро".into(),
        description: description.into(),
        parameters: schema(fields),
    }
}

fn picked() -> Vec<String> {
    vec!["morning".into()]
}

#[test]
fn import_adds_tools_and_a_skill() {
    let taken = BTreeSet::new();
    let plugin = merge(
        None,
        &[found_one("Утро", json!({}))],
        &picked(),
        true,
        &taken,
    );
    assert_eq!(plugin.title.as_deref(), Some(TITLE));
    let t = &plugin.tools["morning"];
    assert_eq!(t.uses, ["home_assistant"]);
    assert!(matches!(&t.implementation,
        Implementation::HaScript(s) if s.script == "morning" && !s.response
            && s.imported_description.as_deref() == Some("Утро")));
    let skill = &plugin.skills[PLUGIN];
    assert_eq!(skill.tools, ["morning"]);
    assert_eq!(skill.ha_domains, Some(vec!["script".into()]));
    let bare = merge(None, &[found_one("Утро", json!({}))], &[], false, &taken);
    assert!(bare.tools.is_empty() && bare.skills.is_empty());
}

#[test]
fn reimport_keeps_edited_descriptions_and_refreshes_the_rest() {
    let taken = BTreeSet::new();
    let first = merge(
        None,
        &[found_one("Утро", json!({"a": {}, "b": {}}))],
        &picked(),
        true,
        &taken,
    );
    let mut edited = first.clone();
    edited.skills.get_mut(PLUGIN).unwrap().pinned = [(
        "morning".into(),
        json!({"a": 1, "b": 2}).as_object().unwrap().clone(),
    )]
    .into();
    let again = merge(
        Some(&edited),
        &[found_one("Новое утро", json!({"a": {}}))],
        &picked(),
        true,
        &taken,
    );
    let t = &again.tools["morning"];
    assert_eq!(t.description, "Новое утро");
    assert!(t.parameters["properties"]["b"].is_null());
    assert_eq!(
        again.skills[PLUGIN].pinned["morning"],
        *json!({"a": 1}).as_object().unwrap()
    );
    assert_eq!(again.skills[PLUGIN].tools, ["morning"]);

    edited.tools.get_mut("morning").unwrap().description = "Моё утро".into();
    if let Implementation::HaScript(s) =
        &mut edited.tools.get_mut("morning").unwrap().implementation
    {
        s.response = true;
    }
    let kept = merge(
        Some(&edited),
        &[found_one("Новое утро", json!({}))],
        &picked(),
        false,
        &taken,
    );
    let t = &kept.tools["morning"];
    assert_eq!(t.description, "Моё утро");
    assert!(matches!(&t.implementation,
        Implementation::HaScript(s) if s.response
            && s.imported_description.as_deref() == Some("Новое утро")));
}

#[test]
fn names_avoid_taken_ones() {
    let taken: BTreeSet<String> = ["get_news".to_owned(), "script_get_news".to_owned()].into();
    let f = Found {
        id: "get__news".into(),
        ..found_one("Новости", json!({}))
    };
    let plugin = merge(None, &[f], &["get__news".into()], false, &taken);
    assert_eq!(
        plugin.tools.keys().collect::<Vec<_>>(),
        ["script_get_news_2"]
    );
}
