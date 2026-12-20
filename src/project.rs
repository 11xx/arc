//! Small JSON projections for commands whose full reports are intentionally rich.

use anyhow::{bail, Context, Result};
use serde_json::{Map, Value};

/// Return the value at a dotted object-key/array-index path.
pub fn get(value: Value, path: &str) -> Option<Value> {
    path.split('.').try_fold(value, |value, part| match value {
        Value::Object(values) => values.get(part).cloned(),
        Value::Array(values) => part
            .parse::<usize>()
            .ok()
            .and_then(|index| values.get(index).cloned()),
        _ => None,
    })
}

/// Return a top-level object containing the requested comma-separated fields.
///
/// For a JSON array, each element is projected with the same field list so
/// list and query views filter consistently.
pub fn fields(value: Value, fields: &str) -> Value {
    let names: Vec<&str> = fields
        .split(',')
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .collect();
    match value {
        Value::Object(values) => select_object_fields(values, &names),
        Value::Array(items) => Value::Array(
            items
                .into_iter()
                .map(|item| match item {
                    Value::Object(values) => select_object_fields(values, &names),
                    _ => Value::Object(Map::new()),
                })
                .collect(),
        ),
        _ => Value::Object(Map::new()),
    }
}

fn select_object_fields(values: Map<String, Value>, names: &[&str]) -> Value {
    let selected = names
        .iter()
        .filter_map(|field| {
            values
                .get(*field)
                .cloned()
                .map(|value| ((*field).to_string(), value))
        })
        .collect();
    Value::Object(selected)
}

/// Outcome of applying `--get` or `--fields` to captured stdout bytes.
#[derive(Debug, Eq, PartialEq)]
pub enum SelectedBytes {
    /// Formatted lines ready to print to stdout, preserving `exit_code`.
    Lines(Vec<String>),
    /// Captured stdout was empty on a non-zero exit; preserve `exit_code`.
    EmptyNonZero,
    /// Captured stdout was not valid JSON (caller should exit 2).
    NotJson(String),
}

/// Select `--get` or `--fields` from captured stdout bytes.
///
/// When `allow_ndjson` is true and the whole buffer is not one JSON document,
/// each non-empty line is parsed and projected independently.
pub fn select_bytes(
    bytes: &[u8],
    get_path: Option<&str>,
    field_list: Option<&str>,
    allow_ndjson: bool,
    exit_code: i32,
) -> Result<SelectedBytes> {
    let flag = if get_path.is_some() {
        "--get"
    } else {
        "--fields"
    };
    let text = String::from_utf8_lossy(bytes);
    if text.trim().is_empty() {
        if exit_code != 0 {
            return Ok(SelectedBytes::EmptyNonZero);
        }
        if allow_ndjson {
            return Ok(SelectedBytes::Lines(Vec::new()));
        }
        return Ok(SelectedBytes::NotJson(format!(
            "{flag} received no JSON output (pass --json)"
        )));
    }
    if let Ok(value) = serde_json::from_str::<Value>(&text) {
        return Ok(SelectedBytes::Lines(vec![format_selected(
            value, get_path, field_list,
        )?]));
    }
    if allow_ndjson {
        let mut parsed = Vec::new();
        let mut all_json = true;
        for line in text.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            match serde_json::from_str::<Value>(trimmed) {
                Ok(value) => parsed.push(value),
                Err(_) => {
                    all_json = false;
                    break;
                }
            }
        }
        if all_json && !parsed.is_empty() {
            let mut out = Vec::with_capacity(parsed.len());
            for value in parsed {
                out.push(format_selected(value, get_path, field_list)?);
            }
            return Ok(SelectedBytes::Lines(out));
        }
    }
    Ok(SelectedBytes::NotJson(format!(
        "{flag} requires JSON output (pass --json)"
    )))
}

fn format_selected(
    value: Value,
    get_path: Option<&str>,
    field_list: Option<&str>,
) -> Result<String> {
    match (get_path, field_list) {
        (Some(path), None) => {
            let value = get(value, path).with_context(|| format!("no value at {path}"))?;
            Ok(match value {
                Value::String(value) => value,
                Value::Array(_) | Value::Object(_) => serde_json::to_string(&value)?,
                value => value.to_string(),
            })
        }
        (None, Some(field_list)) => Ok(serde_json::to_string(&fields(value, field_list))?),
        (None, None) => Ok(serde_json::to_string_pretty(&value)?),
        (Some(_), Some(_)) => bail!("--get and --fields are mutually exclusive"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn gets_nested_object_values() {
        let value = json!({"claim": {"owner": {"actor": "Ada"}}});
        assert_eq!(get(value, "claim.owner.actor"), Some(json!("Ada")));
    }

    #[test]
    fn gets_array_indices() {
        let value = json!({"gates": [{"result": "pass"}]});
        assert_eq!(get(value, "gates.0.result"), Some(json!("pass")));
    }

    #[test]
    fn missing_path_returns_none() {
        assert_eq!(get(json!({"claim": null}), "claim.owner"), None);
    }

    #[test]
    fn fields_projects_objects_and_arrays_and_trims_names() {
        let obj = json!({"schema": "arc-x/1", "id": "a", "extra": 1});
        assert_eq!(
            fields(obj, "schema, id, missing"),
            json!({"schema": "arc-x/1", "id": "a"})
        );

        let arr = json!([
            {"change_id": "c1", "status": "open", "extra": true},
            {"change_id": "c2", "status": "closed"}
        ]);
        assert_eq!(
            fields(arr, "change_id,status"),
            json!([
                {"change_id": "c1", "status": "open"},
                {"change_id": "c2", "status": "closed"}
            ])
        );
        assert_eq!(fields(json!("scalar"), "a"), json!({}));
    }

    #[test]
    fn select_bytes_handles_single_ndjson_empty_and_non_json() {
        let single = br#"{"schema":"arc-config/1","items":[{"k":"v"}]}"#;
        assert_eq!(
            select_bytes(single, Some("items.0.k"), None, false, 0).unwrap(),
            SelectedBytes::Lines(vec!["v".to_string()])
        );
        assert_eq!(
            select_bytes(single, None, Some("schema"), false, 0).unwrap(),
            SelectedBytes::Lines(vec![r#"{"schema":"arc-config/1"}"#.to_string()])
        );
        let ndjson = b"{\"id\":1,\"t\":\"a\"}\n{\"id\":2,\"t\":\"b\"}\n";
        assert_eq!(
            select_bytes(ndjson, Some("t"), None, true, 0).unwrap(),
            SelectedBytes::Lines(vec!["a".to_string(), "b".to_string()])
        );
        assert!(matches!(
            select_bytes(ndjson, Some("t"), None, false, 0).unwrap(),
            SelectedBytes::NotJson(_)
        ));
        assert!(matches!(
            select_bytes(b"plain text\n", Some("t"), None, false, 0).unwrap(),
            SelectedBytes::NotJson(_)
        ));
        assert_eq!(
            select_bytes(b"", Some("t"), None, false, 1).unwrap(),
            SelectedBytes::EmptyNonZero
        );
        assert_eq!(
            select_bytes(b"", Some("t"), None, true, 0).unwrap(),
            SelectedBytes::Lines(Vec::new())
        );
        assert!(matches!(
            select_bytes(b"", Some("t"), None, false, 0).unwrap(),
            SelectedBytes::NotJson(_)
        ));
    }
}
