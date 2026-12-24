//! MCL Core — a complete, extremely fast Minecraft: Java Edition launcher core.
//!
//! # Design goals
//!
//! * **Complete**: version metadata, rule/argument evaluation, inheritance, library
//!   resolution, natives extraction, asset indices (objects / virtual / legacy),
//!   Log4j configuration, Java runtime discovery and Mojang runtime provisioning,
//!   Microsoft / offline authentication, mod-loader installation (Fabric, Quilt,
//!   Forge, NeoForge) and process supervision.
//! * **Fast**: a streaming downloader with connection reuse, adaptive segmented
//!   range requests and hash-on-write; a persistent validation cache that makes
//!   warm re-verification a single `stat` per file; borrowed JSON parsing; and
//!   lock-free progress accounting.
//! * **Portable**: Windows, macOS (Intel & Apple Silicon) and Linux.
//!
//! The public entry point is [`Launcher`], which bundles paths, networking and the
//! download engine. Lower-level modules ([`version`], [`install`], [`launch`],
//! [`net`]) are public so that front-ends can build custom flows.

#![forbid(unsafe_op_in_unsafe_fn)]
#![warn(missing_docs)]

pub mod auth;
pub mod domain;
pub mod error;
pub mod install;
pub mod java;
pub mod launch;
pub mod launcher;
pub mod modloader;
pub mod net;
pub mod paths;
pub mod progress;
pub mod resolve;
pub mod util;
pub mod version;

pub use domain::GameSession;
pub use error::{Error, Result};
pub use install::InstallOptions;
pub use launcher::{LaunchOptions, Launcher, LauncherConfig};
pub use progress::{Progress, ProgressSink};

/// The MCL Core version, e.g. `0.1.0`.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Brand name injected into JVM arguments (`-Dminecraft.launcher.brand`).
pub const BRAND: &str = "mcl-core";
