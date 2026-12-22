// AI-hint: The agent-pipe AI gateway in Rust: one module per Python module of usr/lib/mios/agent-pipe, over a shared App.
// AI-related: usr/lib/mios/agent-pipe/server.py, tools/native/mios-agent-relay/src/main.rs, src/mios-rs/mios-agent-pipe/src/app.rs
#![allow(dead_code, unused_variables, unused_imports)] // until every module is ported
#![allow(clippy::module_inception)] // module names follow the Python files
pub mod access;
pub mod app;
pub mod argval;
pub mod ast_diff;
pub mod auth;
pub mod cli;
pub mod context;
pub mod ctx;
pub mod db;
pub mod dbwrite;
pub mod deliberate;
pub mod devices;
pub mod dispatch;
pub mod dock_pins;
pub mod errors;
pub mod events;
pub mod federation;
pub mod host_guard;
pub mod http;
pub mod identity;
pub mod kernel;
pub mod kvfork;
pub mod lifecycle;
pub mod manifest_rag;
pub mod mcp_manifest;
pub mod memory;
pub mod native_sharing;
pub mod observability;
pub mod opencode_gateway;
pub mod portal_spec;
pub mod portal_status;
pub mod psi;
pub mod py;
pub mod redact;
pub mod reputation;
pub mod routing;
pub mod scheduler;
pub mod schemas;
pub mod server;
pub mod shared_login;
pub mod streaming;
pub mod transport;
pub mod vram_scheduler;
pub mod webhook;
