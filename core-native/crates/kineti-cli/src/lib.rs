//! Native safety and reported-spending gate. Local signatures are not test trust.
pub mod baseline;
pub mod compat;
pub mod crypto;
pub mod gate;
pub mod init;
mod journal;
pub mod mcp;
pub mod pr_guard;
pub mod receipt;
pub mod sandbox;
pub mod sanitize;
pub mod self_test;
pub mod setup;
pub mod spend;
pub mod store;
pub mod undo;
