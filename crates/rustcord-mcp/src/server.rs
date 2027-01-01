//! Loopback Streamable HTTP server for MCP.
//!
//! One endpoint, `POST /mcp`, handles JSON-RPC requests. `DELETE /mcp` closes a
//! session. `GET /mcp` is answered with 405 because this server does not send
//! unsolicited messages over an SSE stream.
//!
//! Security model:
//! - binds to 127.0.0.1 (the caller creates the listener);
//! - every request needs the bearer token, compared in constant time;
//! - `Host` and `Origin` are checked against the listening port to block DNS
//!   rebinding and cross-origin browser requests;
//! - sessions are random, idle-expire after an hour and are capped in number.

use crate::auth;
use crate::http::{self, Method, Request, Response};
use crate::protocol::{self, RpcMessage};
use crate::tool::{ToolDef, ToolError, ToolHost};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::io::AsyncWriteExt;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Semaphore;

/// Most sessions kept at once. The oldest is dropped when a new one needs room.
pub const MAX_SESSIONS: usize = 64;
/// Most requests handled at the same time.
pub const MAX_CONNECTIONS: usize = 32;
/// A session that has not been used for this long is gone.
pub const SESSION_IDLE: Duration = Duration::from_secs(60 * 60);
/// How long a client has to send a complete request.
pub const READ_TIMEOUT: Duration = Duration::from_secs(15);
/// How long one tool call may take (a Discord request may need a few seconds).
pub const CALL_TIMEOUT: Duration = Duration::from_secs(120);

struct Server {
    token: String,
    host: Arc<dyn ToolHost>,
    tools: Vec<ToolDef>,
    port: u16,
    sessions: Mutex<HashMap<String, Instant>>,
    permits: Arc<Semaphore>,
}

/// Serve MCP on `listener` until the task is dropped or the listener fails.
///
/// The caller is responsible for binding `listener` to a loopback address.
pub async fn serve(listener: TcpListener, token: String, host: Arc<dyn ToolHost>) -> std::io::Result<()> {
    let port = listener.local_addr()?.port();
    let tools = host.tools();
    let server = Arc::new(Server {
        token,
        host,
        tools,
        port,
        sessions: Mutex::new(HashMap::new()),
        permits: Arc::new(Semaphore::new(MAX_CONNECTIONS)),
    });
    loop {
        let (mut stream, _) = listener.accept().await?;
        let Ok(permit) = server.permits.clone().try_acquire_owned() else {
            let _ = http::write_response(&mut stream, &Response::text(503, "too many concurrent MCP requests")).await;
            continue;
        };
        let server = server.clone();
        tokio::spawn(async move {
            handle_connection(stream, server, permit).await;
        });
    }
}

async fn handle_connection(mut stream: TcpStream, server: Arc<Server>, _permit: tokio::sync::OwnedSemaphorePermit) {
    let read = tokio::time::timeout(READ_TIMEOUT, http::read_request(&mut stream)).await;
    let response = match read {
        Err(_) => Response::text(408, "timed out while reading the request"),
        Ok(Err(error)) => match http::error_response(&error) {
            Some(response) => response,
            None => return,
        },
        Ok(Ok(request)) => server.handle(&request).await,
    };
    let _ = http::write_response(&mut stream, &response).await;
    let _ = stream.shutdown().await;
}

impl Server {
    fn allowed_host(&self, host: &str) -> bool {
        host.eq_ignore_ascii_case(&format!("127.0.0.1:{}", self.port)) || host.eq_ignore_ascii_case(&format!("localhost:{}", self.port))
    }

    fn allowed_origin(&self, origin: &str) -> bool {
        origin.eq_ignore_ascii_case(&format!("http://127.0.0.1:{}", self.port)) || origin.eq_ignore_ascii_case(&format!("http://localhost:{}", self.port))
    }

    async fn handle(&self, request: &Request) -> Response {
        let Some(host) = request.header("host") else {
            return Response::text(400, "missing Host header");
        };
        if !self.allowed_host(host) {
            return Response::text(403, "forbidden Host header");
        }
        if !auth::authorized(request.header("authorization"), &self.token) {
            return Response::json(401, &json!({ "error": "unauthorized" })).with_header("WWW-Authenticate", "Bearer realm=\"rustcord-mcp\"");
        }
        if let Some(origin) = request.header("origin") {
            if !self.allowed_origin(origin) {
                return Response::text(403, "forbidden Origin header");
            }
        }
        if request.path != "/mcp" {
            return Response::text(404, "not found");
        }
        match request.method {
            Method::Post => self.handle_post(request).await,
            Method::Delete => self.handle_delete(request),
            Method::Get => Response::text(405, "this endpoint does not offer a server-sent event stream; use POST /mcp").with_header("Allow", "POST, DELETE"),
            Method::Other => Response::text(405, "method not allowed").with_header("Allow", "POST, DELETE"),
        }
    }

    fn handle_delete(&self, request: &Request) -> Response {
        let Some(session) = request.header("mcp-session-id") else {
            return Response::text(400, "missing Mcp-Session-Id header");
        };
        if self.sessions.lock().unwrap_or_else(|e| e.into_inner()).remove(session).is_some() {
            Response::empty(204)
        } else {
            Response::text(404, "unknown session")
        }
    }

