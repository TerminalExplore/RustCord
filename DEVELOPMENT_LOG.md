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

## 2027-01-01 - Bridge integration and tools in the client

**Task**

- Embed the MCP server in RustCord behind explicit opt-in environment settings,
  route tool calls through the UI thread, and add read, write and raw REST tools.

**Components**

- `apps/rustcord/Cargo.toml`, `Cargo.lock`: depend on `rustcord-mcp` (no new
  third-party crates).
- `apps/rustcord/src/mcp.rs` (new):
  - configuration: `RUSTCORD_MCP` (`read`/`full`, default off),
    `RUSTCORD_MCP_PORT` (default 3847), `RUSTCORD_MCP_TOKEN`,
    `RUSTCORD_MCP_ALLOW_RAW`;
  - token file handling (`<config>/mcp-token`, created once, `0600` on Unix,
    malformed files never overwritten, value never logged);
  - dedicated `rustcord-mcp` thread with a current-thread tokio runtime;
  - `McpUi` bridge stored on `RustCord`: std mpsc of `UiCall` plus pending
    `Event::Api` tags, `McpUi::start`, `RustCord::mcp_pump`,
    `RustCord::mcp_api_result`, `mcp_api_request`;
  - tools: `rustcord_status`, `list_guilds`, `list_channels`, `get_messages`
    (read); `send_message`, `edit_message`, `delete_message`, `add_reaction`,
    `remove_reaction`, `open_channel` (write); `discord_api` (write + raw);
  - pure helpers with unit tests: mode parsing, snowflake validation,
    `valid_api_path`, `reaction_emoji`, `channel_json`, `compact_message`,
    tool catalogue counts.
- `apps/rustcord/src/app.rs`: `mcp` field, startup in `RustCord::new`, UI pump
  in `update`, interception of `mcp:` `Event::Api` answers in `handle_event`.
- `apps/rustcord/src/main.rs`: register `mod mcp`.
- `docs/mcp.md`, `README.md`, `CONTRIBUTING.md`: setup, token locations, client
  configs, tool table, security model, architecture and limitations.

**Decisions**

- Tool calls execute on the UI thread so they use the same `Store`, navigation
  methods and Rencord hooks as user actions; the MCP thread never touches UI
  state directly.
- REST-backed tools reuse `Command::Api`/`Event::Api` with reserved `mcp:` tags,
  preserving the existing HTTP client, rate limiting and session handling.
- `send_message` runs `outgoing_text` (emoticons, emoji, mentions) and
  `send_prepared` with an explicit empty upload list so MCP sends never consume
  files the user attached in the composer.
- `open_channel` updates `current_guild` before `select_channel` so server
  channels and DMs both switch correctly.
- `discord_api` validates the path (single leading slash, no whitespace,
  control characters, backslashes or dot segments, at most 2048 characters) so
  the custom HTTP client cannot be steered off Discord's API base.
- Tool mode and catalogue are fixed at startup; changing them needs a restart,
  which keeps the host's `tools/list` stable for connected clients.

**Issues found**

