//! One layer of schema-directed repair. Keep the source bytes outside the
//! selected values, including duplicate keys, numeric literals and escapes.
use serde::de::{MapAccess, Visitor};
use serde::Deserializer;
use serde_json::{value::RawValue, Value};
use std::borrow::Cow;
use std::collections::HashSet;

use super::MAX_REPAIR_BYTES;

/// Apply only to the execution copy of a call, before classifying or reviewing it.
/// Avoid constructing a tool schema for oversized or already unquoted inputs.
pub fn repair_schema_args(args: &mut String, schema: impl FnOnce() -> Value) {
    if args.len() > MAX_REPAIR_BYTES
        || !args
            .split(':')
            .skip(1)
            .any(|v| v.trim_start().starts_with('"'))
    {
        return;
    }
    if let Cow::Owned(repaired) = repair_fields(args, &schema()) {
        *args = repaired;
    }
}

fn repair_fields<'a>(args: &'a str, schema: &Value) -> Cow<'a, str> {
    let Some(properties) = schema.get("properties").and_then(Value::as_object) else {
        return Cow::Borrowed(args);
    };
    if args.len() > MAX_REPAIR_BYTES || !args.trim_start().starts_with('{') {
        return Cow::Borrowed(args);
    }
    // Common text-only tools (write, patch, etc.) can carry large payloads.
    if properties
        .values()
        .all(|p| p.get("type").and_then(Value::as_str) == Some("string"))
    {
        return Cow::Borrowed(args);
    }
    let mut parser = serde_json::Deserializer::from_str(args);
    let visitor = Fields { args, properties };
    parser
        .deserialize_map(visitor)
        .and_then(|result| {
            parser.end()?;
            Ok(result)
        })
        .unwrap_or(Cow::Borrowed(args))
}

struct Fields<'a, 's> {
    args: &'a str,
    properties: &'s serde_json::Map<String, Value>,
}

impl<'de> Visitor<'de> for Fields<'de, '_> {
    type Value = Cow<'de, str>;

    fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("tool argument object")
    }

    fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<Self::Value, M::Error> {
        let mut seen = HashSet::new();
        let mut output = String::new();
        let mut cursor = 0;
        while let Some((key, value)) = map.next_entry::<String, &'de RawValue>()? {
            let property = self.properties.get(&key);
            // Leave duplicate handling to the tool's own parser.
            if !seen.insert(key) {
                return Err(serde::de::Error::custom("duplicate tool argument"));
            }
            let Some(property) = property else { continue };
            let raw = value.get();
            if !raw.starts_with('"') {
                continue;
            }
            let Some(decoded) = decode(raw, property) else {
                continue;
            };
            // A borrowed RawValue from the slice deserializer spans the exact
            // JSON token in args. Never search by text (values can repeat).
            let start = raw.as_ptr() as usize - self.args.as_ptr() as usize;
            output.push_str(&self.args[cursor..start]);
            output.push_str(&decoded);
            cursor = start + raw.len();
        }
        if cursor == 0 {
            return Ok(Cow::Borrowed(self.args));
        }
        output.push_str(&self.args[cursor..]);
        Ok(Cow::Owned(output))
    }
}

fn decode(raw: &str, property: &Value) -> Option<String> {
    let mut types = Vec::new();
    collect_types(property, &mut types, 0)?;
    if types.contains(&"string") {
        return None;
    }
    let text = serde_json::from_str::<String>(raw).ok()?;
    let literal = text.trim_matches([' ', '\r', '\n', '\t']);
    let allowed = match literal.as_bytes().first()? {
        b'{' if types.contains(&"object") => {
            serde_json::from_str::<Value>(literal).ok()?.is_object()
        }
        b'[' if types.contains(&"array") => serde_json::from_str::<Value>(literal).ok()?.is_array(),
        b't' | b'f' => types.contains(&"boolean") && matches!(text.as_str(), "true" | "false"),
        _ if types.contains(&"integer") || types.contains(&"number") => {
            // Require the number to round-trip without changing a digit. In
            // particular overflowed integers and underflow to zero stay quoted.
            let number = text.parse::<serde_json::Number>().ok()?;
            (types.contains(&"number") || number.is_i64() || number.is_u64())
                && number.to_string() == text
        }
        _ => false,
    };
    allowed.then_some(text)
}

