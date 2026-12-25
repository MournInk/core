//! Version metadata service: manifest, version JSON chain, asset index.
//!
//! Metadata is the *latency* part of a launcher: before a single byte of game data
//! moves, the launcher must fetch the manifest (~280 KiB), then the version JSON
//! (~150 KiB), then the asset index (~1–5 MiB). On a slow link this dominates.
//! Three mitigations are implemented here:
//!
//! * **Conditional GETs** — a revalidation costs one small round trip and zero
//!   body bytes when nothing changed.
//! * **Disk mirroring** — the version JSON is persisted next to the version jar
//!   (`versions/<id>/<id>.json`), exactly where the vanilla launcher keeps it, so
//!   the file is reusable by other launchers.
//! * **Inheritance** — parent references are followed in order with a depth bound
//!   and cycle detection before fetching the same document twice.

use crate::error::{Error, Result};
use crate::net::http::HttpClient;
use crate::net::meta::MetaCache;
use crate::paths::GamePaths;
use crate::progress::Progress;
use crate::version::model::{AssetIndexRef, VersionJson, VersionManifest, VersionSummary};
use crate::version::{self, AssetIndex};
use std::path::PathBuf;
use std::sync::Arc;

/// A resolved version together with its parsed chain.
#[derive(Debug, Clone)]
pub struct VersionDetails {
    /// Parsed version JSONs, root first.
    pub chain: Vec<(String, VersionJson)>,
    /// Merged view.
    pub resolved: version::ResolvedVersion,
    /// Where the (child) version JSON lives on disk.
    pub json_path: PathBuf,
}

/// Fetches and caches version metadata.
pub struct MetadataService {
    http: HttpClient,
    cache: MetaCache,
    paths: GamePaths,
    progress: Progress,
    manifest_url: String,
}

impl MetadataService {
    /// Create the service.
    pub fn new(http: HttpClient, paths: GamePaths, progress: Progress) -> Self {
        let cache = MetaCache::new(paths.root.join("mcl").join("meta"));
        Self {
            http,
            cache,
            paths,
            progress,
            manifest_url: version::VERSION_MANIFEST_URL.to_string(),
        }
    }

    /// Override the version manifest URL (custom mirror / tests).
    pub fn with_manifest_url(mut self, url: impl Into<String>) -> Self {
        self.manifest_url = url.into();
        self
    }

    /// The version manifest URL in use.
    pub fn manifest_url(&self) -> &str {
        &self.manifest_url
    }

    /// Fetch (or revalidate) the version manifest.
    pub async fn manifest(&self) -> Result<VersionManifest> {
        let url = self.manifest_url.as_str();
        let bytes = self.cache.get(&self.http, url).await?;
        let manifest = version::parse_manifest(&bytes)?;
        // Keep a plain copy where other launchers expect it.
        let _ = crate::util::fs::atomic_write(self.paths.version_manifest_cache(), &bytes);
        Ok(manifest)
    }

