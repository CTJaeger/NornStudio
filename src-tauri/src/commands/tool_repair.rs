//! Repairs a tool call before it is checked and run.
//!
//! Smaller models get the shape of a call wrong in a handful of ways that
//! leave no doubt about what was meant: the arguments packed into a string,
//! a number or a switch written as text, `null` for a field left out, a tool
//! or field name carried over from another harness. Sending such a call back
//! with an error costs a round and often gets the same call again. So what
//! the tool's schema settles beyond doubt is put right here, and nothing
//! else: a call this module does not understand goes on as it came.

use serde_json::{Map, Value};

use crate::providers::{ToolCall, ToolSpec};

/// Tool names models carry over from elsewhere, used only when no tool has
/// the name that was called.
const TOOL_ALIASES: &[(&str, &str)] = &[
    ("bash", "run_command"),
    ("shell", "run_command"),
    ("execute_command", "run_command"),
    ("run_shell_command", "run_command"),
    ("read", "read_file"),
    ("view", "read_file"),
    ("cat", "read_file"),
    ("write", "write_file"),
    ("create_file", "write_file"),
    ("edit", "edit_file"),
    ("str_replace", "edit_file"),
    ("replace", "edit_file"),
    ("ls", "list_dir"),
    ("list", "list_dir"),
    ("list_directory", "list_dir"),
    ("grep", "search"),
    ("websearch", "web_search"),
    ("webfetch", "web_fetch"),
    ("fetch", "web_fetch"),
];

/// Field names carried over the same way, used only when the schema has the
/// right one, the call does not, and the schema does not know the wrong one.
const FIELD_ALIASES: &[(&str, &str)] = &[
    ("file_path", "path"),
    ("filepath", "path"),
    ("filename", "path"),
    ("file", "path"),
    ("old_string", "old_text"),
    ("old_str", "old_text"),
    ("new_string", "new_text"),
    ("new_str", "new_text"),
    ("text", "content"),
    ("file_text", "content"),
];

/// Puts right what the schema settles. Returns whether anything changed.
pub fn repair(call: &mut ToolCall, specs: &[ToolSpec]) -> bool {
    let mut changed = false;
    if !specs.iter().any(|s| s.name == call.name) {
        let lower = call.name.to_lowercase();
        let known = TOOL_ALIASES
            .iter()
            .find(|(from, _)| *from == lower)
            .map(|(_, to)| *to)
            // A name that differs only in case or in `-` for `_`.
            .or_else(|| {
                let plain = lower.replace('-', "_");
                specs
                    .iter()
                    .find(|s| s.name.to_lowercase() == plain)
                    .map(|s| s.name.as_str())
            })
            .filter(|to| specs.iter().any(|s| s.name == *to));
        if let Some(to) = known {
            call.name = to.to_string();
            changed = true;
        }
    }
    let Some(spec) = specs.iter().find(|s| s.name == call.name) else {
        return changed;
    };
    let Ok(mut value) = serde_json::from_str::<Value>(&call.arguments) else {
        // Not JSON at all: cut off, or free text. Nothing to settle.
        return changed;
    };
    let before = value.clone();
    // The whole object packed into a string.
    if let Some(inner) = value.as_str().and_then(parsed_object) {
        value = inner;
    }
    if let Value::Object(fields) = &mut value {
        if spec.name == "run_command" {
            command_line(fields);
        }
        object(fields, &spec.input_schema);
    }
    if value != before
        && let Ok(text) = serde_json::to_string(&value)
    {
        call.arguments = text;
        changed = true;
    }
    changed
}

fn parsed_object(text: &str) -> Option<Value> {
    serde_json::from_str::<Value>(text)
        .ok()
        .filter(Value::is_object)
}

/// `run_command` takes the command split into `argv`. A call that brings one
/// line instead (`command`, `cmd`, or `argv` as text) gets the line handed
/// to the system's shell, which is what the line was written for.
fn command_line(fields: &mut Map<String, Value>) {
    let line = match fields.get("argv") {
        Some(Value::String(line)) => match serde_json::from_str::<Value>(line) {
            // An array written as text is put right with the other fields.
            Ok(Value::Array(_)) => return,
            _ => Some(line.clone()),
        },
        Some(_) => return,
        None => ["command", "cmd"]
            .iter()
            .find_map(|key| fields.get(*key).and_then(Value::as_str))
            .map(str::to_string),
    };
    let Some(line) = line.filter(|l| !l.trim().is_empty()) else {
        return;
    };
    let shell: [&str; 2] = if cfg!(windows) {
        ["cmd", "/c"]
    } else {
        ["sh", "-c"]
    };
    fields.remove("command");
    fields.remove("cmd");
    fields.insert(
        "argv".to_string(),
        Value::Array(vec![shell[0].into(), shell[1].into(), line.into()]),
    );
}

