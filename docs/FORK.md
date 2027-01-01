# RustCord MCP fork

This repository is a fork of [VRonGitHub/RustCord](https://github.com/VRonGitHub/RustCord).
It is not affiliated with the upstream maintainer or with Discord.

The upstream project is kept in the `upstream` remote. `origin` is this fork
(`https://github.com/TerminalExplore/RustCord`). Feature work happens on topic
branches cut from `main`; `main` is kept as a clean mirror of upstream unless a
change has been reviewed and merged into it here.

## Licence and notices

RustCord is released under the [PolyForm Noncommercial License 1.0.0](../LICENSE).
The original copyright notice and licence stay untouched. The `voice` crate keeps
its MIT OR Apache-2.0 licence and `THIRD_PARTY_NOTICES.md` keeps the notices for
the vendored and third-party code. Changes made in this fork are contributed
under the same licence as the code they touch.

RustCord is an unofficial Discord client. Discord's Terms of Service do not allow
third-party clients or automating a user account, so anything built here carries
the same account risk that upstream warns about on its README.

## Fork snapshot

- Upstream commit: `7d6e757b1d6d76b46448e77f628921d6f52152fe` (`v0.4.67`, 2026-12-31)
- Language: Rust 2021 (workspace `rust-version = "1.98"`), edition 2024 for the `voice` crate
- Size at the snapshot: 521 Rust files outside `crates/vendor`, about 308k lines,
  roughly 2,070 `#[test]`/`#[tokio::test]` functions
- Upstream history at the snapshot: 693 commits by one primary author, 2026-12-02 to 2026-12-31

## Architecture audit

### Workspace layout

| Crate or folder | Responsibility |
| --- | --- |
| `apps/rustcord` | egui desktop client. The UI lives on the main thread. `backend.rs` runs a background tokio runtime that owns networking, the gateway, voice calls and rate-limited Discord REST requests. `store.rs` holds the client-side cache of guilds, channels, messages and members. `app.rs` is the main UI state and the event pump. |
| `crates/discord` | Discord data models, a browser-fingerprinted HTTPS client (BoringSSL through `wreq`), REST methods with rate-limit pacing, and the gateway WebSocket. |
| `crates/voice` | Voice, camera and Go Live (UDP/RTP, DAVE end-to-end encryption, codecs). |
| `crates/rencord` | Native client-mod system: compiled-in Rust plugins (`Plugin` trait), declarative settings, theme translation, and a small WebAssembly plugin host for text filters. |
| `crates/egui-d3d11`, `crates/vendor` | Patched egui/eframe and the Direct3D 11 renderer for Windows; vendored fixes for cpal, arboard and wreq. |
| `crates/nowplaying`, `crates/nowplaying-mac-helper` | Reads what other apps play for the custom status. |
| `apps/setup` | Windows installer/uninstaller. |
| `server`, `website` | Cloudflare Worker for the optional RustCord badge registry and the rustcord.app site. Neither is part of the desktop client. |
| `packaging`, `bucket` | Linux/macOS/Flatpak/winget/Scoop packaging. |

### How the desktop client is wired

`main.rs` starts `backend::Backend::spawn`, which creates two channels:

- UI to backend: a tokio `mpsc` of `Command` (111 variants at the snapshot).
  Commands cover login, history fetching, send/edit/delete, reactions, pins,
  profiles, DMs, presence, relationships, acks, voice state, stream setup and a
  generic authenticated REST escape hatch (`Command::Api` / `ApiContext` /
  `ApiReason` / `ApiUpload` / `ApiRaw`).
- Backend to UI: a std `mpsc` of `Event` tagged with the session id. `app.rs`
  drains it in `pump_events()`, applies gateway dispatches to `Store` and
  updates the window. Commands that need an answer carry a `tag`, and the
  backend replies with `Event::Api { tag, result }`.

The store and all navigation state belong to the UI thread; the backend has the
authenticated `Http` client and the gateway sender but no store. Anything that
needs both (for example sending through Rencord's `before_send` hooks, or
opening a channel) has to run on the UI thread.

### Existing extension points, and why they are not an MCP host

- **Rencord built-in plugins** are Rust types implementing `rencord::Plugin`,
  compiled into the binary. Hooks are deliberately narrow: `before_send`,
  `before_edit`, `message_create/update/delete`, `typing`, `reply_mention`,
  context-menu actions, fake messages, `start`/`stop`, plus declarative
  settings. `Cx` only carries the current user id and the plugin's own settings.
  There is no network, store, navigation or backend access.
- **External WebAssembly plugins** (`docs/wasm-plugins.md`) are even narrower:
  `before_send` and `before_edit` text filters in a wasmi sandbox with no
  imports, no WASI, no network, no events and no account data.
- **The local Discord IPC pipe** (`rpc.rs`) intentionally serves Rich Presence
  only. OAuth, guild and voice control requests are answered with an error so
  that no local program can take over the account through it.
- **Accessibility / UI automation** is explicitly incomplete (`ACCESSIBILITY.md`):
  egui draws its own controls, so an external screen reader or UI-automation tree
  cannot drive the client reliably.
- Lift in the upstream metadata: the repository had no MCP-related issues when
  this fork was audited. An unmerged pull request (#351) experiments with
  sandboxed QuickJS plugins, still without network, filesystem or host actions.

### Strengths

- Clear separation between network I/O (`backend.rs`, `crates/discord`) and UI state
  (`store.rs`, `app.rs`), with a command/event protocol that maps almost one to one
  onto agent tools.
- Every UI action already goes through a small set of `Command`s, including
  generic authenticated REST calls; a control bridge can reuse the existing
  rate limiter, session token, retry and fingerprinting instead of duplicating
  any Discord protocol code.
- Strong security and privacy defaults: token confined to the credential store,
  no telemetry, careful plugin sandboxing, explicit refusal of dangerous local
  IPC endpoints.
- Large, meaningful test suite and explanatory comments; CI builds and runs tests
  on Windows, Linux and macOS.

### Weaknesses relevant to this work

- No extension point can host an MCP server: the plugin API is compiled-in and
  hook-only, and the WASM host has no host actions or networking.
- State is split across threads (`App`/`Store` on the UI thread, `Http`/gateway in
  the backend), so a control interface must coordinate both. `app.rs` is very
  large (about 388 KB), which raises the cost of touching it.
- Authentication for a local control interface does not exist yet; the only
  precedent (`rpc.rs`) is intentionally locked down.
- Full local builds on Windows need CMake, LLVM, NASM and the MSVC Build Tools
  because of BoringSSL/Opus/OpenH264; pure-Rust crates can be built and tested
  without that toolchain.
- CI test invocations on Linux and macOS list packages explicitly, so a new
  workspace crate must be added there or it will only be tested on Windows.
- No `CHANGELOG.md` upstream; this fork adds one.

## Why an in-process MCP bridge

An MCP server is a protocol endpoint (JSON-RPC 2.0 over stdio or HTTP) that
offers tools to an AI client. It needs to run next to the authenticated session
to do anything useful:

1. An external MCP server with a bot token can only act as a bot (no user DMs,
   no sending as the user, only guilds the bot joined).
2. Driving the egui window from outside would rely on screenshots and synthetic
   input because there is no accessibility tree.
3. Forking the client and embedding a loopback-only MCP endpoint reuses the real
   session, the existing `Command`/`Event` pipeline and Rencord hooks, while
   keeping the endpoint opt-in, authenticated and off by default.

The bridge is split in two pieces:

- `crates/rustcord-mcp`: transport-agnostic MCP plumbing (JSON-RPC handling,
  Streamable HTTP loopback server, bearer-token authentication, session
  lifecycle, tool host trait). It knows nothing about Discord.
- `apps/rustcord/src/mcp.rs`: RustCord-specific tool schemas and execution.
  Tool calls are sent to the UI thread, which runs reads against `Store` or
  issues `Command`s and waits for the existing events. This keeps plugins,
  optimistic updates and session rules in the normal path.

## Work completed

- [x] Fork documentation, development log and changelog (this document).
- [x] `rustcord-mcp` crate: JSON-RPC/MCP protocol, minimal HTTP/1.1 loopback
  transport, constant-time bearer auth, `Host`/`Origin` validation, session
  handling, `tools/list` and `tools/call`, with 34 tests.
- [x] App integration: opt-in environment configuration, token file in the config
  directory, UI-thread bridge and MCP server thread.
- [x] Read-only tools: client status, guild list, channel list, message history.
- [x] Write tools behind an explicit write opt-in: send, edit, delete, reactions,
  open channel, and an explicitly gated raw REST tool.
- [x] CI (Windows, Linux, macOS), documentation in `docs/mcp.md`, changelog and
  final verification.

See `DEVELOPMENT_LOG.md` for the stages, the issues found and the test and CI
results.

## Git workflow for this fork

- `main` tracks `upstream/main` at the merge base; feature work is done on topic
  branches. The MCP bridge was developed on `feat/mcp-bridge`, reviewed in fork
  PR #1 and merged into `main` with a merge commit (`1b3ef64`); the topic branch
  was deleted afterwards.
- Commits are focused and use conventional prefixes (`feat`, `fix`, `docs`,
  `test`, `chore`, `refactor`).
- No history rewriting, no artificial timestamps, no generated commit churn.
- `upstream` is fetch-only: its push URL is disabled to avoid accidental pushes.

## Testing strategy

- `crates/rustcord-mcp` is pure Rust and covered by unit and loopback integration
  tests; it can be tested locally without the native BoringSSL/Opus toolchain.
- RustCord-side argument parsing and formatting helpers get unit tests where
  they can be isolated.
- Full `cargo test --workspace`, release build and clippy run through the
  upstream CI workflows, dispatched on the fork for the feature branch.
