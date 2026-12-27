//! JSON Schemas for Anthropic's structured outputs, which take a part of
//! JSON Schema and answer 400 for anything else
//! (platform.claude.com/docs/en/build-with-claude/structured-outputs).

use serde_json::{Map, Value};
use std::collections::HashSet;

/// A schema in the form Anthropic takes.
pub(crate) struct OutputSchema {
    pub schema: Value,
    /// Whether limits on values were left out, which the model then has to be
    /// told about.
    pub relaxed: bool,
}

/// `None` when the schema cannot be expressed: it is recursive, has objects
/// with free keys, or uses other parts of JSON Schema.
pub(crate) fn output_schema(schema: &Value) -> Option<OutputSchema> {
    if is_recursive(schema, schema, &mut References::default()) {
        return None;
    }
    let mut relaxed = false;
    let schema = convert(schema, &mut relaxed)?;
    Some(OutputSchema { schema, relaxed })
}

fn convert(schema: &Value, relaxed: &mut bool) -> Option<Value> {
    let schema = schema.as_object()?;
    let mut out = Map::new();
    for (key, value) in schema {
        let value = match key.as_str() {
            "type" | "enum" | "const" | "$ref" | "title" | "description" | "default"
            | "required" => value.clone(),
            "properties" | "$defs" | "definitions" => {
                let mut children = Map::new();
                for (name, child) in value.as_object()? {
                    children.insert(name.clone(), convert(child, relaxed)?);
                }
                Value::Object(children)
            }
            "items" => convert(value, relaxed)?,
            "anyOf" | "allOf" => Value::Array(
                value
                    .as_array()?
                    .iter()
                    .map(|child| convert(child, relaxed))
                    .collect::<Option<_>>()?,
            ),
            "additionalProperties" if value == false => continue,
            "format" if value.as_str().is_some_and(is_known_format) => value.clone(),
            // They say nothing about valid values.
            "$schema" | "$id" | "$comment" | "examples" | "deprecated" | "readOnly"
            | "writeOnly" => continue,
            "format" | "pattern" | "minimum" | "maximum" | "exclusiveMinimum"
            | "exclusiveMaximum" | "multipleOf" | "minLength" | "maxLength" | "minItems"
            | "maxItems" | "uniqueItems" | "minProperties" | "maxProperties" => {
                *relaxed = true;
                continue;
            }
            _ => return None,
        };
        out.insert(key.clone(), value);
    }
    if is_object_schema(schema) {
        // An object without listed keys would only ever come back empty.
        if !schema.contains_key("properties") {
            return None;
        }
        out.insert("additionalProperties".into(), Value::Bool(false));
    }
    Some(Value::Object(out))
}

fn is_object_schema(schema: &Map<String, Value>) -> bool {
    let named = match schema.get("type") {
        Some(Value::String(name)) => name == "object",
        Some(Value::Array(names)) => names.iter().any(|name| name == "object"),
        _ => false,
    };
    named || schema.contains_key("properties")
}

fn is_known_format(format: &str) -> bool {
    matches!(
        format,
        "date-time"
            | "time"
            | "date"
            | "duration"
            | "email"
            | "hostname"
            | "uri"
            | "ipv4"
            | "ipv6"
            | "uuid"
    )
}

#[derive(Default)]
struct References<'a> {
    /// Being followed right now.
    open: HashSet<&'a str>,
    /// Followed to the end without coming back.
    done: HashSet<&'a str>,
}

/// Whether following `$ref`s from `schema` leads back to one of them. A
/// reference that leads nowhere counts as recursive: neither can be used.
fn is_recursive<'a>(root: &'a Value, schema: &'a Value, seen: &mut References<'a>) -> bool {
    match schema {
        Value::Object(fields) => fields.iter().any(|(key, value)| match key.as_str() {
            "$ref" => {
                let Some(target) = value.as_str() else {
                    return true;
                };
                let Some(found) = target.strip_prefix('#').and_then(|p| root.pointer(p)) else {
                    return true;
                };
                if seen.done.contains(target) {
                    return false;
                }
                if target == "#" || !seen.open.insert(target) {
                    return true;
                }
                let recursive = is_recursive(root, found, seen);
                seen.open.remove(target);
                seen.done.insert(target);
                recursive
            }
            // Reached through the references to them.
            "$defs" | "definitions" => false,
            "enum" | "const" | "default" | "examples" => false,
            _ => is_recursive(root, value, seen),
        }),
        Value::Array(items) => items.iter().any(|item| is_recursive(root, item, seen)),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn objects_are_closed_and_limits_are_left_out() {
        let out = output_schema(&json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object",
            "properties": {
                "age": {"type": "integer", "minimum": 0},
                "home": {"$ref": "#/$defs/Place"},
                "minimum": {"type": ["string", "null"], "format": "date"},
            },
            "required": ["age"],
            "$defs": {"Place": {"type": "object", "properties": {"city": {"type": "string"}}}},
        }))
        .unwrap();
        assert!(out.relaxed);
        assert_eq!(
            out.schema,
            json!({
                "type": "object",
                "properties": {
                    "age": {"type": "integer"},
                    "home": {"$ref": "#/$defs/Place"},
                    "minimum": {"type": ["string", "null"], "format": "date"},
                },
                "required": ["age"],
                "$defs": {"Place": {
                    "type": "object",
                    "properties": {"city": {"type": "string"}},
                    "additionalProperties": false,
                }},
                "additionalProperties": false,
            })
        );
    }

    #[test]
    fn a_schema_that_already_fits_is_kept() {
        let schema = json!({
            "type": "object",
            "properties": {"tags": {"type": "array", "items": {"enum": ["a", "b"]}}},
            "required": ["tags"],
            "additionalProperties": false,
        });
        let out = output_schema(&schema).unwrap();
        assert!(!out.relaxed);
        assert_eq!(out.schema, schema);
    }

    #[test]
    fn what_cannot_be_expressed_is_reported() {
        for schema in [
            json!({"type": "object", "additionalProperties": {"type": "number"}, "properties": {}}),
            json!({"type": "object"}),
            json!({"oneOf": [{"type": "string"}]}),
            json!({"type": "string", "nullable": true}),
            json!({"type": "object", "properties": {"next": {"$ref": "#"}}}),
            json!({
                "$ref": "#/$defs/Node",
                "$defs": {"Node": {
                    "type": "object",
                    "properties": {"children": {"type": "array", "items": {"$ref": "#/$defs/Node"}}},
                }},
            }),
            json!({"$ref": "https://example.com/schema.json"}),
            json!(true),
        ] {
            assert!(output_schema(&schema).is_none(), "{schema}");
        }
    }
}