    /// Read a version JSON from disk if present.
    pub fn read_local_json(&self, id: &str) -> Result<Option<VersionJson>> {
        crate::util::fs::validate_path_component(id, "version id")?;
        let path = self.paths.version_json(id);
        match std::fs::read(&path) {
            Ok(bytes) => {
                let json = version::parse_version(&bytes)?;
                json.validate_identity(id)?;
                Ok(Some(json))
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(crate::Error::io(&path, e)),
        }
    }

    /// Fetch a version JSON by id, from cache/disk when possible.
    pub async fn version_json(&self, manifest: &VersionManifest, id: &str) -> Result<VersionJson> {
        let id = manifest.canonical_id(id);
        crate::util::fs::validate_path_component(id, "version id")?;
        let path = self.paths.version_json(id);
        if let Some(local) = self.read_local_json(id)? {
            return Ok(local);
        }
        let summary = manifest
            .resolve(id)
            .ok_or_else(|| Error::VersionNotFound(id.to_string()))?;
        let bytes = self.cache.get(&self.http, &summary.url).await?;
        // Verify against the manifest SHA-1 when provided.
        if let Some(expected) = &summary.sha1 {
            let actual = crate::util::hash::sha1_hex(&bytes);
            if !actual.eq_ignore_ascii_case(expected) {
                return Err(Error::Checksum {
                    path,
                    expected: expected.clone(),
                    actual,
                });
            }
        }
        let json = version::parse_version(&bytes)?;
        json.validate_identity(id)?;
        crate::util::fs::atomic_write(&path, &bytes)?;
        Ok(json)
    }

    /// Load a version and its whole inheritance chain, then merge it.
    pub async fn resolve(&self, id: &str) -> Result<VersionDetails> {
        let manifest = self.manifest().await?;
        self.resolve_with_manifest(&manifest, id).await
    }

    /// Same as [`MetadataService::resolve`] but reusing an already-fetched manifest.
    pub async fn resolve_with_manifest(
        &self,
        manifest: &VersionManifest,
        id: &str,
    ) -> Result<VersionDetails> {
        crate::util::fs::validate_path_component(id, "version id")?;
        // Walk up the chain first (JSONs are tiny; sequential fetch is fine and
        // keeps the code simple — the OS cache makes repeats free).
        let mut chain_rev: Vec<(String, VersionJson)> = Vec::new();
        let mut current = manifest.canonical_id(id).to_owned();
        loop {
            if chain_rev.len() >= version::merge::MAX_CHAIN_LENGTH {
                return Err(Error::InvalidVersion(format!(
                    "inheritance chain for '{id}' is too deep (possible cycle)"
                )));
            }
            if chain_rev.iter().any(|(cid, _)| cid == &current) {
                return Err(Error::InvalidVersion(format!(
                    "inheritance cycle detected at '{current}'"
                )));
            }
            let mut json = self.version_json(manifest, &current).await?;
            if let Some(parent) = &mut json.inherits_from {
                *parent = manifest.canonical_id(parent).to_owned();
            }
            let parent = json.inherits_from.clone();
            chain_rev.push((current, json));
            match parent {
                Some(p) if !p.is_empty() => current = p,
                _ => break,
            }
        }
        chain_rev.reverse();
        let resolved = version::merge_chain(&chain_rev)?;
        let json_path = self.paths.version_json(&resolved.id);
        self.progress.emit(
            crate::progress::Stage::Metadata,
            "version metadata resolved",
        );
        Ok(VersionDetails {
            chain: chain_rev,
            resolved,
            json_path,
        })
    }

    /// Fetch an asset index JSON, verifying its SHA-1 and persisting it next to
    /// the other indexes.
    pub async fn asset_index(&self, reference: &AssetIndexRef, id: &str) -> Result<AssetIndex> {
        crate::util::fs::validate_path_component(id, "asset index id")?;
        let path = self.paths.asset_indexes_dir().join(format!("{id}.json"));
        if let Ok(bytes) = std::fs::read(&path) {
            if crate::util::hash::sha1_hex(&bytes).eq_ignore_ascii_case(&reference.sha1) {
                return version::parse_asset_index(&bytes);
            }
        }
        let bytes = self.cache.get(&self.http, &reference.url).await?;
        let actual = crate::util::hash::sha1_hex(&bytes);
        if !actual.eq_ignore_ascii_case(&reference.sha1) {
            return Err(Error::Checksum {
                path,
                expected: reference.sha1.clone(),
                actual,
            });
        }
        crate::util::fs::atomic_write(&path, &bytes)?;
        version::parse_asset_index(&bytes)
    }

    /// Fetch the Log4j configuration for a version, verifying SHA-1.
    pub async fn log4j_config(
        &self,
        version_id: &str,
        file: &crate::version::model::LoggingFile,
    ) -> Result<PathBuf> {
        crate::util::fs::validate_path_component(version_id, "version id")?;
        let path = self.paths.log4j_config(version_id);
        if let Ok(bytes) = std::fs::read(&path) {
            if crate::util::hash::sha1_hex(&bytes).eq_ignore_ascii_case(&file.sha1) {
                return Ok(path);
            }
        }
        let bytes = self.cache.get(&self.http, &file.url).await?;
        let actual = crate::util::hash::sha1_hex(&bytes);
        if !actual.eq_ignore_ascii_case(&file.sha1) {
            return Err(Error::Checksum {
                path: path.clone(),
                expected: file.sha1.clone(),
                actual,
            });
        }
        crate::util::fs::atomic_write(&path, &bytes)?;
        Ok(path)
    }

    /// Convenience: find a version summary in the manifest.
    pub fn find<'a>(manifest: &'a VersionManifest, id: &str) -> Option<&'a VersionSummary> {
        manifest.resolve(id)
    }

    /// Shared progress handle.
    pub fn progress(&self) -> &Progress {
        &self.progress
    }
}

/// Helper for front-ends that need a shared `Arc<MetadataService>`.
pub type SharedMetadata = Arc<MetadataService>;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::net::http::{HttpClient, HttpConfig};

    #[test]
    fn local_json_rejects_path_like_version_ids() {
        let dir = tempfile::tempdir().unwrap();
        let paths = GamePaths::new(dir.path());
        let http = HttpClient::new(HttpConfig::default()).unwrap();
        let svc = MetadataService::new(http, paths, Progress::silent());
        assert!(svc.read_local_json("../outside").is_err());
        assert!(svc.read_local_json("/tmp/outside").is_err());
    }

    #[test]
    fn local_json_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let paths = GamePaths::new(dir.path());
        paths.ensure_skeleton().unwrap();
        let http = HttpClient::new(HttpConfig::default()).unwrap();
        let svc = MetadataService::new(http, paths.clone(), Progress::silent());
        let json = r#"{"id":"1.21","mainClass":"net.minecraft.client.main.Main"}"#;
        crate::util::fs::atomic_write(paths.version_json("1.21"), json.as_bytes()).unwrap();
        let parsed = svc.read_local_json("1.21").unwrap().unwrap();
        assert_eq!(parsed.id, "1.21");
        assert_eq!(
            parsed.main_class.as_deref(),
            Some("net.minecraft.client.main.Main")
        );
        assert!(svc.read_local_json("missing").unwrap().is_none());
    }
}
