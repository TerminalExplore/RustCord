//! Local MCP bridge: lets an MCP client read and act through a running RustCord.
//!
//! The bridge is off unless `RUSTCORD_MCP` asks for it (`read` or `full`).
//! It binds to 127.0.0.1 only, requires a bearer token that lives in the config
//! folder (or `RUSTCORD_MCP_TOKEN`), and hands every tool call to the UI thread,
//! where the store, navigation and Rencord plugins live. See `docs/mcp.md`.
//!
//! Read-only tools never change anything. Write tools need `RUSTCORD_MCP=full`
//! (or `write`); the raw REST escape hatch also needs `RUSTCORD_MCP_ALLOW_RAW=1`.

use crate::app::{ConnState, RustCord, Screen};
use crate::backend::Command;
use discord::model::{Channel, Id, ReactionEmoji};
use rustcord_mcp::tool::{BoxFuture, ToolAnnotations, ToolDef, ToolError, ToolHost, ToolResult};
use serde::de::DeserializeOwned;
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender};
use std::sync::Arc;
use tokio::sync::oneshot;

/// Every `Command::Api` tag the bridge creates starts with this. `app.rs`
/// routes matching `Event::Api` answers back here instead of its own handlers.
pub const TAG_PREFIX: &str = "mcp:";
/// Default loopback port; `RUSTCORD_MCP_PORT` overrides it.
pub const DEFAULT_PORT: u16 = 3847;
const TOKEN_FILE: &str = "mcp-token";

/// What the MCP bridge may do. Read-only unless the user asks for `full`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Read,
    Write,
}

impl Mode {
    fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "" | "0" | "off" | "false" | "no" => None,
            "read" | "ro" | "readonly" | "read-only" | "1" | "true" | "on" => Some(Mode::Read),
            "write" | "rw" | "full" => Some(Mode::Write),
            _ => None,
        }
    }

    fn from_env() -> Option<Self> {
        let value = std::env::var("RUSTCORD_MCP").ok()?;
        let mode = Mode::parse(&value);
        if mode.is_none() && !matches!(value.trim().to_ascii_lowercase().as_str(), "" | "0" | "off" | "false" | "no") {
            log::warn!("mcp: unknown RUSTCORD_MCP value {value:?}; the bridge stays off");
        }
        mode
    }

    pub fn allows_write(self) -> bool {
        matches!(self, Mode::Write)
    }
}

struct Config {
    mode: Mode,
    port: u16,
    token: String,
    token_path: Option<PathBuf>,
    allow_raw: bool,
}

fn env_flag(name: &str) -> bool {
    matches!(
        std::env::var(name).ok().as_deref().map(str::trim).map(str::to_ascii_lowercase).as_deref(),
        Some("1" | "true" | "on" | "yes")
    )
}

fn load_config(config_dir: Option<&Path>) -> Option<Config> {
    let mode = Mode::from_env()?;
    let port = match std::env::var("RUSTCORD_MCP_PORT") {
        Ok(value) if !value.trim().is_empty() => match value.trim().parse::<u16>() {
            Ok(port) if port != 0 => port,
            _ => {
                log::error!("mcp: RUSTCORD_MCP_PORT must be a port between 1 and 65535; the bridge stays off");
                return None;
            }
        },
        _ => DEFAULT_PORT,
    };
    let (token, token_path) = load_token(config_dir)?;
    Some(Config {
        mode,
        port,
        token,
        token_path,
        allow_raw: mode.allows_write() && env_flag("RUSTCORD_MCP_ALLOW_RAW"),
    })
}

/// The bearer token from `RUSTCORD_MCP_TOKEN`, or from `<config>/mcp-token`.
/// A missing token file is created once (owner-only on Unix); a malformed one
/// is never overwritten silently.
fn load_token(config_dir: Option<&Path>) -> Option<(String, Option<PathBuf>)> {
    if let Ok(value) = std::env::var("RUSTCORD_MCP_TOKEN") {
        let token = value.trim().to_owned();
        if !rustcord_mcp::auth::valid_token(&token) {
            log::error!(
                "mcp: RUSTCORD_MCP_TOKEN must be at least {} printable characters without spaces; the bridge stays off",
                rustcord_mcp::auth::MIN_TOKEN_LEN
            );
            return None;
        }
        return Some((token, None));
    }
    let dir = config_dir?;
    let path = dir.join(TOKEN_FILE);
    match std::fs::read_to_string(&path) {
        Ok(text) => {
            let token = text.trim().to_owned();
            if !rustcord_mcp::auth::valid_token(&token) {
                log::error!("mcp: {} does not contain a valid bearer token; the bridge stays off", path.display());
                return None;
            }
            restrict_token_file(&path);
            Some((token, Some(path)))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => create_token_file(&path).map(|token| (token, Some(path))),
        Err(e) => {
            log::error!("mcp: couldn't read {}: {e}", path.display());
            None
        }
    }
}

fn restrict_token_file(path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
    }
    #[cfg(not(unix))]
    let _ = path;
}

fn create_token_file(path: &Path) -> Option<String> {
    let token = rustcord_mcp::auth::generate_token();
    if let Some(parent) = path.parent() {
        if let Err(e) = std::fs::create_dir_all(parent) {
            log::error!("mcp: couldn't create {}: {e}", parent.display());
            return None;
        }
    }
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    match options.open(path) {
        Ok(mut file) => {
            use std::io::Write;
            if let Err(e) = writeln!(file, "{token}") {
                log::error!("mcp: couldn't write {}: {e}", path.display());
                let _ = std::fs::remove_file(path);
                return None;
            }
            Some(token)
        }
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            // Another start created it between the read and this create: use
            // the file's token if it is valid.
            match std::fs::read_to_string(path) {
                Ok(text) => {
                    let token = text.trim().to_owned();
                    if rustcord_mcp::auth::valid_token(&token) {
                        Some(token)
                    } else {
                        log::error!("mcp: {} does not contain a valid bearer token; the bridge stays off", path.display());
                        None
                    }
                }
                Err(e) => {
                    log::error!("mcp: couldn't read {}: {e}", path.display());
                    None
                }
            }
        }
        Err(e) => {
            log::error!("mcp: couldn't create {}: {e}", path.display());
            None
        }
    }
}

