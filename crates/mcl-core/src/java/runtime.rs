//! Provisioning Mojang's Java runtimes.
//!
//! Modern Minecraft versions declare a `javaVersion.component` (e.g.
//! `java-runtime-epsilon`). When no suitable local JDK exists, the launcher can
//! download the exact runtime Mojang ships, which guarantees the game gets a
//! compatible JVM without asking the user to install anything.
//!
//! The runtime manifest (`.../java-runtime/all.json`) maps
//! `component -> platform -> {manifest: {path -> file}}`; each `file` entry has a
//! raw download descriptor. Files are small (the JRE is ~40–60 MiB compressed
//! into ~2 000 entries), so provisioning uses the same download engine, then
//! unlinks/creates symlinks as the manifest dictates.
//!
//! Runtimes are installed under `<game>/mcl/java/<component>` and are detected by
//! the general Java discovery code, so a provisioned runtime is reused forever.

use crate::error::{Error, Result};
use crate::java::{self, JavaInstall, RuntimeComponent, RuntimeFile};
use crate::net::download::{DownloadTask, Downloader};
use crate::paths::GamePaths;
use crate::progress::{Progress, Stage};
use crate::util::fs::{ensure_dir, ensure_parent, safe_join};
use std::collections::BTreeMap;
use std::path::PathBuf;

/// Official Java runtime manifest URL (the `all.json` index).
pub const RUNTIME_MANIFEST_URL: &str = "https://launchermeta.mojang.com/v1/products/java-runtime/2ec0cc96c44e5a76b9c8b7c39df7210883d12871/all.json";

/// The `all.json` document: component -> platform -> component descriptor.
pub type RuntimeIndex = BTreeMap<String, BTreeMap<String, RuntimeComponent>>;

/// Where provisioned runtimes live inside a game directory.
pub fn runtime_dir(paths: &GamePaths) -> PathBuf {
    paths.root.join("mcl").join("java")
}

/// Directory of one provisioned component.
pub fn component_dir(paths: &GamePaths, component: &str) -> PathBuf {
    runtime_dir(paths).join(component)
}

/// Fetch and parse the runtime index (cached on disk by the caller's MetaCache in
/// the [`Provisioner`]).
pub fn parse_index(bytes: &[u8]) -> Result<RuntimeIndex> {
    serde_json::from_slice(bytes).map_err(Error::Json)
}

/// A parsed plan for installing one runtime component.
#[derive(Debug, Clone)]
pub struct RuntimePlan {
    /// Component name (`java-runtime-gamma`).
    pub component: String,
    /// Destination root.
    pub root: PathBuf,
    /// Files to download.
    pub downloads: Vec<DownloadTask>,
    /// Directories to create.
    pub dirs: Vec<String>,
    /// Symlinks to create (`path -> target`).
    pub links: Vec<(String, String)>,
    /// Total bytes that will be downloaded.
    pub total_bytes: u64,
}

impl RuntimePlan {
    /// Build a plan from the index for `component` on the current platform.
    pub fn build(index: &RuntimeIndex, component: &str, paths: &GamePaths) -> Result<RuntimePlan> {
        let platforms = index.get(component).ok_or_else(|| {
            Error::JavaNotFound(format!("component '{component}' not in the runtime index"))
        })?;
        let key = java::runtime_platform_key();
        let platform = platforms.get(key).ok_or_else(|| {
            Error::JavaNotFound(format!(
                "component '{component}' is not available for platform '{key}'"
            ))
        })?;
        let root = component_dir(paths, component);
        let mut plan = RuntimePlan {
            component: component.to_string(),
            root: root.clone(),
            downloads: Vec::new(),
            dirs: Vec::new(),
            links: Vec::new(),
            total_bytes: 0,
        };
        for (rel, file) in &platform.manifest {
            match file.file_type.as_str() {
                "directory" => plan.dirs.push(rel.clone()),
                "link" => {
                    if let Some(target) = &file.target {
                        plan.links.push((rel.clone(), target.clone()));
                    }
                }
                _ => {
                    let Some(raw) = file.downloads.as_ref().and_then(|d| d.raw.as_ref()) else {
                        continue;
                    };
                    plan.total_bytes += raw.size;
                    plan.downloads.push(DownloadTask {
                        url: raw.url.clone(),
                        dest: safe_join(&root, rel)?,
                        size: Some(raw.size),
                        sha1: Some(raw.sha1.clone()),
                        executable: file.executable,
                    });
                }
            }
        }
        Ok(plan)
    }
}

