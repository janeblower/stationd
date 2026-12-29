//! The arguments of a call, made to fit the schema of the tool, as models are
//! loose with types.

use serde_json::{Map, Value};

/// Numbers in strings and whole floats become what the schema asks for, `null`
/// and an empty string are as good as nothing, and unknown keys pass: rules
/// give some that the model is not told of.
pub fn fit(schema: &Value, args: Value) -> Result<Map<String, Value>, String> {
    let given = match args {
        Value::Object(given) => given,
        Value::Null => Map::new(),
        _ => return Err("the arguments must be an object".into()),
    };
    let mut out = Map::new();
    for (name, value) in given {
        let value = value_of(&schema["properties"][&name], &name, value)?;
        if !value.is_null() && value != "" {
            out.insert(name, value);
        }
    }
    let required = schema["required"].as_array().into_iter().flatten();
    match required
        .filter_map(Value::as_str)
        .find(|name| !out.contains_key(*name))
    {
        Some(name) => Err(format!("{name} is required")),
        None => Ok(out),
    }
}

fn value_of(schema: &Value, name: &str, value: Value) -> Result<Value, String> {
    if value.is_null() || value == "" {
        return Ok(value);
    }
    let what = |kind: &str| format!("{name} must be {kind}");
    let value = match schema["type"].as_str() {
        Some("integer") => whole(&value).ok_or_else(|| what("a whole number"))?.into(),
        Some("number") => real(&value).ok_or_else(|| what("a number"))?.into(),
        Some("boolean") => match (&value, value.as_str()) {
            (Value::Bool(_), _) => value,
            (_, Some("true")) => true.into(),
            (_, Some("false")) => false.into(),
            _ => return Err(what("true or false")),
        },
        Some("string") => match value {
            Value::String(text) => text.trim().into(),
            Value::Number(_) | Value::Bool(_) => value.to_string().into(),
            _ => return Err(what("a string")),
        },
        Some("array") => {
            let items = match value {
                Value::Array(items) => items,
                one => vec![one],
            };
            let items = items
                .into_iter()
                .map(|item| value_of(&schema["items"], name, item));
            items.collect::<Result<Vec<_>, _>>()?.into()
        }
        Some("object") if !value.is_object() => return Err(what("an object")),
        _ => value,
    };
    if let Some(options) = schema["enum"].as_array()
        && !options.contains(&value)
    {
        return Err(what(&format!("one of {}", schema["enum"])));
    }
    let n = value.as_f64();
    let bound = |key: &str| Some((n?, schema[key].as_f64()?));
    if bound("minimum").is_some_and(|(n, min)| n < min) {
        return Err(what(&format!("{} or more", schema["minimum"])));
    }
    if bound("maximum").is_some_and(|(n, max)| n > max) {
        return Err(what(&format!("{} or less", schema["maximum"])));
    }
    Ok(value)
}

fn real(value: &Value) -> Option<f64> {
    let n = match value.as_str() {
        Some(text) => text.trim().parse().ok(),
        None => value.as_f64(),
    };
    n.filter(|n| n.is_finite())
}

fn whole(value: &Value) -> Option<i64> {
    value
        .as_i64()
        .or_else(|| real(value).filter(|n| n.fract() == 0.0).map(|n| n as i64))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn schema() -> Value {
        json!({"type": "object", "required": ["n"], "properties": {
            "n": {"type": "integer", "minimum": 0, "maximum": 10},
            "minutes": {"type": "number"},
            "on": {"type": "boolean"},
            "city": {"type": "string"},
            "kind": {"type": "string", "enum": ["a", "b"]},
            "days": {"type": "array", "items": {"type": "integer"}},
            "data": {"type": "object"}
        }})
    }

    #[test]
    fn loose_arguments_are_made_to_fit() {
        let loose = json!({"n": "5", "minutes": 2, "on": "true", "city": " Омск ", "days": [1.0, "2"],
            "kind": null, "data": {"x": 1}, "if_paused": true});
        assert_eq!(
            Value::Object(fit(&schema(), loose).unwrap()),
            json!({"n": 5, "minutes": 2.0, "on": true, "city": "Омск", "days": [1, 2],
                "data": {"x": 1}, "if_paused": true})
        );
        let one = fit(&schema(), json!({"n": 1.0, "days": 3, "city": ""})).unwrap();
        assert_eq!(Value::Object(one), json!({"n": 1, "days": [3]}));
        assert!(
            fit(&json!({"type": "object"}), Value::Null)
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn what_cannot_fit_is_named() {
        for (args, error) in [
            (json!({}), "n is required"),
            (json!({"n": null}), "n is required"),
            (json!({"n": 1.5}), "n must be a whole number"),
            (json!({"n": -1}), "n must be 0 or more"),
            (json!({"n": 11}), "n must be 10 or less"),
            (json!({"n": 1, "on": 1}), "on must be true or false"),
            (json!({"n": 1, "city": []}), "city must be a string"),
            (
                json!({"n": 1, "kind": "c"}),
                "kind must be one of [\"a\",\"b\"]",
            ),
            (
                json!({"n": 1, "days": [1, "x"]}),
                "days must be a whole number",
            ),
            (json!({"n": 1, "data": "x"}), "data must be an object"),
            (json!([1]), "the arguments must be an object"),
        ] {
            assert_eq!(fit(&schema(), args.clone()).unwrap_err(), error, "{args}");
        }
    }
}
