//! Deterministic, platform-independent core for Nina.
//!
//! This crate owns:
//! - Launch-time configuration parsing and precedence resolution ([`config`]).
//! - Typed Neovim UI protocol events and eligibility records ([`protocol`]).
//! - The single logical session/workspace/metadata state machine ([`state`]).
//! - Versioned capture, offline replay, rebatching invariance, and first-divergence
//!   diagnostics ([`replay`]).
//!
//! Platform I/O (process spawning, sockets, wall clocks, live clipboards, native windows)
//! stays outside this crate so every state transition can be replayed deterministically.

pub mod accessibility;
pub mod config;
pub mod font;
pub mod inspection;
pub mod presentation;
pub mod protocol;
pub mod replay;
pub mod state;
pub mod terminal;
pub mod typography;

/// Package version of `nina-core`, matching the Nina CLI version.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
