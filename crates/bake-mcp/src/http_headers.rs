//! HTTP headers that MCP `2026-07-28` mirrors from the request body:
//! `Mcp-Method`, `Mcp-Name`, and `Mcp-Param-*` for tool arguments a tool's
//! input schema marks with `x-mcp-header`.
//!
//! Ported from Pi's `packages/mcp/src/protocol/http-headers.ts` (v1.12.0,
//! `145f6b3a1f9239e82e587ad60a17290227ae1b55`, MIT).

use std::collections::HashSet;

use serde_json::{Map, Value};

const HEADER_ANNOTATION: &str = "x-mcp-header";
/// Input schemas come from the server; deeper nesting is not worth walking.
const MAX_SCHEMA_DEPTH: usize = 64;
/// Keywords whose values are instance data, not schemas, so an `x-mcp-header`
/// key in them is no annotation.
const DATA_KEYWORDS: [&str; 4] = ["const", "default", "enum", "examples"];
const PRIMITIVE_TYPES: [&str; 3] = ["string", "integer", "boolean"];

/// One tool argument mirrored into a header: the `properties` path to it and
/// the header name part (`Mcp-Param-<header>`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ToolHeaderBinding {
    /// Property path from the tool's root `inputSchema.properties`.
    pub path: Vec<String>,
    /// The suffix after `Mcp-Param-`.
    pub header: String,
}

/// A tool's header bindings, or why its `x-mcp-header` annotations are
/// invalid.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ToolHeaderBindings {
    /// Every annotation in the tool's schema is valid.
    Valid(Vec<ToolHeaderBinding>),
    /// At least one annotation is invalid; HTTP clients exclude this tool.
    Invalid(String),
}

/// Encode `value` for an `Mcp-*` HTTP header: as-is when it is plain
/// printable ASCII (`0x20..=0x7e`) without leading or trailing whitespace and
/// does not look like `=?base64?...?=`, otherwise standard Base64 of its
/// UTF-8 bytes wrapped in `=?base64?...?=`.
pub fn encode_header_value(value: &str) -> String {
    let trimmed = value.trim();
    let plain = trimmed.len() == value.len()
        && !is_base64_sentinel(value)
        && value.bytes().all(|byte| (0x20..=0x7e).contains(&byte));
    if plain {
        value.to_owned()
    } else {
        format!("=?base64?{}?=", base64_encode(value.as_bytes()))
    }
}

fn is_base64_sentinel(value: &str) -> bool {
    value.len() >= "=?base64??=".len() && value.starts_with("=?base64?") && value.ends_with("?=")
}

/// RFC 4648 standard Base64 encoder with `=` padding.
fn base64_encode(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    let (chunks, remainder) = input.as_chunks::<3>();
    for chunk in chunks {
        let n = (u32::from(chunk[0]) << 16) | (u32::from(chunk[1]) << 8) | u32::from(chunk[2]);
        out.push(TABLE[((n >> 18) & 0x3f) as usize] as char);
        out.push(TABLE[((n >> 12) & 0x3f) as usize] as char);
        out.push(TABLE[((n >> 6) & 0x3f) as usize] as char);
        out.push(TABLE[(n & 0x3f) as usize] as char);
    }
    match remainder {
        [a] => {
            let n = u32::from(*a) << 16;
            out.push(TABLE[((n >> 18) & 0x3f) as usize] as char);
            out.push(TABLE[((n >> 12) & 0x3f) as usize] as char);
            out.push('=');
            out.push('=');
        }
        [a, b] => {
            let n = (u32::from(*a) << 16) | (u32::from(*b) << 8);
            out.push(TABLE[((n >> 18) & 0x3f) as usize] as char);
            out.push(TABLE[((n >> 12) & 0x3f) as usize] as char);
            out.push(TABLE[((n >> 6) & 0x3f) as usize] as char);
            out.push('=');
        }
        _ => {}
    }
    out
}

