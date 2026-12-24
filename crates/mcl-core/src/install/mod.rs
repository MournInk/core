//! Installation: fetch metadata, download artifacts, extract natives, verify.
//!
//! The installer is split into small, composable steps so that a front-end can
//! run only what it needs (e.g. `ensure_version_json` for a version list refresh):
//!
//! 1. [`MetadataService`] — manifest and version JSON, cached with conditional
//!    GETs.
//! 2. [`Validator`] — the `(size, mtime) → sha1` persistent cache that makes warm
//!    re-verification a single `stat` per file.
//! 3. [`Installer`] — plan → filter existing → download → verify → extract.

pub mod assets;
pub mod metadata;
pub mod natives;
pub mod plan;
pub mod validate;

pub use assets::AssetPlan;
pub use metadata::{MetadataService, VersionDetails};
pub use plan::{InstallPlan, PlanItem};
pub use validate::{ValidationCache, Validator};

use crate::error::Result;
use crate::net::download::{DownloadReport, DownloadTask, Downloader};
use crate::paths::GamePaths;
use crate::progress::{Progress, Stage};
use crate::version::AssetIndex;
use crate::version::ResolvedVersion;
use crate::version::rules::{Features, Platform};

/// Options controlling an install.
#[derive(Debug, Clone)]
pub struct InstallOptions {
    /// Download the client jar.
    pub client: bool,
    /// Download assets.
    pub assets: bool,
    /// Extract natives.
    pub natives: bool,
    /// Re-verify every file even when the validation cache says it is fresh.
    pub force_verify: bool,
    /// Skip files whose size/mtime match the validation cache.
    pub use_validation_cache: bool,
}

impl Default for InstallOptions {
    fn default() -> Self {
        Self {
            client: true,
            assets: true,
            natives: true,
            force_verify: false,
            use_validation_cache: true,
        }
    }
}

/// Report of one install run.
#[derive(Debug, Clone, Default)]
pub struct InstallReport {
    /// Files that were already valid.
    pub already_valid: u64,
    /// Files downloaded.
    pub downloaded: u64,
    /// Bytes downloaded.
    pub bytes: u64,
    /// Assets checked.
    pub assets_checked: u64,
    /// Native jars extracted.
    pub natives_extracted: u64,
    /// Total wall-clock time.
    pub elapsed: std::time::Duration,
    /// Throughput of the download phase.
    pub throughput_bps: f64,
}

impl InstallReport {
    fn merge_download(&mut self, r: DownloadReport) {
        self.downloaded += r.files;
        self.bytes += r.bytes;
        self.throughput_bps = r.throughput_bps;
    }
}

/// The install engine.
pub struct Installer {
    paths: GamePaths,
    downloader: Downloader,
    progress: Progress,
    validator: Validator,
    platform: Platform,
    features: Features,
    asset_base_url: String,
}

impl Installer {
    /// Create an installer.
    pub fn new(
        paths: GamePaths,
        downloader: Downloader,
        progress: Progress,
        validator: Validator,
        platform: Platform,
    ) -> Self {
        Self {
            paths,
            downloader,
            progress,
            validator,
            platform,
            features: Features::default(),
            asset_base_url: "https://resources.download.minecraft.net".to_string(),
        }
    }

    /// Override the asset objects base URL (mirror / tests).
    pub fn with_asset_base_url(mut self, base: impl Into<String>) -> Self {
        self.asset_base_url = base.into();
        self
    }

    /// Set feature flags (demo mode etc.).
    pub fn with_features(mut self, features: Features) -> Self {
        self.features = features;
        self
    }

    /// Game paths in use.
    pub fn paths(&self) -> &GamePaths {
        &self.paths
    }

    /// Validator in use.
    pub fn validator(&self) -> &Validator {
        &self.validator
    }

