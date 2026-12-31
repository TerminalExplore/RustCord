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
