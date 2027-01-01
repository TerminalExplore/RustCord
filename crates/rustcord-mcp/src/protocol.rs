//! JSON-RPC 2.0 messages and MCP result shapes used by the bridge.

use serde_json::{json, Value};

pub const SERVER_NAME: &str = "rustcord-mcp";
pub const LATEST_PROTOCOL_VERSION: &str = "2025-06-18";
pub const SUPPORTED_PROTOCOL_VERSIONS: &[&str] = &["2025-06-18", "2025-03-26"];

pub const PARSE_ERROR: i64 = -32700;
pub const INVALID_REQUEST: i64 = -32600;
pub const METHOD_NOT_FOUND: i64 = -32601;
pub const INVALID_PARAMS: i64 = -32602;
pub const INTERNAL_ERROR: i64 = -32603;

/// A JSON-RPC message sent by the client.
#[derive(Debug, Clone, PartialEq)]
pub struct RpcMessage {
    /// `None` for notifications.
    pub id: Option<Value>,
    pub method: String,
    pub params: Value,
}

impl RpcMessage {
    pub fn is_notification(&self) -> bool {
        self.id.is_none()
    }
}

/// Parse one JSON-RPC 2.0 message. `Err` is a ready-to-send error response.
///
/// Batches are rejected: MCP 2025-06-18 removed JSON-RPC batching, and older
/// clients still work by sending one message per request.
pub fn parse_message(value: Value) -> Result<RpcMessage, Value> {
    let Some(object) = value.as_object() else {
        return Err(error_response(Value::Null, INVALID_REQUEST, "Invalid Request"));
    };
    if object.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
        return Err(error_response(Value::Null, INVALID_REQUEST, "Invalid Request: jsonrpc must be \"2.0\""));
    }
    let id = match object.get("id") {
        None => None,
        Some(Value::Null) => None,
        Some(id @ (Value::String(_) | Value::Number(_))) => Some(id.clone()),
        Some(_) => return Err(error_response(Value::Null, INVALID_REQUEST, "Invalid Request: id must be a string or number")),
    };
    let Some(method) = object.get("method").and_then(Value::as_str).filter(|m| !m.is_empty()) else {
        return Err(error_response(id.unwrap_or(Value::Null), INVALID_REQUEST, "Invalid Request: method is missing"));
    };
    Ok(RpcMessage {
        id,
        method: method.to_owned(),
        params: object.get("params").cloned().unwrap_or(Value::Null),
    })
}

/// Pick the protocol version to answer with. Per MCP version negotiation, an
/// unknown request falls back to a version this server supports.
pub fn negotiate_version(requested: Option<&str>) -> String {
    match requested {
        Some(v) if SUPPORTED_PROTOCOL_VERSIONS.contains(&v) => v.to_owned(),
        _ => LATEST_PROTOCOL_VERSION.to_owned(),
    }
}

pub fn protocol_version_supported(version: &str) -> bool {
    SUPPORTED_PROTOCOL_VERSIONS.contains(&version)
}

/// Result of the `initialize` request. `protocol` is the negotiated version.
pub fn initialize_result(protocol: &str) -> Value {
    json!({
        "protocolVersion": protocol,
        "capabilities": {
            "tools": { "listChanged": false }
        },
        "serverInfo": {
            "name": SERVER_NAME,
            "version": env!("CARGO_PKG_VERSION")
        },
        "instructions": "Tools for inspecting and controlling the running RustCord client. Read tools are safe. Write tools act on the signed-in Discord account: confirm destructive or public actions with the user before calling them."
    })
}

pub fn success_response(id: Value, result: Value) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "result": result })
}

pub fn error_response(id: Value, code: i64, message: impl Into<String>) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": { "code": code, "message": message.into() }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_request_and_notification() {
        let req = parse_message(json!({"jsonrpc":"2.0","id":7,"method":"ping"})).unwrap();
        assert_eq!(req.id, Some(json!(7)));
        assert_eq!(req.method, "ping");
        assert_eq!(req.params, Value::Null);
        assert!(!req.is_notification());

        let note = parse_message(json!({"jsonrpc":"2.0","method":"notifications/initialized"})).unwrap();
        assert!(note.is_notification());
        assert_eq!(note.method, "notifications/initialized");

        let with_params = parse_message(json!({"jsonrpc":"2.0","id":"a","method":"tools/call","params":{"name":"x"}})).unwrap();
        assert_eq!(with_params.params["name"], "x");
    }

    #[test]
    fn rejects_invalid_messages() {
        for bad in [
            json!([]),
            json!("hello"),
            json!({"jsonrpc":"1.0","id":1,"method":"ping"}),
            json!({"jsonrpc":"2.0","id":1}),
            json!({"jsonrpc":"2.0","id":1,"method":""}),
            json!({"jsonrpc":"2.0","id":{},"method":"ping"}),
        ] {
            let err = parse_message(bad).unwrap_err();
            assert_eq!(err["error"]["code"], INVALID_REQUEST);
            assert_eq!(err["jsonrpc"], "2.0");
        }
    }

    #[test]
    fn null_id_is_a_notification() {
        let msg = parse_message(json!({"jsonrpc":"2.0","id":null,"method":"ping"})).unwrap();
        assert!(msg.is_notification());
    }

    #[test]
    fn negotiates_known_versions_and_falls_back() {
        assert_eq!(negotiate_version(Some("2025-06-18")), "2025-06-18");
        assert_eq!(negotiate_version(Some("2025-03-26")), "2025-03-26");
        assert_eq!(negotiate_version(Some("2099-01-01")), LATEST_PROTOCOL_VERSION);
        assert_eq!(negotiate_version(None), LATEST_PROTOCOL_VERSION);
        assert!(protocol_version_supported("2025-06-18"));
        assert!(!protocol_version_supported("2024-11-05"));
    }

    #[test]
    fn initialize_result_advertises_tools_only() {
        let result = initialize_result("2025-06-18");
        assert_eq!(result["protocolVersion"], "2025-06-18");
        assert_eq!(result["capabilities"]["tools"]["listChanged"], false);
        assert_eq!(result["serverInfo"]["name"], SERVER_NAME);
        assert!(result["capabilities"].get("resources").is_none());
        assert!(result["capabilities"].get("prompts").is_none());
    }
}