/// One tool call sent from the MCP server thread to the UI thread.
pub struct UiCall {
    pub name: String,
    pub args: Value,
    pub reply: oneshot::Sender<ToolResult>,
}

/// A REST call waiting for its `Event::Api` answer. `format` turns the raw
/// result into the tool's JSON before it is handed back to the server thread.
pub(crate) struct PendingApi {
    pub reply: oneshot::Sender<ToolResult>,
    pub format: Box<dyn FnOnce(Result<Value, String>) -> ToolResult + Send>,
}

/// UI-thread end of the bridge, stored on [`RustCord`].
pub struct McpUi {
    pub(crate) rx: Receiver<UiCall>,
    tx: Sender<UiCall>,
    pub(crate) pending: HashMap<String, PendingApi>,
    next_tag: u64,
    pub(crate) write: bool,
    pub(crate) allow_raw: bool,
    started: bool,
}

impl Default for McpUi {
    fn default() -> Self {
        Self::new()
    }
}

impl McpUi {
    pub fn new() -> Self {
        let (tx, rx) = std::sync::mpsc::channel();
        Self {
            rx,
            tx,
            pending: HashMap::new(),
            next_tag: 0,
            write: false,
            allow_raw: false,
            started: false,
        }
    }

    /// Starts the loopback MCP server when `RUSTCORD_MCP` enables it. Safe to
    /// call once from `RustCord::new`; configuration errors only log and leave
    /// the client running without a bridge.
    pub fn start(&mut self, ctx: eframe::egui::Context) {
        if self.started {
            return;
        }
        let config = match load_config(crate::paths::config_dir().as_deref()) {
            Some(config) => config,
            None => {
                if Mode::from_env().is_some() {
                    log::warn!("mcp: the bridge is enabled but has no usable token or config folder; staying off");
                }
                return;
            }
        };
        self.started = true;
        self.write = config.mode.allows_write();
        self.allow_raw = config.allow_raw;
        let host = Arc::new(UiHost {
            tx: self.tx.clone(),
            ctx,
            write: self.write,
            allow_raw: self.allow_raw,
        });
        let mode = if self.write { "write" } else { "read-only" };
        log::info!("mcp: bridge enabled ({mode}, raw REST: {})", if self.allow_raw { "on" } else { "off" });
        match &config.token_path {
            Some(path) => log::info!("mcp: bearer token file: {}", path.display()),
            None => log::info!("mcp: bearer token from RUSTCORD_MCP_TOKEN"),
        }
        spawn_server(config.port, config.token, host);
    }

    pub(crate) fn next_tag(&mut self) -> String {
        self.next_tag += 1;
        format!("{TAG_PREFIX}{}", self.next_tag)
    }
}

struct UiHost {
    tx: Sender<UiCall>,
    ctx: eframe::egui::Context,
    write: bool,
    allow_raw: bool,
}

impl ToolHost for UiHost {
    fn tools(&self) -> Vec<ToolDef> {
        tool_defs(self.write, self.allow_raw)
    }

    fn call(&self, name: String, args: Value) -> BoxFuture<Result<ToolResult, ToolError>> {
        let (reply, rx) = oneshot::channel();
        if self.tx.send(UiCall { name, args, reply }).is_err() {
            return Box::pin(async { Err(ToolError::Internal("the RustCord window is not running".into())) });
        }
        self.ctx.request_repaint();
        Box::pin(async move {
            rx.await
                .map_err(|_| ToolError::Internal("RustCord closed the request without answering".into()))
        })
    }
}

fn spawn_server(port: u16, token: String, host: Arc<dyn ToolHost>) {
    let spawned = std::thread::Builder::new()
        .name("rustcord-mcp".into())
        .spawn(move || {
            let runtime = match tokio::runtime::Builder::new_current_thread().enable_all().build() {
                Ok(runtime) => runtime,
                Err(e) => {
                    log::error!("mcp: couldn't start the bridge's network runtime: {e}");
                    return;
                }
            };
            runtime.block_on(async move {
                let listener = match tokio::net::TcpListener::bind(("127.0.0.1", port)).await {
                    Ok(listener) => listener,
                    Err(e) => {
                        log::error!("mcp: couldn't listen on 127.0.0.1:{port}: {e}");
                        return;
                    }
                };
                log::info!("mcp: listening on http://127.0.0.1:{port}/mcp");
                if let Err(e) = rustcord_mcp::serve(listener, token, host).await {
                    log::error!("mcp: server stopped: {e}");
                }
            });
        });
    if let Err(e) = spawned {
        log::error!("mcp: couldn't start the bridge's thread: {e}");
    }
}

fn object_schema(properties: Value, required: &[&str]) -> Value {
    json!({
        "type": "object",
        "properties": properties,
        "required": required,
        "additionalProperties": false
    })
}

