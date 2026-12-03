//! Shopping and to-do lists: the `todo` entities of Home Assistant. The
//! scripts in `builtin/home_assistant` read and change them.

use serde_json::{Value, json};

/// Home Assistant's own shopping list integration.
pub const DEFAULT_LIST: &str = "todo.shopping_list";

/// `lists` are the `todo` entities with their names, for the model to pick.
pub fn definitions(default: &str, lists: &[(String, String)]) -> Vec<Value> {
    let known = lists
        .iter()
        .map(|(id, name)| format!("{id} ({name})"))
        .collect::<Vec<_>>()
        .join(", ");
    let entity = json!({"type": "string", "description": format!(
        "A todo.* list; without it {default}, the shopping list. Lists: {known}")});
    let tool = |name: &str, description: &str, item: bool| {
        let mut properties = json!({"entity": entity});
        let mut required = vec![];
        if item {
            properties["item"] = json!({"type": "string", "description": "One item, as said"});
            required.push("item");
        }
        json!({"type": "function", "function": {"name": name, "description": description,
            "parameters": {"type": "object", "properties": properties, "required": required}}})
    };
    vec![
        tool("todo_list", "Read the open items of a list.", false),
        tool(
            "todo_add",
            "Add an item to a list; call once per item.",
            true,
        ),
        tool(
            "todo_remove",
            "Remove an item from a list by its name; call once per item.",
            true,
        ),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn definitions_name_the_default_and_the_lists() {
        let defs = definitions(DEFAULT_LIST, &[("todo.dela".into(), "Дела".into())]);
        let d = defs[0]["function"]["parameters"]["properties"]["entity"]["description"]
            .as_str()
            .unwrap();
        assert!(
            d.contains("todo.shopping_list") && d.contains("todo.dela (Дела)"),
            "{d}"
        );
        assert_eq!(
            defs[1]["function"]["parameters"]["required"],
            json!(["item"])
        );
    }
}
