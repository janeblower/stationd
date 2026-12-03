//! Shopping and to-do lists: the `todo` entities of Home Assistant.

use anyhow::{Context, bail};
use serde_json::{Value, json};

use super::home::Home;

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

pub fn is_tool(name: &str) -> bool {
    matches!(name, "todo_list" | "todo_add" | "todo_remove")
}

pub async fn call(home: &Home, default: &str, name: &str, args: &Value) -> anyhow::Result<Value> {
    let text = |key: &str| {
        args.get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or_default()
    };
    let entity = match text("entity") {
        "" => default,
        e => e,
    };
    let ok = entity.strip_prefix("todo.").is_some_and(|id| {
        !id.is_empty() && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
    });
    if !ok {
        bail!("{entity:?} is not a todo.* list");
    }
    match name {
        "todo_list" => Ok(json!({"list": entity, "items": items(home, entity).await?
            .iter().map(|(summary, _)| summary).collect::<Vec<_>>()})),
        "todo_add" => {
            let item = non_empty(text("item"))?;
            home.post(
                "services/todo/add_item",
                &json!({"entity_id": entity, "item": item}),
            )
            .await?;
            Ok(json!({"added": item, "list": entity}))
        }
        "todo_remove" => {
            let asked = non_empty(text("item"))?;
            let items = items(home, entity).await?;
            let (summary, uid) = find(&items, asked).with_context(|| {
                let names: Vec<&str> = items.iter().map(|(s, _)| s.as_str()).collect();
                format!("no item {asked:?} in {entity}; it has {names:?}")
            })?;
            home.post(
                "services/todo/remove_item",
                &json!({"entity_id": entity, "item": uid}),
            )
            .await?;
            Ok(json!({"removed": summary, "list": entity}))
        }
        _ => bail!("no such tool: {name}"),
    }
}

fn non_empty(item: &str) -> anyhow::Result<&str> {
    match item {
        "" => bail!("item is required"),
        item if item.chars().count() > 200 => bail!("the item is longer than 200 characters"),
        item => Ok(item),
    }
}

/// Open items as `(summary, uid)`.
async fn items(home: &Home, entity: &str) -> anyhow::Result<Vec<(String, String)>> {
    let answer = home
        .post(
            "services/todo/get_items?return_response",
            &json!({"entity_id": entity, "status": ["needs_action"]}),
        )
        .await?;
    let items = answer["service_response"][entity]["items"]
        .as_array()
        .with_context(|| format!("Home Assistant has no list {entity}"))?;
    Ok(items
        .iter()
        .map(|i| {
            let field = |k: &str| {
                i.get(k)
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned()
            };
            let uid = field("uid");
            (
                field("summary"),
                if uid.is_empty() {
                    field("summary")
                } else {
                    uid
                },
            )
        })
        .collect())
}

/// The item named `asked`: exactly, else the one that contains it or that
/// it contains, ignoring case and ё.
fn find<'a>(items: &'a [(String, String)], asked: &str) -> Option<&'a (String, String)> {
    let norm = |s: &str| s.trim().to_lowercase().replace('ё', "е");
    let asked = norm(asked);
    items.iter().find(|(s, _)| norm(s) == asked).or_else(|| {
        items.iter().find(|(s, _)| {
            let s = norm(s);
            !s.is_empty() && (s.contains(&asked) || asked.contains(&s))
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn items_are_found_by_any_case_and_part() {
        let items = vec![
            ("Молоко 2 л".to_owned(), "u1".to_owned()),
            ("Хлеб".to_owned(), "u2".to_owned()),
        ];
        assert_eq!(find(&items, "хлеб").unwrap().1, "u2");
        assert_eq!(find(&items, "молоко").unwrap().1, "u1");
        assert!(find(&items, "сыр").is_none());
    }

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
