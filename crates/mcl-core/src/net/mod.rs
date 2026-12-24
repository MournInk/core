//! Networking: HTTP client, mirrors and the concurrent download engine.

#[cfg(feature = "download")]
pub mod download;
pub mod http;
pub mod meta;
pub mod mirror;
