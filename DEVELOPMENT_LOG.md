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