/// Downloads and installs Java runtimes.
pub struct Provisioner {
    paths: GamePaths,
    downloader: Downloader,
    progress: Progress,
    index: tokio::sync::Mutex<Option<RuntimeIndex>>,
}

impl Provisioner {
    /// Create a provisioner.
    pub fn new(paths: GamePaths, downloader: Downloader, progress: Progress) -> Self {
        Self {
            paths,
            downloader,
            progress,
            index: tokio::sync::Mutex::new(None),
        }
    }

    /// Load (or reuse) the runtime index.
    pub async fn index(&self, http: &crate::net::http::HttpClient) -> Result<RuntimeIndex> {
        let mut guard = self.index.lock().await;
        if let Some(index) = guard.as_ref() {
            return Ok(index.clone());
        }
        let bytes = http.get_bytes(RUNTIME_MANIFEST_URL).await?;
        // Persist for offline reuse.
        let _ = crate::util::fs::atomic_write(self.paths.java_runtime_cache(), &bytes);
        let index = parse_index(&bytes)?;
        *guard = Some(index.clone());
        Ok(index)
    }

    /// Check whether `component` is already installed and usable.
    pub fn installed(&self, component: &str) -> Option<JavaInstall> {
        java::probe_runtime(&component_dir(&self.paths, component))
    }

    /// Install `component` if necessary and return the resulting Java install.
    pub async fn ensure(
        &self,
        http: &crate::net::http::HttpClient,
        component: &str,
    ) -> Result<JavaInstall> {
        if let Some(existing) = self.installed(component) {
            return Ok(existing);
        }
        self.progress
            .emit_forced(Stage::JavaRuntime, "installing Java runtime");
        let index = self.index(http).await?;
        let plan = RuntimePlan::build(&index, component, &self.paths)?;

        // Directories and symlinks first: the manifest expects them to exist.
        ensure_dir(&plan.root)?;
        for d in &plan.dirs {
            ensure_dir(safe_join(&plan.root, d)?)?;
        }
        for (rel, target) in &plan.links {
            let link_path = safe_join(&plan.root, rel)?;
            ensure_parent(&link_path)?;
            let _ = std::fs::remove_file(&link_path);
            #[cfg(unix)]
            {
                std::os::unix::fs::symlink(target, &link_path)
                    .map_err(|e| Error::io(&link_path, e))?;
            }
            #[cfg(not(unix))]
            {
                // Windows: the manifest uses links for `bin/java.exe`-style
                // aliases; copy the target instead.
                let resolved = safe_join(&plan.root, target)?;
                if resolved.is_file() {
                    let _ = crate::util::fs::copy_file(&resolved, &link_path);
                }
            }
        }

        // Download everything not already present and valid.
        let mut needed = Vec::with_capacity(plan.downloads.len());
        for task in plan.downloads {
            let fresh = match crate::util::fs::FileStamp::read(&task.dest) {
                Ok(Some(stamp)) => task.size.map(|s| s == stamp.size).unwrap_or(true),
                _ => false,
            };
            if fresh {
                self.progress.file_skipped(task.size.unwrap_or(0));
            } else {
                needed.push(task);
            }
        }
        if !needed.is_empty() {
            self.downloader.download_all(needed).await?;
        }
        self.progress
            .finish(Stage::JavaRuntime, "Java runtime ready");
        self.installed(component)
            .ok_or_else(|| Error::JavaNotFound(format!("runtime '{component}' failed to install")))
    }
}

/// One entry of the runtime index for the current platform, for UI listing.
#[derive(Debug, Clone)]
pub struct AvailableRuntime {
    /// Component name.
    pub component: String,
    /// Whether it can run on this machine.
    pub available: bool,
    /// Already installed under this game directory.
    pub installed: bool,
}

/// List runtimes available for the current platform.
pub fn available_runtimes(index: &RuntimeIndex, paths: &GamePaths) -> Vec<AvailableRuntime> {
    let key = java::runtime_platform_key();
    index
        .iter()
        .map(|(component, platforms)| AvailableRuntime {
            component: component.clone(),
            available: platforms.contains_key(key),
            installed: java::runtime_is_intact(&component_dir(paths, component)),
        })
        .collect()
}

/// Read a cached runtime index from disk (offline fallback).
pub fn read_cached_index(paths: &GamePaths) -> Option<RuntimeIndex> {
    let bytes = std::fs::read(paths.java_runtime_cache()).ok()?;
    parse_index(&bytes).ok()
}

/// True when the manifest entry is a file that must be downloaded.
pub fn is_downloadable(file: &RuntimeFile) -> bool {
    file.file_type != "directory" && file.file_type != "link" && file.downloads.is_some()
}