/// The tool catalogue for the current mode. The list is fixed when the server
/// starts; changing the mode needs a restart.
pub fn tool_defs(write: bool, allow_raw: bool) -> Vec<ToolDef> {
    let mut tools = vec![
        ToolDef::new(
            "rustcord_status",
            "Current RustCord state: signed-in user, connection, open channel, screen and which MCP modes are on.",
            object_schema(json!({}), &[]),
        )
        .with_annotations(ToolAnnotations::read_only()),
        ToolDef::new(
            "list_guilds",
            "List the Discord servers this account is in, as known to RustCord (id, name, owner, member count, channel count).",
            object_schema(json!({}), &[]),
        )
        .with_annotations(ToolAnnotations::read_only()),
        ToolDef::new(
            "list_channels",
            "List channels. With guild_id: the channels of that server. Without guild_id: direct messages, group DMs and message requests known to RustCord.",
            object_schema(
                json!({ "guild_id": { "type": "string", "description": "Server (guild) id. Omit for DMs and group DMs." } }),
                &[],
            ),
        )
        .with_annotations(ToolAnnotations::read_only()),
        ToolDef::new(
            "get_messages",
            "Fetch recent messages from a channel through Discord's API. Returns id, author, content, timestamp, attachments, reactions and reply reference.",
            object_schema(
                json!({
                    "channel_id": { "type": "string", "description": "Channel id." },
                    "limit": { "type": "integer", "minimum": 1, "maximum": 100, "default": 20, "description": "How many messages to fetch." },
                    "before": { "type": "string", "description": "Only messages before this message id." },
                    "after": { "type": "string", "description": "Only messages after this message id." },
                    "around": { "type": "string", "description": "Messages around this message id." }
                }),
                &["channel_id"],
            ),
        )
        .with_annotations(ToolAnnotations::read_only()),
    ];
    if write {
        tools.push(
            ToolDef::new(
                "send_message",
                "Send a message to a channel as the signed-in user. Goes through RustCord's normal send path, including Rencord before_send plugins.",
                object_schema(
                    json!({
                        "channel_id": { "type": "string", "description": "Channel id." },
                        "content": { "type": "string", "description": "Message text (Discord's 2000-character limit applies)." }
                    }),
                    &["channel_id", "content"],
                ),
            )
            .with_annotations(ToolAnnotations::write(false)),
        );
        tools.push(
            ToolDef::new(
                "edit_message",
                "Edit a message through Discord's API. Normally used on your own messages.",
                object_schema(
                    json!({
                        "channel_id": { "type": "string", "description": "Channel id." },
                        "message_id": { "type": "string", "description": "Message id." },
                        "content": { "type": "string", "description": "New message text." }
                    }),
                    &["channel_id", "message_id", "content"],
                ),
            )
            .with_annotations(ToolAnnotations::write(true)),
        );
        tools.push(
            ToolDef::new(
                "delete_message",
                "Delete a message through Discord's API. This cannot be undone.",
                object_schema(
                    json!({
                        "channel_id": { "type": "string", "description": "Channel id." },
                        "message_id": { "type": "string", "description": "Message id." }
                    }),
                    &["channel_id", "message_id"],
                ),
            )
            .with_annotations(ToolAnnotations::write(true)),
        );
        tools.push(
            ToolDef::new(
                "add_reaction",
                "Add a reaction to a message as the signed-in user. emoji is a Unicode emoji, or name:id (or a:name:id for animated custom emoji).",
                object_schema(
                    json!({
                        "channel_id": { "type": "string", "description": "Channel id." },
                        "message_id": { "type": "string", "description": "Message id." },
                        "emoji": { "type": "string", "description": "Unicode emoji or custom emoji name:id." }
                    }),
                    &["channel_id", "message_id", "emoji"],
                ),
            )
            .with_annotations(ToolAnnotations::write(false)),
        );
        tools.push(
            ToolDef::new(
                "remove_reaction",
                "Remove your own reaction from a message. emoji is a Unicode emoji, or name:id (or a:name:id for animated custom emoji).",
                object_schema(
                    json!({
                        "channel_id": { "type": "string", "description": "Channel id." },
                        "message_id": { "type": "string", "description": "Message id." },
                        "emoji": { "type": "string", "description": "Unicode emoji or custom emoji name:id." }
                    }),
                    &["channel_id", "message_id", "emoji"],
                ),
            )
            .with_annotations(ToolAnnotations::write(true)),
        );
        tools.push(
            ToolDef::new(
                "open_channel",
                "Show a channel in the RustCord window and switch to it. Changes only the local view, not Discord.",
                object_schema(
                    json!({ "channel_id": { "type": "string", "description": "Channel id." } }),
                    &["channel_id"],
                ),
            )
            .with_annotations(ToolAnnotations {
                read_only_hint: Some(false),
                destructive_hint: Some(false),
                idempotent_hint: Some(true),
                open_world_hint: Some(false),
            }),
        );
    }
    if write && allow_raw {
        tools.push(
            ToolDef::new(
                "discord_api",
                "ADVANCED: send any Discord REST request as the signed-in user. Can do anything the account can do (roles, moderation, settings, messages). path is relative to Discord's API base (for example /users/@me or /guilds/123). Prefer the specific tools when they exist.",
                object_schema(
                    json!({
                        "method": { "type": "string", "enum": ["GET", "POST", "PUT", "PATCH", "DELETE"], "description": "HTTP method." },
                        "path": { "type": "string", "description": "API path starting with /, for example /users/@me. Query strings are allowed." },
                        "body": { "description": "JSON request body; omit for GET and most DELETEs." }
                    }),
                    &["method", "path"],
                ),
            )
            .with_annotations(ToolAnnotations::write(true)),
        );
    }
    tools
}

fn parse_args<T: DeserializeOwned>(args: Value) -> Result<T, ToolResult> {
    serde_json::from_value(args).map_err(|e| ToolResult::error(format!("invalid arguments: {e}")))
}

