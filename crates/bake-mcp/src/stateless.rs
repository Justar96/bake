//! Wire rules of the stateless MCP revision (`2026-07-28`): request metadata,
//! result types, `server/discover` validation, and `subscriptions/listen`
//! filters.
//!
//! Ported from Pi's `packages/mcp/src/protocol/stateless.ts` (v1.12.0,
//! `145f6b3a1f9239e82e587ad60a17290227ae1b55`, MIT).

use std::collections::BTreeMap;

use serde_json::{Map, Value};

use crate::protocol::{Implementation, ProtocolVersion, ServerCapabilities};

/// Error code of a request whose `Mcp-*` headers do not match its body
/// (MCP `2026-07-28`).
pub const HEADER_MISMATCH_ERROR_CODE: i64 = -32020;

/// Error codes MCP `2026-07-28` reserves: header mismatch (`-32020`), missing
/// required client capability (`-32021`), and unsupported protocol version
/// (`-32022`). Only servers of that revision send them.
pub const STATELESS_ERROR_CODES: [i64; 3] = [HEADER_MISMATCH_ERROR_CODE, -32021, -32022];

/// What every stateless request declares about the client in its `_meta`.
#[derive(Clone, Debug, PartialEq)]
pub struct StatelessRequestMeta {
    /// Always [`ProtocolVersion::STATELESS`] (`"2026-07-28"`).
    pub protocol_version: ProtocolVersion,
    /// The client's name and version.
    pub client_info: Implementation,
    /// The client's capabilities object.
    pub client_capabilities: Map<String, Value>,
    /// Optional log level for `notifications/message` on stateless requests.
    pub log_level: Option<String>,
}

/// Return `params` with the stateless request metadata added to its `_meta`,
/// keeping any `_meta` keys `params` already has.
pub fn with_stateless_meta(
    params: Option<Map<String, Value>>,
    meta: &StatelessRequestMeta,
) -> Map<String, Value> {
    let mut out = params.unwrap_or_default();
    let mut meta_obj = match out.remove("_meta") {
        Some(Value::Object(existing)) => existing,
        _ => Map::new(),
    };
    meta_obj.insert(
        "io.modelcontextprotocol/protocolVersion".into(),
        meta.protocol_version.as_str().into(),
    );
    meta_obj.insert(
        "io.modelcontextprotocol/clientInfo".into(),
        meta.client_info.to_value(),
    );
    meta_obj.insert(
        "io.modelcontextprotocol/clientCapabilities".into(),
        Value::Object(meta.client_capabilities.clone()),
    );
    if let Some(level) = &meta.log_level {
        meta_obj.insert(
            "io.modelcontextprotocol/logLevel".into(),
            level.clone().into(),
        );
    }
    out.insert("_meta".into(), Value::Object(meta_obj));
    out
}

/// The validated answer to `server/discover` (MCP `2026-07-28`).
#[derive(Clone, Debug, PartialEq)]
pub struct DiscoverResult {
    /// Protocol versions the server supports.
    pub supported_versions: Vec<String>,
    /// The server's capabilities.
    pub capabilities: ServerCapabilities,
    /// Optional server instructions for the model.
    pub instructions: Option<String>,
    /// The server's name and version from
    /// `_meta["io.modelcontextprotocol/serverInfo"]`, if present and valid.
    pub server_info: Option<Implementation>,
}