/// Convenience: the path of a component's `java` executable.
pub fn java_executable(paths: &GamePaths, component: &str) -> PathBuf {
    component_dir(paths, component).join(java::runtime_java_relpath())
}

/// Remove a provisioned runtime.
pub fn remove(paths: &GamePaths, component: &str) -> Result<()> {
    let dir = component_dir(paths, component);
    match std::fs::remove_dir_all(&dir) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(Error::io(&dir, e)),
    }
}

/// Parse helper for tests: build a tiny index document.
pub fn index_from_json(json: &str) -> Result<RuntimeIndex> {
    parse_index(json.as_bytes())
}

/// Ensure the runtime root exists.
pub fn ensure_runtime_root(paths: &GamePaths) -> Result<()> {
    ensure_dir(runtime_dir(paths))
}

/// Describe a plan without downloading (used by dry-run UIs).
pub fn describe(plan: &RuntimePlan) -> String {
    format!(
        "{}: {} files, {} dirs, {} links, {:.1} MiB",
        plan.component,
        plan.downloads.len(),
        plan.dirs.len(),
        plan.links.len(),
        plan.total_bytes as f64 / (1024.0 * 1024.0)
    )
}

/// Helper for callers that only have a component name and want the install path.
pub fn install_path(paths: &GamePaths, component: &str) -> PathBuf {
    component_dir(paths, component)
}

#[cfg(test)]
mod tests {
    use super::*;

    const INDEX: &str = r#"{
      "java-runtime-test": {
        "mac-os-arm64": {
          "manifest": {
            "bin": {"type": "directory"},
            "bin/java": {"type": "file", "executable": true,
              "downloads": {"raw": {"sha1": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa", "size": 1234,
                "url": "https://example.invalid/java"}}},
            "legal": {"type": "file",
              "downloads": {"raw": {"sha1": "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb", "size": 10,
                "url": "https://example.invalid/legal"}}},
            "lib/server/libjsig.dylib": {"type": "link", "target": "libjsig.dylib"}
          }
        },
        "windows-x64": {"manifest": {}}
      }
    }"#;

    #[test]
    fn plan_extracts_files_dirs_links() {
        let index = index_from_json(INDEX).unwrap();
        let paths = GamePaths::new("/mc");
        let plan = RuntimePlan::build(&index, "java-runtime-test", &paths).unwrap();
        if java::runtime_platform_key() == "mac-os-arm64" {
            assert_eq!(plan.downloads.len(), 2);
            assert_eq!(plan.dirs, vec!["bin"]);
            assert_eq!(plan.links.len(), 1);
            assert_eq!(plan.total_bytes, 1244);
            // `bin/java` is executable; `legal` is not. Order follows manifest order.
            assert_eq!(plan.downloads.iter().filter(|d| d.executable).count(), 1);
            assert!(
                plan.downloads
                    .iter()
                    .all(|d| d.dest.starts_with("/mc/mcl/java/java-runtime-test"))
            );
        } else {
            // On other platforms the component has an empty manifest.
            assert_eq!(plan.downloads.len(), 0);
        }
    }

    #[test]
    fn platform_filtering() {
        let index = index_from_json(INDEX).unwrap();
        let all = available_runtimes(&index, &GamePaths::new("/mc"));
        assert_eq!(all.len(), 1);
        let key = java::runtime_platform_key();
        assert_eq!(
            all[0].available,
            index["java-runtime-test"].contains_key(key)
        );
    }

    #[test]
    fn missing_component_errors() {
        let index = index_from_json("{}").unwrap();
        let err = RuntimePlan::build(&index, "nope", &GamePaths::new("/mc")).unwrap_err();
        assert!(matches!(err, Error::JavaNotFound(_)));
    }

    #[test]
    fn downloadability() {
        let dir: RuntimeFile = serde_json::from_str(r#"{"type":"directory"}"#).unwrap();
        assert!(!is_downloadable(&dir));
        let f: RuntimeFile = serde_json::from_str(
            r#"{"type":"file","downloads":{"raw":{"sha1":"aa","size":1,"url":"u"}}}"#,
        )
        .unwrap();
        assert!(is_downloadable(&f));
    }

    #[test]
    fn describe_plan() {
        let index = index_from_json(INDEX).unwrap();
        let plan = RuntimePlan::build(&index, "java-runtime-test", &GamePaths::new("/mc")).unwrap();
        let text = describe(&plan);
        assert!(text.contains("java-runtime-test"));
    }
}