fn valid_api_path(path: &str) -> bool {
    if !path.starts_with('/') || path.starts_with("//") || path.len() > 2048 {
        return false;
    }
    if path.bytes().any(|b| b <= 0x20 || b == 0x7f || b == b'\\') {
        return false;
    }
    // Query values may contain dots, so only the path part is checked.
    let path_only = path.split(['?', '#']).next().unwrap_or(path);
    !path_only.split('/').any(|segment| segment == "." || segment == "..")
}

fn parse_snowflake(value: &str) -> Result<Id, ToolResult> {
    let value = value.trim();
    if value.is_empty() || !value.bytes().all(|b| b.is_ascii_digit()) {
        return Err(ToolResult::error(format!("invalid id {value:?}: expected a numeric Discord id")));
    }
    value
        .parse::<u64>()
        .map(Id)
        .map_err(|_| ToolResult::error(format!("invalid id {value:?}: expected a numeric Discord id")))
}

fn channel_kind_name(kind: u8) -> &'static str {
    match kind {
        0 => "text",
        1 => "dm",
        2 => "voice",
        3 => "group_dm",
        4 => "category",
        5 => "announcement",
        10 => "announcement_thread",
        11 => "public_thread",
        12 => "private_thread",
        13 => "stage",
        14 => "directory",
        15 => "forum",
        16 => "media",
        _ => "unknown",
    }
}

fn channel_json(channel: &Channel) -> Value {
    let mut value = json!({
        "id": channel.id.0.to_string(),
        "type": channel_kind_name(channel.kind),
        "name": channel.name.as_deref(),
        "guild_id": channel.guild_id.map(|g| g.0.to_string()),
        "parent_id": channel.parent_id.map(|p| p.0.to_string()),
        "position": channel.position,
        "topic": channel.topic.as_deref(),
    });
    if channel.guild_id.is_none() {
        let recipients: Vec<Value> = channel
            .recipients
            .iter()
            .map(|user| {
                json!({
                    "id": user.id.0.to_string(),
                    "username": user.username.as_str(),
                    "global_name": user.global_name.as_deref(),
                })
            })
            .collect();
        if channel.name.is_none() && !channel.recipients.is_empty() {
            let names: Vec<&str> = channel
                .recipients
                .iter()
                .map(|user| user.global_name.as_deref().unwrap_or(user.username.as_str()))
                .collect();
            value["name"] = Value::String(names.join(", "));
        }
        value["recipients"] = Value::Array(recipients);
    }
    value
}

fn compact_message(message: &Value) -> Value {
    let author = &message["author"];
    let mut out = json!({
        "id": message["id"],
        "author": {
            "id": author["id"],
            "username": author["username"],
            "global_name": author["global_name"],
        },
        "content": message["content"],
        "timestamp": message["timestamp"],
        "type": message["type"],
    });
    if let Some(edited) = message.get("edited_timestamp").filter(|value| !value.is_null()) {
        out["edited_timestamp"] = edited.clone();
    }
    if message["pinned"] == Value::Bool(true) {
        out["pinned"] = Value::Bool(true);
    }
    if let Some(attachments) = message["attachments"].as_array().filter(|list| !list.is_empty()) {
        out["attachments"] = Value::Array(
            attachments
                .iter()
                .map(|attachment| {
                    json!({
                        "id": attachment["id"],
                        "filename": attachment["filename"],
                        "content_type": attachment["content_type"],
                        "size": attachment["size"],
                        "url": attachment["url"],
                    })
                })
                .collect(),
        );
    }
    if let Some(reactions) = message["reactions"].as_array().filter(|list| !list.is_empty()) {
        out["reactions"] = Value::Array(
            reactions
                .iter()
                .map(|reaction| {
                    json!({
                        "emoji": { "name": reaction["emoji"]["name"], "id": reaction["emoji"]["id"] },
                        "count": reaction["count"],
                        "me": reaction["me"] == Value::Bool(true),
                    })
                })
                .collect(),
        );
    }
    if let Some(id) = message["referenced_message"]["id"].as_str() {
        out["reply_to"] = Value::String(id.to_owned());
    }
    if let Some(id) = message["message_reference"]["message_id"].as_str() {
        out["references_message"] = Value::String(id.to_owned());
    }
    out
}

fn reaction_emoji(input: &str) -> ReactionEmoji {
    let input = input.trim();
    let (animated, rest) = match input.strip_prefix("a:") {
        Some(rest) => (true, rest),
        None => (false, input),
    };
    if let Some((name, id)) = rest.rsplit_once(':') {
        if !name.is_empty() && !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit()) {
            if let Ok(id) = id.parse::<u64>() {
                return ReactionEmoji {
                    id: Some(Id(id)),
                    name: Some(name.to_owned()),
                    animated,
                };
            }
        }
    }
    ReactionEmoji::unicode(input)
}

impl RustCord {
    /// Runs tool calls queued by the MCP server thread on the UI thread. Returns
    /// whether anything was handled, so the frame knows the store may have changed.
    pub(crate) fn mcp_pump(&mut self) -> bool {
        let mut handled = false;
        loop {
            let next = self.mcp.rx.try_recv();
            match next {
                Ok(call) => {
                    handled = true;
                    self.mcp_dispatch(call);
                }
                // Empty now, or the server has gone: either way nothing left to do.
                Err(_) => break,
            }
        }
        handled
    }

    /// `Event::Api` for a bridge request arrived. Completes the waiting tool call.
    pub(crate) fn mcp_api_result(&mut self, tag: String, result: Result<Value, String>) {
        let Some(pending) = self.mcp.pending.remove(&tag) else {
            return;
        };
        let _ = pending.reply.send((pending.format)(result));
    }

