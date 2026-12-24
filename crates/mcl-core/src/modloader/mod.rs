//! Mod loader installation: Fabric, Quilt, Forge and NeoForge.
//!
//! Each loader ships a *patch* version JSON (`inheritsFrom` the vanilla version)
//! and possibly installer processors that must be executed to produce the final
//! patched client jar.
//!
//! | Loader | How the profile is obtained |
//! |--------|-----------------------------|
//! | Fabric | `GET https://meta.fabricmc.net/v2/versions/loader/<mc>/<loader>/profile/json` |
//! | Quilt  | `GET https://meta.quiltmc.org/v3/versions/loader/<mc>/<loader>/profile/json` |
//! | Forge  | installer jar → `install_profile.json` (`processors`) |
//! | NeoForge | same installer format, different Maven host **and a different version scheme** |
//!
//! NeoForge is *not* a drop-in Forge rename: it has no `promotions_slim.json`,
//! its version list comes from Maven metadata, and its release numbers drop the
//! leading `1.` of the Minecraft version (`1.21.1` → `21.1.x`). Version matching
//! is therefore per dotted segment — a prefix test would confuse `21.1` with
//! `21.11`.
//!
//! Fabric/Quilt are pure metadata merges (fast, no Java needed). Forge/NeoForge
//! need `tools.jar`-era processors run through the *installer's* own JVM, which is
//! the slow path; the comparison text is in `docs/protocols.md`.

#[cfg(any(feature = "fabric", feature = "quilt"))]
pub mod fabric;
#[cfg(any(feature = "forge", feature = "neoforge"))]
pub mod forge;

use crate::error::Result;
use crate::net::http::HttpClient;
use crate::paths::GamePaths;
use crate::progress::Progress;
use serde::{Deserialize, Serialize};

/// Which loader to install.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum LoaderKind {
    /// Fabric.
    Fabric,
    /// Quilt.
    Quilt,
    /// Forge (legacy or modern installer).
    Forge,
    /// NeoForge.
    NeoForge,
}

impl LoaderKind {
    /// Human readable name.
    pub fn as_str(self) -> &'static str {
        match self {
            LoaderKind::Fabric => "fabric",
            LoaderKind::Quilt => "quilt",
            LoaderKind::Forge => "forge",
            LoaderKind::NeoForge => "neoforge",
        }
    }

    /// Parse from a user-supplied string.
    pub fn parse(s: &str) -> Option<Self> {
        match s.to_ascii_lowercase().as_str() {
            "fabric" => Some(LoaderKind::Fabric),
            "quilt" => Some(LoaderKind::Quilt),
            "forge" => Some(LoaderKind::Forge),
            "neoforge" | "neo-forge" | "neo" => Some(LoaderKind::NeoForge),
            _ => None,
        }
    }
}

/// A loader version offered by a loader's meta API.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LoaderVersion {
    /// Version string (`0.16.0` for Fabric, `1.20.1-47.2.0` for Forge).
    pub version: String,
    /// `true` when this is the recommended/stable build.
    #[serde(default)]
    pub stable: bool,
}

/// A complete installation request.
#[derive(Debug, Clone)]
pub struct LoaderInstallRequest {
    /// Minecraft version to patch.
    pub minecraft: String,
    /// Loader kind.
    pub kind: LoaderKind,
    /// Loader version (`None` → latest stable).
    pub loader_version: Option<String>,
}

/// Result of a loader install: the id under `versions/` plus the patch JSON.
#[derive(Debug, Clone)]
pub struct LoaderInstallResult {
    /// Installed version id.
    pub version_id: String,
    /// The patch JSON written to disk.
    pub profile: crate::version::model::VersionJson,
}

/// Compute the conventional version id for an installed loader.
pub fn loader_version_id(mc: &str, kind: LoaderKind, loader_version: &str) -> String {
    match kind {
        LoaderKind::Fabric => format!("fabric-loader-{loader_version}-{mc}"),
        LoaderKind::Quilt => format!("quilt-loader-{loader_version}-{mc}"),
        LoaderKind::Forge => format!("{mc}-forge-{loader_version}"),
        LoaderKind::NeoForge => format!("neoforge-{loader_version}"),
    }
}

/// Install a loader (dispatch).
pub async fn install(
    http: &HttpClient,
    paths: &GamePaths,
    progress: &Progress,
    request: &LoaderInstallRequest,
) -> Result<LoaderInstallResult> {
    match request.kind {
        #[cfg(feature = "fabric")]
        LoaderKind::Fabric => fabric::install(http, paths, progress, request, false).await,
        #[cfg(feature = "quilt")]
        LoaderKind::Quilt => fabric::install(http, paths, progress, request, true).await,
        #[cfg(feature = "forge")]
        LoaderKind::Forge => forge::install(http, paths, progress, request, false).await,
        #[cfg(feature = "neoforge")]
        LoaderKind::NeoForge => forge::install(http, paths, progress, request, true).await,
        #[cfg(not(all(
            feature = "fabric",
            feature = "quilt",
            feature = "forge",
            feature = "neoforge"
        )))]
        kind => Err(crate::Error::Unsupported(format!(
            "{} support is disabled",
            kind.as_str()
        ))),
    }
}
