# MCP bridge

This fork adds an optional [Model Context Protocol](https://modelcontextprotocol.io)
server to RustCord. It lets an MCP client (an AI agent such as Claude, OpenCode or
any other MCP host) inspect and act through the running RustCord client, using
the session you are already signed in with.

The bridge is **off by default**, listens only on loopback (`127.0.0.1`), and
needs a bearer token on every request. It is not part of upstream RustCord.

> **Read this first**
>
> - Anything that gets the bearer token can act as your Discord account through
>   the client. Treat the token like a password.
> - Tool calls run on your real account. Messages, edits, deletions and reactions
>   are visible to other people and cannot always be undone.
> - Discord's Terms of Service do not allow automating a user account. Upstream
>   warns that third-party clients can already be suspended; an agent driving
>   one adds the same kind of risk.
> - Discord messages are untrusted input. An AI client that reads them can be
>   tricked by prompt injection into calling write tools. Use read-only mode
>   unless you need writes, and require confirmation before destructive calls.

## Enabling

Set environment variables before starting RustCord (for a GUI launch, set them
as user environment variables and start RustCord again):

| Variable | Values | Meaning |
| --- | --- | --- |
| `RUSTCORD_MCP` | unset, `0`, `off`, `false`, `no` | Bridge disabled (default). |
| | `1`, `true`, `on`, `read`, `ro`, `read-only` | Read-only tools. |
| | `write`, `rw`, `full` | Read-only tools plus write tools. |
| `RUSTCORD_MCP_PORT` | `1`-`65535` | Loopback port. Default `3847`. |
| `RUSTCORD_MCP_TOKEN` | at least 32 printable ASCII characters, no spaces | Bearer token, overriding the token file. |
| `RUSTCORD_MCP_ALLOW_RAW` | `1`, `true`, `on`, `yes` | Also offer the `discord_api` raw REST tool. Only with `full`/`write` mode. |

An unknown value of `RUSTCORD_MCP` logs a warning and leaves the bridge off.

### Token

Without `RUSTCORD_MCP_TOKEN`, the first start creates a random 256-bit token in
the config folder and logs its path (never the token itself):

| OS | Path |
| --- | --- |
| Windows | `%APPDATA%\RustCord\RustCord\config\mcp-token` |
| Linux | `~/.config/rustcord/mcp-token` |
| macOS | `~/Library/Application Support/dev.RustCord.RustCord/mcp-token` |

On Unix the file is created with mode `0600`. A malformed or too-short token
file is never overwritten; the bridge stays off and the log says why. Delete the
file to have RustCord generate a new token.

When the bridge starts successfully, the log (`rustcord.log` in the config
folder) contains lines such as:

```
mcp: bridge enabled (read-only, raw REST: off)
mcp: bearer token file: C:\Users\you\AppData\Roaming\RustCord\RustCord\config\mcp-token
mcp: listening on http://127.0.0.1:3847/mcp
```

If the port is already in use, the error is logged and the client continues
without a bridge.

## Connecting an MCP client

The endpoint is Streamable HTTP at `http://127.0.0.1:<port>/mcp`. Every request
needs `Authorization: Bearer <token>`. Supported protocol versions are
`2025-06-18` and `2025-03-26`; an unknown requested version falls back to
`2025-06-18`.

Typical client configurations:

- **Claude Code**:

  ```sh
  claude mcp add --transport http rustcord http://127.0.0.1:3847/mcp \
    --header "Authorization: Bearer <token>"
  ```

- **OpenCode** (`opencode.json`):

  ```json
  {
    "mcp": {
      "rustcord": {
        "type": "remote",
        "url": "http://127.0.0.1:3847/mcp",
        "headers": { "Authorization": "Bearer <token>" },
        "enabled": true
      }
    }
  }
  ```

- **Clients that only speak stdio**, such as Claude Desktop, through
  [`mcp-remote`](https://www.npmjs.com/package/mcp-remote):

  ```json
  {
    "mcpServers": {
      "rustcord": {
        "command": "npx",
        "args": [
          "mcp-remote",
          "http://127.0.0.1:3847/mcp",
          "--header",
          "Authorization: Bearer <token>"
        ]
      }
    }
  }
  ```

Exact configuration keys differ between clients; any MCP client that supports
Streamable HTTP with custom headers works.

### Checking with curl

```sh
TOKEN=$(cat ~/.config/rustcord/mcp-token)

# 1. Initialize: note the Mcp-Session-Id response header.
curl -sS -D - -X POST http://127.0.0.1:3847/mcp \
  -H "Authorization: Bearer $TOKEN" \
  -H "Content-Type: application/json" \
  -H "Accept: application/json, text/event-stream" \
  -d '{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"curl","version":"0"}}}'

# 2. Tell the server initialization is done (202, empty body).
curl -sS -o /dev/null -w '%{http_code}\n' -X POST http://127.0.0.1:3847/mcp \
  -H "Authorization: Bearer $TOKEN" \
  -H "Content-Type: application/json" \
  -H "Mcp-Session-Id: <session-id>" \
  -d '{"jsonrpc":"2.0","method":"notifications/initialized"}'

# 3. List tools.
curl -sS -X POST http://127.0.0.1:3847/mcp \
  -H "Authorization: Bearer $TOKEN" \
  -H "Content-Type: application/json" \
  -H "Mcp-Session-Id: <session-id>" \
  -d '{"jsonrpc":"2.0","id":2,"method":"tools/list"}'
```

## Tools

Read tools are available in `read` mode. Write tools need `full` (or `write`).
`discord_api` also needs `RUSTCORD_MCP_ALLOW_RAW=1`.

| Tool | Mode | What it does |
| --- | --- | --- |
| `rustcord_status` | read | Signed-in user, connection state, screen, open guild/channel, enabled bridge modes. |
| `list_guilds` | read | Servers in `Store`: id, name, owner id, member count, channel count. |
| `list_channels` | read | With `guild_id`: that server's channels. Without: DMs, group DMs and message requests known to the client. |
| `get_messages` | read | `GET /channels/{id}/messages` through the client's rate-limited API client. Supports `limit` (1-100, default 20) and one of `before`/`after`/`around`. Returns compact messages (author, content, timestamp, attachments, reactions, reply reference). |
| `send_message` | write | Formats text like the message box (emoticons, emoji shortcodes, mentions) and calls the client's normal send path: applies Rencord `before_send` hooks and shows an optimistic local message. Existing files attached in that channel's composer are left alone. Returns `queued: true`; the Discord response arrives asynchronously. |
| `edit_message` | write | `PATCH /channels/{id}/messages/{id}`. Returns the edited message. Does not run Rencord `before_edit` hooks. |
| `delete_message` | write | `DELETE /channels/{id}/messages/{id}`. |
| `add_reaction` | write | `PUT .../reactions/{emoji}/@me`. `emoji` is Unicode or `name:id` / `a:name:id` for custom emoji. |
| `remove_reaction` | write | `DELETE .../reactions/{emoji}/@me`. |
| `open_channel` | write | Switches the RustCord window to a channel (local view only). |
| `discord_api` | write + raw | Sends an arbitrary authenticated Discord REST request: `method` (`GET`, `POST`, `PUT`, `PATCH`, `DELETE`), `path` (starting with `/`, relative to the API base the client already uses) and optional JSON `body`. |

Failed tool calls return normal MCP results with `isError: true` and a text
message. Unknown tools and malformed `tools/call` parameters (a missing `name`
or `arguments` that is not an object) are JSON-RPC errors (`-32602`). Invalid
tool-specific arguments are reported as `isError: true` with a message saying
which argument was wrong.

## Security model

- **Loopback only.** The server binds `127.0.0.1`; it never listens on another
  interface and has no TLS (traffic stays on the machine).
- **Bearer token on every request.** The token is compared in constant time and
  is never logged. A missing or wrong token gets `401` with
  `WWW-Authenticate: Bearer`.
- **`Host` and `Origin` validation.** `Host` must be `127.0.0.1:<port>` or
  `localhost:<port>`. If an `Origin` header is present it must be the same
  loopback origin; other origins get `403`. This blocks DNS rebinding and
  cross-origin browser requests.
- **Sessions.** `initialize` creates a random `Mcp-Session-Id` (128 bits).
  Non-initialize requests need one; sessions expire after an hour idle, are
  capped at 64 (oldest dropped), and can be closed with `DELETE /mcp`.
- **Bounded HTTP.** Request head at most 16 KiB, body at most 2 MiB, 64 headers,
  only `Content-Length` bodies (no chunked transfer encoding), a 15-second read
  timeout, 32 concurrent connections, 120-second tool-call timeout, and one
  request per connection (`Connection: close`).
- **Least privilege modes.** Read-only is the default when enabled; write tools
  require `full`/`write`; the raw REST tool requires a further explicit flag.
  The tool catalogue is built from the mode at startup.
- **No disk or network access from the protocol crate.** `rustcord-mcp` has no
  Discord logic and only talks to the `ToolHost` it is given.

What this does not protect against: malicious software already running as your
Windows/Linux/macOS user can read environment variables and (unless the OS
restricts it) the token file, just as it could read the client's own memory.
Keep the token out of shell history and shared configs.

## Architecture

```
MCP client ──HTTP(127.0.0.1)──▶ crates/rustcord-mcp
                                  protocol + auth + sessions + HTTP
                                  │ ToolHost::call
                                  ▼
                           UiHost (apps/rustcord/src/mcp.rs)
                                  │ std mpsc + oneshot + egui repaint
                                  ▼
                        UI thread: RustCord::mcp_pump()
                          ├─ reads Store (guilds, channels, status)
                          ├─ calls normal UI methods (send_message, select_channel)
                          └─ sends Command::Api tag "mcp:N" to the backend
                                  │ Event::Api { tag: "mcp:N" }
                                  ▼
                        app.rs handle_event -> mcp_api_result()
                                  └─ formats JSON -> oneshot -> HTTP response
```

- The MCP server runs on its own thread with a small current-thread tokio
  runtime, created only when enabled.
- Tool calls are handed to the UI thread through a standard channel; a oneshot
  carries the result back. `egui::Context::request_repaint` wakes the window so
  calls are handled on the next frame.
- REST-backed tools reuse `Command::Api` / `Event::Api`, so they go through the
  client's authenticated HTTP client and rate limiter. Their tags use the
  reserved `mcp:` prefix and are intercepted in `app.rs` before normal UI
  handling.
- `send_message` and `open_channel` run the same code paths as user actions.
  Edit, delete and reaction tools use the API directly; the resulting gateway
  events keep the local cache in sync.

### Why not a Rencord or WASM plugin?

Rencord built-in plugins are compiled-in Rust hooks around message text and
menus; they receive no store, network, backend or navigation handles. External
WASM plugins are text filters with no imports, WASI, network or events. Neither
can host an MCP transport or act on the account. See `docs/FORK.md` for the
full audit.

## Limitations and roadmap

- No voice, screen share, file uploads, search, friend management or role
  management tools yet. `discord_api` can reach anything REST allows.
- No MCP resources, prompts, notifications or server-initiated SSE stream;
  `GET /mcp` returns `405`.
- Write tools call REST directly except `send_message`; Rencord `before_edit`
  and context-menu hooks are not applied to edits made through MCP.
- The bridge does not switch accounts or expose data from accounts other than
  the one the window is using.
- In `--demo` mode, REST-backed tools and `discord_api` answer that a real
  account is needed. `rustcord_status`, the list tools, `open_channel` and
  `send_message` work against the simulated client, which is useful for trying
  the bridge without logging in.
- The mode and tool catalogue are read from the environment at startup; change
  requires restarting RustCord.
- Editing `crates/rustcord-mcp` is covered by `cargo test -p rustcord-mcp`.
  RustCord-side helpers in `apps/rustcord/src/mcp.rs` have unit tests that run
  with the rest of the workspace tests.
