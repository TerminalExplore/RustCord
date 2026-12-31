use rustcord_mcp::http::{MAX_BODY, MAX_HEAD};
use rustcord_mcp::tool::{BoxFuture, ToolAnnotations, ToolDef, ToolError, ToolHost, ToolResult};
use rustcord_mcp::{auth, serve};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

struct TestHost {
    calls: Arc<AtomicUsize>,
}

impl ToolHost for TestHost {
    fn tools(&self) -> Vec<ToolDef> {
        vec![
            ToolDef::new(
                "echo",
                "Echoes text",
                json!({
                    "type": "object",
                    "properties": { "text": { "type": "string" } },
                    "required": ["text"],
                    "additionalProperties": false
                }),
            )
            .with_annotations(ToolAnnotations::read_only()),
            ToolDef::new("fail", "Returns a tool-level error", json!({ "type": "object", "properties": {}, "additionalProperties": false }))
                .with_annotations(ToolAnnotations::write(true)),
            ToolDef::new("internal", "Returns a protocol-level error", json!({ "type": "object", "properties": {}, "additionalProperties": false })),
        ]
    }

    fn call(&self, name: String, arguments: Value) -> BoxFuture<Result<ToolResult, ToolError>> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Box::pin(async move {
            match name.as_str() {
                "echo" => match arguments.get("text").and_then(Value::as_str) {
                    Some(text) => Ok(ToolResult::json(json!({ "echo": text }))),
                    None => Err(ToolError::InvalidParams("text must be a string".into())),
                },
                "fail" => Ok(ToolResult::error("tool-level failure")),
                "internal" => Err(ToolError::Internal("host failure".into())),
                other => Err(ToolError::UnknownTool(other.into())),
            }
        })
    }
}

struct TestServer {
    addr: SocketAddr,
    token: String,
    calls: Arc<AtomicUsize>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for TestServer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn start() -> TestServer {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let token = auth::generate_token();
    let calls = Arc::new(AtomicUsize::new(0));
    let host = Arc::new(TestHost { calls: calls.clone() });
    let token_for_server = token.clone();
    let task = tokio::spawn(async move {
        let _ = serve(listener, token_for_server, host).await;
    });
    TestServer { addr, token, calls, task }
}

struct HttpResponse {
    status: u16,
    headers: HashMap<String, String>,
    body: Vec<u8>,
}

impl HttpResponse {
    fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap_or_else(|e| panic!("body is not JSON ({e}): {:?}", String::from_utf8_lossy(&self.body)))
    }

    fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(&name.to_ascii_lowercase()).map(String::as_str)
    }
}

fn parse_response(raw: &[u8]) -> HttpResponse {
    let split = raw.windows(4).position(|w| w == b"\r\n\r\n").expect("response has a head");
    let head = std::str::from_utf8(&raw[..split]).unwrap();
    let mut lines = head.split("\r\n");
    let status_line = lines.next().unwrap();
    let status: u16 = status_line.split(' ').nth(1).unwrap().parse().unwrap();
    let mut headers = HashMap::new();
    for line in lines {
        let (name, value) = line.split_once(':').unwrap();
        headers.insert(name.to_ascii_lowercase(), value.trim().to_owned());
    }
    HttpResponse {
        status,
        headers,
        body: raw[(split + 4)..].to_vec(),
    }
}

async fn raw(addr: SocketAddr, request: &[u8]) -> HttpResponse {
    let mut stream = TcpStream::connect(addr).await.unwrap();
    stream.write_all(request).await.unwrap();
    let _ = stream.shutdown().await;
    let mut out = Vec::new();
    stream.read_to_end(&mut out).await.unwrap();
    parse_response(&out)
}

async fn request(server: &TestServer, method: &str, path: &str, headers: &[(&str, &str)], body: Option<&[u8]>) -> HttpResponse {
    let mut head = format!("{method} {path} HTTP/1.1\r\nHost: {}\r\n", server.addr);
    for (name, value) in headers {
        head.push_str(&format!("{name}: {value}\r\n"));
    }
    if let Some(body) = body {
        head.push_str(&format!("Content-Type: application/json\r\nContent-Length: {}\r\n", body.len()));
    }
    head.push_str("\r\n");
    let mut bytes = head.into_bytes();
    if let Some(body) = body {
        bytes.extend_from_slice(body);
    }
    raw(server.addr, &bytes).await
}