/// `Mcp-Method`, and `Mcp-Name` for the methods that name a tool, prompt, or
/// resource (`tools/call`, `prompts/get`, `resources/read`).
pub fn standard_request_headers(method: &str, params: Option<&Value>) -> Vec<(String, String)> {
    let mut headers = vec![("Mcp-Method".to_owned(), method.to_owned())];
    let name = match method {
        "resources/read" => params
            .and_then(Value::as_object)
            .and_then(|obj| obj.get("uri"))
            .and_then(Value::as_str),
        "tools/call" | "prompts/get" => params
            .and_then(Value::as_object)
            .and_then(|obj| obj.get("name"))
            .and_then(Value::as_str),
        _ => None,
    };
    if let Some(name) = name {
        headers.push(("Mcp-Name".to_owned(), encode_header_value(name)));
    }
    headers
}

/// Inspect a tool's `inputSchema` for `x-mcp-header` annotations (wire input).
///
/// Annotations are valid only on `string`, `integer`, and `boolean` properties
/// reached from the schema root through `properties` alone, with non-empty
/// RFC 9110 token names that are unique ignoring case. Clients on HTTP exclude
/// tools with an invalid annotation.
pub fn tool_header_bindings(input_schema: &Map<String, Value>) -> ToolHeaderBindings {
    let mut bindings = Vec::new();
    let mut seen = HashSet::new();
    let mut problem: Option<String> = None;

    if let Some(Value::Object(properties)) = input_schema.get("properties") {
        for (name, property) in properties {
            visit(
                property,
                Some(vec![name.clone()]),
                1,
                &mut bindings,
                &mut seen,
                &mut problem,
            );
        }
    }
    for (key, value) in input_schema {
        if key == HEADER_ANNOTATION {
            if problem.is_none() {
                problem = Some(format!("{HEADER_ANNOTATION} on the schema root"));
            }
        } else if key != "properties" && !DATA_KEYWORDS.contains(&key.as_str()) {
            visit(value, None, 1, &mut bindings, &mut seen, &mut problem);
        }
    }
    match problem {
        Some(reason) => ToolHeaderBindings::Invalid(reason),
        None => ToolHeaderBindings::Valid(bindings),
    }
}

fn visit(
    schema: &Value,
    path: Option<Vec<String>>,
    depth: usize,
    bindings: &mut Vec<ToolHeaderBinding>,
    seen: &mut HashSet<String>,
    problem: &mut Option<String>,
) {
    if problem.is_some() || depth > MAX_SCHEMA_DEPTH {
        return;
    }
    match schema {
        Value::Array(items) => {
            for item in items {
                visit(item, None, depth + 1, bindings, seen, problem);
            }
        }
        Value::Object(object) => {
            if object.contains_key(HEADER_ANNOTATION) {
                let Some(prop_path) = path.as_ref() else {
                    *problem = Some(format!("{HEADER_ANNOTATION} outside of nested properties"));
                    return;
                };
                match read_annotation(object, seen) {
                    Ok(header) => {
                        seen.insert(header.to_ascii_lowercase());
                        bindings.push(ToolHeaderBinding {
                            path: prop_path.clone(),
                            header,
                        });
                    }
                    Err(reason) => {
                        *problem = Some(reason);
                        return;
                    }
                }
            }
            for (key, value) in object {
                if key == "properties"
                    && let Some(prop_path) = path.as_ref()
                    && let Value::Object(properties) = value
                {
                    for (name, property) in properties {
                        let mut next_path = prop_path.clone();
                        next_path.push(name.clone());
                        visit(
                            property,
                            Some(next_path),
                            depth + 1,
                            bindings,
                            seen,
                            problem,
                        );
                    }
                } else if key != HEADER_ANNOTATION && !DATA_KEYWORDS.contains(&key.as_str()) {
                    visit(value, None, depth + 1, bindings, seen, problem);
                }
            }
        }
        _ => {}
    }
}

fn is_header_token(value: &str) -> bool {
    !value.is_empty()
        && value.bytes().all(|b| {
            b.is_ascii_alphanumeric()
                || matches!(
                    b,
                    b'!' | b'#'
                        | b'$'
                        | b'%'
                        | b'&'
                        | b'\''
                        | b'*'
                        | b'+'
                        | b'-'
                        | b'.'
                        | b'^'
                        | b'_'
                        | b'`'
                        | b'|'
                        | b'~'
                )
        })
}

