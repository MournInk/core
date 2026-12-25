//! Minecraft Java Edition launcher services for Rust hosts.
//!
//! The minimal build includes metadata, rules, version resolution and launch inputs.
//! The default feature set also provides the Launcher facade, installation, account,
//! runtime, loader and process services. See the workspace migration guide for
//! individual capabilities.

#![forbid(unsafe_op_in_unsafe_fn)]
#![warn(missing_docs)]

#[cfg(feature = "auth")]
pub mod auth;
pub mod domain;
pub mod error;
#[cfg(feature = "install")]
pub mod install;
#[cfg(feature = "verify")]
pub mod integrity;
#[cfg(feature = "java")]
pub mod java;
#[cfg(feature = "launch")]
pub mod launch;
#[cfg(feature = "launcher")]
pub mod launcher;
#[cfg(any(
    feature = "fabric",
    feature = "quilt",
    feature = "forge",
    feature = "neoforge"
))]
pub mod modloader;
#[cfg(feature = "http")]
pub mod net;
pub mod paths;
mod platform;
pub mod progress;
pub mod resolve;
#[cfg(feature = "storage")]
pub mod storage;
pub mod util;
pub mod version;

pub use domain::GameSession;
pub use error::{Error, Result};
#[cfg(feature = "install")]
pub use install::InstallOptions;
#[cfg(feature = "launcher")]
pub use launcher::{LaunchOptions, Launcher, LauncherConfig};
pub use progress::{Progress, ProgressSink};

/// The MCL Core version, e.g. `0.1.0`.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Brand name injected into JVM arguments (`-Dminecraft.launcher.brand`).
pub const BRAND: &str = "mcl-core";
