//! Minimal HTTP/1.1 request reader and response writer.
//!
//! The MCP endpoint is loopback-only and handles one small JSON-RPC request per
//! connection, so only what that needs is implemented: origin-form request
//! targets, `Content-Length` bodies, no keep-alive, no chunked transfer
//! encoding, no compression. Everything else is rejected with a 4xx/5xx instead
//! of being guessed at.

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

/// Largest request head (request line and headers) accepted, in bytes.
pub const MAX_HEAD: usize = 16 * 1024;
/// Largest request body accepted, in bytes.
pub const MAX_BODY: usize = 2 * 1024 * 1024;
const MAX_TARGET: usize = 2048;
const MAX_HEADERS: usize = 64;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Method {
    Get,
    Post,
    Delete,
    Other,
}

impl Method {
    pub fn as_str(self) -> &'static str {
        match self {
            Method::Get => "GET",
            Method::Post => "POST",
            Method::Delete => "DELETE",
            Method::Other => "OTHER",
        }
    }
}

#[derive(Debug)]
pub struct Request {
    pub method: Method,
    /// Raw request target, including any query string.
    pub target: String,
    /// Request target without the query string.
    pub path: String,
    /// Header names are ASCII lowercase, values trimmed of optional whitespace.
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl Request {
    /// Look up a header by lowercase name.
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(header, _)| header == name)
            .map(|(_, value)| value.as_str())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HttpError {
    /// The peer closed the connection before sending anything.
    Closed,
    Io(std::io::ErrorKind),
    HeadTooLarge,
    BodyTooLarge,
    BadRequest(&'static str),
    Unsupported(&'static str),
}

fn tchar(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'!' | b'#' | b'$' | b'%' | b'&' | b'\'' | b'*' | b'+' | b'-' | b'.' | b'^' | b'_' | b'`' | b'|' | b'~')
}

fn find_head_end(buf: &[u8]) -> Option<usize> {
    buf.windows(4).position(|w| w == b"\r\n\r\n")
}

/// Read one request from `stream`, answering `Expect: 100-continue` when a
/// client asks for it before sending the body.
pub async fn read_request<S>(stream: &mut S) -> Result<Request, HttpError>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let mut buf = Vec::with_capacity(1024);
    let mut scratch = [0u8; 1024];
    let head_end = loop {
        if let Some(end) = find_head_end(&buf) {
            break end;
        }
        if buf.len() > MAX_HEAD {
            return Err(HttpError::HeadTooLarge);
        }
        let n = stream.read(&mut scratch).await.map_err(|e| HttpError::Io(e.kind()))?;
        if n == 0 {
            return if buf.is_empty() {
                Err(HttpError::Closed)
            } else {
                Err(HttpError::BadRequest("connection closed before the request head was complete"))
            };
        }
        buf.extend_from_slice(&scratch[..n]);
    };
    if head_end > MAX_HEAD {
        return Err(HttpError::HeadTooLarge);
    }
    let head = std::str::from_utf8(&buf[..head_end]).map_err(|_| HttpError::BadRequest("request head is not valid UTF-8"))?;
    let mut lines = head.split("\r\n");
    let request_line = lines.next().ok_or(HttpError::BadRequest("missing request line"))?;
    let mut parts = request_line.split(' ');
    let (Some(method), Some(target), Some(version), None) = (parts.next(), parts.next(), parts.next(), parts.next()) else {
        return Err(HttpError::BadRequest("malformed request line"));
    };
    let method = match method {
        "GET" => Method::Get,
        "POST" => Method::Post,
        "DELETE" => Method::Delete,
        _ if !method.is_empty() && method.bytes().all(|b| b.is_ascii_uppercase()) => Method::Other,
        _ => return Err(HttpError::BadRequest("malformed request method")),
    };
    if version != "HTTP/1.1" && version != "HTTP/1.0" {
        return Err(HttpError::BadRequest("unsupported HTTP version"));
    }
    if target.len() > MAX_TARGET || !target.starts_with('/') || target.bytes().any(|b| b <= 0x20 || b == 0x7f) {
        return Err(HttpError::BadRequest("malformed request target"));
    }

    let mut headers: Vec<(String, String)> = Vec::new();
    for line in lines {
        if line.is_empty() {
            continue;
        }
        if line.starts_with(' ') || line.starts_with('\t') {
            return Err(HttpError::BadRequest("folded header lines are not supported"));
        }
        let Some((name, value)) = line.split_once(':') else {
            return Err(HttpError::BadRequest("malformed header line"));
        };
        if name.is_empty() || !name.bytes().all(tchar) {
            return Err(HttpError::BadRequest("malformed header name"));
        }
        let value = value.trim_matches(|c| c == ' ' || c == '\t');
        if value.bytes().any(|b| (b < 0x20 && b != b'\t') || b == 0x7f) {
            return Err(HttpError::BadRequest("control character in header value"));
        }
        if headers.len() >= MAX_HEADERS {
            return Err(HttpError::HeadTooLarge);
        }
        headers.push((name.to_ascii_lowercase(), value.to_owned()));
    }

    let mut content_length: Option<usize> = None;
    let mut expect_continue = false;
    for (name, value) in &headers {
        match name.as_str() {
            "content-length" => {
                if content_length.is_some() {
                    return Err(HttpError::BadRequest("duplicate Content-Length"));
                }
                if value.is_empty() || !value.bytes().all(|b| b.is_ascii_digit()) {
                    return Err(HttpError::BadRequest("invalid Content-Length"));
                }
                let len: u64 = value.parse().map_err(|_| HttpError::BadRequest("invalid Content-Length"))?;
                if len > MAX_BODY as u64 {
                    return Err(HttpError::BodyTooLarge);
                }
                content_length = Some(len as usize);
            }
            "transfer-encoding" => return Err(HttpError::Unsupported("Transfer-Encoding is not supported")),
            "expect" => {
                if !value.eq_ignore_ascii_case("100-continue") {
                    return Err(HttpError::Unsupported("unsupported Expect value"));
                }
                expect_continue = true;
            }
            _ => {}
        }
    }

    let mut rest = buf[(head_end + 4)..].to_vec();
    let wanted = content_length.unwrap_or(0);
    if rest.len() > wanted {
        return Err(HttpError::BadRequest("unexpected bytes after the request body"));
    }
    if expect_continue && rest.len() < wanted {
        stream
            .write_all(b"HTTP/1.1 100 Continue\r\n\r\n")
            .await
            .map_err(|e| HttpError::Io(e.kind()))?;
        stream.flush().await.map_err(|e| HttpError::Io(e.kind()))?;
    }
    while rest.len() < wanted {
        let remaining = wanted - rest.len();
        let take = remaining.min(scratch.len());
        let n = stream.read(&mut scratch[..take]).await.map_err(|e| HttpError::Io(e.kind()))?;
        if n == 0 {
            return Err(HttpError::BadRequest("request body is shorter than Content-Length"));
        }
        rest.extend_from_slice(&scratch[..n]);
    }

    let path = target.split('?').next().unwrap_or(target).to_owned();
    Ok(Request {
        method,
        target: target.to_owned(),
        path,
        headers,
        body: rest,
    })
}

/// An HTTP response ready to be written.
#[derive(Clone, Debug)]
pub struct Response {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl Response {
    pub fn json(status: u16, value: &serde_json::Value) -> Self {
        let body = serde_json::to_vec(value).unwrap_or_else(|_| b"null".to_vec());
        Self {
            status,
            headers: vec![("Content-Type".into(), "application/json".into())],
            body,
        }
    }

