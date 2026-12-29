//! Changes of JSON documents.

use serde_json::{Map, Value};

/// Lays `patch` over `target` by RFC 7386: `null` removes a key, objects are
/// merged, anything else is replaced.
pub fn merge(target: &mut Value, patch: &Value) {
    let Value::Object(patch) = patch else {
        target.clone_from(patch);
        return;
    };
    if !target.is_object() {
        *target = Value::Object(Map::new());
    }
    let Value::Object(target) = target else {
        return;
    };
    for (key, value) in patch {
        if value.is_null() {
            target.remove(key);
        } else {
            merge(target.entry(key.as_str()).or_insert(Value::Null), value);
        }
    }
}

/// `value` without what equals `default`, and without objects that have
/// nothing left.
pub fn sparse(value: Value, default: &Value) -> Value {
    let Value::Object(value) = value else {
        return value;
    };
    let kept = value.into_iter().filter_map(|(key, value)| {
        let Some(default) = default.get(&key) else {
            return Some((key, value));
        };
        if value == *default {
            return None;
        }
        let nested = value.is_object() && default.is_object();
        let value = sparse(value, default);
        let empty = nested && value.as_object().is_some_and(Map::is_empty);
        (!empty).then_some((key, value))
    });
    Value::Object(kept.collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_patch_merges_as_the_rfc_says() {
        let cases = [
            (json!({"a": "b"}), json!({"a": "c"}), json!({"a": "c"})),
            (json!({"a": "b"}), json!({"a": null}), json!({})),
            (json!({"a": ["b"]}), json!({"a": "c"}), json!({"a": "c"})),
            (
                json!({"a": {"b": "c"}}),
                json!({"a": {"b": "d", "c": null}}),
                json!({"a": {"b": "d"}}),
            ),
            (json!({"a": [1]}), json!([2]), json!([2])),
            (
                json!({"e": null}),
                json!({"a": 1}),
                json!({"e": null, "a": 1}),
            ),
            (
                json!({}),
                json!({"a": {"bb": {"ccc": null}}}),
                json!({"a": {"bb": {}}}),
            ),
        ];
        for (mut target, patch, result) in cases {
            merge(&mut target, &patch);
            assert_eq!(target, result, "{patch}");
        }
    }

    #[test]
    fn only_what_differs_from_the_defaults_is_kept() {
        let default = json!({"a": 1, "b": {"c": true, "d": 2}, "e": [1]});
        let value = json!({"a": 1, "b": {"c": false, "d": 2}, "e": [], "f": {}});
        assert_eq!(
            sparse(value, &default),
            json!({"b": {"c": false}, "e": [], "f": {}})
        );
        assert_eq!(sparse(default.clone(), &default), json!({}));
    }
}