    async fn handle_post(&self, request: &Request) -> Response {
        let Some(content_type) = request.header("content-type") else {
            return Response::text(415, "Content-Type must be application/json");
        };
        let media_type = content_type.split(';').next().unwrap_or_default().trim();
        if !media_type.eq_ignore_ascii_case("application/json") {
            return Response::text(415, "Content-Type must be application/json");
        }
        let value: Value = match serde_json::from_slice(&request.body) {
            Ok(value) => value,
            Err(_) => return Response::json(400, &protocol::error_response(Value::Null, protocol::PARSE_ERROR, "Parse error")),
        };
        if value.is_array() {
            return Response::json(400, &protocol::error_response(Value::Null, protocol::INVALID_REQUEST, "Invalid Request: JSON-RPC batches are not supported"));
        }
        let message = match protocol::parse_message(value) {
            Ok(message) => message,
            Err(error) => return Response::json(400, &error),
        };

        if message.method == "initialize" {
            if message.is_notification() {
                return Response::json(400, &protocol::error_response(Value::Null, protocol::INVALID_REQUEST, "Invalid Request: initialize must be a request"));
            }
            return self.initialize(&message);
        }

        let response_id = message.id.clone().unwrap_or(Value::Null);
        if let Some(version) = request.header("mcp-protocol-version") {
            if !protocol::protocol_version_supported(version) {
                return Response::json(
                    400,
                    &protocol::error_response(response_id, protocol::INVALID_REQUEST, format!("Unsupported MCP-Protocol-Version: {version}")),
                );
            }
        }
        let Some(session) = request.header("mcp-session-id") else {
            return Response::json(400, &protocol::error_response(response_id, protocol::INVALID_REQUEST, "Missing Mcp-Session-Id header; send initialize first"));
        };
        if !self.touch_session(session) {
            return Response::json(404, &protocol::error_response(response_id, protocol::INVALID_REQUEST, "Unknown or expired session; initialize again"));
        }

        // Notifications are acknowledged without a body. None of the MCP
        // notifications need work on this server (`initialized`, `cancelled`).
        if message.is_notification() {
            return Response::empty(202);
        }

        let id = message.id.clone().unwrap_or(Value::Null);
        let body = match self.dispatch(&message).await {
            Ok(result) => protocol::success_response(id, result),
            Err((code, text)) => protocol::error_response(id, code, text),
        };
        Response::json(200, &body).with_header("Mcp-Session-Id", session)
    }

    fn initialize(&self, message: &RpcMessage) -> Response {
        let requested = message.params.get("protocolVersion").and_then(Value::as_str);
        let protocol = protocol::negotiate_version(requested);
        let id = message.id.clone().unwrap_or(Value::Null);
        let session = self.new_session();
        let result = protocol::initialize_result(&protocol);
        Response::json(200, &protocol::success_response(id, result)).with_header("Mcp-Session-Id", session)
    }

    fn new_session(&self) -> String {
        let now = Instant::now();
        let mut sessions = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
        sessions.retain(|_, last| now.saturating_duration_since(*last) < SESSION_IDLE);
        while sessions.len() >= MAX_SESSIONS {
            let Some(oldest) = sessions.iter().min_by_key(|(_, last)| **last).map(|(id, _)| id.clone()) else { break };
            sessions.remove(&oldest);
        }
        loop {
            let id = auth::random_hex(16);
            if !sessions.contains_key(&id) {
                sessions.insert(id.clone(), now);
                return id;
            }
        }
    }

    fn touch_session(&self, id: &str) -> bool {
        let now = Instant::now();
        let mut sessions = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
        match sessions.get_mut(id) {
            Some(last) if now.saturating_duration_since(*last) < SESSION_IDLE => {
                *last = now;
                true
            }
            Some(_) => {
                sessions.remove(id);
                false
            }
            None => false,
        }
    }

    async fn dispatch(&self, message: &RpcMessage) -> Result<Value, (i64, String)> {
        match message.method.as_str() {
            "ping" => Ok(json!({})),
            "tools/list" => Ok(json!({ "tools": self.tools })),
            "tools/call" => self.call_tool(&message.params).await,
            other => Err((protocol::METHOD_NOT_FOUND, format!("Method not found: {other}"))),
        }
    }

    async fn call_tool(&self, params: &Value) -> Result<Value, (i64, String)> {
        let Some(object) = params.as_object() else {
            return Err((protocol::INVALID_PARAMS, "Invalid params: expected an object".into()));
        };
        let Some(name) = object.get("name").and_then(Value::as_str).filter(|name| !name.is_empty()) else {
            return Err((protocol::INVALID_PARAMS, "Invalid params: name is required".into()));
        };
        if !self.tools.iter().any(|tool| tool.name == name) {
            return Err((protocol::INVALID_PARAMS, format!("Unknown tool: {name}")));
        }
        let arguments = match object.get("arguments") {
            None | Some(Value::Null) => json!({}),
            Some(value @ Value::Object(_)) => value.clone(),
            Some(_) => return Err((protocol::INVALID_PARAMS, "Invalid params: arguments must be an object".into())),
        };
        let call = self.host.call(name.to_owned(), arguments);
        match tokio::time::timeout(CALL_TIMEOUT, call).await {
            Err(_) => Err((protocol::INTERNAL_ERROR, format!("Tool {name} timed out"))),
            Ok(Err(ToolError::UnknownTool(tool))) => Err((protocol::INVALID_PARAMS, format!("Unknown tool: {tool}"))),
            Ok(Err(ToolError::InvalidParams(message))) => Err((protocol::INVALID_PARAMS, format!("Invalid params: {message}"))),
            Ok(Err(ToolError::Internal(message))) => Err((protocol::INTERNAL_ERROR, message)),
            Ok(Ok(result)) => Ok(result.to_json()),
        }
    }
}
