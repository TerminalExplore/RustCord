# Changelog

All notable changes to this fork are documented in this file. The format is
based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and this
project uses its own versioning alongside upstream RustCord versions.

Upstream RustCord releases: <https://github.com/VRonGitHub/RustCord/releases>

## [Unreleased]

### Added

- Fork audit, roadmap and development log (`docs/FORK.md`, `DEVELOPMENT_LOG.md`).
- `rustcord-mcp` crate: JSON-RPC 2.0 / MCP handling, a loopback Streamable HTTP
  endpoint, constant-time bearer-token authentication, `Host`/`Origin` checks and
  session management, with unit and loopback integration tests.
- Optional local MCP bridge in the RustCord client (`apps/rustcord/src/mcp.rs`),
  off by default and enabled with `RUSTCORD_MCP=read|full`:
  - read tools: `rustcord_status`, `list_guilds`, `list_channels`, `get_messages`;
  - write tools (`full`): `send_message`, `edit_message`, `delete_message`,
    `add_reaction`, `remove_reaction`, `open_channel`;
  - raw REST tool (`full` + `RUSTCORD_MCP_ALLOW_RAW=1`): `discord_api`.
  Token from `RUSTCORD_MCP_TOKEN` or a generated config-folder `mcp-token` file;
  loopback port `RUSTCORD_MCP_PORT` (default 3847).
