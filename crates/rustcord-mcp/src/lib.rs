//! Model Context Protocol (MCP) server plumbing for RustCord's local bridge.
//!
//! This crate is deliberately independent of Discord and of the RustCord app:
//! it speaks MCP over a loopback-only Streamable HTTP endpoint, authenticates
//! every request with a bearer token, and forwards tool calls to a [`ToolHost`].
//! The app decides which tools exist and what they do.
//!
//! Supported transport: Streamable HTTP (POST JSON-RPC to `/mcp`), protocol
//! versions `2025-06-18` and `2025-03-26`. Server-initiated SSE streams are not
//! offered (GET returns 405), which the transport specification allows.

pub mod auth;
pub mod http;
pub mod protocol;
pub mod server;
pub mod tool;

pub use server::serve;
pub use tool::{BoxFuture, ContentBlock, ToolAnnotations, ToolDef, ToolError, ToolHost, ToolResult};