    /// Install everything required to launch `version`.
    pub async fn install(
        &self,
        version: &ResolvedVersion,
        asset_index: Option<&AssetIndex>,
        options: &InstallOptions,
    ) -> Result<InstallReport> {
        crate::util::fs::validate_path_component(&version.id, "version id")?;
        crate::util::fs::validate_path_component(version.jar_id(), "version jar id")?;
        let started = std::time::Instant::now();
        self.paths.ensure_skeleton()?;
        let mut report = InstallReport::default();

        // 1. Client jar.
        let mut tasks: Vec<DownloadTask> = Vec::new();
        if options.client {
            if let Some(client) = version.client_download() {
                let dest = self.paths.version_jar(version.jar_id());
                tasks.push(DownloadTask {
                    url: client.url.clone(),
                    dest,
                    size: client.size,
                    sha1: client.sha1.clone(),
                    executable: false,
                });
            }
        }

        // 2. Libraries (classpath jars).
        for lib in version.resolve_libraries(&self.platform, &self.features)? {
            if lib.native.is_some() {
                continue;
            }
            let dest = self.paths.libraries_dir().join(&lib.rel_path);
            tasks.push(DownloadTask {
                url: lib.url,
                dest,
                size: lib.size,
                sha1: lib.sha1,
                executable: false,
            });
        }

        // 3. Native jars (downloaded now, extracted in step 5).
        let natives = version.natives(&self.paths, &self.platform, &self.features)?;
        if options.natives {
            for lib in version.resolve_libraries(&self.platform, &self.features)? {
                if lib.native.is_none() {
                    continue;
                }
                let dest = self.paths.libraries_dir().join(&lib.rel_path);
                tasks.push(DownloadTask {
                    url: lib.url,
                    dest,
                    size: lib.size,
                    sha1: lib.sha1,
                    executable: false,
                });
            }
        }

        // 4. Filter existing files with the validation cache (no I/O per file
        //    beyond a single stat), then download the rest concurrently.
        self.progress
            .emit_forced(Stage::Verify, "checking existing files");
        let mut needed = Vec::with_capacity(tasks.len());
        for task in tasks {
            let valid = if options.force_verify {
                self.validator.force_check(&task)?
            } else if options.use_validation_cache {
                self.validator.check(&task)?
            } else {
                false
            };
            if valid {
                report.already_valid += 1;
                self.progress.file_skipped(task.size.unwrap_or(0));
            } else {
                needed.push(task);
            }
        }
        self.progress.finish(
            Stage::Verify,
            &format!("{} files already valid", report.already_valid),
        );

        if !needed.is_empty() {
            self.progress
                .emit_forced(Stage::Libraries, "downloading libraries");
            let downloaded_dests: Vec<std::path::PathBuf> =
                needed.iter().map(|t| t.dest.clone()).collect();
            let dl = self.downloader.download_all(needed).await?;
            // Record fresh stamps so the next run can skip them with one stat.
            for dest in &downloaded_dests {
                self.validator.mark_downloaded(dest);
            }
            self.validator.persist()?;
            report.merge_download(dl);
        }

        // 5. Extract natives.
        if options.natives && !natives.is_empty() {
            self.progress
                .emit_forced(Stage::Natives, "extracting natives");
            let dir = self.paths.version_natives_dir(&version.id);
            report.natives_extracted = natives::extract_all(&natives, &dir)?;
            self.progress.finish(Stage::Natives, "natives extracted");
        }

        // 6. Assets.
        if options.assets {
            if let Some(index) = asset_index {
                let index_id = version.asset_index_id();
                self.progress.emit_forced(Stage::Assets, "checking assets");
                let plan = AssetPlan::from_index_with_base(
                    index,
                    &self.paths,
                    &index_id,
                    &self.asset_base_url,
                )?;
                let report_assets = assets::install_assets(
                    &self.downloader,
                    &self.validator,
                    &plan,
                    &self.progress,
                    options.force_verify,
                )
                .await?;
                report.assets_checked = report_assets.checked;
                report.bytes += report_assets.bytes;
                report.downloaded += report_assets.downloaded;
                report.already_valid += report_assets.skipped;
            }
        }

        report.elapsed = started.elapsed();
        if report.elapsed.as_secs_f64() > 0.0 {
            report.throughput_bps = report.bytes as f64 / report.elapsed.as_secs_f64();
        }
        self.progress.finish(Stage::Assets, "installation complete");
        Ok(report)
    }
}
