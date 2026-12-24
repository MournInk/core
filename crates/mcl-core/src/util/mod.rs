//! Small, dependency-free utilities used by the launcher core.
//!
//! Everything here is deliberately allocation-light: the launcher hot paths
//! (file validation, argument expansion, zip extraction) run these helpers
//! millions of times.

pub mod fs;
pub mod hash;
pub mod md5;
pub mod time;
pub mod zip;
