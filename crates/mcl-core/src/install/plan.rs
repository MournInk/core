//! An explicit, deterministic install plan.
//!
//! Building the full list of files *before* downloading has three benefits:
//! the UI can show an accurate total, downloads can be ordered by priority
//! (client jar and libraries first, assets in parallel), and the same plan can be
//! dry-run to estimate size without touching the network.

use crate::net::download::DownloadTask;
use crate::paths::GamePaths;
use crate::resolve::ResolvedLibrary;
use crate::version::ResolvedVersion;
use crate::version::rules::{Features, Platform};

/// A planned file with its role.
#[derive(Debug, Clone)]
pub struct PlanItem {
    /// What this file is for.
    pub kind: ItemKind,
    /// The download task.
    pub task: DownloadTask,
}

/// Role of a planned file (used for ordering and progress accounting).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum ItemKind {
    /// The version's client jar.
    Client = 0,
    /// A classpath library.
    Library = 1,
    /// A native library jar (must be extracted).
    Native = 2,
    /// An asset object.
    Asset = 3,
    /// The Log4j configuration.
    Logging = 4,
    /// A Java runtime file.
    JavaRuntime = 5,
}

/// A complete install plan.
#[derive(Debug, Clone, Default)]
pub struct InstallPlan {
    /// Planned files, ordered by [`ItemKind`].
    pub items: Vec<PlanItem>,
}

impl InstallPlan {
    /// Total bytes that will be downloaded (sum of known sizes).
    pub fn total_bytes(&self) -> u64 {
        self.items.iter().filter_map(|i| i.task.size).sum()
    }

    /// Number of planned files.
    pub fn len(&self) -> usize {
        self.items.len()
    }

    /// True when nothing is planned.
    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    /// Build the plan for a resolved version.
    pub fn build(
        version: &ResolvedVersion,
        paths: &GamePaths,
        platform: &Platform,
        features: &Features,
    ) -> crate::error::Result<Self> {
        let libraries = version.resolve_libraries(platform, features)?;
        Self::from_libraries(version, paths, libraries)
    }

    pub(crate) fn from_libraries(
        version: &ResolvedVersion,
        paths: &GamePaths,
        libraries: Vec<ResolvedLibrary>,
    ) -> crate::error::Result<Self> {
        crate::domain::validate_path_component(&version.id, "version id")?;
        crate::util::fs::validate_path_component(version.jar_id(), "version jar id")?;
        let mut items = Vec::with_capacity(libraries.len() + 1);

        // 1. Client jar.
        if let Some(client) = version.client_download() {
            items.push(PlanItem {
                kind: ItemKind::Client,
                task: DownloadTask {
                    url: client.url.clone(),
                    dest: paths.version_jar(version.jar_id()),
                    size: client.size,
                    sha1: client.sha1.clone(),
                    executable: false,
                },
            });
        }

        // 2. Libraries and natives.
        let root = paths.libraries_dir();
        for lib in libraries {
            let dest = root.join(&lib.rel_path);
            let kind = if lib.native.is_some() {
                ItemKind::Native
            } else {
                ItemKind::Library
            };
            items.push(PlanItem {
                kind,
                task: DownloadTask {
                    url: lib.url,
                    dest,
                    size: lib.size,
                    sha1: lib.sha1,
                    executable: false,
                },
            });
        }

        items.sort_by_key(|i| i.kind);
        Ok(Self { items })
    }

    /// Split into (classpath/native items, asset items) for phased execution.
    pub fn split_assets(self) -> (Vec<PlanItem>, Vec<PlanItem>) {
        self.items
            .into_iter()
            .partition(|i| i.kind != ItemKind::Asset)
    }
}
