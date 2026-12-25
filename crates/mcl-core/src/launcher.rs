//! The high-level launcher facade.
//!
//! [`Launcher`] is the entry point most applications need: it owns the game
//! directory layout, the HTTP client, the download engine and the metadata
//! service, and exposes the three operations a launcher front-end performs:
//!
//! 1. list available versions,
//! 2. install a version (download + verify + extract),
//! 3. launch it.
//!
//! Everything is `async`; the launcher is `Send + Sync` so it can live in a
//! `tauri::State` or an `axum` extension.

use crate::domain::GameSession;
use crate::error::{Error, Result};
pub use crate::install::InstallOptions as InstallOptionsReexport;
use crate::install::metadata::{MetadataService, VersionDetails};
use crate::install::validate::{ValidationCache, Validator};
use crate::install::{InstallOptions, InstallReport, Installer};
use crate::java::{self, JavaInstall};
use crate::launch::command::{self, CommandSpec, GcChoice, JavaOptions};
use crate::launch::process::{self, ChildHandle};
use crate::net::download::{DownloadConfig, Downloader};
use crate::net::http::{HttpClient, HttpConfig};
use crate::net::mirror::Mirrors;
use crate::paths::GamePaths;
use crate::progress::{Progress, ProgressSink};
use crate::resolve::ResolvedLibrary;
use crate::version::rules::{Features, Platform};
use crate::version::{ResolvedVersion, VersionManifest};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// Static configuration for a [`Launcher`].
#[derive(Clone)]
pub struct LauncherConfig {
    /// Game directory (`.minecraft`).
    pub game_dir: PathBuf,
    /// Shared libraries/assets root; defaults to `game_dir`.
    pub shared_dir: Option<PathBuf>,
    /// HTTP tuning.
    pub http: HttpConfig,
    /// Download tuning.
    pub download: DownloadConfig,
    /// Progress sink.
    pub progress: Arc<dyn ProgressSink>,
    /// Minimum interval between progress events.
    pub progress_interval: Duration,
    /// Version manifest URL override (custom mirror or tests).
    pub manifest_url: Option<String>,
    /// Asset objects base URL override.
    pub asset_base_url: Option<String>,
}

impl std::fmt::Debug for LauncherConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LauncherConfig")
            .field("game_dir", &self.game_dir)
            .field("shared_dir", &self.shared_dir)
            .field("http", &self.http)
            .field("download", &self.download)
            .field("progress_interval", &self.progress_interval)
            .field("manifest_url", &self.manifest_url)
            .field("asset_base_url", &self.asset_base_url)
            .finish_non_exhaustive()
    }
}

impl LauncherConfig {
    /// Configuration using the given game directory and defaults elsewhere.
    pub fn new(game_dir: impl Into<PathBuf>) -> Self {
        Self {
            game_dir: game_dir.into(),
            shared_dir: None,
            http: HttpConfig::default(),
            download: DownloadConfig::default(),
            progress: Arc::new(crate::progress::NoopSink),
            progress_interval: Duration::from_millis(80),
            manifest_url: None,
            asset_base_url: None,
        }
    }

    /// Use mirrors first (BMCLAPI).
    pub fn with_bmclapi_first(mut self) -> Self {
        self.http.mirrors = Mirrors::bmclapi_first();
        self
    }

    /// Set a progress sink.
    pub fn with_progress(mut self, sink: Arc<dyn ProgressSink>) -> Self {
        self.progress = sink;
        self
    }
}

/// Options for [`Launcher::launch`].
#[derive(Debug, Clone)]
pub struct LaunchOptions {
    /// Version to launch (a loader version id works too).
    pub version_id: String,
    /// Authentication session.
    pub session: GameSession,
    /// Java executable override (discovered automatically when `None`).
    pub java: Option<PathBuf>,
    /// Heap / GC / extra JVM arguments.
    pub java_options: JavaOptions,
    /// Extra game arguments appended after the version's own.
    pub extra_game_args: Vec<String>,
    /// Demo mode.
    pub demo: bool,
    /// Custom resolution.
    pub resolution: Option<(u32, u32)>,
    /// Quick-play target.
    pub quick_play: Option<QuickPlay>,
    /// Install missing files before launching.
    pub auto_install: bool,
    /// Force re-verification of all files.
    pub force_verify: bool,
}