fn read_annotation(schema: &Map<String, Value>, seen: &HashSet<String>) -> Result<String, String> {
    let invalid = |reason: String| Err(format!("{HEADER_ANNOTATION} {reason}"));
    let Some(header) = schema.get(HEADER_ANNOTATION).and_then(Value::as_str) else {
        return invalid("must be a non-empty string".into());
    };
    if header.is_empty() {
        return invalid("must be a non-empty string".into());
    }
    if !is_header_token(header) {
        return invalid(format!("\"{header}\" is not a valid header name"));
    }
    if seen.contains(&header.to_ascii_lowercase()) {
        return invalid(format!("\"{header}\" is not unique"));
    }
    let valid_type = match schema.get("type") {
        Some(Value::String(kind)) => PRIMITIVE_TYPES.contains(&kind.as_str()),
        Some(Value::Array(items)) => {
            let non_null: Vec<&Value> = items
                .iter()
                .filter(|item| item.as_str() != Some("null"))
                .collect();
            non_null.len() == 1
                && non_null[0]
                    .as_str()
                    .is_some_and(|kind| PRIMITIVE_TYPES.contains(&kind))
        }
        _ => false,
    };
    if !valid_type {
        return invalid(format!(
            "\"{header}\" must be on a string, integer, or boolean property"
        ));
    }
    Ok(header.to_owned())
}

/// `Mcp-Param-*` headers for a tool call. Arguments that are absent, null, or
/// not primitive (`string`, `integer`, `boolean`) get no header.
pub fn tool_param_headers(
    bindings: &[ToolHeaderBinding],
    args: Option<&Map<String, Value>>,
) -> Vec<(String, String)> {
    let mut headers = Vec::new();
    let Some(args) = args else {
        return headers;
    };
    for binding in bindings {
        let mut current: Option<&Value> = None;
        for (index, key) in binding.path.iter().enumerate() {
            current = if index == 0 {
                args.get(key)
            } else {
                current
                    .and_then(Value::as_object)
                    .and_then(|obj| obj.get(key))
            };
        }
        if let Some(encoded) = current.and_then(param_header_value) {
            headers.push((format!("Mcp-Param-{}", binding.header), encoded));
        }
    }
    headers
}