/// Validate a `server/discover` result (wire input), extracting
/// `_meta["io.modelcontextprotocol/serverInfo"]` when present.
pub fn validate_discover_result(value: Value) -> Result<DiscoverResult, String> {
    let Value::Object(mut object) = value else {
        return Err("Invalid MCP server/discover result".into());
    };
    let Some(Value::Array(raw_versions)) = object.remove("supportedVersions") else {
        return Err("Invalid MCP server/discover result".into());
    };
    let mut supported_versions = Vec::with_capacity(raw_versions.len());
    for version in raw_versions {
        let Value::String(text) = version else {
            return Err("Invalid MCP server/discover result".into());
        };
        supported_versions.push(text);
    }
    let Some(Value::Object(capabilities)) = object.remove("capabilities") else {
        return Err("Invalid MCP server/discover result".into());
    };
    let instructions = match object.remove("instructions") {
        None => None,
        Some(Value::String(text)) => Some(text),
        Some(_) => return Err("Invalid MCP server/discover result".into()),
    };
    // Servers SHOULD name themselves, but need not.
    let server_info = object
        .get("_meta")
        .and_then(Value::as_object)
        .and_then(|meta| meta.get("io.modelcontextprotocol/serverInfo"))
        .and_then(Value::as_object)
        .and_then(|info| {
            let name = info.get("name")?.as_str()?.to_owned();
            let version = info.get("version")?.as_str()?.to_owned();
            let title = info.get("title").and_then(Value::as_str).map(str::to_owned);
            Some(Implementation {
                name,
                version,
                title,
            })
        });
    Ok(DiscoverResult {
        supported_versions,
        capabilities: ServerCapabilities::from_raw(capabilities),
        instructions,
        server_info,
    })
}

/// A request the server needs answered before it can complete a stateless
/// request (MCP `2026-07-28`).
#[derive(Clone, Debug, PartialEq)]
pub struct InputRequest {
    /// The JSON-RPC method the server asks the client to answer.
    pub method: String,
    /// Optional parameters object for the input request.
    pub params: Option<Map<String, Value>>,
}

/// A stateless request result classified by `resultType`.
#[derive(Clone, Debug, PartialEq)]
pub enum StatelessResult {
    /// Result is complete (`resultType` omitted or `"complete"`).
    Complete(Value),
    /// Server needs client input before completing the request.
    InputRequired {
        /// Keyed input requests the client must answer.
        input_requests: BTreeMap<String, InputRequest>,
        /// Opaque server state token to echo back on the next round.
        request_state: Option<String>,
    },
    /// A result type defined by an MCP extension (`upload_required`, etc.).
    Extension {
        /// The extension's `resultType` string.
        result_type: String,
        /// The full unchecked result object.
        result: Map<String, Value>,
    },
}

/// Read the `resultType` of a stateless result (wire input).
///
/// A result without `resultType` or with `"complete"` is complete; unknown
/// string result types are returned as [`StatelessResult::Extension`].
pub fn read_stateless_result(method: &str, value: Value) -> Result<StatelessResult, String> {
    let Value::Object(object) = value else {
        return Err(format!("Invalid MCP {method} result"));
    };
    let result_type = match object.get("resultType") {
        None => return Ok(StatelessResult::Complete(Value::Object(object))),
        Some(Value::String(text)) if text == "complete" => {
            return Ok(StatelessResult::Complete(Value::Object(object)));
        }
        Some(Value::String(text)) => text.clone(),
        Some(other) => {
            return Err(format!("Unsupported MCP {method} result type: {other}"));
        }
    };
    if result_type != "input_required" {
        return Ok(StatelessResult::Extension {
            result_type,
            result: object,
        });
    }
    let has_requests = object.contains_key("inputRequests");
    let has_state = object.contains_key("requestState");
    let input_requests = match object.get("inputRequests") {
        None => BTreeMap::new(),
        Some(Value::Object(map)) => {
            let mut parsed = BTreeMap::new();
            for (key, item) in map {
                let Some(req_obj) = item.as_object() else {
                    return Err(format!("Invalid input requests in MCP {method} result"));
                };
                let Some(req_method) = req_obj.get("method").and_then(Value::as_str) else {
                    return Err(format!("Invalid input requests in MCP {method} result"));
                };
                let req_params = match req_obj.get("params") {
                    None => None,
                    Some(Value::Object(params)) => Some(params.clone()),
                    Some(_) => {
                        return Err(format!("Invalid input requests in MCP {method} result"));
                    }
                };
                parsed.insert(
                    key.clone(),
                    InputRequest {
                        method: req_method.to_owned(),
                        params: req_params,
                    },
                );
            }
            parsed
        }
        Some(_) => return Err(format!("Invalid input requests in MCP {method} result")),
    };
    let request_state = match object.get("requestState") {
        None => None,
        Some(Value::String(state)) => Some(state.clone()),
        Some(_) => return Err(format!("Invalid request state in MCP {method} result")),
    };
    if !has_requests && !has_state {
        return Err(format!(
            "MCP {method} result requires input but names neither input requests nor request state"
        ));
    }
    Ok(StatelessResult::InputRequired {
        input_requests,
        request_state,
    })
}

