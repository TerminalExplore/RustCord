# Development log

Real development stages of this fork. Dates are the dates work was done.

## 2027-01-01 - Fork setup and upstream audit

**Task**

- Audit the upstream RustCord repository before making changes.
- Create a full fork, configure remotes and a topic branch, and document the
  project and plan.

**Components reviewed**

- `README.md`, `CONTRIBUTING.md`, `SECURITY.md`, `ACCESSIBILITY.md`,
  `docs/wasm-plugins.md`, `LICENSE`, `Cargo.toml`, `Cargo.lock`, `.cargo/config.toml`,
  `clippy.toml`.
- `apps/rustcord/src/main.rs`, `backend.rs`, `app.rs`, `store.rs`, `rpc.rs`,
  `paths.rs`, `features.rs`, `channels.rs`.
- `crates/discord/src/model.rs`, `http.rs`, `gateway.rs`.
- `crates/rencord/src/lib.rs`, `wasm.rs`, `plugins/mod.rs`.
- `crates/voice/Cargo.toml` and the workspace dependency list.
- `.github/workflows/windows.yml`, `linux.yml`, `macos.yml`.
- Git history: 693 commits, 2026-12-02 to 2026-12-31, 72 merges.

**Findings**

- Rencord built-in plugins are compiled-in Rust types with hook-only access
  (message text, context-menu actions, fake messages, settings). No network,
  store, navigation or backend access.
- External WASM plugins only transform text before send/edit; no imports, WASI,
  host actions, events or account data.
- The local Discord IPC pipe (`rpc.rs`) serves Rich Presence only and refuses
  OAuth/guild/voice control on purpose.
- The desktop backend already exposes 111 `Command` variants and a generic
  authenticated `Command::Api`; the UI thread owns the cache and navigation
  state. An in-process bridge can therefore reuse the real session instead of
  duplicating Discord protocol code.
- No MCP-related issues or merged work upstream. PR #351 (unmerged) adds
  sandboxed JS plugins but still no host actions or network.
- UI accessibility is limited (egui-drawn controls), so external UI automation
  is not a dependable route.

**Decisions**

- Implement an in-process, loopback-only MCP bridge as a fork feature rather
  than a Rencord plugin. The existing plugin APIs cannot host it.
- Put protocol/transport in a new pure-Rust workspace crate
  (`crates/rustcord-mcp`) and RustCord-specific tools in
  `apps/rustcord/src/mcp.rs`, executed on the UI thread.
- Keep the upstream project untouched in spirit: opt-in via environment
  variables, off by default, read-only mode first, explicit write opt-in,
  dedicated raw REST tool behind its own opt-in.
- Keep the fork's upstream licence and notices; document everything in
  `docs/FORK.md`, `docs/mcp.md`, `README.md`, `CHANGELOG.md`.

**Fork setup**

- GitHub fork created: `TerminalExplore/RustCord`.
- Remotes: `origin` = fork, `upstream` = `VRonGitHub/RustCord`.
- Working branch: `feat/mcp-bridge` from `main` at upstream `7d6e757` (`v0.4.67`).

**Testing**

- Documentation only; no code changes yet.

**Next steps**

1. Add the `rustcord-mcp` crate with protocol handling, loopback HTTP transport,
   authentication and tests.
2. Wire the bridge into the RustCord app behind environment configuration.
3. Add read tools, then write tools, with tests and CI verification.

## 2027-01-01 - MCP protocol and loopback HTTP crate

**Task**

- Add `crates/rustcord-mcp`, a RustCord-independent MCP server layer, and cover
  it with unit and loopback tests.

**Components**

- `crates/rustcord-mcp/src/protocol.rs`: JSON-RPC 2.0 parsing and responses,
  protocol version negotiation (`2025-06-18`, `2025-03-26`), initialize result.
- `crates/rustcord-mcp/src/tool.rs`: `ToolDef`, tool annotations, `ToolResult`,
  `ToolHost` trait and error mapping.
- `crates/rustcord-mcp/src/auth.rs`: OS-random hex tokens, token validation,
  constant-time comparison, bearer header parsing.
- `crates/rustcord-mcp/src/http.rs`: bounded HTTP/1.1 parser and response writer
  (16 KiB head, 2 MiB body, `Expect: 100-continue`, no chunked encoding).
- `crates/rustcord-mcp/src/server.rs`: `POST/DELETE/GET /mcp`, bearer auth,
  `Host`/`Origin` validation, session map with idle expiry and cap, tool listing
  and calls with timeout.
- `crates/rustcord-mcp/tests/server.rs`: loopback integration tests.
- Workspace `Cargo.toml`/`Cargo.lock`: new member and its minimal dependency set
  (all already in the lockfile except the new crate entry).

**Issues found and fixed**

- Local Windows verification needed a working GNU linker and `dlltool`. The
  rustup GNU toolchain's bundled `dlltool` could not create import libraries, and
  w64devkit's GCC 16 no longer ships `libgcc_eh`, which Rust's GNU target asks
  for. Using w64devkit only for `dlltool` and the toolchain's bundled self-contained
  linker (`x86_64-w64-mingw32-gcc.exe`) links and runs the tests. This affects only
  the local test environment, not the repository or CI.
- One HTTP test declared the wrong `Content-Length`; corrected the test.
- Clippy flagged `repeat().take()` in two tests; replaced with `repeat_n`.

**Decisions**

- No new third-party dependencies for HTTP: the endpoint handles one small
  JSON-RPC message per connection over loopback, so the parser stays minimal and
  rejects everything it does not implement explicitly.
- `GET /mcp` returns 405 (no server-initiated SSE stream), which the Streamable
  HTTP transport permits.
- Tool-level failures return `isError: true` results; unknown tools and invalid
  arguments use JSON-RPC `-32602`; host failures use `-32603`.
- Stricter security defaults than the minimum MCP requirements: every request is
  authenticated (including notifications and `tools/list`), and `Host`/`Origin`
  must be loopback on the listening port.

**Testing**

- `cargo test -p rustcord-mcp`: 34 tests passed (23 unit, 11 integration; covers
  auth, malformed HTTP, size limits, `Expect: 100-continue`, host/origin checks,
  session lifecycle and cap, version negotiation, tool listing/calling/errors,
  notifications, timeouts and oversized requests).
- `cargo clippy -p rustcord-mcp --all-targets -- -D warnings`: clean.

**Next steps**

- Wire the bridge into `apps/rustcord`: config and token handling, UI-thread
  bridge, startup and shutdown, and read-only tools first.