impl LaunchOptions {
    /// Options for `version` with `session`.
    pub fn new(version_id: impl Into<String>, session: GameSession) -> Self {
        Self {
            version_id: version_id.into(),
            session,
            java: None,
            java_options: JavaOptions::default(),
            extra_game_args: Vec::new(),
            demo: false,
            resolution: None,
            quick_play: None,
            auto_install: true,
            force_verify: false,
        }
    }

    /// Feature flags implied by the options.
    pub fn features(&self) -> Features {
        Features {
            is_demo_user: self.demo,
            has_custom_resolution: self.resolution.is_some(),
            has_quick_plays_support: self.quick_play.is_some(),
            is_quick_play_singleplayer: matches!(self.quick_play, Some(QuickPlay::Singleplayer(_))),
            is_quick_play_multiplayer: matches!(self.quick_play, Some(QuickPlay::Multiplayer(_))),
            is_quick_play_realms: matches!(self.quick_play, Some(QuickPlay::Realms(_))),
        }
    }
}

/// Quick-play target passed via `--quickPlay*` arguments.
#[derive(Debug, Clone)]
pub enum QuickPlay {
    /// Single-player world directory name.
    Singleplayer(String),
    /// Multiplayer `host:port` address.
    Multiplayer(String),
    /// Realms world id.
    Realms(String),
}

/// A fully wired launcher.
pub struct Launcher {
    paths: GamePaths,
    http: HttpClient,
    progress: Progress,
    metadata: MetadataService,
    downloader: Downloader,
    validation_cache: Arc<ValidationCache>,
    platform: Platform,
    asset_base_url: String,
    java_cache: Mutex<Option<Vec<JavaInstall>>>,
}

impl Launcher {
    /// Build a launcher from configuration.
    pub fn new(config: LauncherConfig) -> Result<Self> {
        let paths = match &config.shared_dir {
            Some(shared) => GamePaths::with_shared(config.game_dir.clone(), shared.clone()),
            None => GamePaths::new(config.game_dir.clone()),
        };
        paths.ensure_skeleton()?;
        crate::util::fs::ensure_dir(paths.asset_objects_dir())?;
        let http = HttpClient::new(config.http.clone())?;
        let progress = Progress::new(config.progress.clone(), config.progress_interval);
        let mut metadata = MetadataService::new(http.clone(), paths.clone(), progress.clone());
        if let Some(url) = &config.manifest_url {
            metadata = metadata.with_manifest_url(url.clone());
        }
        let downloader = Downloader::new(http.clone(), config.download.clone(), progress.clone());
        let validation_cache = Arc::new(ValidationCache::open(paths.validation_cache()));
        let platform = Platform::current();
        Ok(Self {
            paths,
            http,
            progress,
            metadata,
            downloader,
            validation_cache,
            platform,
            asset_base_url: config
                .asset_base_url
                .clone()
                .unwrap_or_else(|| "https://resources.download.minecraft.net".to_string()),
            java_cache: Mutex::new(None),
        })
    }

    /// Game paths.
    pub fn paths(&self) -> &GamePaths {
        &self.paths
    }

    /// HTTP client.
    pub fn http(&self) -> &HttpClient {
        &self.http
    }

    /// Progress handle.
    pub fn progress(&self) -> &Progress {
        &self.progress
    }

    /// Platform descriptor used for rule evaluation.
    pub fn platform(&self) -> &Platform {
        &self.platform
    }

    /// Override the platform (tests, cross-target installs).
    pub fn set_platform(&mut self, platform: Platform) {
        self.platform = platform;
    }

    /// Fetch the version manifest (revalidated with conditional GETs).
    pub async fn manifest(&self) -> Result<VersionManifest> {
        self.metadata.manifest().await
    }

    /// Resolve a version (including its inheritance chain).
    pub async fn resolve(&self, version_id: &str) -> Result<VersionDetails> {
        self.metadata.resolve(version_id).await
    }