/// Notification types a `subscriptions/listen` stream delivers (MCP `2026-07-28`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SubscriptionFilter {
    /// Subscribe to `notifications/tools/list_changed`.
    pub tools_list_changed: Option<bool>,
    /// Subscribe to `notifications/prompts/list_changed`.
    pub prompts_list_changed: Option<bool>,
    /// Subscribe to `notifications/resources/list_changed`.
    pub resources_list_changed: Option<bool>,
    /// Resource URIs to subscribe to.
    pub resource_subscriptions: Option<Vec<String>>,
}

impl SubscriptionFilter {
    /// Serialize the filter to the wire JSON object, omitting unset fields.
    pub fn to_value(&self) -> Value {
        let mut object = Map::new();
        if let Some(value) = self.tools_list_changed {
            object.insert("toolsListChanged".into(), value.into());
        }
        if let Some(value) = self.prompts_list_changed {
            object.insert("promptsListChanged".into(), value.into());
        }
        if let Some(value) = self.resources_list_changed {
            object.insert("resourcesListChanged".into(), value.into());
        }
        if let Some(uris) = &self.resource_subscriptions {
            object.insert(
                "resourceSubscriptions".into(),
                Value::Array(uris.iter().cloned().map(Value::String).collect()),
            );
        }
        Value::Object(object)
    }
}

/// The subscription a notification belongs to (`_meta`), by the id of its
/// `subscriptions/listen` request.
pub fn subscription_id_of(params: Option<&Value>) -> Option<&Value> {
    params?
        .as_object()?
        .get("_meta")?
        .as_object()?
        .get("io.modelcontextprotocol/subscriptionId")
}