fn object(fields: &mut Map<String, Value>, schema: &Value) {
    let Some(properties) = schema.get("properties").and_then(Value::as_object) else {
        return;
    };
    for (from, to) in FIELD_ALIASES {
        if properties.contains_key(*to)
            && !properties.contains_key(*from)
            && !fields.contains_key(*to)
            && let Some(value) = fields.remove(*from)
        {
            fields.insert((*to).to_string(), value);
        }
    }
    let required: Vec<&str> = schema
        .get("required")
        .and_then(Value::as_array)
        .map(|names| names.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    // `null` for a field that may be left out is the field left out.
    fields.retain(|name, value| {
        !(value.is_null() && properties.contains_key(name) && !required.contains(&name.as_str()))
    });
    for (name, value) in fields.iter_mut() {
        if let Some(property) = properties.get(name) {
            field(value, property);
        }
    }
}

fn field(value: &mut Value, schema: &Value) {
    let kind = schema.get("type").and_then(Value::as_str).unwrap_or("");
    match (kind, &*value) {
        ("integer", Value::String(text)) => {
            if let Ok(number) = text.trim().parse::<i64>() {
                *value = number.into();
            }
        }
        // 20.0 for 20.
        ("integer", Value::Number(number)) => {
            if !number.is_i64()
                && !number.is_u64()
                && let Some(whole) = number
                    .as_f64()
                    .filter(|f| f.fract() == 0.0 && f.abs() < 9e15)
            {
                *value = (whole as i64).into();
            }
        }
        ("number", Value::String(text)) => {
            if let Some(number) = text
                .trim()
                .parse::<f64>()
                .ok()
                .and_then(serde_json::Number::from_f64)
            {
                *value = Value::Number(number);
            }
        }
        ("boolean", Value::String(text)) => match text.trim().to_lowercase().as_str() {
            "true" => *value = true.into(),
            "false" => *value = false.into(),
            _ => {}
        },
        ("array", Value::String(text)) => {
            if let Ok(parsed @ Value::Array(_)) = serde_json::from_str::<Value>(text) {
                *value = parsed;
            }
        }
        ("object", Value::String(text)) => {
            if let Some(parsed) = parsed_object(text) {
                *value = parsed;
            }
        }
        _ => {}
    }
    match value {
        Value::Object(fields) => object(fields, schema),
        Value::Array(items) => {
            if let Some(item_schema) = schema.get("items") {
                for item in items {
                    field(item, item_schema);
                }
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn specs() -> Vec<ToolSpec> {
        let spec = |name: &str, schema: Value| ToolSpec {
            name: name.to_string(),
            description: String::new(),
            input_schema: schema,
        };
        vec![
            spec(
                "read_file",
                json!({"type": "object", "properties": {
                    "path": {"type": "string"},
                    "offset": {"type": "integer"},
                    "limit": {"type": "integer"}
                }, "required": ["path"]}),
            ),
            spec(
                "edit_file",
                json!({"type": "object", "properties": {
                    "path": {"type": "string"},
                    "old_text": {"type": "string"},
                    "new_text": {"type": "string"},
                    "replace_all": {"type": "boolean"}
                }, "required": ["path", "old_text", "new_text"]}),
            ),
            spec(
                "run_command",
                json!({"type": "object", "properties": {
                    "argv": {"type": "array", "items": {"type": "string"}},
                    "background": {"type": "boolean"}
                }, "required": ["argv"]}),
            ),
            spec(
                "mcp__files__file",
                json!({"type": "object", "properties": {
                    "file": {"type": "string"},
                    "path": {"type": "string"}
                }}),
            ),
        ]
    }

    fn repaired(name: &str, arguments: Value) -> (String, Value, bool) {
        let mut call = ToolCall {
            id: "1".to_string(),
            name: name.to_string(),
            arguments: match arguments {
                Value::String(raw) => raw,
                other => other.to_string(),
            },
        };
        let changed = repair(&mut call, &specs());
        let value = serde_json::from_str(&call.arguments).unwrap_or(Value::Null);
        (call.name, value, changed)
    }

    #[test]
    fn a_call_that_is_right_stays_as_it_came() {
        let raw = r#"{ "path": "a.txt",  "limit": 5 }"#;
        let mut call = ToolCall {
            id: "1".to_string(),
            name: "read_file".to_string(),
            arguments: raw.to_string(),
        };
        assert!(!repair(&mut call, &specs()));
        assert_eq!(call.arguments, raw);
    }

    #[test]
    fn text_for_a_number_or_a_switch_becomes_the_value() {
        let (_, value, changed) = repaired(
            "read_file",
            json!({"path": "a.txt", "offset": "20", "limit": 5.0}),
        );
        assert!(changed);
        assert_eq!(value, json!({"path": "a.txt", "offset": 20, "limit": 5}));
        let (_, value, _) = repaired(
            "edit_file",
            json!({"path": "a", "old_text": "1", "new_text": "true", "replace_all": "True"}),
        );
        // Text that a text field asks for stays text.
        assert_eq!(
            value,
            json!({"path": "a", "old_text": "1", "new_text": "true", "replace_all": true})
        );
        // Not a number: left for the tool to refuse.
        let (_, value, changed) = repaired("read_file", json!({"path": "a", "limit": "many"}));
        assert!(!changed);
        assert_eq!(value["limit"], "many");
    }

    #[test]
    fn packed_arguments_are_unpacked() {
        let (_, value, changed) = repaired(
            "read_file",
            Value::String(r#""{\"path\":\"a.txt\",\"limit\":\"3\"}""#.to_string()),
        );
        assert!(changed);
        assert_eq!(value, json!({"path": "a.txt", "limit": 3}));
        let (_, value, _) = repaired(
            "run_command",
            json!({"argv": "[\"git\", \"status\"]", "background": "false"}),
        );
        assert_eq!(
            value,
            json!({"argv": ["git", "status"], "background": false})
        );
    }

    #[test]
    fn null_for_a_field_left_out_is_dropped_and_a_needed_one_stays() {
        let (_, value, _) = repaired(
            "read_file",
            json!({"path": null, "offset": null, "other": null}),
        );
        assert_eq!(value, json!({"path": null, "other": null}));
    }

    #[test]
    fn names_from_elsewhere_find_their_tool() {
        let (name, value, changed) = repaired("Bash", json!({"command": "npm test"}));
        assert!(changed);
        assert_eq!(name, "run_command");
        let shell = if cfg!(windows) {
            json!(["cmd", "/c", "npm test"])
        } else {
            json!(["sh", "-c", "npm test"])
        };
        assert_eq!(value, json!({"argv": shell}));
        let (name, value, _) = repaired(
            "Edit",
            json!({"file_path": "a", "old_string": "x", "new_string": "y"}),
        );
        assert_eq!(name, "edit_file");
        assert_eq!(
            value,
            json!({"path": "a", "old_text": "x", "new_text": "y"})
        );
        assert_eq!(repaired("Read-File", json!({"path": "a"})).0, "read_file");
        // No such tool and no such name elsewhere: as it came.
        let (name, _, changed) = repaired("teleport", json!({"to": "x"}));
        assert_eq!(name, "teleport");
        assert!(!changed);
    }

    #[test]
    fn a_field_the_tool_knows_is_never_renamed() {
        let (_, value, changed) = repaired("mcp__files__file", json!({"file": "a"}));
        assert!(!changed);
        assert_eq!(value, json!({"file": "a"}));
        // Both given: the right one stands.
        let (_, value, _) = repaired("read_file", json!({"path": "a", "file_path": "b"}));
        assert_eq!(value["path"], "a");
    }

    #[test]
    fn what_is_no_json_is_left_alone() {
        let mut call = ToolCall {
            id: "1".to_string(),
            name: "read_file".to_string(),
            arguments: r#"{"path": "a.tx"#.to_string(),
        };
        assert!(!repair(&mut call, &specs()));
        assert_eq!(call.arguments, r#"{"path": "a.tx"#);
    }
}
