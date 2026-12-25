//! Assets: objects tree, virtual/legacy trees, and their installation.
//!
//! Modern asset indices map logical names (`minecraft/sounds/…`) to
//! content-addressed objects stored at `assets/objects/<first two hex chars>/<hash>`.
//! That layout deduplicates identical files across versions for free — two
//! versions sharing 90 % of their assets download only the delta.
//!
//! Legacy versions (≤ 1.6) need a *virtual* tree (`assets/virtual/<index>/…`
//! containing symlinks/hard links/copies) or a `resources/` tree
//! (`map_to_resources`). We materialise those with hard links when possible: an
//! inode operation instead of a full copy, thousands of times faster for the
//! ~2 000 small files involved.

use crate::error::{Error, Result};
use crate::install::validate::Validator;
use crate::net::download::DownloadTask;
use crate::paths::GamePaths;
use crate::progress::{Progress, Stage};
use crate::util::fs::{ensure_dir, ensure_parent, link_or_copy};
use crate::version::AssetIndex;
use std::path::Path;

#[cfg(all(test, feature = "launcher"))]
std::thread_local! {
    pub(crate) static ASSET_PLANS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// The asset installation plan derived from an index.
#[derive(Debug, Clone)]
pub struct AssetPlan {
    /// Objects to download (deduplicated by hash).
    pub objects: Vec<AssetObjectPlan>,
    /// Logical-name → object-hash mapping for virtual/legacy materialisation.
    pub virtual_map: Vec<(String, String)>,
    /// Index id (`assets` field of the version).
    pub index_id: String,
    /// True when a virtual tree is required.
    pub needs_virtual: bool,
    /// True when assets must be mirrored into `resources/`.
    pub map_to_resources: bool,
}

/// One object to download.
#[derive(Debug, Clone)]
pub struct AssetObjectPlan {
    /// Object hash (hex).
    pub hash: String,
    /// Size in bytes.
    pub size: u64,
    /// Destination path inside `assets/objects`.
    pub dest: std::path::PathBuf,
    /// Absolute URL.
    pub url: String,
}

/// Statistics of an asset install.
#[derive(Debug, Clone, Default)]
pub struct AssetReport {
    /// Objects checked.
    pub checked: u64,
    /// Objects downloaded.
    pub downloaded: u64,
    /// Bytes downloaded.
    pub bytes: u64,
    /// Objects skipped because they were already present.
    pub skipped: u64,
}

impl AssetPlan {
    /// Build a plan from a parsed asset index using the official asset CDN.
    pub fn from_index(index: &AssetIndex, paths: &GamePaths, index_id: &str) -> Result<Self> {
        Self::from_index_with_base(
            index,
            paths,
            index_id,
            "https://resources.download.minecraft.net",
        )
    }

    /// Build a plan from a parsed asset index with a custom objects base URL
    /// (mirrors, tests, or an offline asset cache).
    pub fn from_index_with_base(
        index: &AssetIndex,
        paths: &GamePaths,
        index_id: &str,
        objects_base: &str,
    ) -> Result<Self> {
        #[cfg(all(test, feature = "launcher"))]
        ASSET_PLANS.set(ASSET_PLANS.get() + 1);
        crate::util::fs::validate_path_component(index_id, "asset index id")?;
        // Deduplicate by hash: several logical names can point at one object.
        let mut seen = std::collections::HashSet::new();
        let mut objects = Vec::new();
        let mut virtual_map = Vec::new();
        for (name, obj) in &index.objects {
            if obj.hash.len() != 40 || !obj.hash.bytes().all(|b| b.is_ascii_hexdigit()) {
                return Err(Error::InvalidVersion(format!(
                    "invalid asset hash for '{name}': expected 40 hexadecimal characters"
                )));
            }
            let (prefix, _rest) = obj.hash.split_at(2);
            let dest = paths.asset_objects_dir().join(prefix).join(&obj.hash);
            virtual_map.push((name.clone(), obj.hash.clone()));
            if seen.insert(obj.hash.clone()) {
                objects.push(AssetObjectPlan {
                    hash: obj.hash.clone(),
                    size: obj.size,
                    dest,
                    url: format!(
                        "{}/{}/{}",
                        objects_base.trim_end_matches('/'),
                        prefix,
                        obj.hash
                    ),
                });
            }
        }
        virtual_map.sort();
        objects.sort_by(|a, b| a.hash.cmp(&b.hash));
        let needs_virtual = index.virtual_.unwrap_or(false) || index_id == "legacy";
        Ok(Self {
            objects,
            virtual_map,
            index_id: index_id.to_string(),
            needs_virtual,
            map_to_resources: index.map_to_resources.unwrap_or(false),
        })
    }

    /// Total bytes of all objects.
    pub fn total_bytes(&self) -> u64 {
        self.objects.iter().map(|o| o.size).sum()
    }

    /// Convert to download tasks.
    pub fn tasks(&self) -> Vec<DownloadTask> {
        self.objects
            .iter()
            .map(|o| DownloadTask {
                url: o.url.clone(),
                dest: o.dest.clone(),
                size: Some(o.size),
                sha1: Some(o.hash.clone()),
                executable: false,
            })
            .collect()
    }
}

/// Install all assets of a plan: verify, download the missing ones, then
/// materialise legacy trees.
pub async fn install_assets(
    downloader: &crate::net::download::Downloader,
    validator: &Validator,
    plan: &AssetPlan,
    progress: &Progress,
    force_verify: bool,
) -> Result<AssetReport> {
    let mut report = AssetReport::default();
    progress.add_total(plan.objects.len() as u64, plan.total_bytes());
    let mut needed = Vec::new();
    for task in plan.tasks() {
        report.checked += 1;
        let ok = if force_verify {
            validator.force_check(&task)?
        } else {
            validator.check(&task)?
        };
        if ok {
            report.skipped += 1;
            progress.file_skipped(task.size.unwrap_or(0));
        } else {
            needed.push(task);
        }
    }
    if !needed.is_empty() {
        let dests: Vec<std::path::PathBuf> = needed.iter().map(|t| t.dest.clone()).collect();
        let dl = downloader.download_all(needed).await?;
        for dest in &dests {
            validator.mark_downloaded(dest);
        }
        report.downloaded = dl.files;
        report.bytes = dl.bytes;
    }
    validator.persist()?;
    Ok(report)
}

/// Materialise the virtual (legacy) asset tree using hard links.
pub fn materialize_virtual(plan: &AssetPlan, paths: &GamePaths) -> Result<usize> {
    if !plan.needs_virtual && !plan.map_to_resources {
        return Ok(0);
    }
    let objects = paths.asset_objects_dir();
    let mut count = 0;
    if plan.needs_virtual {
        let root = paths.virtual_assets_dir(&plan.index_id);
        for (name, hash) in &plan.virtual_map {
            let Ok((prefix, _)) = Ok::<(&str, &str), ()>(hash.split_at(2)) else {
                continue;
            };
            let src = objects.join(prefix).join(hash);
            if !src.exists() {
                continue;
            }
            let dst = crate::util::fs::safe_join(&root, name)?;
            ensure_parent(&dst)?;
            if dst.exists() {
                continue;
            }
            link_or_copy(&src, &dst)?;
            count += 1;
        }
    }
    Ok(count)
}

/// Materialise the pre-1.7 `resources/` tree.
pub fn materialize_resources(plan: &AssetPlan, paths: &GamePaths) -> Result<usize> {
    if !plan.map_to_resources {
        return Ok(0);
    }
    let objects = paths.asset_objects_dir();
    let root = paths.root.join("resources");
    let mut count = 0;
    for (name, hash) in &plan.virtual_map {
        if !name.starts_with("minecraft/") {
            continue;
        }
        let rel = name.trim_start_matches("minecraft/");
        let (prefix, _) = hash.split_at(2);
        let src = objects.join(prefix).join(hash);
        if !src.exists() {
            continue;
        }
        let dst = crate::util::fs::safe_join(&root, rel)?;
        ensure_parent(&dst)?;
        if dst.exists() {
            continue;
        }
        link_or_copy(&src, &dst)?;
        count += 1;
    }
    Ok(count)
}

/// Report progress for an asset batch (kept for API symmetry with the installer).
pub fn report_stage(progress: &Progress) {
    progress.emit(Stage::Assets, "assets");
}

/// Check whether an object file exists (cheap, used by callers that skip planning).
pub fn object_present(paths: &GamePaths, hash: &str) -> bool {
    if hash.len() < 2 {
        return false;
    }
    let (prefix, _) = hash.split_at(2);
    let p = paths.asset_objects_dir().join(prefix).join(hash);
    Path::new(&p).is_file()
}

/// Ensure the object directory skeleton exists for a batch of hashes.
pub fn ensure_object_dirs(paths: &GamePaths, plan: &AssetPlan) -> Result<()> {
    let mut prefixes = std::collections::HashSet::new();
    for o in &plan.objects {
        if o.hash.len() >= 2 {
            prefixes.insert(o.hash[..2].to_string());
        }
    }
    for p in prefixes {
        ensure_dir(paths.asset_objects_dir().join(p))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn index() -> AssetIndex {
        serde_json::from_str(
            r#"{"objects":{
                "minecraft/sounds/a.ogg":{"hash":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","size":10},
                "minecraft/sounds/b.ogg":{"hash":"bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb","size":20},
                "minecraft/sounds/dup.ogg":{"hash":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","size":10},
                "icons/icon_16x16.png":{"hash":"cccccccccccccccccccccccccccccccccccccccc","size":5}
            }}"#,
        )
        .unwrap()
    }

    #[test]
    fn plan_dedupes_objects_and_keeps_virtual_map() {
        let paths = GamePaths::new("/mc");
        let plan = AssetPlan::from_index(&index(), &paths, "1.21").unwrap();
        assert_eq!(plan.objects.len(), 3);
        assert_eq!(plan.virtual_map.len(), 4);
        assert_eq!(plan.total_bytes(), 35);
        assert!(
            plan.objects
                .iter()
                .all(|o| o.dest.starts_with("/mc/assets/objects/aa/")
                    || o.dest.starts_with("/mc/assets/objects/bb/")
                    || o.dest.starts_with("/mc/assets/objects/cc/"))
        );
        assert!(!plan.needs_virtual);
    }

    #[test]
    fn legacy_index_needs_virtual() {
        let paths = GamePaths::new("/mc");
        let plan = AssetPlan::from_index(&index(), &paths, "legacy").unwrap();
        assert!(plan.needs_virtual);
    }

    #[test]
    fn rejects_malformed_hash_before_splitting_or_path_construction() {
        let paths = GamePaths::new("/mc");
        let malformed_hex = "g".repeat(40);
        for hash in ["", "a", "../outside", malformed_hex.as_str()] {
            let json = format!(r#"{{"objects":{{"bad":{{"hash":"{hash}","size":1}}}}}}"#);
            let index: AssetIndex = serde_json::from_str(&json).unwrap();
            assert!(AssetPlan::from_index(&index, &paths, "1.21").is_err());
        }
    }

    #[test]
    fn rejects_unsafe_asset_index_id() {
        let paths = GamePaths::new("/mc");
        assert!(AssetPlan::from_index(&index(), &paths, "../outside").is_err());
    }
}