async fn post(server: &TestServer, token: Option<&str>, session: Option<&str>, body: &Value) -> HttpResponse {
    let auth = token.map(|token| format!("Bearer {token}"));
    let mut headers: Vec<(&str, &str)> = Vec::new();
    if let Some(auth) = &auth {
        headers.push(("Authorization", auth));
    }
    if let Some(session) = session {
        headers.push(("Mcp-Session-Id", session));
    }
    request(server, "POST", "/mcp", &headers, Some(body.to_string().as_bytes())).await
}

async fn initialize(server: &TestServer) -> String {
    let response = post(
        server,
        Some(&server.token),
        None,
        &json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": "2025-06-18",
                "capabilities": {},
                "clientInfo": { "name": "test", "version": "0" }
            }
        }),
    )
    .await;
    assert_eq!(response.status, 200);
    response.header("mcp-session-id").expect("initialize returns a session id").to_owned()
}

#[tokio::test]
async fn initialize_list_and_call_tools() {
    let server = start().await;
    let response = post(
        &server,
        Some(&server.token),
        None,
        &json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": { "protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": { "name": "test", "version": "0" } }
        }),
    )
    .await;
    assert_eq!(response.status, 200);
    assert_eq!(response.header("content-type"), Some("application/json"));
    let session = response.header("mcp-session-id").expect("session header").to_owned();
    let body = response.json();
    assert_eq!(body["jsonrpc"], "2.0");
    assert_eq!(body["id"], 1);
    assert_eq!(body["result"]["protocolVersion"], "2025-06-18");
    assert_eq!(body["result"]["capabilities"]["tools"]["listChanged"], false);
    assert_eq!(body["result"]["serverInfo"]["name"], "rustcord-mcp");

    // The initialized notification is accepted without a body.
    let note = post(&server, Some(&server.token), Some(&session), &json!({ "jsonrpc": "2.0", "method": "notifications/initialized" })).await;
    assert_eq!(note.status, 202);
    assert!(note.body.is_empty());

    // Ping.
    let ping = post(&server, Some(&server.token), Some(&session), &json!({ "jsonrpc": "2.0", "id": "p", "method": "ping" })).await;
    assert_eq!(ping.status, 200);
    assert_eq!(ping.json()["result"], json!({}));

    // Tools list.
    let list = post(&server, Some(&server.token), Some(&session), &json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list" })).await;
    assert_eq!(list.status, 200);
    let body = list.json();
    let tools = body["result"]["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 3);
    assert_eq!(tools[0]["name"], "echo");
    assert_eq!(tools[0]["inputSchema"]["type"], "object");
    assert_eq!(tools[0]["annotations"]["readOnlyHint"], true);
    assert_eq!(tools[1]["annotations"]["destructiveHint"], true);

    // Tool call with structured content.
    let call = post(
        &server,
        Some(&server.token),
        Some(&session),
        &json!({ "jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": { "name": "echo", "arguments": { "text": "hello" } } }),
    )
    .await;
    assert_eq!(call.status, 200);
    let body = call.json();
    assert_eq!(body["result"]["content"][0]["type"], "text");
    assert_eq!(body["result"]["content"][0]["text"], "{\"echo\":\"hello\"}");
    assert_eq!(body["result"]["structuredContent"]["echo"], "hello");
    assert!(body["result"].get("isError").is_none());

    // A tool-level failure is a normal result with isError.
    let failed = post(
        &server,
        Some(&server.token),
        Some(&session),
        &json!({ "jsonrpc": "2.0", "id": 4, "method": "tools/call", "params": { "name": "fail" } }),
    )
    .await;
    assert_eq!(failed.status, 200);
    let body = failed.json();
    assert_eq!(body["result"]["isError"], true);
    assert_eq!(body["result"]["content"][0]["text"], "tool-level failure");

    // Missing arguments default to an empty object, which the host rejects.
    let invalid = post(
        &server,
        Some(&server.token),
        Some(&session),
        &json!({ "jsonrpc": "2.0", "id": 5, "method": "tools/call", "params": { "name": "echo", "arguments": {} } }),
    )
    .await;
    assert_eq!(invalid.status, 200);
    let body = invalid.json();
    assert_eq!(body["error"]["code"], -32602);
    assert!(body["error"]["message"].as_str().unwrap().contains("Invalid params"));
}

#[tokio::test]
async fn unknown_tools_and_methods_are_json_rpc_errors() {
    let server = start().await;
    let session = initialize(&server).await;

    let unknown_tool = post(
        &server,
        Some(&server.token),
        Some(&session),
        &json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": { "name": "nope", "arguments": {} } }),
    )
    .await;
    assert_eq!(unknown_tool.status, 200);
    assert_eq!(unknown_tool.json()["error"]["code"], -32602);
    assert!(unknown_tool.json()["error"]["message"].as_str().unwrap().contains("Unknown tool"));
    assert_eq!(server.calls.load(Ordering::SeqCst), 0, "unknown tools must not reach the host");

    let internal = post(
        &server,
        Some(&server.token),
        Some(&session),
        &json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": { "name": "internal" } }),
    )
    .await;
    assert_eq!(internal.json()["error"]["code"], -32603);
    assert_eq!(internal.json()["error"]["message"], "host failure");

    let bad_arguments = post(
        &server,
        Some(&server.token),
        Some(&session),
        &json!({ "jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": { "name": "echo", "arguments": [] } }),
    )
    .await;
    assert_eq!(bad_arguments.json()["error"]["code"], -32602);

    let unknown_method = post(&server, Some(&server.token), Some(&session), &json!({ "jsonrpc": "2.0", "id": 4, "method": "resources/list" })).await;
    assert_eq!(unknown_method.status, 200);
    assert_eq!(unknown_method.json()["error"]["code"], -32601);
}

#[tokio::test]
async fn notifications_do_not_run_tools_or_return_bodies() {
    let server = start().await;
    let session = initialize(&server).await;
    let response = post(
        &server,
        Some(&server.token),
        Some(&session),
        &json!({ "jsonrpc": "2.0", "method": "tools/call", "params": { "name": "echo", "arguments": { "text": "quiet" } } }),
    )
    .await;
    assert_eq!(response.status, 202);
    assert!(response.body.is_empty());
    assert_eq!(server.calls.load(Ordering::SeqCst), 0, "notifications are not executed");
}

#[tokio::test]
async fn rejects_missing_and_wrong_tokens() {
    let server = start().await;
    let body = json!({ "jsonrpc": "2.0", "id": 1, "method": "ping" });

    let missing = post(&server, None, None, &body).await;
    assert_eq!(missing.status, 401);
    assert_eq!(missing.header("www-authenticate"), Some("Bearer realm=\"rustcord-mcp\""));

    let wrong = post(&server, Some("not-the-token"), None, &body).await;
    assert_eq!(wrong.status, 401);

    let basic = request(&server, "POST", "/mcp", &[("Authorization", "Basic abc")], Some(body.to_string().as_bytes())).await;
    assert_eq!(basic.status, 401);
}

#[tokio::test]
async fn rejects_foreign_host_and_origin() {
    let server = start().await;
    let body = json!({ "jsonrpc": "2.0", "id": 1, "method": "ping" }).to_string();

    // Wrong Host with an otherwise valid token.
    let raw_request = format!(
        "POST /mcp HTTP/1.1\r\nHost: evil.example\r\nAuthorization: Bearer {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{}",
        server.token,
        body.len(),
        body
    );
    let response = raw(server.addr, raw_request.as_bytes()).await;
    assert_eq!(response.status, 403);

    // localhost is allowed as a Host.
    let localhost = format!(
        "POST /mcp HTTP/1.1\r\nHost: localhost:{}\r\nAuthorization: Bearer {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{}",
        server.addr.port(),
        server.token,
        body.len(),
        body
    );
    let response = raw(server.addr, localhost.as_bytes()).await;
    assert_eq!(response.status, 400, "localhost Host passes the Host check and then fails the session check");
    assert_eq!(response.json()["error"]["code"], -32600, "ping without a session is an invalid request");

    // Cross-origin browser requests are refused even with the token.
    let foreign_origin = post(&server, Some(&server.token), None, &json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize" })).await;
    assert_eq!(foreign_origin.status, 200);
    for origin in ["http://evil.example", "null", "http://127.0.0.1:1"] {
        let raw_request = format!(
            "POST /mcp HTTP/1.1\r\nHost: {}\r\nOrigin: {}\r\nAuthorization: Bearer {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{}",
            server.addr,
            origin,
            server.token,
            body.len(),
            body
        );
        assert_eq!(raw(server.addr, raw_request.as_bytes()).await.status, 403, "origin {origin}");
    }
    let good_origin = format!(
        "POST /mcp HTTP/1.1\r\nHost: {}\r\nOrigin: http://localhost:{}\r\nAuthorization: Bearer {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{}",
        server.addr,
        server.addr.port(),
        server.token,
        body.len(),
        body
    );
    assert_ne!(raw(server.addr, good_origin.as_bytes()).await.status, 403);
}

#[tokio::test]
async fn session_lifecycle_is_enforced() {
    let server = start().await;
    let ping = json!({ "jsonrpc": "2.0", "id": 1, "method": "ping" });

    // No session header on a non-initialize request.
    let no_session = post(&server, Some(&server.token), None, &ping).await;
    assert_eq!(no_session.status, 400);
    assert_eq!(no_session.json()["error"]["code"], -32600);

    // Unknown session.
    let bogus = post(&server, Some(&server.token), Some("deadbeef"), &ping).await;
    assert_eq!(bogus.status, 404);

    let session = initialize(&server).await;
    assert_eq!(post(&server, Some(&server.token), Some(&session), &ping).await.status, 200);

    // Deletes need the session header and remove only that session.
    let missing = request(&server, "DELETE", "/mcp", &[("Authorization", &format!("Bearer {}", server.token))], None).await;
    assert_eq!(missing.status, 400);
    let deleted = request(
        &server,
        "DELETE",
        "/mcp",
        &[("Authorization", &format!("Bearer {}", server.token)), ("Mcp-Session-Id", &session)],
        None,
    )
    .await;
    assert_eq!(deleted.status, 204);
    assert!(deleted.body.is_empty());
    assert_eq!(post(&server, Some(&server.token), Some(&session), &ping).await.status, 404);
    let again = request(
        &server,
        "DELETE",
        "/mcp",
        &[("Authorization", &format!("Bearer {}", server.token)), ("Mcp-Session-Id", &session)],
        None,
    )
    .await;
    assert_eq!(again.status, 404);

    // Each initialize is its own session.
    let one = initialize(&server).await;
    let two = initialize(&server).await;
    assert_ne!(one, two);
    assert_eq!(post(&server, Some(&server.token), Some(&one), &ping).await.status, 200);
    assert_eq!(post(&server, Some(&server.token), Some(&two), &ping).await.status, 200);
}

#[tokio::test]
async fn protocol_version_negotiation_and_header_checks() {
    let server = start().await;

    // An unknown requested version falls back to a supported one.
    let response = post(
        &server,
        Some(&server.token),
        None,
        &json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": { "protocolVersion": "2099-01-01" } }),
    )
    .await;
    assert_eq!(response.json()["result"]["protocolVersion"], "2025-06-18");
    let session = response.header("mcp-session-id").unwrap().to_owned();

    // A supported request is echoed back.
    let response = post(
        &server,
        Some(&server.token),
        None,
        &json!({ "jsonrpc": "2.0", "id": 2, "method": "initialize", "params": { "protocolVersion": "2025-03-26" } }),
    )
    .await;
    assert_eq!(response.json()["result"]["protocolVersion"], "2025-03-26");

    let body = json!({ "jsonrpc": "2.0", "id": 3, "method": "ping" }).to_string();
    let with_version = |version: &str| {
        format!(
            "POST /mcp HTTP/1.1\r\nHost: {}\r\nAuthorization: Bearer {}\r\nMcp-Session-Id: {}\r\nMCP-Protocol-Version: {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{}",
            server.addr,
            server.token,
            session,
            version,
            body.len(),
            body
        )
    };
    let ok = raw(server.addr, with_version("2025-06-18").as_bytes()).await;
    assert_eq!(ok.status, 200);
    let bad = raw(server.addr, with_version("1999-01-01").as_bytes()).await;
    assert_eq!(bad.status, 400);
    assert_eq!(bad.json()["error"]["code"], -32600);
}

#[tokio::test]
async fn http_framing_and_method_errors() {
    let server = start().await;
    let session = initialize(&server).await;
    let auth_header = format!("Bearer {}", server.token);

    let get = request(&server, "GET", "/mcp", &[("Authorization", &auth_header)], None).await;
    assert_eq!(get.status, 405);
    assert_eq!(get.header("allow"), Some("POST, DELETE"));

    let put = request(&server, "PUT", "/mcp", &[("Authorization", &auth_header)], Some(b"{}")).await;
    assert_eq!(put.status, 405);

    let wrong_path = request(&server, "POST", "/other", &[("Authorization", &auth_header)], Some(b"{}")).await;
    assert_eq!(wrong_path.status, 404);

    // Wrong content type.
    let raw_request = format!(
        "POST /mcp HTTP/1.1\r\nHost: {}\r\nAuthorization: {}\r\nContent-Type: text/plain\r\nContent-Length: 2\r\n\r\n{{}}",
        server.addr, auth_header
    );
    assert_eq!(raw(server.addr, raw_request.as_bytes()).await.status, 415);

    // Parse error.
    let parse_error = request(&server, "POST", "/mcp", &[("Authorization", &auth_header)], Some(b"not json")).await;
    assert_eq!(parse_error.status, 400);
    assert_eq!(parse_error.json()["error"]["code"], -32700);

    // Batch rejected.
    let batch = post(&server, Some(&server.token), Some(&session), &json!([{ "jsonrpc": "2.0", "id": 1, "method": "ping" }])).await;
    assert_eq!(batch.status, 400);
    assert_eq!(batch.json()["error"]["code"], -32600);

    // Initialization notification rejected.
    let init_note = post(&server, Some(&server.token), None, &json!({ "jsonrpc": "2.0", "method": "initialize" })).await;
    assert_eq!(init_note.status, 400);

    // Oversized body is refused before reading it.
    let huge = format!(
        "POST /mcp HTTP/1.1\r\nHost: {}\r\nAuthorization: {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n",
        server.addr,
        auth_header,
        MAX_BODY + 1
    );
    assert_eq!(raw(server.addr, huge.as_bytes()).await.status, 413);

    // Oversized head.
    let mut huge_head = format!("POST /mcp HTTP/1.1\r\nHost: {}\r\nAuthorization: {}\r\nX-Pad: ", server.addr, auth_header).into_bytes();
    huge_head.extend(std::iter::repeat_n(b'a', MAX_HEAD + 16));
    huge_head.extend_from_slice(b"\r\n\r\n");
    assert_eq!(raw(server.addr, &huge_head).await.status, 431);
}

#[tokio::test]
async fn slow_client_times_out_without_blocking_others() {
    let server = start().await;
    // Open a connection and send nothing. The server should still serve
    // another client immediately.
    let _idle = TcpStream::connect(server.addr).await.unwrap();
    let session = initialize(&server).await;
    let response = post(&server, Some(&server.token), Some(&session), &json!({ "jsonrpc": "2.0", "id": 1, "method": "ping" })).await;
    assert_eq!(response.status, 200);
}

#[tokio::test]
async fn sessions_are_capped_and_oldest_is_dropped() {
    let server = start().await;
    let first = initialize(&server).await;
    for _ in 0..rustcord_mcp::server::MAX_SESSIONS {
        let _ = initialize(&server).await;
    }
    // The first session was the oldest and was evicted.
    let ping = json!({ "jsonrpc": "2.0", "id": 1, "method": "ping" });
    assert_eq!(post(&server, Some(&server.token), Some(&first), &ping).await.status, 404);
}

#[tokio::test]
async fn disconnect_before_request_is_handled_quietly() {
    let server = start().await;
    {
        let stream = TcpStream::connect(server.addr).await.unwrap();
        drop(stream);
    }
    tokio::time::sleep(Duration::from_millis(50)).await;
    let session = initialize(&server).await;
    assert_eq!(post(&server, Some(&server.token), Some(&session), &json!({ "jsonrpc": "2.0", "id": 1, "method": "ping" })).await.status, 200);
}