    fn mcp_dispatch(&mut self, call: UiCall) {
        let UiCall { name, args, reply } = call;
        let write = self.mcp.write;
        let allow_raw = self.mcp.allow_raw;
        match name.as_str() {
            "rustcord_status" => {
                let _ = reply.send(self.mcp_status());
            }
            "list_guilds" => {
                let _ = reply.send(self.mcp_list_guilds());
            }
            "list_channels" => {
                let _ = reply.send(self.mcp_list_channels(&args));
            }
            "get_messages" => self.mcp_get_messages(args, reply),
            "send_message" if write => {
                let _ = reply.send(self.mcp_send_message(&args));
            }
            "edit_message" if write => self.mcp_edit_message(args, reply),
            "delete_message" if write => self.mcp_delete_message(args, reply),
            "add_reaction" if write => self.mcp_reaction(args, reply, true),
            "remove_reaction" if write => self.mcp_reaction(args, reply, false),
            "open_channel" if write => {
                let _ = reply.send(self.mcp_open_channel(&args));
            }
            "discord_api" if write && allow_raw => self.mcp_raw_api(args, reply),
            other => {
                let _ = reply.send(ToolResult::error(format!("tool {other:?} is unknown or disabled in this mode")));
            }
        }
    }

    fn mcp_api_request<F>(&mut self, method: reqwest::Method, path: String, body: Option<Value>, format: F, reply: oneshot::Sender<ToolResult>)
    where
        F: FnOnce(Result<Value, String>) -> ToolResult + Send + 'static,
    {
        let tag = self.mcp.next_tag();
        self.mcp.pending.insert(tag.clone(), PendingApi { reply, format: Box::new(format) });
        self.backend.send(Command::Api { tag, method, path, body });
    }

    fn mcp_status(&self) -> ToolResult {
        let user = self.store.me.as_ref().map(|user| {
            json!({
                "id": user.id.0.to_string(),
                "username": user.username.as_str(),
                "global_name": user.global_name.as_deref(),
                "discriminator": user.discriminator.as_deref(),
            })
        });
        let connection = match &self.conn {
            ConnState::Offline => "offline",
            ConnState::Connecting => "connecting",
            ConnState::Online => "online",
            ConnState::Reconnecting(_) => "reconnecting",
            ConnState::Failed(_) => "failed",
        };
        let screen = match self.screen {
            Screen::Login => "login",
            Screen::Main => "main",
        };
        ToolResult::json(json!({
            "logged_in": self.store.me.is_some(),
            "user": user,
            "connection": connection,
            "screen": screen,
            "demo": self.demo,
            "current_guild_id": self.current_guild.map(|g| g.0.to_string()),
            "current_channel_id": self.current_channel.map(|c| c.0.to_string()),
            "write_tools": self.mcp.write,
            "raw_api": self.mcp.allow_raw,
        }))
    }

    fn mcp_list_guilds(&self) -> ToolResult {
        let guilds: Vec<Value> = self
            .store
            .guild_order
            .iter()
            .filter_map(|id| {
                let state = self.store.guilds.get(id)?;
                let guild = &state.guild;
                Some(json!({
                    "id": guild.id.0.to_string(),
                    "name": guild.name.as_str(),
                    "owner_id": guild.owner_id.map(|id| id.0.to_string()),
                    "member_count": guild.member_count,
                    "channels": state.channels.len(),
                }))
            })
            .collect();
        ToolResult::json(json!({ "guilds": guilds }))
    }

    fn mcp_list_channels(&self, args: &Value) -> ToolResult {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Args {
            guild_id: Option<String>,
        }
        let args: Args = match parse_args(args.clone()) {
            Ok(args) => args,
            Err(e) => return e,
        };
        let mut channels: Vec<Value> = Vec::new();
        match args.guild_id.as_deref() {
            Some(raw) => {
                let guild = match parse_snowflake(raw) {
                    Ok(id) => id,
                    Err(e) => return e,
                };
                let Some(state) = self.store.guilds.get(&guild) else {
                    return ToolResult::error(format!("unknown server: {}", guild.0));
                };
                for id in &state.channels {
                    if let Some(channel) = self.store.channels.get(id) {
                        channels.push(channel_json(channel));
                    }
                }
            }
            None => {
                let mut private: Vec<&Channel> = self.store.channels.private().collect();
                private.sort_by_key(|channel| channel.id.0);
                for channel in private {
                    channels.push(channel_json(channel));
                }
            }
        }
        ToolResult::json(json!({ "channels": channels }))
    }

    fn mcp_get_messages(&mut self, args: Value, reply: oneshot::Sender<ToolResult>) {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Args {
            channel_id: String,
            limit: Option<u32>,
            before: Option<String>,
            after: Option<String>,
            around: Option<String>,
        }
        let args: Args = match parse_args(args) {
            Ok(args) => args,
            Err(e) => {
                let _ = reply.send(e);
                return;
            }
        };
        let channel = match parse_snowflake(&args.channel_id) {
            Ok(id) => id,
            Err(e) => {
                let _ = reply.send(e);
                return;
            }
        };
        let limit = args.limit.unwrap_or(20);
        if !(1..=100).contains(&limit) {
            let _ = reply.send(ToolResult::error("limit must be between 1 and 100"));
            return;
        }
        let cursors = [("before", args.before.as_deref()), ("after", args.after.as_deref()), ("around", args.around.as_deref())];
        if cursors.iter().filter(|(_, value)| value.is_some()).count() > 1 {
            let _ = reply.send(ToolResult::error("only one of before, after or around may be given"));
            return;
        }
        let mut path = format!("/channels/{}/messages?limit={limit}", channel.0);
        for (key, value) in cursors {
            let Some(value) = value else { continue };
            match parse_snowflake(value) {
                Ok(id) => path.push_str(&format!("&{key}={}", id.0)),
                Err(e) => {
                    let _ = reply.send(e);
                    return;
                }
            }
        }
        let channel_id = channel.0.to_string();
        self.mcp_api_request(
            reqwest::Method::GET,
            path,
            None,
            move |result| match result {
                Ok(Value::Array(items)) => {
                    let messages: Vec<Value> = items.iter().map(compact_message).collect();
                    ToolResult::json(json!({ "channel_id": channel_id, "messages": messages }))
                }
                Ok(other) => ToolResult::error(format!("Discord returned an unexpected message list: {other}")),
                Err(e) => ToolResult::error(format!("Discord API error: {e}")),
            },
            reply,
        );
    }

