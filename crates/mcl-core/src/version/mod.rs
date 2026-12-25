//! Minecraft version metadata: manifests, version JSONs, rules, arguments,
//! libraries, asset indices and inheritance.

pub mod arguments;
pub mod library;
pub mod merge;
pub mod model;
pub mod rules;

pub use arguments::{
    Placeholders, evaluate, evaluate_arguments, evaluate_legacy, split_legacy_arguments,
};
pub use library::{Coordinate, join_maven_url};
pub use merge::{ResolvedVersion, merge_chain};
pub use model::{
    Arguments, AssetIndexRef, DownloadArtifact, JavaVersion, Library, LibraryDownloads,
    LoggingClient, VersionJson, VersionManifest, VersionSummary,
};
pub use rules::{Arch, Features, OsName, Platform, rules_allow};

use crate::error::{Error, Result};
use serde::Deserialize;

#[cfg(all(test, feature = "launcher"))]
std::thread_local! {
    pub(crate) static VERSION_PARSES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// URL of the official version manifest (v2, includes SHA-1 for version JSONs).
pub const VERSION_MANIFEST_URL: &str =
    "https://launchermeta.mojang.com/mc/game/version_manifest_v2.json";

/// Parse a version manifest from bytes.
pub fn parse_manifest(data: &[u8]) -> Result<VersionManifest> {
    serde_json::from_slice(data).map_err(Error::from)
}

/// Parse a version JSON from bytes.
pub fn parse_version(data: &[u8]) -> Result<VersionJson> {
    #[cfg(all(test, feature = "launcher"))]
    VERSION_PARSES.set(VERSION_PARSES.get() + 1);
    serde_json::from_slice(data).map_err(Error::from)
}

/// One entry of an asset index (`objects` map).
#[derive(Debug, Clone, Deserialize)]
pub struct AssetObject {
    /// Object SHA-1 (hex) and storage directory name.
    pub hash: String,
    /// Size in bytes.
    pub size: u64,
}

/// An asset index (`assets/indexes/<id>.json`).
#[derive(Debug, Clone, Deserialize)]
pub struct AssetIndex {
    /// Indexed objects, keyed by logical asset path.
    #[serde(default)]
    pub objects: std::collections::HashMap<String, AssetObject>,
    /// Legacy: whether the launcher must materialise a virtual asset tree.
    #[serde(default)]
    pub virtual_: Option<bool>,
    /// Legacy: whether assets must be copied into `resources/`.
    #[serde(default)]
    pub map_to_resources: Option<bool>,
}

/// Parse an asset index from bytes.
pub fn parse_asset_index(data: &[u8]) -> Result<AssetIndex> {
    serde_json::from_slice(data).map_err(Error::from)
}