    /// List all versions from the manifest.
    pub async fn list_versions(&self) -> Result<Vec<crate::version::VersionSummary>> {
        Ok(self.manifest().await?.versions)
    }

    /// Install a version (download everything required to launch it).
    pub async fn install(
        &self,
        version_id: &str,
        options: &InstallOptions,
    ) -> Result<InstallReport> {
        let details = self.metadata.resolve(version_id).await?;
        let libraries = details
            .resolved
            .resolve_libraries(&self.platform, &Features::default())?;
        self.install_resolved(&details.resolved, libraries, options)
            .await
    }

    async fn install_resolved(
        &self,
        resolved: &ResolvedVersion,
        libraries: Vec<ResolvedLibrary>,
        options: &InstallOptions,
    ) -> Result<InstallReport> {
        let installer = Installer::new(
            self.paths.clone(),
            self.downloader.clone(),
            self.progress.clone(),
            Validator::new_shared(self.validation_cache.clone()),
            self.platform.clone(),
        );
        // Asset index (only when assets are requested and the version has one).
        let asset_index = if options.assets {
            match &resolved.asset_index {
                Some(reference) => Some(
                    self.metadata
                        .asset_index(reference, &resolved.asset_index_id())
                        .await?,
                ),
                None => None,
            }
        } else {
            None
        };
        let installer = installer.with_asset_base_url(self.asset_base_url.clone());
        installer
            .install_resolved(resolved, libraries, asset_index.as_ref(), options)
            .await
    }

    /// Pick a Java runtime for `details`.
    pub fn find_java(&self, details: &VersionDetails) -> Option<JavaInstall> {
        java::select_java(&java::discover_javas(), details.resolved.required_java()).cloned()
    }

    /// Build the launch command without spawning the game.
    pub async fn build_command(
        &self,
        options: &LaunchOptions,
    ) -> Result<(CommandSpec, VersionDetails, JavaInstall)> {
        let details = self.metadata.resolve(&options.version_id).await?;
        let features = options.features();
        let libraries = details
            .resolved
            .resolve_libraries(&self.platform, &features)?;
        let classpath = details.resolved.classpath_from(&self.paths, &libraries)?;
        if options.auto_install {
            let install_opts = InstallOptions {
                force_verify: options.force_verify,
                ..InstallOptions::default()
            };
            self.install_resolved(&details.resolved, libraries, &install_opts)
                .await?;
        }
        let java = match &options.java {
            Some(path) => {
                let home = path
                    .parent()
                    .and_then(|bin| bin.parent())
                    .map(|p| p.to_path_buf())
                    .unwrap_or_else(|| path.clone());
                java::probe_java_home(&home).ok_or_else(|| {
                    Error::JavaNotFound(format!("invalid Java executable: {}", path.display()))
                })?
            }
            None => {
                let javas = self.cached_java_discovery().await;
                match java::select_java(&javas, details.resolved.required_java()) {
                    Some(found) => found.clone(),
                    None => {
                        // No suitable local JDK: try to provision Mojang's runtime
                        // (only possible when the version declares a component).
                        match details
                            .resolved
                            .java_version
                            .as_ref()
                            .and_then(|j| j.component.as_deref())
                        {
                            Some(component) => self.install_java_runtime(component).await?,
                            None => {
                                return Err(Error::JavaNotFound(format!(
                                    "Minecraft {} requires Java {}+ and no suitable runtime was found",
                                    details.resolved.id,
                                    details.resolved.required_java()
                                )));
                            }
                        }
                    }
                }
            }
        };

        // Log4j config (best effort: a missing config only costs structured logs).
        let log_config_path: Option<PathBuf> = match &details.resolved.logging {
            Some(logging) => self
                .metadata
                .log4j_config(&details.resolved.id, &logging.file)
                .await
                .ok(),
            None => None,
        };

        // Optional placeholders referenced by feature-gated game arguments in
        // the version JSON. Supplying them here lets the metadata's own
        // `--width ${resolution_width}` / `--quickPlay*` entries expand instead
        // of us appending a second, duplicate copy of the flags.
        let mut extra_placeholders: Vec<(String, String)> = Vec::new();
        if let Some((w, h)) = options.resolution {
            extra_placeholders.push(("resolution_width".into(), w.to_string()));
            extra_placeholders.push(("resolution_height".into(), h.to_string()));
        }
        if let Some((key, value)) = match &options.quick_play {
            Some(QuickPlay::Singleplayer(v)) => Some(("quickPlaySingleplayer", v)),
            Some(QuickPlay::Multiplayer(v)) => Some(("quickPlayMultiplayer", v)),
            Some(QuickPlay::Realms(v)) => Some(("quickPlayRealms", v)),
            None => None,
        } {
            extra_placeholders.push((key.to_string(), value.clone()));
            extra_placeholders.push((
                "quickPlayPath".to_string(),
                self.paths
                    .root
                    .join("logs")
                    .join("quick-play.log")
                    .to_string_lossy()
                    .into_owned(),
            ));
        }

        let mut plan = command::build_plan_with_classpath(
            &details.resolved,
            &self.paths,
            &self.platform,
            &features,
            &options.session,
            &java.path,
            java.major,
            &options.java_options,
            match (&details.resolved.logging, &log_config_path) {
                (Some(logging), Some(path)) => Some((logging, path.as_path())),
                _ => None,
            },
            &extra_placeholders,
            classpath,
        )?;

        plan.game_args
            .extend(options.extra_game_args.iter().cloned());

        let spec = command::to_command_spec(plan);
        if spec.exceeds_safe_length() {
            tracing_warn_command_length(&spec);
        }
        Ok((spec, details, java))
    }