    fn mcp_send_message(&mut self, args: &Value) -> ToolResult {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Args {
            channel_id: String,
            content: String,
        }
        let args: Args = match parse_args(args.clone()) {
            Ok(args) => args,
            Err(e) => return e,
        };
        let channel = match parse_snowflake(&args.channel_id) {
            Ok(id) => id,
            Err(e) => return e,
        };
        if self.store.me.is_none() {
            return ToolResult::error("not logged in");
        }
        if args.content.trim().is_empty() {
            return ToolResult::error("content is empty");
        }
        if self.store.channels.get(&channel).is_none() {
            return ToolResult::error(format!("unknown channel: {}", channel.0));
        }
        // Same text formatting as the message box (emoticons, emoji
        // shortcodes, mentions). An explicit empty upload list keeps whatever
        // files the user has attached in that channel's box out of this send.
        let content = self.outgoing_text(&args.content, channel);
        if content.trim().is_empty() {
            return ToolResult::error("the message is empty after formatting");
        }
        let before = self.store.messages.get(&channel).map_or(0, |messages| messages.list.len());
        self.send_prepared(channel, content, Some(Vec::new()), None);
        let after = self.store.messages.get(&channel).map_or(0, |messages| messages.list.len());
        if after == before {
            return ToolResult::error("the message was not queued: a plugin blocked it, or a confirmation dialog in RustCord is waiting for the user");
        }
        ToolResult::json(json!({ "queued": true, "channel_id": channel.0.to_string() }))
    }

    fn mcp_edit_message(&mut self, args: Value, reply: oneshot::Sender<ToolResult>) {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Args {
            channel_id: String,
            message_id: String,
            content: String,
        }
        let args: Args = match parse_args(args) {
            Ok(args) => args,
            Err(e) => {
                let _ = reply.send(e);
                return;
            }
        };
        let channel = match parse_snowflake(&args.channel_id) {
            Ok(id) => id,
            Err(e) => {
                let _ = reply.send(e);
                return;
            }
        };
        let message = match parse_snowflake(&args.message_id) {
            Ok(id) => id,
            Err(e) => {
                let _ = reply.send(e);
                return;
            }
        };
        if args.content.trim().is_empty() {
            let _ = reply.send(ToolResult::error("content is empty; use delete_message to remove a message"));
            return;
        }
        let path = format!("/channels/{}/messages/{}", channel.0, message.0);
        let body = json!({ "content": args.content });
        self.mcp_api_request(
            reqwest::Method::PATCH,
            path,
            Some(body),
            |result| match result {
                Ok(message) => ToolResult::json(json!({ "ok": true, "message": compact_message(&message) })),
                Err(e) => ToolResult::error(format!("Discord API error: {e}")),
            },
            reply,
        );
    }

    fn mcp_delete_message(&mut self, args: Value, reply: oneshot::Sender<ToolResult>) {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Args {
            channel_id: String,
            message_id: String,
        }
        let args: Args = match parse_args(args) {
            Ok(args) => args,
            Err(e) => {
                let _ = reply.send(e);
                return;
            }
        };
        let channel = match parse_snowflake(&args.channel_id) {
            Ok(id) => id,
            Err(e) => {
                let _ = reply.send(e);
                return;
            }
        };
        let message = match parse_snowflake(&args.message_id) {
            Ok(id) => id,
            Err(e) => {
                let _ = reply.send(e);
                return;
            }
        };
        let path = format!("/channels/{}/messages/{}", channel.0, message.0);
        let (channel_id, message_id) = (channel.0.to_string(), message.0.to_string());
        self.mcp_api_request(
            reqwest::Method::DELETE,
            path,
            None,
            move |result| match result {
                Ok(_) => ToolResult::json(json!({ "ok": true, "channel_id": channel_id, "message_id": message_id })),
                Err(e) => ToolResult::error(format!("Discord API error: {e}")),
            },
            reply,
        );
    }

    fn mcp_reaction(&mut self, args: Value, reply: oneshot::Sender<ToolResult>, add: bool) {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Args {
            channel_id: String,
            message_id: String,
            emoji: String,
        }
        let args: Args = match parse_args(args) {
            Ok(args) => args,
            Err(e) => {
                let _ = reply.send(e);
                return;
            }
        };
        let channel = match parse_snowflake(&args.channel_id) {
            Ok(id) => id,
            Err(e) => {
                let _ = reply.send(e);
                return;
            }
        };
        let message = match parse_snowflake(&args.message_id) {
            Ok(id) => id,
            Err(e) => {
                let _ = reply.send(e);
                return;
            }
        };
        if args.emoji.trim().is_empty() {
            let _ = reply.send(ToolResult::error("emoji is empty"));
            return;
        }
        let emoji = reaction_emoji(&args.emoji);
        let path = format!("/channels/{}/messages/{}/reactions/{}/@me", channel.0, message.0, emoji.api_path());
        let method = if add { reqwest::Method::PUT } else { reqwest::Method::DELETE };
        let (channel_id, message_id, label) = (channel.0.to_string(), message.0.to_string(), args.emoji);
        self.mcp_api_request(
            method,
            path,
            None,
            move |result| match result {
                Ok(_) => ToolResult::json(json!({ "ok": true, "channel_id": channel_id, "message_id": message_id, "emoji": label, "added": add })),
                Err(e) => ToolResult::error(format!("Discord API error: {e}")),
            },
            reply,
        );
    }