- Full `cargo check -p rustcord` cannot complete in this local environment: the
  native dependency build stops at `libopus_sys` because CMake is not installed
  (RustCord's README requires CMake, LLVM, NASM and the MSVC Build Tools).
  Workspace build/tests therefore have to be verified through the upstream CI
  workflows on the fork. The new pure-Rust crate is tested locally.

**Testing**

- `cargo test -p rustcord-mcp`: 34 passed; `clippy -D warnings`: clean.
- `rustfmt --emit stdout` parses `apps/rustcord/src/mcp.rs` and `app.rs` with no
  syntax errors.
- Workspace tests, including the new `apps/rustcord/src/mcp.rs` unit tests and
  a Windows release build, are dispatched on GitHub Actions for this branch.

**Next steps**

- Push the branch, run the Windows, Linux and macOS CI workflows, fix anything
  they report, then update this log with the results.

## 2027-01-01 - Local verification, fixes and end-to-end demo run

**Task**

- Get local compilation and tests working for the new code, fix what they find,
  and exercise the real bridge end to end.

**Local toolchain (test environment only, not repository changes)**

- `rustup` stable 1.101 with the `x86_64-pc-windows-gnu` host, w64devkit
  (gcc/make/CMake/Ninja/objdump), standalone NASM, `libclang` from PyPI, and the
  `BINDGEN_EXTRA_CLANG_ARGS` pointing at w64devkit's headers. This made
  `cargo check -p rustcord`, `cargo test -p rustcord` and the full test binary
  link without MSVC/Visual Studio.
- `WebView2Loader.dll` from `webview2-com-sys` was copied next to the debug
  binary for the demo run.

**Issues found and fixed (separate commits)**

- `fix(mcp): use Value::Null in message formatting test` - unimported `Null`.
- `fix(mcp): use eframe::egui path in the bridge module` - `egui` is re-exported
  through `eframe`, not a direct dependency.
- `test(mcp): bind tool catalogue before borrowing its names` - E0716 caught by
  the test profile.
- `docs: clarify MCP argument error reporting`.
- `test(mcp): cover UI host bridging and reserved API tags` - two more unit
  tests for `UiHost` delivery/failure and unique `mcp:` tags.

**Testing**

- `cargo test -p rustcord-mcp`: 34 passed; clippy `-D warnings`: clean.
- `cargo check -p rustcord`: passes.
- `cargo test -p rustcord mcp::tests`: 11 passed (up from 8).
- `cargo clippy -p rustcord -p rustcord-mcp --all-targets --no-deps`: no
  diagnostics in either new or changed file. Running clippy with `-D warnings`
  over dependencies still reports pre-existing lints in `apps/rustcord/build.rs`
  and `crates/voice` under Rust 1.101's newer clippy; those files were not
  touched.
- End-to-end demo run of `target/debug/rustcord.exe --demo` with
  `RUSTCORD_MCP=full`, a loopback port 39471, `RUSTCORD_MCP_TOKEN` and
  `RUSTCORD_MCP_ALLOW_RAW=1` in a temporary config folder:
  - log: `mcp: bridge enabled (write, raw REST: on)`, `mcp: listening on
    http://127.0.0.1:39471/mcp`;
  - `initialize` -> 200 with `Mcp-Session-Id`, serverInfo `rustcord-mcp 0.4.67`;
  - `ping` without a token -> 401; `notifications/initialized` -> 202;
  - `tools/list` -> 11 tools;
  - `rustcord_status` -> demo user `you`, online, then after `open_channel`
    showed `current_guild_id: "10"`, `current_channel_id: "12"`;
  - `list_guilds` -> 2 demo servers; `list_channels` -> guild channels and 5
    private channels; `open_channel` and `send_message` -> `queued: true`;
  - `get_messages` and `discord_api` -> `isError: true` with
    "Discord API error: Needs a real account (this is the demo)." (expected).

**CI**

- First PR run failed on the two compile errors above (as expected before the
  fixes).
- Run on commit `65e281b` passed every job:
  - Windows: build (x64 and arm64) and tests (windows-2025 x64, windows-11-arm)
    passed, including `cargo test --locked --workspace`.
  - Linux: build and tests on x86_64 and aarch64 passed, including the new
    `-p rustcord-mcp` entry.
  - macOS: tests passed, including `-p rustcord-mcp`.
- PR #1 on the fork: all checks green.

**Next steps**

- Commit the documentation update, push it, merge PR #1 into `main` and verify
  the fork state (remotes, clean tree, upstream untouched).

## 2027-01-01 - Merge to main and final verification

**Task**

- Merge the reviewed MCP bridge PR into the fork's `main`, remove the topic
  branch and verify the pushed result.

**Components**

- PR #1 (`MCP bridge: local opt-in MCP server for RustCord`) merged into `main`
  with merge commit `1b3ef64`.
- Topic branch `feat/mcp-bridge` deleted locally and on `origin`.
- Remote layout verified: `origin` = `https://github.com/TerminalExplore/RustCord`
  (ssh), `upstream` = `VRonGitHub/RustCord` fetch-only (push URL `DISABLED`).
- Upstream history, licence and notices unchanged (`upstream/main` still at
  `7d6e757`).

**Testing**

- PR #1 checks on commit `65e281b`: all passed.
- Push CI on `main` (merge commit `1b3ef64`), runs:
  - Windows build (x64, arm64; build and installer) - passed;
  - Linux build and tests (x86_64, aarch64) - passed;
  - macOS tests - passed.
- Local: `cargo test -p rustcord-mcp` 34 passed; `cargo test -p rustcord
  mcp::tests` 11 passed; `cargo check -p rustcord` passes; demo-mode end-to-end
  MCP session verified.

**Known limitations / next steps**

- Voice, Go Live, uploads and a few account-specific flows have no dedicated
  tools yet; `discord_api` (explicit opt-in) covers other REST actions.
- No MCP resources, prompts or server-initiated SSE stream.
- Future upstream updates are pulled by fetching `upstream` and merging into
  `main`; fork changes should stay documented in `CHANGELOG.md` and this log.

## 2027-01-01 - Live control test with a signed-in account

**Task**

- Launch the fork build with the MCP bridge enabled next to the installed
  RustCord and drive a real (non-demo) account through MCP tools.

**Setup**

- Launch: `target/debug/rustcord.exe` with `RUSTCORD_KEEP_OTHERS=1` (separate
  test config and window), `RUSTCORD_MCP=full`, `RUSTCORD_MCP_ALLOW_RAW=1`,
  port `3847`.
- The token was generated automatically in the test config folder (64 hex
  characters); the log showed `mcp: bridge enabled (write, raw REST: on)`,
  the token file path and `mcp: listening on http://127.0.0.1:3847/mcp`.
- The installed upstream RustCord stayed running in parallel; no account
  settings, servers or other users' channels were changed.

**What was exercised through MCP**

- `initialize` + `notifications/initialized`; `tools/list` returned 11 tools.
- `rustcord_status` -> signed-in account, online, real (non-demo) session.
- `list_guilds` -> 10 servers; `list_channels` -> server channels and 15
  private channels; `discord_api GET /users/@me` matched the same account.
- `open_channel` -> switched the test window to a private test server channel;
  status showed the new guild and channel.
- `get_messages` -> fetched real channel history.
- Write cycle in a private single-member test server: `send_message` created a
  message, `edit_message` changed its text (confirmed by `get_messages`),
  `add_reaction` / `remove_reaction` toggled a thumbs-up (confirmed in the
  message's reactions), and `delete_message` removed it (confirmed absent
  afterwards). No test message was left behind.

**State after the test**

- The fork test window is running with the bridge on
  `http://127.0.0.1:3847/mcp`; the token is in the test config folder.
- The installed upstream RustCord is still running untouched.

Personal account names, IDs, server names and message IDs from the live test
are not recorded in this repository.