    pub fn text(status: u16, text: impl Into<String>) -> Self {
        Self {
            status,
            headers: vec![("Content-Type".into(), "text/plain; charset=utf-8".into())],
            body: text.into().into_bytes(),
        }
    }

    pub fn empty(status: u16) -> Self {
        Self {
            status,
            headers: Vec::new(),
            body: Vec::new(),
        }
    }

    pub fn with_header(mut self, name: &str, value: impl Into<String>) -> Self {
        self.headers.push((name.to_owned(), value.into()));
        self
    }
}

fn reason(status: u16) -> &'static str {
    match status {
        100 => "Continue",
        200 => "OK",
        202 => "Accepted",
        204 => "No Content",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        408 => "Request Timeout",
        413 => "Payload Too Large",
        415 => "Unsupported Media Type",
        431 => "Request Header Fields Too Large",
        500 => "Internal Server Error",
        501 => "Not Implemented",
        503 => "Service Unavailable",
        _ => "Unknown",
    }
}

/// Write one response and flush it. The connection is always closed by the
/// caller afterwards (`Connection: close` is sent).
pub async fn write_response<S>(stream: &mut S, response: &Response) -> std::io::Result<()>
where
    S: AsyncWrite + Unpin,
{
    let mut out = Vec::with_capacity(256 + response.body.len());
    out.extend_from_slice(format!("HTTP/1.1 {} {}\r\n", response.status, reason(response.status)).as_bytes());
    for (name, value) in &response.headers {
        out.extend_from_slice(format!("{name}: {value}\r\n").as_bytes());
    }
    let has_body = response.status != 204 && response.status != 304;
    if has_body {
        out.extend_from_slice(format!("Content-Length: {}\r\n", response.body.len()).as_bytes());
    }
    out.extend_from_slice(b"Cache-Control: no-store\r\nConnection: close\r\n\r\n");
    if has_body {
        out.extend_from_slice(&response.body);
    }
    stream.write_all(&out).await?;
    stream.flush().await
}

/// Turn a request-reading error into the response the server sends, or `None`
/// when the connection should just be dropped.
pub fn error_response(error: &HttpError) -> Option<Response> {
    Some(match error {
        HttpError::Closed => return None,
        HttpError::Io(_) => Response::text(400, "could not read the request"),
        HttpError::HeadTooLarge => Response::text(431, "request headers are too large"),
        HttpError::BodyTooLarge => Response::text(413, "request body is too large"),
        HttpError::BadRequest(message) => Response::text(400, format!("bad request: {message}")),
        HttpError::Unsupported(message) => Response::text(501, format!("not implemented: {message}")),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::AsyncReadExt;

    async fn parse(raw: &[u8]) -> Result<Request, HttpError> {
        let (mut client, mut server) = tokio::io::duplex(64);
        let input = raw.to_vec();
        let writer = tokio::spawn(async move {
            let _ = client.write_all(&input).await;
            let _ = client.shutdown().await;
        });
        let result = read_request(&mut server).await;
        writer.abort();
        result
    }

    #[tokio::test]
    async fn parses_a_post_with_headers_and_body() {
        let raw = b"POST /mcp?x=1 HTTP/1.1\r\nHost: 127.0.0.1:3847\r\nContent-Type: application/json\r\nContent-Length: 10\r\nAuthorization: Bearer abc\r\n\r\n{\"id\":100}";
        let req = parse(raw).await.unwrap();
        assert_eq!(req.method, Method::Post);
        assert_eq!(req.target, "/mcp?x=1");
        assert_eq!(req.path, "/mcp");
        assert_eq!(req.header("host"), Some("127.0.0.1:3847"));
        assert_eq!(req.header("content-type"), Some("application/json"));
        assert_eq!(req.header("authorization"), Some("Bearer abc"));
        assert_eq!(req.header("missing"), None);
        assert_eq!(req.body, b"{\"id\":100}");
    }

    #[tokio::test]
    async fn parses_get_and_delete_without_body() {
        let req = parse(b"GET /mcp HTTP/1.1\r\nHost: localhost:1\r\n\r\n").await.unwrap();
        assert_eq!(req.method, Method::Get);
        assert!(req.body.is_empty());
        let req = parse(b"DELETE /mcp HTTP/1.1\r\nHost: localhost:1\r\nMcp-Session-Id: s\r\n\r\n").await.unwrap();
        assert_eq!(req.method, Method::Delete);
        assert_eq!(req.header("mcp-session-id"), Some("s"));
    }

    #[tokio::test]
    async fn body_can_arrive_in_a_later_read() {
        let (mut client, mut server) = tokio::io::duplex(16);
        let writer = tokio::spawn(async move {
            client.write_all(b"POST /mcp HTTP/1.1\r\nHost: h\r\nContent-Length: 4\r\n\r\n").await.unwrap();
            tokio::task::yield_now().await;
            client.write_all(b"body").await.unwrap();
            let _ = client.shutdown().await;
        });
        let req = read_request(&mut server).await.unwrap();
        assert_eq!(req.body, b"body");
        writer.await.unwrap();
    }

    #[tokio::test]
    async fn answers_expect_100_continue_before_the_body() {
        let (mut client, mut server) = tokio::io::duplex(128);
        let writer = tokio::spawn(async move {
            client.write_all(b"POST /mcp HTTP/1.1\r\nHost: h\r\nContent-Length: 2\r\nExpect: 100-continue\r\n\r\n").await.unwrap();
            let mut buf = [0u8; 25];
            client.read_exact(&mut buf).await.unwrap();
            assert_eq!(&buf, b"HTTP/1.1 100 Continue\r\n\r\n");
            client.write_all(b"{}").await.unwrap();
            let _ = client.shutdown().await;
        });
        let req = read_request(&mut server).await.unwrap();
        assert_eq!(req.body, b"{}");
        writer.await.unwrap();
    }

    #[tokio::test]
    async fn closed_before_anything_is_not_an_error_response() {
        let err = parse(b"").await.unwrap_err();
        assert_eq!(err, HttpError::Closed);
        assert!(error_response(&err).is_none());
    }

    #[tokio::test]
    async fn rejects_truncated_and_malformed_requests() {
        for (raw, expected) in [
            (&b"POST /mcp HTTP/1.1\r\nHost: h\r\n"[..], HttpError::BadRequest("connection closed before the request head was complete")),
            (&b"POST /mcp HTTP/1.1\r\nHost: h\r\nContent-Length: 5\r\n\r\nab"[..], HttpError::BadRequest("request body is shorter than Content-Length")),
            (&b"POST /mcp HTTP/1.1\r\nHost: h\r\nContent-Length: 1\r\n\r\nab"[..], HttpError::BadRequest("unexpected bytes after the request body")),
            (&b"GET /mcp HTTP/2.0\r\nHost: h\r\n\r\n"[..], HttpError::BadRequest("unsupported HTTP version")),
            (&b"GET mcp HTTP/1.1\r\nHost: h\r\n\r\n"[..], HttpError::BadRequest("malformed request target")),
            (&b"GET /mcp HTTP/1.1\r\n bad: folded\r\n\r\n"[..], HttpError::BadRequest("folded header lines are not supported")),
            (&b"GET /mcp HTTP/1.1\r\nHost: h\r\nContent-Length: x\r\n\r\n"[..], HttpError::BadRequest("invalid Content-Length")),
            (&b"POST /mcp HTTP/1.1\r\nHost: h\r\nContent-Length: 1\r\nContent-Length: 1\r\n\r\nx"[..], HttpError::BadRequest("duplicate Content-Length")),
        ] {
            assert_eq!(parse(raw).await.unwrap_err(), expected);
        }
        assert_eq!(parse(b"POST /mcp HTTP/1.1\r\nHost: h\r\nTransfer-Encoding: chunked\r\n\r\n").await.unwrap_err(), HttpError::Unsupported("Transfer-Encoding is not supported"));
        assert_eq!(parse(b"GET /mcp HTTP/1.1\r\nHost: h\r\nExpect: something\r\n\r\n").await.unwrap_err(), HttpError::Unsupported("unsupported Expect value"));
    }

    #[tokio::test]
    async fn rejects_oversized_head_and_body() {
        let mut head = b"GET /mcp HTTP/1.1\r\nHost: h\r\nX-Pad: ".to_vec();
        head.extend(std::iter::repeat_n(b'a', MAX_HEAD + 8));
        head.extend_from_slice(b"\r\n\r\n");
        assert_eq!(parse(&head).await.unwrap_err(), HttpError::HeadTooLarge);

        let huge = format!("POST /mcp HTTP/1.1\r\nHost: h\r\nContent-Length: {}\r\n\r\n", MAX_BODY + 1);
        assert_eq!(parse(huge.as_bytes()).await.unwrap_err(), HttpError::BodyTooLarge);
    }

    #[tokio::test]
    async fn error_responses_map_to_statuses() {
        assert_eq!(error_response(&HttpError::HeadTooLarge).unwrap().status, 431);
        assert_eq!(error_response(&HttpError::BodyTooLarge).unwrap().status, 413);
        assert_eq!(error_response(&HttpError::BadRequest("x")).unwrap().status, 400);
        assert_eq!(error_response(&HttpError::Unsupported("x")).unwrap().status, 501);
    }

    async fn written(response: Response) -> String {
        let (mut server, mut client) = tokio::io::duplex(4096);
        let writer = tokio::spawn(async move {
            write_response(&mut server, &response).await.unwrap();
            drop(server);
        });
        let mut out = Vec::new();
        client.read_to_end(&mut out).await.unwrap();
        writer.await.unwrap();
        String::from_utf8(out).unwrap()
    }

    #[tokio::test]
    async fn writes_json_responses_with_content_length_and_close() {
        let raw = written(Response::json(200, &serde_json::json!({"ok":true})).with_header("Mcp-Session-Id", "s1")).await;
        assert!(raw.starts_with("HTTP/1.1 200 OK\r\n"), "{raw}");
        assert!(raw.contains("Content-Type: application/json\r\n"));
        assert!(raw.contains("Content-Length: 11\r\n"));
        assert!(raw.contains("Mcp-Session-Id: s1\r\n"));
        assert!(raw.contains("Connection: close\r\n"));
        assert!(raw.ends_with("\r\n\r\n{\"ok\":true}"), "{raw}");
    }

    #[tokio::test]
    async fn no_content_responses_have_no_body_or_length() {
        let raw = written(Response::empty(204)).await;
        assert!(raw.starts_with("HTTP/1.1 204 No Content\r\n"), "{raw}");
        assert!(!raw.contains("Content-Length"));
        assert!(raw.ends_with("\r\n\r\n"), "{raw}");
    }
}