    fn mcp_open_channel(&mut self, args: &Value) -> ToolResult {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Args {
            channel_id: String,
        }
        let args: Args = match parse_args(args.clone()) {
            Ok(args) => args,
            Err(e) => return e,
        };
        let channel = match parse_snowflake(&args.channel_id) {
            Ok(id) => id,
            Err(e) => return e,
        };
        let Some(target) = self.store.channels.get(&channel) else {
            return ToolResult::error(format!("unknown channel: {}", channel.0));
        };
        let guild = target.guild_id;
        if let Some(guild) = guild {
            if !self.store.guilds.contains_key(&guild) {
                return ToolResult::error(format!("unknown server: {}", guild.0));
            }
        }
        self.current_guild = guild;
        self.select_channel(Some(channel));
        self.ctx.request_repaint();
        ToolResult::json(json!({
            "opened": true,
            "channel_id": channel.0.to_string(),
            "guild_id": guild.map(|g| g.0.to_string()),
        }))
    }

    fn mcp_raw_api(&mut self, args: Value, reply: oneshot::Sender<ToolResult>) {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Args {
            method: String,
            path: String,
            body: Option<Value>,
        }
        let args: Args = match parse_args(args) {
            Ok(args) => args,
            Err(e) => {
                let _ = reply.send(e);
                return;
            }
        };
        let method = match args.method.trim().to_ascii_uppercase().as_str() {
            "GET" => reqwest::Method::GET,
            "POST" => reqwest::Method::POST,
            "PUT" => reqwest::Method::PUT,
            "PATCH" => reqwest::Method::PATCH,
            "DELETE" => reqwest::Method::DELETE,
            other => {
                let _ = reply.send(ToolResult::error(format!("unsupported method {other:?}; use GET, POST, PUT, PATCH or DELETE")));
                return;
            }
        };
        let path = args.path.trim().to_owned();
        // Single leading slash keeps the request on Discord's API host; dot
        // segments and backslashes could let a URL parser normalise elsewhere.
        if !valid_api_path(&path) {
            let _ = reply.send(ToolResult::error("path must be an API path starting with a single /, with no spaces, backslashes or dot segments (for example /users/@me)"));
            return;
        }
        self.mcp_api_request(
            method,
            path,
            args.body,
            |result| match result {
                Ok(value) => ToolResult::json(json!({ "ok": true, "result": value })),
                Err(e) => ToolResult::error(format!("Discord API error: {e}")),
            },
            reply,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn api_tags_are_unique_and_reserved() {
        let mut ui = McpUi::new();
        let first = ui.next_tag();
        let second = ui.next_tag();
        assert!(first.starts_with(TAG_PREFIX));
        assert!(second.starts_with(TAG_PREFIX));
        assert_ne!(first, second);
        assert!(!ui.write);
        assert!(!ui.allow_raw);
    }

    #[test]
    fn ui_host_bridges_a_call_to_the_ui_channel() {
        let (tx, rx) = std::sync::mpsc::channel();
        let host = UiHost {
            tx,
            ctx: eframe::egui::Context::default(),
            write: false,
            allow_raw: false,
        };
        let future = host.call("rustcord_status".into(), json!({}));
        let call = rx.try_recv().expect("call reaches the UI channel");
        assert_eq!(call.name, "rustcord_status");
        assert_eq!(call.args, json!({}));
        call.reply.send(ToolResult::text("ok")).unwrap();
        let runtime = tokio::runtime::Builder::new_current_thread().build().unwrap();
        let result = runtime.block_on(future).unwrap();
        assert_eq!(result, ToolResult::text("ok"));
        assert_eq!(host.tools().len(), 4);
        assert!(host.tools().iter().all(|tool| tool.name != "send_message"));
    }

    #[test]
    fn ui_host_reports_a_missing_ui() {
        let (tx, rx) = std::sync::mpsc::channel();
        drop(rx);
        let host = UiHost {
            tx,
            ctx: eframe::egui::Context::default(),
            write: false,
            allow_raw: false,
        };
        let runtime = tokio::runtime::Builder::new_current_thread().build().unwrap();
        let error = runtime.block_on(host.call("rustcord_status".into(), json!({}))).unwrap_err();
        assert_eq!(error, ToolError::Internal("the RustCord window is not running".into()));
    }

    #[test]
    fn mode_parsing_is_explicit_about_write() {
        assert_eq!(Mode::parse("read"), Some(Mode::Read));
        assert_eq!(Mode::parse("1"), Some(Mode::Read));
        assert_eq!(Mode::parse("full"), Some(Mode::Write));
        assert_eq!(Mode::parse("write"), Some(Mode::Write));
        assert_eq!(Mode::parse("off"), None);
        assert_eq!(Mode::parse(""), None);
        assert_eq!(Mode::parse("everything"), None);
        assert!(!Mode::Read.allows_write());
        assert!(Mode::Write.allows_write());
    }

    #[test]
    fn raw_api_paths_stay_on_the_api() {
        for ok in ["/users/@me", "/guilds/123/roles?limit=10", "/channels/1/messages?before=9"] {
            assert!(valid_api_path(ok), "{ok}");
        }
        for bad in [
            "",
            "users/@me",
            "//evil.example/x",
            "/users/@me ",
            "/users/../@me",
            "/a/./b",
            "/a\\b",
            "/a\nb",
            "https://evil.example/x",
        ] {
            assert!(!valid_api_path(bad), "{bad:?}");
        }
    }

    #[test]
    fn snowflakes_reject_non_numeric_input() {
        assert_eq!(parse_snowflake(" 123 ").unwrap().0, 123);
        for bad in ["", "abc", "12a", "-1", "1.0"] {
            assert!(parse_snowflake(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn tool_catalogue_grows_with_the_enabled_modes() {
        assert_eq!(tool_defs(false, false).len(), 4);
        assert_eq!(tool_defs(true, false).len(), 10);
        assert_eq!(tool_defs(true, true).len(), 11);
        let read_only = tool_defs(false, false);
        let read_names: Vec<&str> = read_only.iter().map(|tool| tool.name.as_str()).collect();
        assert_eq!(read_names, ["rustcord_status", "list_guilds", "list_channels", "get_messages"]);
        let all = tool_defs(true, true);
        let raw = all.iter().find(|tool| tool.name == "discord_api").unwrap();
        assert_eq!(raw.annotations.as_ref().unwrap().destructive_hint, Some(true));
        let open = all.iter().find(|tool| tool.name == "open_channel").unwrap();
        assert_eq!(open.annotations.as_ref().unwrap().read_only_hint, Some(false));
    }

    #[test]
    fn custom_and_unicode_emoji_are_encoded_for_the_reactions_endpoint() {
        assert_eq!(reaction_emoji("👍").api_path(), "%F0%9F%91%8D");
        assert_eq!(reaction_emoji(" party:12345 ").api_path(), "party:12345");
        let animated = reaction_emoji("a:wave:42");
        assert_eq!((animated.id, animated.name.as_deref(), animated.animated), (Some(Id(42)), Some("wave"), true));
        assert_eq!(animated.api_path(), "wave:42");
        // A colon that is not followed by a numeric id stays a Unicode emoji name.
        let odd = reaction_emoji(":smile:");
        assert_eq!((odd.id, odd.name.as_deref()), (None, Some(":smile:")));
    }

    #[test]
    fn compact_message_keeps_the_useful_fields() {
        let raw = json!({
            "id": "10",
            "author": { "id": "1", "username": "alice", "global_name": "Alice", "avatar": "hash" },
            "content": "hello",
            "timestamp": "2026-01-01T00:00:00.000000+00:00",
            "edited_timestamp": null,
            "type": 19,
            "pinned": false,
            "attachments": [{ "id": "a1", "filename": "notes.txt", "content_type": "text/plain", "size": 12, "url": "https://cdn.example/a1" }],
            "reactions": [{ "emoji": { "name": "👍", "id": null }, "count": 2, "me": true }],
            "message_reference": { "message_id": "9" },
            "referenced_message": { "id": "9" }
        });
        let out = compact_message(&raw);
        assert_eq!(out["id"], "10");
        assert_eq!(out["author"]["username"], "alice");
        assert_eq!(out["author"].get("avatar"), None);
        assert_eq!(out["content"], "hello");
        assert_eq!(out["type"], 19);
        assert!(out.get("edited_timestamp").is_none());
        assert!(out.get("pinned").is_none());
        assert_eq!(out["attachments"][0]["filename"], "notes.txt");
        assert_eq!(out["reactions"][0]["emoji"]["name"], "👍");
        assert_eq!(out["reactions"][0]["me"], true);
        assert_eq!(out["reply_to"], "9");
        assert_eq!(out["references_message"], "9");
    }

    #[test]
    fn compact_message_omits_empty_collections_and_marks_edits() {
        let raw = json!({
            "id": "11",
            "author": { "id": "2", "username": "bob" },
            "content": "edited",
            "timestamp": "2026-01-01T00:00:00Z",
            "edited_timestamp": "2026-01-01T00:01:00Z",
            "type": 0,
            "pinned": true,
            "attachments": [],
            "reactions": []
        });
        let out = compact_message(&raw);
        assert_eq!(out["edited_timestamp"], "2026-01-01T00:01:00Z");
        assert_eq!(out["pinned"], true);
        assert!(out.get("attachments").is_none());
        assert!(out.get("reactions").is_none());
        assert!(out.get("reply_to").is_none());
        assert_eq!(out["author"]["global_name"], Value::Null);
    }

    #[test]
    fn channel_json_marks_kinds_and_names_group_dms() {
        let channel: Channel = serde_json::from_value(json!({
            "id": "50",
            "type": 3,
            "recipients": [
                { "id": "1", "username": "alice", "global_name": "Alice" },
                { "id": "2", "username": "bob" }
            ]
        }))
        .unwrap();
        let out = channel_json(&channel);
        assert_eq!(out["type"], "group_dm");
        assert_eq!(out["name"], "Alice, bob");
        assert_eq!(out["recipients"][1]["username"], "bob");
        assert!(out["guild_id"].is_null());

        let text: Channel = serde_json::from_value(json!({ "id": "51", "type": 0, "name": "general", "guild_id": "9", "position": 2 })).unwrap();
        let out = channel_json(&text);
        assert_eq!(out["type"], "text");
        assert_eq!(out["name"], "general");
        assert_eq!(out["guild_id"], "9");
        assert_eq!(out["position"], 2);
        assert!(out.get("recipients").is_none());
    }
}
