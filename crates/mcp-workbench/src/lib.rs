//! Development-only MCP verification suite and web playground for Scomp Core.

#![forbid(unsafe_code)]

pub mod cli;
pub mod mcp_client;
pub mod model;
pub mod sandbox;
pub mod scenarios;
pub mod web;

pub use cli::main_entry;
