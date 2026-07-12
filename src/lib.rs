//! Webify: adaptive web research for AI coding agents.
//!
//! See `webify-mcp` (the binary in `src/main.rs`) for the MCP server entry point.

#![deny(unsafe_code)]
#![warn(missing_docs)]

pub mod config;
pub mod entities;
pub mod error;
pub mod extract;
pub mod fetch;
pub mod graph;
pub mod ml;
pub mod orchestrate;
pub mod retrieve;
pub mod search;
pub mod synthesize;