    /// Install and launch a version, returning the supervised child process.
    pub async fn launch(&self, options: &LaunchOptions) -> Result<(ChildHandle, CommandSpec)> {
        let (spec, _details, _java) = self.build_command(options).await?;
        // Best-effort install of the selected Java runtime is handled by callers;
        // if the discovered Java is too old the error above explains why.
        let handle = process::spawn(spec.clone(), 2048).await?;
        Ok((handle, spec))
    }

    /// Discover Java installations.
    pub fn discover_java(&self) -> Vec<JavaInstall> {
        java::discover_javas()
    }

    /// Recommend a heap size for this machine.
    pub fn recommended_heap_mb(&self, modded: bool) -> u32 {
        command::recommended_max_heap_mb(command::total_memory_mb(), modded)
    }

    /// Default GC choice for a Java major version.
    pub fn default_gc(&self, java_major: u32) -> GcChoice {
        if java_major >= 17 {
            GcChoice::G1
        } else {
            GcChoice::Default
        }
    }

    /// Install a mod loader (Fabric/Quilt/Forge/NeoForge).
    #[cfg(any(
        feature = "fabric",
        feature = "quilt",
        feature = "forge",
        feature = "neoforge"
    ))]
    pub async fn install_loader(
        &self,
        request: &crate::modloader::LoaderInstallRequest,
    ) -> Result<crate::modloader::LoaderInstallResult> {
        crate::modloader::install(&self.http, &self.paths, &self.progress, request).await
    }

    /// Persist the validation cache (call on shutdown).
    pub fn flush(&self) -> Result<()> {
        self.validation_cache.persist()
    }

    /// Forget the memoized Java discovery result.
    ///
    /// Callers can use this after installing or removing a JDK while the
    /// launcher is still alive.
    pub fn invalidate_java_cache(&self) {
        let mut cache = match self.java_cache.lock() {
            Ok(cache) => cache,
            Err(poisoned) => poisoned.into_inner(),
        };
        *cache = None;
    }

    /// Return memoized Java discovery, running the first walk on the blocking
    /// pool so a slow filesystem does not stall the async runtime.
    async fn cached_java_discovery(&self) -> Vec<JavaInstall> {
        if let Some(cached) = self.java_cache.lock().ok().and_then(|cache| cache.clone()) {
            return cached;
        }
        let discovered = tokio::task::spawn_blocking(java::discover_javas)
            .await
            .unwrap_or_default();
        let mut cache = match self.java_cache.lock() {
            Ok(cache) => cache,
            Err(poisoned) => poisoned.into_inner(),
        };
        if let Some(existing) = cache.as_ref() {
            return existing.clone();
        }
        if discovered.is_empty() {
            // Do NOT memoise a negative result. A JDK can appear later in this
            // process's lifetime (user installs one, or we provision Mojang's
            // runtime), and caching `[]` here would hide it until an explicit
            // `invalidate_java_cache()`.
            return discovered;
        }
        *cache = Some(discovered.clone());
        discovered
    }

    /// Provision a Mojang Java runtime component (`javaVersion.component`) and
    /// return the installed JDK.
    ///
    /// The runtime is installed under `<game>/mcl/java/<component>` and reused by
    /// all future launches; no user interaction is required.
    pub async fn install_java_runtime(&self, component: &str) -> Result<java::JavaInstall> {
        let provisioner = crate::java::runtime::Provisioner::new(
            self.paths.clone(),
            self.downloader.clone(),
            self.progress.clone(),
        );
        provisioner.ensure(&self.http, component).await
    }

    /// Resolve the Java runtime for a version, optionally provisioning Mojang's
    /// runtime when no local installation satisfies the version.
    pub async fn resolve_java(
        &self,
        details: &VersionDetails,
        allow_provisioning: bool,
    ) -> Result<java::JavaInstall> {
        let required = details.resolved.required_java();
        let javas = self.cached_java_discovery().await;
        if let Some(found) = java::select_java(&javas, required) {
            return Ok(found.clone());
        }
        if allow_provisioning {
            if let Some(component) = details
                .resolved
                .java_version
                .as_ref()
                .and_then(|j| j.component.as_deref())
            {
                return self.install_java_runtime(component).await;
            }
        }
        java::require_java(&javas, required)
    }

    /// Access the metadata service directly.
    pub fn metadata(&self) -> &MetadataService {
        &self.metadata
    }

    /// Access the download engine directly.
    pub fn downloader(&self) -> &Downloader {
        &self.downloader
    }
}

