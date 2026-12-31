//! Tool definitions, results and the host interface the server calls.

use serde::Serialize;
use serde_json::{json, Value};
use std::future::Future;
use std::pin::Pin;

pub type BoxFuture<T> = Pin<Box<dyn Future<Output = T> + Send + 'static>>;

/// One MCP tool as listed by `tools/list`.
#[derive(Clone, Debug, Serialize)]
pub struct ToolDef {
    pub name: String,
    pub description: String,
    #[serde(rename = "inputSchema")]
    pub input_schema: Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub annotations: Option<ToolAnnotations>,
}

impl ToolDef {
    pub fn new(name: impl Into<String>, description: impl Into<String>, input_schema: Value) -> Self {
        Self {
            name: name.into(),
            description: description.into(),
            input_schema,
            annotations: None,
        }
    }

    pub fn with_annotations(mut self, annotations: ToolAnnotations) -> Self {
        self.annotations = Some(annotations);
        self
    }
}

/// Behaviour hints from the MCP `ToolAnnotations` object. Hints are advisory
/// for clients; the server decides what it actually allows.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct ToolAnnotations {
    #[serde(rename = "readOnlyHint", skip_serializing_if = "Option::is_none")]
    pub read_only_hint: Option<bool>,
    #[serde(rename = "destructiveHint", skip_serializing_if = "Option::is_none")]
    pub destructive_hint: Option<bool>,
    #[serde(rename = "idempotentHint", skip_serializing_if = "Option::is_none")]
    pub idempotent_hint: Option<bool>,
    #[serde(rename = "openWorldHint", skip_serializing_if = "Option::is_none")]
    pub open_world_hint: Option<bool>,
}

impl ToolAnnotations {
    /// Reads data without changing the account or the client.
    pub fn read_only() -> Self {
        Self {
            read_only_hint: Some(true),
            destructive_hint: Some(false),
            idempotent_hint: Some(true),
            open_world_hint: Some(false),
        }
    }

    /// Changes Discord on behalf of the signed-in user. `destructive` is true
    /// when the change can remove or overwrite something.
    pub fn write(destructive: bool) -> Self {
        Self {
            read_only_hint: Some(false),
            destructive_hint: Some(destructive),
            idempotent_hint: Some(false),
            open_world_hint: Some(true),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum ContentBlock {
    Text { text: String },
}

/// Result of `tools/call`. `structured` is returned as `structuredContent`
/// when present, alongside the text copy that every client can read.
#[derive(Clone, Debug, PartialEq)]
pub struct ToolResult {
    pub content: Vec<ContentBlock>,
    pub structured: Option<Value>,
    pub is_error: bool,
}

impl ToolResult {
    /// A successful result whose data is JSON. The text block is compact JSON.
    pub fn json(value: Value) -> Self {
        let text = serde_json::to_string(&value).unwrap_or_else(|_| "null".into());
        Self {
            content: vec![ContentBlock::Text { text }],
            structured: Some(value),
            is_error: false,
        }
    }

    /// A successful result that is only text.
    pub fn text(text: impl Into<String>) -> Self {
        Self {
            content: vec![ContentBlock::Text { text: text.into() }],
            structured: None,
            is_error: false,
        }
    }

    /// A tool-level failure (bad argument, disabled mode, Discord refused
    /// something). Returned as a normal result with `isError: true`.
    pub fn error(message: impl Into<String>) -> Self {
        Self {
            content: vec![ContentBlock::Text { text: message.into() }],
            structured: None,
            is_error: true,
        }
    }

    pub fn to_json(&self) -> Value {
        let mut value = json!({ "content": self.content });
        if self.is_error {
            value["isError"] = Value::Bool(true);
        }
        if let Some(structured) = &self.structured {
            value["structuredContent"] = structured.clone();
        }
        value
    }
}

/// A protocol-level tool-call error raised by the host before or instead of
/// running the tool. Execution failures belong in `Ok(ToolResult::error(..))`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ToolError {
    UnknownTool(String),
    InvalidParams(String),
    Internal(String),
}

/// Supplies the tool catalogue and executes calls. The server may call methods
/// from several connection tasks at once, so implementations must be `Sync`.
pub trait ToolHost: Send + Sync + 'static {
    fn tools(&self) -> Vec<ToolDef>;

    fn call(&self, name: String, arguments: Value) -> BoxFuture<Result<ToolResult, ToolError>>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json_result_has_text_and_structured_content() {
        let result = ToolResult::json(json!({"id":"1","name":"general"}));
        let wire = result.to_json();
        assert_eq!(wire["content"][0]["type"], "text");
        assert_eq!(wire["content"][0]["text"], r#"{"id":"1","name":"general"}"#);
        assert_eq!(wire["structuredContent"]["id"], "1");
        assert!(wire.get("isError").is_none());
    }

    #[test]
    fn error_result_sets_is_error() {
        let wire = ToolResult::error("nope").to_json();
        assert_eq!(wire["isError"], true);
        assert_eq!(wire["content"][0]["text"], "nope");
        assert!(wire.get("structuredContent").is_none());
    }

    #[test]
    fn annotations_use_camel_case_and_omit_unset_fields() {
        let value = serde_json::to_value(ToolAnnotations::read_only()).unwrap();
        assert_eq!(value["readOnlyHint"], true);
        assert_eq!(value["destructiveHint"], false);
        assert_eq!(value["idempotentHint"], true);
        assert_eq!(value["openWorldHint"], false);
        let write = serde_json::to_value(ToolAnnotations::write(true)).unwrap();
        assert_eq!(write["readOnlyHint"], false);
        assert_eq!(write["destructiveHint"], true);
    }
}