// Decline ambiguous or unsupported alternatives instead of guessing from the
// first branch. An untyped branch may allow the string as supplied.
fn collect_types<'a>(schema: &'a Value, types: &mut Vec<&'a str>, depth: u8) -> Option<()> {
    if depth > 8 {
        return None;
    }
    let before = types.len();
    match schema.get("type") {
        Some(Value::String(t)) => types.push(t),
        Some(Value::Array(items)) => {
            for item in items {
                types.push(item.as_str()?);
            }
        }
        Some(_) => return None,
        None => {}
    }
    // An intersection requires satisfying every constraint. Do not treat
    // allOf as a union or guess what a referenced schema permits.
    if schema.get("allOf").is_some() || schema.get("$ref").is_some() {
        return None;
    }
    for keyword in ["anyOf", "oneOf"] {
        if let Some(branches) = schema.get(keyword) {
            // Sibling constraints apply together. Only combine alternatives
            // within a single keyword, never with a sibling type or union.
            let branches = branches.as_array()?;
            if types.len() != before || branches.is_empty() {
                return None;
            }
            for branch in branches {
                collect_types(branch, types, depth + 1)?;
            }
        }
    }
    (types.len() > before).then_some(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn unquoted_arguments_do_not_build_a_schema() {
        for input in ["{}", r#"{"limit":12,"force":true}"#] {
            let mut args = input.to_owned();
            repair_schema_args(&mut args, || -> Value {
                panic!("unnecessary schema lookup")
            });
            assert_eq!(args, input);
        }
    }

    #[test]
    fn repair_is_local_and_unambiguous() {
        let schema = json!({"properties":{"n":{"type":"integer"},"rate":{"type":"number"}}});
        let input = r#" { "id":18446744073709551617, "note":"3", "n":"3", "nested":{"n":"3"}, "s":"\u0061" } "#;
        assert_eq!(
            repair_fields(input, &schema),
            input.replace(r#""n":"3", "nested""#, r#""n":3, "nested""#)
        );
        for input in [
            r#"{"n":"3","n":4}"#,
            r#"{"n":"3"} trailing"#,
            r#"{"n":"3",}"#,
            r#"{"rate":"18446744073709551617"}"#,
            r#"{"rate":"1e-400"}"#,
            r#"{"rate":"9007199254740993.5"}"#,
        ] {
            assert_eq!(repair_fields(input, &schema), input);
        }
    }

    #[test]
    fn sibling_constraints_are_not_alternatives() {
        for property in [
            json!({"type":"integer","anyOf":[{"type":"integer"},{"type":"boolean"}]}),
            json!({"anyOf":[{"type":"integer"}],"oneOf":[{"type":"integer"},{"type":"boolean"}]}),
            json!({"allOf":[{"type":"integer"},{"type":"boolean"}]}),
        ] {
            let schema = json!({"properties":{"n":property}});
            let input = r#"{"n":"true"}"#;
            assert_eq!(repair_fields(input, &schema), input);
        }
        let schema = json!({"properties":{"n":{"anyOf":[{"type":"integer"},{"type":"boolean"}]}}});
        assert_eq!(repair_fields(r#"{"n":"true"}"#, &schema), r#"{"n":true}"#);
    }

    #[test]
    fn unions_respect_the_value_and_preserve_ambiguous_strings() {
        for ty in [json!(["integer", "boolean"]), json!(["boolean", "integer"])] {
            let schema = json!({"properties":{
                "n":{"type":ty},
                "flag":{"type":ty},
                "text":{"anyOf":[{"type":"integer"},{"type":"string"}]},
                "unknown":{"oneOf":[{"type":"number"},{}]}
            }});
            assert_eq!(
                repair_fields(
                    r#"{"n":"3","flag":"true","text":"42","unknown":"42"}"#,
                    &schema
                ),
                r#"{"n":3,"flag":true,"text":"42","unknown":"42"}"#
            );
        }
    }

    #[test]
    fn quoted_scalars_coerce_to_the_declared_type() {
        let schema = serde_json::json!({
            "properties": {
                "limit": {"type": "integer"},
                "rate": {"type": "number"},
                "force": {"type": "boolean"},
                "pattern": {"type": "string"}
            }
        });
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&repair_fields(
                r#"{"limit":"100","rate":"1.5","force":"true","pattern":"abc"}"#,
                &schema
            ))
            .unwrap(),
            serde_json::json!({"limit": 100, "rate": 1.5, "force": true, "pattern": "abc"})
        );
    }

    #[test]
    fn number_coercion_preserves_large_integer_precision() {
        // Beyond 2^53 a float round-trip could silently drop digits.
        let schema = serde_json::json!({"properties": {"big": {"type": "number"}}});
        let coerced = serde_json::from_str::<serde_json::Value>(&repair_fields(
            r#"{"big":"9007199254740993"}"#,
            &schema,
        ))
        .unwrap();
        assert_eq!(coerced["big"].as_i64(), Some(9007199254740993));
        // A genuine float still coerces through f64.
        let float_schema = serde_json::json!({"properties": {"rate": {"type": "number"}}});
        let float_coerced = serde_json::from_str::<serde_json::Value>(&repair_fields(
            r#"{"rate":"1.5"}"#,
            &float_schema,
        ))
        .unwrap();
        assert_eq!(float_coerced["rate"].as_f64(), Some(1.5));
    }

    #[test]
    fn declared_strings_and_unparsable_values_pass_through() {
        let schema =
            serde_json::json!({"properties": {"id": {"type": "string"}, "n": {"type": "integer"}}});
        // A string field that looks like a number stays a string.
        assert_eq!(
            &*repair_fields(r#"{"id":"123","n":"7"}"#, &schema),
            r#"{"id":"123","n":7}"#
        );
        // Not a number after all: the tool's own validation still rejects it.
        assert_eq!(&*repair_fields(r#"{"n":"abc"}"#, &schema), r#"{"n":"abc"}"#);
        // The unchanged path BORROWS (no copy): the returned Cow points at the
        // input slice, so we never copy the whole argument string.
        let input = r#"{"n":"abc"}"#;
        assert!(matches!(
            repair_fields(input, &schema),
            std::borrow::Cow::Borrowed(_)
        ));
    }

    #[test]
    fn oversized_arguments_skip_coercion_and_borrow() {
        // A multi-hundred-KB argument is not run through the DOM parse (the
        // defense-in-depth bound matching `repair_tool_args`); it is returned
        // borrowed, verbatim.
        let big = format!("{{\"n\":\"{}\"}}", "x".repeat(600 * 1024));
        let schema = serde_json::json!({"properties": {"n": {"type": "integer"}}});
        let out = repair_fields(&big, &schema);
        assert!(matches!(out, std::borrow::Cow::Borrowed(_)));
        assert_eq!(&*out, big.as_str());
    }

    #[test]
    fn malformed_arguments_and_missing_schemas_are_returned_verbatim() {
        assert_eq!(
            &*repair_fields("{not json", &serde_json::json!({})),
            "{not json"
        );
        let no_properties = serde_json::json!({"type": "object"});
        assert_eq!(
            &*repair_fields(r#"{"limit":"100"}"#, &no_properties),
            r#"{"limit":"100"}"#
        );
        // Malformed JSON also borrows (the parse failed, nothing changed).
        assert!(matches!(
            repair_fields("{not json", &serde_json::json!({})),
            std::borrow::Cow::Borrowed(_)
        ));
    }

    #[test]
    fn array_form_type_declarations_are_coerced_too() {
        // JSON Schema allows `type` to be an array; the optional-numeric shape
        // (`["integer","null"]`) is common and must not be skipped — a quoted
        // scalar in such a field is coerced exactly like the string form. A
        // non-coercible array (all `string`/`null`)
        // is left untouched.
        let schema = serde_json::json!({
            "properties": {
                "optional_count": {"type": ["integer", "null"]},
                "optional_flag": {"type": ["boolean", "null"]},
                "plain": {"type": ["string", "null"]}
            }
        });
        let coerced = serde_json::from_str::<serde_json::Value>(&repair_fields(
            r#"{"optional_count":"7","optional_flag":"false","plain":"8"}"#,
            &schema,
        ))
        .unwrap();
        assert_eq!(coerced["optional_count"], serde_json::json!(7));
        assert_eq!(coerced["optional_flag"], serde_json::json!(false));
        assert_eq!(
            coerced["plain"],
            serde_json::json!("8"),
            "a string-only array stays a string"
        );
        // A union that ALSO permits `string` (`["integer","string"]`) is left
        // untouched: the schema explicitly allows the string value, so coercing
        // it rewrites a value the tool accepts as-is — the coercion may only fix
        // a value the schema would REJECT as a string.
        let union_schema = serde_json::json!({
            "properties": {
                "flexible": {"type": ["integer", "string"]},
                "strict": {"type": ["integer", "null"]}
            }
        });
        let union_coerced = serde_json::from_str::<serde_json::Value>(&repair_fields(
            r#"{"flexible":"100","strict":"200"}"#,
            &union_schema,
        ))
        .unwrap();
        assert_eq!(
            union_coerced["flexible"],
            serde_json::json!("100"),
            "a string-permitting union keeps the string value: {union_coerced:?}"
        );
        assert_eq!(
            union_coerced["strict"],
            serde_json::json!(200),
            "a string-free union still coerces: {union_coerced:?}"
        );
    }
}
