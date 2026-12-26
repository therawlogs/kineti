//! Native safety and reported-spending gate. Local signatures are not test trust.
pub mod baseline;
pub mod compat;
pub mod crypto;
pub mod diagnostics;
pub mod gate;
pub mod governance;
pub mod guard;
pub mod hooks;
pub mod init;
mod journal;
pub mod mcp;
pub(crate) mod platform;
pub mod pr_guard;
pub mod receipt;
pub mod sandbox;
pub mod sanitize;
pub mod self_test;
pub mod setup;
pub mod spend;
pub mod store;
#[cfg(test)]
pub(crate) mod test_util;
pub mod undo;