fn tracing_warn_command_length(spec: &CommandSpec) {
    // Kept as a function so the hot path can be inlined and the string formatting
    // only happens when the limit is actually approached.
    eprintln!(
        "mcl-core: warning: command line is {} bytes, platform limit is {} bytes",
        spec.command_line_len(),
        CommandSpec::platform_limit()
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn auto_install_shares_the_parsed_chain_and_conditional_libraries() {
        use crate::install::assets::ASSET_PLANS;
        use crate::resolve::LIBRARY_SELECTIONS;
        use crate::util::fs::atomic_write;
        use crate::util::hash::sha1_hex;
        use crate::version::VERSION_PARSES;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            while let Ok((mut socket, _)) = listener.accept().await {
                let mut request = Vec::new();
                while !request.ends_with(b"\r\n\r\n") {
                    request.push(socket.read_u8().await.unwrap());
                }
                let body = if request.starts_with(b"GET /manifest ") {
                    r#"{"latest":{"release":"base","snapshot":"base"},"versions":[]}"#
                } else {
                    assert!(request.starts_with(b"GET /demo.jar "));
                    "demo"
                };
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                socket.write_all(response.as_bytes()).await.unwrap();
            }
        });
        let dir = tempfile::tempdir().unwrap();
        let mut config = LauncherConfig::new(dir.path());
        config.manifest_url = Some(format!("{base}/manifest"));
        config.http.mirrors = Mirrors::official();
        let launcher = Launcher::new(config).unwrap();
        let paths = launcher.paths();
        let assets = br#"{"objects":{}}"#;
        atomic_write(paths.asset_indexes_dir().join("test.json"), assets).unwrap();
        let parent = serde_json::json!({
            "id":"base", "mainClass":"Main",
            "assetIndex":{"id":"test","size":assets.len(),"sha1":sha1_hex(assets),"url":format!("{base}/assets")}
        });
        let child = serde_json::json!({
            "id":"demo", "inheritsFrom":"base", "libraries":[{
                "name":"test:demo:1", "rules":[{"action":"allow","features":{"is_demo_user":true}}],
                "downloads":{"artifact":{"url":format!("{base}/demo.jar"), "sha1":sha1_hex(b"demo"),"size":4}}
            }]
        });
        atomic_write(paths.version_json("base"), parent.to_string().as_bytes()).unwrap();
        atomic_write(paths.version_json("demo"), child.to_string().as_bytes()).unwrap();
        *launcher.java_cache.lock().unwrap() = Some(vec![JavaInstall {
            path: dir.path().join("bin/java"),
            home: dir.path().into(),
            major: 8,
            version: "1.8.0".into(),
            vendor: None,
            arch: None,
            is_jre: false,
        }]);
        let mut options = LaunchOptions::new("demo", GameSession::offline("Alex"));
        options.demo = true;
        for run in 1..=2 {
            let (command, details, _) = launcher.build_command(&options).await.unwrap();
            assert_eq!(details.resolved.chain, ["base", "demo"]);
            assert_eq!(VERSION_PARSES.get(), 2 * run);
            assert_eq!(LIBRARY_SELECTIONS.get(), run);
            assert_eq!(ASSET_PLANS.get(), run);
            let jar = paths.libraries_dir().join("test/demo/1/demo-1.jar");
            assert_eq!(std::fs::read(&jar).unwrap(), b"demo");
            assert!(
                command
                    .args
                    .iter()
                    .any(|arg| arg.contains(jar.to_str().unwrap()))
            );
        }
        server.abort();
    }

    #[test]
    fn config_defaults() {
        let c = LauncherConfig::new("/tmp/mc");
        assert_eq!(c.game_dir, PathBuf::from("/tmp/mc"));
        assert!(c.http.mirrors.bmclapi);
        assert!(c.http.mirrors.has_mirrors());
    }

    #[test]
    fn features_from_options() {
        let mut o = LaunchOptions::new("1.21", GameSession::offline("Steve"));
        assert!(!o.features().has_custom_resolution);
        o.resolution = Some((1280, 720));
        o.demo = true;
        o.quick_play = Some(QuickPlay::Multiplayer("localhost:25565".into()));
        let f = o.features();
        assert!(f.is_demo_user);
        assert!(f.has_custom_resolution);
        assert!(f.has_quick_plays_support);
        assert!(f.is_quick_play_multiplayer);
        assert!(!f.is_quick_play_singleplayer);
    }

    #[test]
    fn flush_persists_the_shared_validation_cache() {
        let dir = tempfile::tempdir().unwrap();
        let launcher = Launcher::new(LauncherConfig::new(dir.path())).unwrap();
        let file = dir.path().join("stamp.bin");
        std::fs::write(&file, b"cache-me").unwrap();
        launcher.validation_cache.mark_valid(&file);
        launcher.flush().unwrap();

        let reopened = ValidationCache::open(launcher.paths().validation_cache());
        assert!(!reopened.is_empty());
    }

    #[tokio::test]
    async fn java_cache_memoizes_and_can_be_invalidated() {
        let dir = tempfile::tempdir().unwrap();
        let launcher = Launcher::new(LauncherConfig::new(dir.path())).unwrap();
        let fake = JavaInstall {
            path: PathBuf::from("/fake/bin/java"),
            home: PathBuf::from("/fake"),
            major: 21,
            version: "21.0".into(),
            vendor: None,
            arch: None,
            is_jre: false,
        };
        *launcher.java_cache.lock().unwrap() = Some(vec![fake.clone()]);
        let first = launcher.cached_java_discovery().await;
        let second = launcher.cached_java_discovery().await;
        assert_eq!(first.len(), 1);
        assert_eq!(second.len(), 1);
        assert_eq!(first[0].path, fake.path);
        assert_eq!(second[0].path, fake.path);

        launcher.invalidate_java_cache();
        assert!(launcher.java_cache.lock().unwrap().is_none());
        let rescanned = launcher.cached_java_discovery().await;
        if !rescanned.is_empty() {
            assert!(
                launcher.java_cache.lock().unwrap().is_some(),
                "cache must be repopulated after invalidation"
            );
        } else {
            // No JDK on this host: a negative result must not be memoised, so a
            // JDK installed later is still discovered.
            assert!(launcher.java_cache.lock().unwrap().is_none());
        }
    }
}
