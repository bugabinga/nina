//! Deterministic, platform-independent core for Nina.
//!
//! This crate owns:
//! - Launch-time configuration parsing and precedence resolution ([`config`]).
//! - Typed Neovim UI protocol events, session lifecycle, non-blocking metadata correlation,
//!   and deterministic replay (added incrementally in vertical slices).
//!
//! Platform I/O (process spawning, sockets, wall clocks, live clipboards, native windows)
//! stays outside this crate so every state transition can be replayed deterministically.

pub mod config;

/// Package version of `nina-core`, matching the Nina CLI version.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