/// The notification types a `notifications/subscriptions/acknowledged` agrees
/// to (wire input); unknown or invalid fields are left out.
pub fn read_subscription_filter(params: Option<&Value>) -> SubscriptionFilter {
    let Some(value) = params
        .and_then(Value::as_object)
        .and_then(|obj| obj.get("notifications"))
        .and_then(Value::as_object)
    else {
        return SubscriptionFilter::default();
    };
    let tools_list_changed = value.get("toolsListChanged").and_then(Value::as_bool);
    let prompts_list_changed = value.get("promptsListChanged").and_then(Value::as_bool);
    let resources_list_changed = value.get("resourcesListChanged").and_then(Value::as_bool);
    let resource_subscriptions = value
        .get("resourceSubscriptions")
        .and_then(Value::as_array)
        .and_then(|items| {
            items
                .iter()
                .map(|item| item.as_str().map(str::to_owned))
                .collect::<Option<Vec<_>>>()
        });
    SubscriptionFilter {
        tools_list_changed,
        prompts_list_changed,
        resources_list_changed,
        resource_subscriptions,
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn meta() -> StatelessRequestMeta {
        StatelessRequestMeta {
            protocol_version: ProtocolVersion::STATELESS,
            client_info: Implementation::new("test-client", "1.0.0"),
            client_capabilities: Map::new(),
            log_level: None,
        }
    }

    #[test]
    fn with_stateless_meta_merges_existing_meta_and_optional_log_level() {
        let mut params = Map::new();
        params.insert("name".into(), "echo".into());
        params.insert("_meta".into(), json!({"progressToken": 7}));
        let mut m = meta();
        m.log_level = Some("info".into());
        let merged = with_stateless_meta(Some(params), &m);
        assert_eq!(
            Value::Object(merged),
            json!({
                "name": "echo",
                "_meta": {
                    "progressToken": 7,
                    "io.modelcontextprotocol/protocolVersion": "2026-07-28",
                    "io.modelcontextprotocol/clientInfo": {"name": "test-client", "version": "1.0.0"},
                    "io.modelcontextprotocol/clientCapabilities": {},
                    "io.modelcontextprotocol/logLevel": "info",
                }
            })
        );
    }

    #[test]
    fn validate_discover_result_checks_shape_and_optional_server_info() {
        let ok = validate_discover_result(json!({
            "supportedVersions": ["2026-07-28"],
            "capabilities": {"tools": {}},
            "instructions": "Hello",
            "_meta": {
                "io.modelcontextprotocol/serverInfo": {
                    "name": "s",
                    "version": "2.0.0",
                    "title": "S"
                }
            }
        }))
        .unwrap();
        assert_eq!(ok.supported_versions, vec!["2026-07-28"]);
        assert!(ok.capabilities.tools().is_some());
        assert_eq!(ok.instructions.as_deref(), Some("Hello"));
        assert_eq!(
            ok.server_info,
            Some(Implementation {
                name: "s".into(),
                version: "2.0.0".into(),
                title: Some("S".into()),
            })
        );

        let minimal = validate_discover_result(json!({
            "supportedVersions": ["2026-07-28"],
            "capabilities": {}
        }))
        .unwrap();
        assert_eq!(minimal.server_info, None);
        assert_eq!(minimal.instructions, None);

        for bad in [
            json!(null),
            json!([]),
            json!({"supportedVersions": [1], "capabilities": {}}),
            json!({"supportedVersions": ["2026-07-28"], "capabilities": []}),
            json!({"supportedVersions": ["2026-07-28"], "capabilities": {}, "instructions": 42}),
        ] {
            assert!(validate_discover_result(bad.clone()).is_err(), "{bad}");
        }
    }

    #[test]
    fn read_stateless_result_classifies_complete_input_required_and_extension() {
        assert!(matches!(
            read_stateless_result("tools/call", json!({"content": []})),
            Ok(StatelessResult::Complete(_))
        ));
        assert!(matches!(
            read_stateless_result(
                "tools/call",
                json!({"resultType": "complete", "content": []})
            ),
            Ok(StatelessResult::Complete(_))
        ));
        let input = read_stateless_result(
            "tools/call",
            json!({
                "resultType": "input_required",
                "inputRequests": {"p": {"method": "ping"}},
                "requestState": "s1"
            }),
        )
        .unwrap();
        match input {
            StatelessResult::InputRequired {
                input_requests,
                request_state,
            } => {
                assert_eq!(request_state.as_deref(), Some("s1"));
                assert_eq!(input_requests["p"].method, "ping");
                assert_eq!(input_requests["p"].params, None);
            }
            other => panic!("unexpected {other:?}"),
        }
        let ext = read_stateless_result(
            "tools/call",
            json!({"resultType": "upload_required", "requestState": "u1"}),
        )
        .unwrap();
        assert!(matches!(
            ext,
            StatelessResult::Extension { ref result_type, .. } if result_type == "upload_required"
        ));

        assert!(read_stateless_result("tools/call", json!(1)).is_err());
        assert!(read_stateless_result("tools/call", json!({"resultType": 1})).is_err());
        assert!(
            read_stateless_result("tools/call", json!({"resultType": "input_required"})).is_err()
        );
        assert!(
            read_stateless_result(
                "tools/call",
                json!({"resultType": "input_required", "requestState": 9})
            )
            .is_err()
        );
        assert!(
            read_stateless_result(
                "tools/call",
                json!({"resultType": "input_required", "inputRequests": {"a": {"method": 1}}})
            )
            .is_err()
        );
    }

    #[test]
    fn subscription_helpers_read_id_and_filter() {
        let params = json!({
            "_meta": {"io.modelcontextprotocol/subscriptionId": 7},
            "notifications": {
                "toolsListChanged": true,
                "promptsListChanged": "bad",
                "resourcesListChanged": false,
                "resourceSubscriptions": ["file:///a", "file:///b"],
                "bogus": 1
            }
        });
        assert_eq!(subscription_id_of(Some(&params)), Some(&json!(7)));
        let filter = read_subscription_filter(Some(&params));
        assert_eq!(
            filter,
            SubscriptionFilter {
                tools_list_changed: Some(true),
                prompts_list_changed: None,
                resources_list_changed: Some(false),
                resource_subscriptions: Some(vec!["file:///a".into(), "file:///b".into()]),
            }
        );
        assert_eq!(
            filter.to_value(),
            json!({
                "toolsListChanged": true,
                "resourcesListChanged": false,
                "resourceSubscriptions": ["file:///a", "file:///b"],
            })
        );
    }
}