fn param_header_value(value: &Value) -> Option<String> {
    match value {
        Value::String(text) => Some(encode_header_value(text)),
        Value::Bool(flag) => Some(flag.to_string()),
        Value::Number(number) => {
            if let Some(i) = number.as_i64() {
                Some(i.to_string())
            } else if let Some(u) = number.as_u64() {
                Some(u.to_string())
            } else {
                number
                    .as_f64()
                    .filter(|f| f.is_finite() && f.fract() == 0.0)
                    .map(|f| format!("{f:.0}"))
            }
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;
    use serde_json::json;

    use super::*;

    fn base64_decode(input: &str) -> Vec<u8> {
        let val = |b: u8| -> u8 {
            match b {
                b'A'..=b'Z' => b - b'A',
                b'a'..=b'z' => b - b'a' + 26,
                b'0'..=b'9' => b - b'0' + 52,
                b'+' => 62,
                b'/' => 63,
                _ => panic!("invalid base64 byte {b}"),
            }
        };
        let bytes = input.as_bytes();
        assert_eq!(bytes.len() % 4, 0);
        let mut out = Vec::with_capacity(bytes.len() / 4 * 3);
        let (chunks, _) = bytes.as_chunks::<4>();
        for chunk in chunks {
            let a = val(chunk[0]);
            let b = val(chunk[1]);
            out.push((a << 2) | (b >> 4));
            if chunk[2] != b'=' {
                let c = val(chunk[2]);
                out.push((b << 4) | (c >> 2));
                if chunk[3] != b'=' {
                    let d = val(chunk[3]);
                    out.push((c << 6) | d);
                }
            }
        }
        out
    }

    fn decode_header_value(encoded: &str) -> String {
        if is_base64_sentinel(encoded) {
            let inner = &encoded["=?base64?".len()..encoded.len() - "?=".len()];
            String::from_utf8(base64_decode(inner)).unwrap()
        } else {
            encoded.to_owned()
        }
    }

    #[test]
    fn encode_header_value_matches_spec_examples() {
        for (value, encoded) in [
            ("us-west1", "us-west1"),
            ("us west 1", "us west 1"),
            ("", ""),
            ("Hello, 世界", "=?base64?SGVsbG8sIOS4lueVjA==?="),
            (" padded ", "=?base64?IHBhZGRlZCA=?="),
            ("line1\nline2", "=?base64?bGluZTEKbGluZTI=?="),
            ("\tindented", "=?base64?CWluZGVudGVk?="),
            ("=?base64?literal?=", "=?base64?PT9iYXNlNjQ/bGl0ZXJhbD89?="),
        ] {
            assert_eq!(encode_header_value(value), encoded, "{value:?}");
        }
    }

    #[test]
    fn standard_request_headers_match_pi() {
        assert_eq!(
            standard_request_headers("tools/list", Some(&json!({}))),
            vec![("Mcp-Method".into(), "tools/list".into())]
        );
        assert_eq!(
            standard_request_headers("tools/call", Some(&json!({"name": "my-tool"}))),
            vec![
                ("Mcp-Method".into(), "tools/call".into()),
                ("Mcp-Name".into(), "my-tool".into()),
            ]
        );
        assert_eq!(
            standard_request_headers("prompts/get", Some(&json!({"name": "greet"}))),
            vec![
                ("Mcp-Method".into(), "prompts/get".into()),
                ("Mcp-Name".into(), "greet".into()),
            ]
        );
        assert_eq!(
            standard_request_headers("resources/read", Some(&json!({"uri": "file:///a%20b.txt"}))),
            vec![
                ("Mcp-Method".into(), "resources/read".into()),
                ("Mcp-Name".into(), "file:///a%20b.txt".into()),
            ]
        );
        assert_eq!(
            standard_request_headers("tools/call", Some(&json!({"name": "café"}))),
            vec![
                ("Mcp-Method".into(), "tools/call".into()),
                ("Mcp-Name".into(), "=?base64?Y2Fmw6k=?=".into()),
            ]
        );
    }

    #[test]
    fn tool_header_bindings_collects_nested_properties_and_ignores_instance_data() {
        let schema = json!({
            "type": "object",
            "properties": {
                "region": {"type": "string", "x-mcp-header": "Region"},
                "options": {
                    "type": "object",
                    "properties": {"verbose": {"type": ["boolean", "null"], "x-mcp-header": "Verbose"}}
                },
                "count": {"type": "integer", "x-mcp-header": "Count"},
                "query": {"type": "string"}
            }
        });
        assert_eq!(
            tool_header_bindings(schema.as_object().unwrap()),
            ToolHeaderBindings::Valid(vec![
                ToolHeaderBinding {
                    path: vec!["region".into()],
                    header: "Region".into(),
                },
                ToolHeaderBinding {
                    path: vec!["options".into(), "verbose".into()],
                    header: "Verbose".into(),
                },
                ToolHeaderBinding {
                    path: vec!["count".into()],
                    header: "Count".into(),
                },
            ])
        );

        let with_default = json!({
            "type": "object",
            "properties": {"config": {"type": "object", "default": {"x-mcp-header": "nope"}}}
        });
        assert_eq!(
            tool_header_bindings(with_default.as_object().unwrap()),
            ToolHeaderBindings::Valid(vec![])
        );
    }

    #[test]
    fn tool_header_bindings_rejects_invalid_annotations() {
        let cases = [
            (
                "empty",
                json!({"value": {"type": "string", "x-mcp-header": ""}}),
            ),
            (
                "object",
                json!({"data": {"type": "object", "x-mcp-header": "Data"}}),
            ),
            (
                "array",
                json!({"items": {"type": "array", "items": {"type": "string"}, "x-mcp-header": "Items"}}),
            ),
            (
                "null",
                json!({"nil": {"type": "null", "x-mcp-header": "Nil"}}),
            ),
            (
                "number",
                json!({"ratio": {"type": "number", "x-mcp-header": "Ratio"}}),
            ),
            ("untyped", json!({"value": {"x-mcp-header": "Value"}})),
            (
                "duplicate",
                json!({
                    "field1": {"type": "string", "x-mcp-header": "Region"},
                    "field2": {"type": "string", "x-mcp-header": "Region"},
                }),
            ),
            (
                "duplicate ignoring case",
                json!({
                    "field1": {"type": "string", "x-mcp-header": "MyField"},
                    "field2": {"type": "string", "x-mcp-header": "myfield"},
                }),
            ),
            (
                "space",
                json!({"value": {"type": "string", "x-mcp-header": "My Region"}}),
            ),
            (
                "colon",
                json!({"value": {"type": "string", "x-mcp-header": "Region:Primary"}}),
            ),
            (
                "non-ASCII",
                json!({"value": {"type": "string", "x-mcp-header": "Région"}}),
            ),
            (
                "control character",
                json!({"value": {"type": "string", "x-mcp-header": "Region\t1"}}),
            ),
            (
                "array items",
                json!({"list": {"type": "array", "items": {"type": "string", "x-mcp-header": "Item"}}}),
            ),
            (
                "composition",
                json!({"value": {"anyOf": [{"type": "string", "x-mcp-header": "Value"}]}}),
            ),
        ];
        for (name, properties) in cases {
            let schema = json!({"type": "object", "properties": properties});
            assert!(
                matches!(
                    tool_header_bindings(schema.as_object().unwrap()),
                    ToolHeaderBindings::Invalid(_)
                ),
                "{name}"
            );
        }

        let in_defs =
            json!({"type": "object", "$defs": {"id": {"type": "string", "x-mcp-header": "Id"}}});
        assert!(matches!(
            tool_header_bindings(in_defs.as_object().unwrap()),
            ToolHeaderBindings::Invalid(_)
        ));
        let on_root = json!({"type": "object", "x-mcp-header": "Root"});
        assert!(matches!(
            tool_header_bindings(on_root.as_object().unwrap()),
            ToolHeaderBindings::Invalid(_)
        ));
    }

    #[test]
    fn tool_param_headers_mirrors_primitives_and_omits_others() {
        let bindings = vec![
            ToolHeaderBinding {
                path: vec!["region".into()],
                header: "Region".into(),
            },
            ToolHeaderBinding {
                path: vec!["priority".into()],
                header: "Priority".into(),
            },
            ToolHeaderBinding {
                path: vec!["verbose".into()],
                header: "Verbose".into(),
            },
            ToolHeaderBinding {
                path: vec!["options".into(), "mode".into()],
                header: "Mode".into(),
            },
        ];
        let args = json!({
            "region": " us-west1",
            "priority": 42,
            "verbose": false,
            "options": {"mode": "fast"}
        });
        assert_eq!(
            tool_param_headers(&bindings, args.as_object()),
            vec![
                ("Mcp-Param-Region".into(), "=?base64?IHVzLXdlc3Qx?=".into()),
                ("Mcp-Param-Priority".into(), "42".into()),
                ("Mcp-Param-Verbose".into(), "false".into()),
                ("Mcp-Param-Mode".into(), "fast".into()),
            ]
        );

        let omitted = json!({"region": null, "priority": 1.5, "options": "flat"});
        assert!(tool_param_headers(&bindings, omitted.as_object()).is_empty());
        assert!(tool_param_headers(&bindings, None).is_empty());
    }

    proptest! {
        #[test]
        fn encode_header_value_is_always_safe_ascii_and_roundtrips(input in ".*") {
            let encoded = encode_header_value(&input);
            prop_assert_eq!(encoded.trim(), encoded.as_str());
            prop_assert!(encoded.bytes().all(|b| (0x20..=0x7e).contains(&b)));
            prop_assert_eq!(decode_header_value(&encoded), input);
        }

        #[test]
        fn tool_header_bindings_accepts_only_unique_rfc9110_tokens(
            header_a in "[!#$%&'*+\\-.^_`|~0-9A-Za-z]{1,16}",
            header_b in "[!#$%&'*+\\-.^_`|~0-9A-Za-z]{1,16}",
            kind in prop_oneof![Just("string"), Just("integer"), Just("boolean")],
        ) {
            let schema = json!({
                "type": "object",
                "properties": {
                    "a": {"type": kind, "x-mcp-header": header_a},
                    "b": {"type": kind, "x-mcp-header": header_b},
                }
            });
            let result = tool_header_bindings(schema.as_object().unwrap());
            if header_a.eq_ignore_ascii_case(&header_b) {
                prop_assert!(matches!(result, ToolHeaderBindings::Invalid(_)));
            } else {
                match result {
                    ToolHeaderBindings::Valid(bindings) => {
                        prop_assert_eq!(bindings.len(), 2);
                        prop_assert!(bindings.iter().all(|b| is_header_token(&b.header)));
                    }
                    ToolHeaderBindings::Invalid(reason) => prop_assert!(false, "unexpected invalid: {reason}"),
                }
            }
        }
    }
}
