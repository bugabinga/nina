//! Nina live session host, CLI parser, and MsgPack-RPC Neovim transport.
//!
//! All deterministic state transitions live in [`nina_core`]; this crate supplies the
//! platform boundary (process launching, Unix/TCP RPC sockets, Windows named pipes, and CLI entry point).

pub mod cli;
pub mod io_batch;
pub mod logging;
pub mod msgpack;
#[cfg(windows)]
mod named_pipe;
pub mod rpc;
pub mod session;
pub mod test_logging;
mod worker;
