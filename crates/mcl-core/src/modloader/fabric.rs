//! Fabric / Quilt installation: pure metadata, no Java required.
//!
//! The meta API returns a complete profile JSON that already contains
//! `inheritsFrom`, the loader libraries (with Maven `url` + `sha1`), the new
//! `mainClass` and the extra JVM/game arguments. Installation therefore reduces to
//! one HTTP GET plus a file write — typically < 250 ms.

use crate::error::{Error, Result};
use crate::modloader::{
    LoaderInstallRequest, LoaderInstallResult, LoaderVersion, loader_version_id,
};
use crate::net::http::HttpClient;
use crate::paths::GamePaths;
use crate::progress::{Progress, Stage};
use crate::version::{self, model::VersionJson};
use serde::Deserialize;

/// Fabric meta endpoint.
pub const FABRIC_META: &str = "https://meta.fabricmc.net/v2";
/// Quilt meta endpoint.
pub const QUILT_META: &str = "https://meta.quiltmc.org/v3";

fn meta_base(quilt: bool) -> &'static str {
    if quilt { QUILT_META } else { FABRIC_META }
}

/// One entry of the loader list API (the shape both Fabric and Quilt use).
#[derive(Debug, Clone, Deserialize)]
struct LoaderEntry {
    loader: LoaderInfo,
    #[serde(default)]
    intermediary: Option<IntermediaryInfo>,
}

#[derive(Debug, Clone, Deserialize)]
struct LoaderInfo {
    version: String,
    #[serde(default)]
    stable: bool,
}

#[derive(Debug, Clone, Deserialize)]
struct IntermediaryInfo {
    #[serde(default)]
    stable: bool,
}

/// List available loader versions for a Minecraft version.
///
/// The Fabric/Quilt v2 API returns objects (`{"loader": {...}, "intermediary":
/// {...}}`), not plain version strings. Both shapes are accepted so custom
/// mirrors that expose the older/documented-flat form keep working.
pub async fn list_loaders(http: &HttpClient, mc: &str, quilt: bool) -> Result<Vec<LoaderVersion>> {
    let url = format!("{}/versions/loader/{mc}", meta_base(quilt));
    let bytes = http.get_bytes(&url).await?;
    if let Ok(list) = serde_json::from_slice::<Vec<LoaderEntry>>(&bytes) {
        let mut out: Vec<LoaderVersion> = list
            .into_iter()
            .filter_map(|entry| {
                let loader = entry.loader;
                if loader.version.is_empty() {
                    return None;
                }
                // A build is stable when both the loader and its intermediary
                // mapping are stable (Quilt gates on this; Fabric always true).
                let stable = loader.stable && entry.intermediary.map(|i| i.stable).unwrap_or(true);
                Some(LoaderVersion {
                    version: loader.version,
                    stable,
                })
            })
            .collect();
        out.sort_by(|a, b| b.version.cmp(&a.version));
        return Ok(out);
    }
    // Fall back to the flat `[{version, stable}]` shape.
    let mut list: Vec<LoaderVersion> = serde_json::from_slice(&bytes).map_err(Error::Json)?;
    list.sort_by(|a, b| b.version.cmp(&a.version));
    Ok(list)
}

/// Install Fabric or Quilt.
pub async fn install(
    http: &HttpClient,
    paths: &GamePaths,
    progress: &Progress,
    request: &LoaderInstallRequest,
    quilt: bool,
) -> Result<LoaderInstallResult> {
    progress.emit_forced(Stage::ModLoader, "resolving loader version");
    let loader_version = match &request.loader_version {
        Some(v) => v.clone(),
        None => {
            let loaders = list_loaders(http, &request.minecraft, quilt).await?;
            let stable = loaders
                .iter()
                .find(|l| l.stable)
                .or_else(|| loaders.first())
                .ok_or_else(|| {
                    Error::Unsupported(format!(
                        "no loader versions available for Minecraft {}",
                        request.minecraft
                    ))
                })?;
            stable.version.clone()
        }
    };

    let url = format!(
        "{}/versions/loader/{}/{}/profile/json",
        meta_base(quilt),
        request.minecraft,
        loader_version
    );
    progress.emit_forced(Stage::ModLoader, "fetching loader profile");
    let bytes = http.get_bytes(&url).await?;
    let profile: VersionJson = version::parse_version(&bytes)?;

    let version_id = loader_version_id(&request.minecraft, request.kind, &loader_version);
    crate::util::fs::validate_path_component(&version_id, "loader version id")?;
    paths.ensure_skeleton()?;
    let dir = paths.version_dir(&version_id);
    crate::util::fs::ensure_dir(&dir)?;
    // Persist exactly as received: it is a valid version JSON for any launcher.
    crate::util::fs::atomic_write(paths.version_json(&version_id), &bytes)?;
    progress.finish(
        Stage::ModLoader,
        &format!("{} {loader_version} installed", request.kind.as_str()),
    );
    Ok(LoaderInstallResult {
        version_id,
        profile,
    })
}
