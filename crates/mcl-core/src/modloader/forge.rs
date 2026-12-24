//! Forge / NeoForge installation.
//!
//! # Two eras
//!
//! * **Legacy (≤ 1.12.2)**: the installer jar contains `version.json` (or
//!   `install_profile.json`) whose `install` block describes a handful of files to
//!   copy plus `libraries` entries; installation is mostly copying.
//! * **Modern (1.13+)**: `install_profile.json` contains `processors` executing
//!   `net.minecraftforge:installertools` with `--task` arguments; they emit the
//!   patched client jar and several intermediate artifacts. Running them requires
//!   spawning a JVM (`java -cp <installer> net.minecraftforge.installer.ServerInstall`
//!   equivalent), which is the dominant cost of a Forge install.
//!
//! This module implements both halves:
//!
//! * **planning** — fetch the installer, read `install_profile.json`, derive the
//!   final version JSON, and build a [`ForgeInstallPlan`] with resolved data
//!   entries and processor command lines;
//! * **execution** — [`run_processors`] runs the processor chain with a chosen
//!   Java, skipping processors whose declared outputs already exist and match
//!   their expected SHA-1 (the same idempotency rule Forge's own installer uses).
//!
//! Processor execution is exposed as a separate free function because it needs a
//! Java binary that the caller selects (the same runtime used to launch the game).

use crate::error::{Error, Result};
use crate::modloader::{
    LoaderInstallRequest, LoaderInstallResult, LoaderVersion, loader_version_id,
};
use crate::net::http::HttpClient;
use crate::paths::GamePaths;
use crate::progress::{Progress, Stage};
use crate::version::{self, model::VersionJson};
use serde::Deserialize;
use std::path::{Path, PathBuf};

/// Forge Maven promotion metadata (recommended / latest).
pub const FORGE_PROMOTIONS: &str =
    "https://files.minecraftforge.net/net/minecraftforge/forge/promotions_slim.json";
/// Forge Maven base for installers.
pub const FORGE_MAVEN: &str = "https://maven.minecraftforge.net";
/// NeoForge Maven base.
pub const NEOFORGE_MAVEN: &str = "https://maven.neoforged.net/releases";
/// NeoForge version index (Maven `maven-metadata.xml`).
///
/// NeoForge publishes no promotion file like Forge's `promotions_slim.json`, so
/// the version list has to come from Maven metadata.
pub const NEOFORGE_METADATA: &str =
    "https://maven.neoforged.net/releases/net/neoforged/neoforge/maven-metadata.xml";

/// `install_profile.json` of a modern Forge installer.
#[derive(Debug, Clone, Deserialize)]
pub struct InstallProfile {
    /// Which side to install (`client` / `server`).
    #[serde(default)]
    pub spec: Option<serde_json::Value>,
    /// Version id to create.
    #[serde(default)]
    pub version: Option<String>,
    /// Inline version JSON (modern installers) or a path inside the jar (legacy).
    #[serde(default)]
    pub json: Option<serde_json::Value>,
    /// Legacy: path to the version JSON inside the installer jar.
    #[serde(default)]
    pub version_json: Option<String>,
    /// Libraries to download (legacy form).
    #[serde(default)]
    pub libraries: Vec<InstallProfileLibrary>,
    /// Post-install processors (modern form).
    #[serde(default)]
    pub processors: Vec<Processor>,
    /// Data entries (MCP mappings, patched jars, …).
    #[serde(default)]
    pub data: std::collections::BTreeMap<String, DataEntry>,
    /// Legacy: files to copy from the installer.
    #[serde(default)]
    pub install: Option<LegacyInstall>,
}

/// One library entry of `install_profile.json`.
#[derive(Debug, Clone, Deserialize)]
pub struct InstallProfileLibrary {
    /// Maven coordinate.
    pub name: String,
    /// Repository URL (usually a `[maven]` placeholder).
    #[serde(default)]
    pub url: Option<String>,
    /// Download descriptor.
    #[serde(default)]
    pub downloads: Option<serde_json::Value>,
}

/// One processor of a modern Forge installer.
#[derive(Debug, Clone, Deserialize)]
pub struct Processor {
    /// Sides this processor runs on.
    #[serde(default)]
    pub sides: Option<Vec<String>>,
    /// Maven coordinate of the processor tool.
    #[serde(default)]
    pub jar: Option<String>,
    /// Classpath entries of the processor.
    #[serde(default)]
    pub classpath: Vec<String>,
    /// Main class to run.
    #[serde(default)]
    pub main_class: Option<String>,
    /// Program arguments (may reference `{DATA_*}` / `{MINECRAFT_JAR}` …).
    #[serde(default)]
    pub args: Vec<String>,
    /// Outputs: template path → target path.
    #[serde(default)]
    pub outputs: std::collections::BTreeMap<String, String>,
}

/// One `data` entry: `{"client": "...", "server": "..."}` or a plain string.
#[derive(Debug, Clone, Deserialize)]
#[serde(untagged)]
pub enum DataEntry {
    /// Client/server split.
    Sides {
        /// Client value.
        #[serde(default)]
        client: String,
        /// Server value.
        #[serde(default)]
        server: String,
    },
    /// Single value.
    Plain(String),
}

impl DataEntry {
    /// The client-side value.
    pub fn client(&self) -> &str {
        match self {
            DataEntry::Sides { client, .. } => client,
            DataEntry::Plain(v) => v,
        }
    }
}

/// Legacy `install` block.
#[derive(Debug, Clone, Deserialize)]
pub struct LegacyInstall {
    /// Path inside the installer jar of the profile JSON to copy.
    #[serde(default)]
    pub profile_name: Option<String>,
    /// Files to extract from the installer.
    #[serde(default)]
    pub file_path: Option<String>,
    /// Maven coordinate of the built jar.
    #[serde(default)]
    pub path: Option<String>,
    /// `true` when the installer already contains the client jar.
    #[serde(default)]
    pub minecraft: Option<String>,
}

/// Outcome of running the processor chain.
#[derive(Debug, Clone, Default)]
pub struct ProcessorRunReport {
    /// Processors that were skipped because all outputs existed.
    pub skipped: usize,
    /// Processors that were executed.
    pub executed: usize,
    /// Total wall-clock time.
    pub elapsed: std::time::Duration,
}

/// Run the processor chain of a Forge/NeoForge install.
///
/// Each processor command is spawned with piped stdio; a non-zero exit aborts the
/// install with the processor's captured stderr (the most useful diagnostic the
/// installer produces). A processor is skipped when every declared output already
/// exists — Forge's installers are idempotent, and re-running them after a partial
/// network failure then costs only the remaining steps.
///
/// Returns an error when `plan.processors` is empty (nothing to do is not an
/// error for legacy plans; callers should check [`ForgeInstallPlan::legacy`]).
pub async fn run_processors(
    plan: &ForgeInstallPlan,
    java: &std::path::Path,
    progress: &Progress,
) -> Result<ProcessorRunReport> {
    let started = std::time::Instant::now();
    let mut report = ProcessorRunReport::default();
    progress.emit_forced(Stage::ModLoader, "running Forge install processors");
    for (idx, processor) in plan.processors.iter().enumerate() {
        if let Some(sides) = &processor.sides {
            if !sides.is_empty() && !sides.iter().any(|s| s == "client") {
                // Server-only processor: not part of a client install.
                report.skipped += 1;
                continue;
            }
        }
        let declared = plan.processor_output_hashes(processor);
        let outputs: Vec<PathBuf> = declared.iter().map(|(p, _)| p.clone()).collect();
        if !outputs.is_empty() && outputs.iter().all(|p| p.exists()) {
            verify_processor_outputs(&declared)?;
            report.skipped += 1;
            continue;
        }
        let args = plan.processor_command(processor, java, &plan.root);
        let output = tokio::process::Command::new(java)
            .args(&args)
            .current_dir(&plan.root)
            .stdin(std::process::Stdio::null())
            .output()
            .await
            .map_err(|e| Error::Process(format!("failed to start Forge processor #{idx}: {e}")))?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            let tail: String = stderr
                .chars()
                .rev()
                .take(4000)
                .collect::<String>()
                .chars()
                .rev()
                .collect();
            return Err(Error::Process(format!(
                "Forge processor #{idx} ({}) failed with {}:\n{}",
                processor.main_class.as_deref().unwrap_or("<no main class>"),
                output.status,
                tail
            )));
        }
        verify_processor_outputs(&declared)?;
        report.executed += 1;
        progress.emit(Stage::ModLoader, "Forge processors");
    }
    report.elapsed = started.elapsed();
    progress.finish(
        Stage::ModLoader,
        &format!(
            "Forge install finished: {} executed, {} skipped",
            report.executed, report.skipped
        ),
    );
    Ok(report)
}

/// Check that a processor actually produced the outputs its metadata declared.
fn verify_processor_outputs(declared: &[(PathBuf, Option<String>)]) -> Result<()> {
    for (path, expected) in declared {
        if !path.exists() {
            return Err(Error::Process(format!(
                "Forge processor did not produce '{}'",
                path.display()
            )));
        }
        if let Some(expected) = expected {
            let actual = crate::util::hash::sha1_file(path).map_err(|e| Error::io(path, e))?;
            if !actual.eq_ignore_ascii_case(expected) {
                return Err(Error::Checksum {
                    path: path.clone(),
                    expected: expected.clone(),
                    actual,
                });
            }
        }
    }
    Ok(())
}

/// A ready-to-execute Forge install plan.
#[derive(Debug, Clone)]
pub struct ForgeInstallPlan {
    /// Version id to create.
    pub version_id: String,
    /// The final version JSON (merged with vanilla by the loader at launch time).
    pub profile: VersionJson,
    /// Installer jar on disk.
    pub installer_jar: PathBuf,
    /// Processors to run, in order.
    pub processors: Vec<Processor>,
    /// Resolved processor classpaths (`group:artifact` → jar path).
    pub processor_classpath: Vec<PathBuf>,
    /// Resolved data entries.
    pub data: std::collections::BTreeMap<String, String>,
    /// `true` when this is a legacy (copy-only) install.
    pub legacy: bool,
    /// Game directory root (the parent of `libraries/`).
    pub root: PathBuf,
}

impl ForgeInstallPlan {
    /// Output paths of one processor.
    pub fn processor_outputs(&self, processor: &Processor) -> Vec<PathBuf> {
        processor
            .outputs
            .keys()
            .map(|raw| self.expand_output_path(raw))
            .collect()
    }

    /// Declared outputs with their expected SHA-1, when the template resolves to
    /// a literal 40-hex digest (`[KEY]` references are resolved through `data`).
    pub fn processor_output_hashes(&self, processor: &Processor) -> Vec<(PathBuf, Option<String>)> {
        processor
            .outputs
            .iter()
            .map(|(path_tpl, sha_tpl)| {
                let path = self.expand_output_path(path_tpl);
                let resolved = self.expand_template(sha_tpl);
                let hex = resolved
                    .trim()
                    .trim_start_matches('[')
                    .trim_end_matches(']');
                let sha = if hex.len() == 40 && hex.chars().all(|c| c.is_ascii_hexdigit()) {
                    Some(hex.to_ascii_lowercase())
                } else {
                    None
                };
                (path, sha)
            })
            .collect()
    }

    /// Expand a processor output template (`{ROOT}`, `[DATA_KEY]`, plain path).
    ///
    /// Data entries themselves may reference `{ROOT}`/`{SIDE}`, so expansion is
    /// repeated until the string stabilises (bounded, to keep a cyclic mapping
    /// from hanging the installer). Unknown `[KEY]` references are preserved
    /// verbatim: better a visible odd path than a silently wrong one.
    pub fn expand_output_path(&self, raw: &str) -> PathBuf {
        let value = self.expand_template(raw);
        let p = PathBuf::from(&value);
        if p.is_absolute() {
            p
        } else {
            self.root.join(p)
        }
    }

    /// Expand `{ROOT}` / `{SIDE}` / `[DATA_KEY]` in an arbitrary template.
    pub fn expand_template(&self, raw: &str) -> String {
        let mut value = raw.to_string();
        for _ in 0..8 {
            let before = value.clone();
            value = value.replace("{ROOT}", &self.root.to_string_lossy());
            value = value.replace("{SIDE}", "client");
            // Single left-to-right pass over `[KEY]` references.
            let mut out = String::with_capacity(value.len());
            let mut rest = value.as_str();
            while let Some(start) = rest.find('[') {
                out.push_str(&rest[..start]);
                let after = &rest[start + 1..];
                let Some(len) = after.find(']') else {
                    // Unterminated '[': emit the remainder unchanged.
                    out.push_str(&rest[start..]);
                    rest = "";
                    break;
                };
                let key = &after[..len];
                match self.data.get(key) {
                    Some(replacement) => out.push_str(replacement),
                    None => {
                        out.push('[');
                        out.push_str(key);
                        out.push(']');
                    }
                }
                rest = &after[len + 1..];
            }
            out.push_str(rest);
            value = out;
            if value == before {
                break;
            }
        }
        value
    }

    /// Build the `java` command line for one processor.
    ///
    /// Argument templates are substituted with the standard placeholders
    /// (`{MINECRAFT_JAR}`, `{ROOT}`, `{SIDE}`, `{DATA_*}`, `{INSTALLER}`).
    pub fn processor_command(
        &self,
        processor: &Processor,
        java: &std::path::Path,
        root: &std::path::Path,
    ) -> Vec<String> {
        let mut args: Vec<String> = Vec::new();
        args.push("-cp".to_string());
        let sep = if cfg!(windows) { ';' } else { ':' };
        let mut cp = String::new();
        for p in &self.processor_classpath {
            if !cp.is_empty() {
                cp.push(sep);
            }
            cp.push_str(&p.to_string_lossy());
        }
        if let Some(jar) = &processor.jar {
            let jar_path = root.join("libraries").join(maven_path(jar));
            if !cp.is_empty() {
                cp.push(sep);
            }
            cp.push_str(&jar_path.to_string_lossy());
        }
        args.push(cp);
        if let Some(main) = &processor.main_class {
            args.push(main.clone());
        }
        for arg in &processor.args {
            let mut expanded = arg.clone();
            expanded = expanded.replace("{SIDE}", "client");
            expanded = expanded.replace(
                "{MINECRAFT_JAR}",
                &self
                    .installer_jar
                    .parent()
                    .unwrap_or_else(|| std::path::Path::new("."))
                    .to_string_lossy(),
            );
            expanded = expanded.replace("{ROOT}", &root.to_string_lossy());
            expanded = expanded.replace("{INSTALLER}", &self.installer_jar.to_string_lossy());
            for (k, v) in &self.data {
                expanded = expanded.replace(&format!("{{{k}}}"), v);
            }
            args.push(expanded);
        }
        let _ = java;
        args
    }
}

/// Resolve one `install_profile.libraries` entry to a download task.
fn profile_library_task(
    lib: &InstallProfileLibrary,
    root: &Path,
    default_base: &str,
) -> Option<crate::net::download::DownloadTask> {
    let coord = version::Coordinate::parse(&lib.name)?;
    let rel = coord.path();
    // Modern installers carry an explicit `downloads.artifact` descriptor.
    if let Some(art) = lib.downloads.as_ref().and_then(|d| d.get("artifact")) {
        let url = art.get("url").and_then(|v| v.as_str())?;
        let path = art
            .get("path")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string())
            .unwrap_or_else(|| rel.clone());
        return Some(crate::net::download::DownloadTask {
            url: url.to_string(),
            dest: root.join("libraries").join(path),
            size: art.get("size").and_then(|v| v.as_u64()),
            sha1: art
                .get("sha1")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string()),
            executable: false,
        });
    }
    // `[maven]` means "the installer's own Maven"; anything else is a base URL.
    let base = match lib.url.as_deref() {
        None | Some("[maven]") => default_base,
        Some(u) => u,
    };
    Some(crate::net::download::DownloadTask {
        url: version::join_maven_url(base, &rel),
        dest: root.join("libraries").join(&rel),
        size: None,
        sha1: None,
        executable: false,
    })
}

/// Push a Maven coordinate as a library download, skipping duplicates.
fn push_coord_task(
    coord: &str,
    root: &Path,
    base: &str,
    out: &mut Vec<crate::net::download::DownloadTask>,
    seen: &mut std::collections::HashSet<PathBuf>,
) {
    let Some(c) = version::Coordinate::parse(coord) else {
        return;
    };
    let rel = c.path();
    let dest = root.join("libraries").join(&rel);
    if !seen.insert(dest.clone()) {
        return;
    }
    out.push(crate::net::download::DownloadTask {
        url: version::join_maven_url(base, &rel),
        dest,
        size: None,
        sha1: None,
        executable: false,
    });
}

/// Everything a modern installer needs on disk before its processors can run.
fn processor_download_tasks(
    profile: &InstallProfile,
    root: &Path,
    base: &str,
) -> Vec<crate::net::download::DownloadTask> {
    let mut out = Vec::new();
    let mut seen: std::collections::HashSet<PathBuf> = std::collections::HashSet::new();
    for lib in &profile.libraries {
        if let Some(task) = profile_library_task(lib, root, base) {
            if seen.insert(task.dest.clone()) {
                out.push(task);
            }
        }
    }
    for p in &profile.processors {
        if let Some(jar) = &p.jar {
            push_coord_task(jar, root, base, &mut out, &mut seen);
        }
        for c in &p.classpath {
            push_coord_task(c, root, base, &mut out, &mut seen);
        }
    }
    out
}

/// Download one installer library, verifying size/SHA-1 when declared.
async fn download_installer_library(
    http: &HttpClient,
    task: &crate::net::download::DownloadTask,
) -> Result<()> {
    if let Ok(Some(st)) = crate::util::fs::FileStamp::read(&task.dest) {
        if task.size.map(|s| s == st.size).unwrap_or(false) {
            return Ok(());
        }
    }
    let bytes = http.get_bytes(&task.url).await?;
    if let Some(size) = task.size {
        if bytes.len() as u64 != size {
            return Err(Error::Download {
                url: task.url.clone(),
                message: format!("size mismatch: expected {size}, got {}", bytes.len()),
            });
        }
    }
    if let Some(expected) = &task.sha1 {
        let actual = crate::util::hash::sha1_hex(&bytes);
        if !actual.eq_ignore_ascii_case(expected) {
            return Err(Error::Checksum {
                path: task.dest.clone(),
                expected: expected.clone(),
                actual,
            });
        }
    }
    crate::util::fs::atomic_write(&task.dest, &bytes)?;
    Ok(())
}

/// Convert a Maven coordinate to a relative library path.
fn maven_path(coord: &str) -> String {
    match version::Coordinate::parse(coord) {
        Some(c) => c.path(),
        None => coord.to_string(),
    }
}

/// List Forge versions for a Minecraft version using the promotions file.
pub async fn list_versions(http: &HttpClient, mc: &str) -> Result<Vec<LoaderVersion>> {
    list_forge_versions(http, mc).await
}

/// List loader versions for `mc`, dispatching on the loader family.
///
/// Forge and NeoForge publish their version lists in completely different
/// formats (promotion JSON vs Maven metadata) and number their releases
/// differently, so they cannot share one source.
pub async fn list_loader_versions(
    http: &HttpClient,
    mc: &str,
    neo: bool,
) -> Result<Vec<LoaderVersion>> {
    if neo {
        list_neoforge_versions(http, mc).await
    } else {
        list_forge_versions(http, mc).await
    }
}

/// List Forge versions for a Minecraft version from the promotion file.
pub async fn list_forge_versions(http: &HttpClient, mc: &str) -> Result<Vec<LoaderVersion>> {
    let bytes = http.get_bytes(FORGE_PROMOTIONS).await?;
    let v: serde_json::Value = serde_json::from_slice(&bytes)?;
    let mut out = Vec::new();
    if let Some(promos) = v["promos"].as_object() {
        let latest = promos
            .get(&format!("{mc}-latest"))
            .and_then(|x| x.as_str())
            .map(|s| s.to_string());
        let recommended = promos
            .get(&format!("{mc}-recommended"))
            .and_then(|x| x.as_str())
            .map(|s| s.to_string());
        if let Some(rec) = recommended.clone() {
            out.push(LoaderVersion {
                version: rec,
                stable: true,
            });
        }
        if let Some(lat) = latest {
            if Some(&lat) != recommended.as_ref() {
                out.push(LoaderVersion {
                    version: lat,
                    stable: false,
                });
            }
        }
    }
    Ok(out)
}

/// List NeoForge versions for a Minecraft version from Maven metadata.
///
/// NeoForge numbers releases after the Minecraft version with the leading `1.`
/// dropped: MC `1.21.1` -> `21.1.x`, MC `1.21.11` -> `21.11.x`, MC `26.3` ->
/// `26.3.x`. Matching is therefore done per dotted segment — a plain
/// `starts_with` would confuse `21.1` with `21.11`.
pub async fn list_neoforge_versions(http: &HttpClient, mc: &str) -> Result<Vec<LoaderVersion>> {
    let bytes = http.get_bytes(NEOFORGE_METADATA).await?;
    let xml = std::str::from_utf8(&bytes)
        .map_err(|e| Error::other(format!("NeoForge metadata is not valid UTF-8: {e}")))?;
    Ok(select_neoforge_versions(xml, mc))
}

/// Pick the NeoForge versions that belong to `mc`, newest first.
///
/// Pure so it can be tested without the network.
pub fn select_neoforge_versions(xml: &str, mc: &str) -> Vec<LoaderVersion> {
    let mut versions: Vec<String> = xml_versions(xml)
        .into_iter()
        .filter(|v| neoforge_version_matches(mc, v))
        .collect();
    versions.sort_by(|a, b| version_cmp(b, a));
    versions.dedup();

    // `stable` means "the preferred default", mirroring Forge's `recommended`
    // entry: exactly one version carries it. Everything else is still listed so
    // callers can pick an older or a preview build explicitly.
    let recommended = versions
        .iter()
        .find(|v| neoforge_version_is_stable(v))
        .cloned();

    versions
        .into_iter()
        .take(NEOFORGE_MAX_LISTED)
        .map(|v| {
            let stable = recommended.as_deref() == Some(v.as_str());
            LoaderVersion { version: v, stable }
        })
        .collect()
}

/// Upper bound on how many versions [`select_neoforge_versions`] returns.
///
/// The Maven index lists ~1800 NeoForge builds; a front-end only needs the
/// recent ones, and the default-pick logic only inspects the first entry.
const NEOFORGE_MAX_LISTED: usize = 25;

/// Extract `<version>…</version>` values from Maven metadata.
///
/// Hand-rolled on purpose: Maven metadata is machine-generated, flat and
/// predictable, and the crate deliberately avoids an XML dependency.
fn xml_versions(xml: &str) -> Vec<String> {
    const OPEN: &str = "<version>";
    const CLOSE: &str = "</version>";
    let mut out = Vec::new();
    let mut rest = xml;
    while let Some(start) = rest.find(OPEN) {
        let after = &rest[start + OPEN.len()..];
        let Some(end) = after.find(CLOSE) else {
            break;
        };
        let v = after[..end].trim();
        if !v.is_empty() {
            out.push(v.to_string());
        }
        rest = &after[end + CLOSE.len()..];
    }
    out
}

/// The NeoForge version prefix for a Minecraft version (`1.21.11` -> `["21","11"]`).
fn neoforge_prefix(mc: &str) -> Vec<&str> {
    let stripped = mc.strip_prefix("1.").unwrap_or(mc);
    stripped.split('.').take(2).collect()
}

/// True when `neo_version` belongs to Minecraft `mc`.
///
/// Compares leading dotted segments exactly, so `21.1.80` matches MC `1.21.1`
/// but not `1.21.11`, and vice versa.
pub fn neoforge_version_matches(mc: &str, neo_version: &str) -> bool {
    let want = neoforge_prefix(mc);
    if want.is_empty() || want.iter().any(|s| s.is_empty()) {
        return false;
    }
    let mut have = neo_version.split('.');
    want.iter().all(|seg| have.next() == Some(*seg))
}

/// True for release builds (no `-alpha`/`-beta`/`-pre`/`+snapshot` marker).
pub fn neoforge_version_is_stable(version: &str) -> bool {
    let lower = version.to_ascii_lowercase();
    !(lower.contains("alpha")
        || lower.contains("beta")
        || lower.contains("-pre")
        || lower.contains("snapshot")
        || lower.contains("-rc"))
}

/// Natural ordering for dotted versions with numeric segments.
fn version_cmp(a: &str, b: &str) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    let split =
        |s: &str| -> Vec<String> { s.split(['.', '-', '+']).map(|p| p.to_string()).collect() };
    let (av, bv) = (split(a), split(b));
    for (x, y) in av.iter().zip(bv.iter()) {
        let ord = match (x.parse::<u64>(), y.parse::<u64>()) {
            (Ok(nx), Ok(ny)) => nx.cmp(&ny),
            _ => x.cmp(y),
        };
        if ord != Ordering::Equal {
            return ord;
        }
    }
    av.len().cmp(&bv.len())
}

/// Install Forge or NeoForge: fetch installer, parse `install_profile.json`,
/// produce the version JSON and an executable processor plan.
pub async fn install(
    http: &HttpClient,
    paths: &GamePaths,
    progress: &Progress,
    request: &LoaderInstallRequest,
    neo: bool,
) -> Result<LoaderInstallResult> {
    progress.emit_forced(Stage::ModLoader, "resolving installer");
    let loader_version = match &request.loader_version {
        Some(v) => v.clone(),
        None => {
            let list = list_loader_versions(http, &request.minecraft, neo).await?;
            list.first().map(|l| l.version.clone()).ok_or_else(|| {
                Error::Unsupported(format!(
                    "no {} versions for Minecraft {}",
                    if neo { "NeoForge" } else { "Forge" },
                    request.minecraft
                ))
            })?
        }
    };

    let version_id = loader_version_id(&request.minecraft, request.kind, &loader_version);
    crate::util::fs::validate_path_component(&version_id, "loader version id")?;
    let installer_name = if neo {
        format!("neoforge-{loader_version}-installer.jar")
    } else {
        format!(
            "forge-{mc}-{loader_version}-installer.jar",
            mc = request.minecraft
        )
    };
    let base = if neo { NEOFORGE_MAVEN } else { FORGE_MAVEN };
    let group = if neo {
        "net/neoforged/neoforge"
    } else {
        "net/minecraftforge/forge"
    };
    let url = if neo {
        format!("{base}/{group}/{loader_version}/{installer_name}")
    } else {
        format!(
            "{base}/{group}/{mc}-{loader_version}/{installer_name}",
            mc = request.minecraft
        )
    };

    progress.emit_forced(Stage::ModLoader, "downloading installer");
    let cache_dir = paths.root.join("mcl").join("installers");
    crate::util::fs::ensure_dir(&cache_dir)?;
    let installer_path = cache_dir.join(&installer_name);
    if !installer_path.exists() {
        let bytes = http.get_bytes(&url).await?;
        crate::util::fs::atomic_write(&installer_path, &bytes)?;
    }

    // Read install_profile.json straight out of the installer jar.
    let mut zip = crate::util::zip::ZipArchive::open(&installer_path)?;
    let profile_bytes = zip
        .read_entry("install_profile.json")
        .map_err(|_| Error::Unsupported(format!("{installer_name} has no install_profile.json")))?;
    let profile: InstallProfile = serde_json::from_slice(&profile_bytes)?;

    // Modern installers embed the final version JSON under `json`.
    let final_json: Option<VersionJson> = match &profile.json {
        Some(serde_json::Value::Object(_)) => profile
            .json
            .clone()
            .and_then(|v| serde_json::from_value(v).ok()),
        Some(serde_json::Value::String(path)) => zip
            .read_entry(path)
            .ok()
            .and_then(|b| version::parse_version(&b).ok()),
        Some(_) => None,
        None => match &profile.version_json {
            Some(path) => zip
                .read_entry(path)
                .ok()
                .and_then(|b| version::parse_version(&b).ok()),
            None => None,
        },
    };

    let mut final_profile = final_json.ok_or_else(|| {
        Error::Unsupported(format!(
            "{installer_name}: cannot derive the version JSON (unsupported installer layout)"
        ))
    })?;
    if final_profile.id.is_empty() {
        final_profile.id = version_id.clone();
    }
    if final_profile.inherits_from.is_none() {
        final_profile.inherits_from = Some(request.minecraft.clone());
    }

    // ------------------------------------------------------------------
    // Modern installers: fetch the processor toolchain and run it.
    // Without this the version JSON exists but the patched client jar and
    // processor outputs do not, so the game cannot start.
    // ------------------------------------------------------------------
    let tasks = processor_download_tasks(&profile, &paths.root, base);
    if !tasks.is_empty() {
        progress.emit_forced(Stage::ModLoader, "downloading Forge processor libraries");
    }
    for task in &tasks {
        download_installer_library(http, task).await?;
    }

    let plan = build_plan(
        &profile,
        installer_path.clone(),
        version_id.clone(),
        final_profile.clone(),
        paths.root.clone(),
    );
    if !plan.legacy {
        let required = final_profile
            .java_version
            .as_ref()
            .map(|j| j.major_version)
            .unwrap_or(8);
        let javas = crate::java::discover_javas();
        let java = crate::java::select_java(&javas, required)
            .ok_or_else(|| {
                Error::JavaNotFound(format!(
                    "Forge/NeoForge {loader_version} needs Java {required}+ to run its install processors"
                ))
            })?
            .clone();
        run_processors(&plan, &java.path, progress).await?;
    }

    // Persist the version JSON next to the conventional id.
    paths.ensure_skeleton()?;
    crate::util::fs::ensure_dir(paths.version_dir(&version_id))?;
    crate::util::fs::atomic_write(
        paths.version_json(&version_id),
        &serde_json::to_vec_pretty(&final_profile)?,
    )?;

    progress.finish(
        Stage::ModLoader,
        &format!(
            "{} {loader_version} profile installed",
            request.kind.as_str()
        ),
    );
    Ok(LoaderInstallResult {
        version_id,
        profile: final_profile,
    })
}

/// Build the processor plan from an installer (used by the CLI/Java runner).
pub fn build_plan(
    profile: &InstallProfile,
    installer_jar: PathBuf,
    version_id: String,
    profile_json: VersionJson,
    root: PathBuf,
) -> ForgeInstallPlan {
    let mut data = std::collections::BTreeMap::new();
    for (k, v) in &profile.data {
        data.insert(k.clone(), v.client().to_string());
    }
    let processor_classpath = profile
        .processors
        .iter()
        .flat_map(|p| p.classpath.iter())
        .filter_map(|c| version::Coordinate::parse(c))
        .map(|c| root.join("libraries").join(c.path()))
        .collect();
    ForgeInstallPlan {
        version_id,
        profile: profile_json,
        installer_jar,
        processors: profile.processors.clone(),
        processor_classpath,
        data,
        legacy: profile.processors.is_empty(),
        root,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maven_paths() {
        assert_eq!(
            maven_path("net.minecraftforge:forge:1.20.1-47.2.0:universal"),
            "net/minecraftforge/forge/1.20.1-47.2.0/forge-1.20.1-47.2.0-universal.jar"
        );
    }

    #[test]
    fn data_entry_forms() {
        let a: DataEntry = serde_json::from_str(r#"{"client":"c","server":"s"}"#).unwrap();
        assert_eq!(a.client(), "c");
        let b: DataEntry = serde_json::from_str(r#""plain""#).unwrap();
        assert_eq!(b.client(), "plain");
    }

    #[test]
    fn output_path_expansion() {
        let plan = ForgeInstallPlan {
            version_id: "v".into(),
            profile: serde_json::from_str(r#"{"id":"v","mainClass":"M"}"#).unwrap(),
            installer_jar: PathBuf::from("/tmp/i.jar"),
            processors: vec![],
            processor_classpath: vec![],
            data: [
                (
                    "MAPPINGS".to_string(),
                    "{ROOT}/libraries/mappings.tsrg".to_string(),
                ),
                ("MC_JAR".to_string(), "/abs/client.jar".to_string()),
            ]
            .into(),
            legacy: false,
            root: PathBuf::from("/mc"),
        };
        assert_eq!(
            plan.expand_output_path("{ROOT}/libraries/out.jar"),
            PathBuf::from("/mc/libraries/out.jar")
        );
        // Legacy installers use square-bracket data references; the referenced
        // value may itself contain {ROOT}.
        assert_eq!(
            plan.expand_output_path("[MAPPINGS]"),
            PathBuf::from("/mc/libraries/mappings.tsrg")
        );
        assert_eq!(
            plan.expand_output_path("[MC_JAR]"),
            PathBuf::from("/abs/client.jar")
        );
        // Unknown keys are left untouched (relative paths anchor at the root).
        assert_eq!(
            plan.expand_output_path("[NOPE]"),
            PathBuf::from("/mc/[NOPE]")
        );
    }

    #[tokio::test]
    async fn processors_run_only_for_client_and_skip_existing_outputs() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_path_buf();
        let out_dir = root.join("libraries");
        std::fs::create_dir_all(&out_dir).unwrap();
        let payload = b"patched-client";
        let out_file = out_dir.join("out.jar");
        std::fs::write(&out_file, payload).unwrap();
        let sha = crate::util::hash::sha1_hex(payload);

        let profile: InstallProfile = serde_json::from_str(&format!(
            r#"{{"processors":[
                {{"jar":"net.minecraftforge:tool:1.0","classpath":["net.minecraftforge:tool:1.0"],
                  "main_class":"a.B","args":[],
                  "outputs":{{"{{ROOT}}/libraries/out.jar":"{sha}"}}}},
                {{"sides":["server"],"main_class":"a.Server","args":[],
                  "outputs":{{"{{ROOT}}/libraries/server-only.jar":"{sha}"}}}}
            ]}}"#
        ))
        .unwrap();

        let plan = build_plan(
            &profile,
            root.join("installer.jar"),
            "v".into(),
            serde_json::from_str(r#"{"id":"v","mainClass":"M"}"#).unwrap(),
            root.clone(),
        );
        assert!(
            !plan.legacy,
            "modern installer must not be treated as legacy"
        );

        // A bogus java path proves no process is spawned: the client processor is
        // skipped (its output already exists and matches) and the server one is
        // filtered by `sides`.
        let report = run_processors(&plan, Path::new("/nonexistent/java"), &Progress::silent())
            .await
            .unwrap();
        assert_eq!(report.executed, 0);
        assert_eq!(report.skipped, 2);
    }

    #[tokio::test]
    async fn processor_output_hash_mismatch_is_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_path_buf();
        std::fs::create_dir_all(root.join("libraries")).unwrap();
        std::fs::write(root.join("libraries/out.jar"), b"tampered").unwrap();
        let profile: InstallProfile = serde_json::from_str(
            r#"{"processors":[{"main_class":"a.B","args":[],
                "outputs":{"{ROOT}/libraries/out.jar":"0000000000000000000000000000000000000000"}}]}"#,
        )
        .unwrap();
        let plan = build_plan(
            &profile,
            root.join("installer.jar"),
            "v".into(),
            serde_json::from_str(r#"{"id":"v","mainClass":"M"}"#).unwrap(),
            root.clone(),
        );
        let err = run_processors(&plan, Path::new("/nonexistent/java"), &Progress::silent())
            .await
            .unwrap_err();
        assert!(matches!(err, Error::Checksum { .. }), "got {err:?}");
    }

    #[test]
    fn processor_download_tasks_cover_libraries_and_tools() {
        let profile: InstallProfile = serde_json::from_str(
            r#"{"libraries":[{"name":"net.minecraftforge:forge:1.0:universal","url":"[maven]"}],
                "processors":[{"jar":"net.minecraftforge:installertools:1.4",
                              "classpath":["net.minecraftforge:installertools:1.4",
                                           "net.minecraftforge:installertools:1.4"]}]}"#,
        )
        .unwrap();
        let tasks = processor_download_tasks(&profile, Path::new("/mc"), "https://maven.example");
        // library + processor jar, with the duplicate classpath entry collapsed.
        assert_eq!(tasks.len(), 2);
        assert_eq!(
            tasks[0].url,
            "https://maven.example/net/minecraftforge/forge/1.0/forge-1.0-universal.jar"
        );
        assert_eq!(
            tasks[1].dest,
            PathBuf::from(
                "/mc/libraries/net/minecraftforge/installertools/1.4/installertools-1.4.jar"
            )
        );
    }

    fn neo_meta(versions: &[&str]) -> String {
        let mut xml = String::from("<metadata><versioning><versions>");
        for v in versions {
            xml.push_str(&format!("<version>{v}</version>"));
        }
        xml.push_str("</versions></versioning></metadata>");
        xml
    }

    #[test]
    fn neoforge_versions_are_selected_per_dotted_segment() {
        let xml = neo_meta(&[
            "21.1.80",
            "21.1.9",
            "21.11.48",
            "21.11.44",
            "20.2.93",
            "21.1.0-beta",
            "26.3.0.95",
        ]);

        // MC 1.21.1 must not pick up 21.11.x, and must sort numerically (80 > 9).
        let got = select_neoforge_versions(&xml, "1.21.1");
        let names: Vec<&str> = got.iter().map(|v| v.version.as_str()).collect();
        assert_eq!(names[0], "21.1.80", "newest first: {names:?}");
        assert!(names.contains(&"21.1.9"));
        assert!(
            !names.iter().any(|v| v.starts_with("21.11.")),
            "21.11 must not match MC 1.21.1: {names:?}"
        );

        // The symmetric case.
        let got = select_neoforge_versions(&xml, "1.21.11");
        let names: Vec<&str> = got.iter().map(|v| v.version.as_str()).collect();
        assert_eq!(names, vec!["21.11.48", "21.11.44"]);

        // Modern scheme without the leading 1.
        let got = select_neoforge_versions(&xml, "26.3");
        assert_eq!(got[0].version, "26.3.0.95");

        // No match for an unrelated MC version.
        assert!(select_neoforge_versions(&xml, "1.19.2").is_empty());
    }

    #[test]
    fn neoforge_stability_flags() {
        assert!(neoforge_version_is_stable("21.1.80"));
        assert!(!neoforge_version_is_stable("21.1.0-beta"));
        assert!(!neoforge_version_is_stable("26.1.0.0-alpha.1+snapshot-1"));
        assert!(!neoforge_version_is_stable("21.1.0-rc1"));

        // Exactly one entry (the newest release build) is flagged as the
        // preferred default; the newer beta is listed but not preferred.
        let xml = neo_meta(&["21.1.80", "21.1.79", "21.1.81-beta"]);
        let got = select_neoforge_versions(&xml, "1.21.1");
        assert_eq!(got.iter().filter(|v| v.stable).count(), 1);
        assert_eq!(got[0].version, "21.1.81-beta");
        assert!(!got[0].stable);
        let preferred = got.iter().find(|v| v.stable).unwrap();
        assert_eq!(preferred.version, "21.1.80");
    }

    #[test]
    fn neoforge_matches_real_metadata_sample() {
        // A verbatim slice of maven-metadata.xml fetched from
        // maven.neoforged.net, including the snapshot-style entries that must
        // not leak into a release list.
        let xml = neo_meta(&[
            "26.1.0.0-alpha.1+snapshot-1",
            "20.2.92",
            "20.2.93",
            "21.1.80",
            "26.3.0.94",
            "26.3.0.95",
        ]);
        let got = select_neoforge_versions(&xml, "1.20.2");
        let names: Vec<&str> = got.iter().map(|v| v.version.as_str()).collect();
        assert_eq!(names, vec!["20.2.93", "20.2.92"]);
        // Both are release builds; the newest one is the preferred default.
        assert_eq!(got.iter().filter(|v| v.stable).count(), 1);
        assert!(got[0].stable);
        // The alpha entry belongs to a different MC line and must not leak in.
        assert!(!names.iter().any(|v| v.contains("alpha")));
    }

    #[test]
    fn processor_placeholder_expansion() {
        let p = Processor {
            sides: None,
            jar: Some("net.minecraftforge:installertools:1.0".into()),
            classpath: vec![],
            main_class: Some("Main".into()),
            args: vec![
                "--task".into(),
                "PATCH".into(),
                "--output".into(),
                "{SIDE}/{DATA_X}".into(),
            ],
            outputs: Default::default(),
        };
        let plan = ForgeInstallPlan {
            version_id: "v".into(),
            profile: serde_json::from_str(r#"{"id":"v","mainClass":"M"}"#).unwrap(),
            installer_jar: PathBuf::from("/tmp/i.jar"),
            processors: vec![],
            processor_classpath: vec![],
            data: [("DATA_X".to_string(), "/out.jar".to_string())].into(),
            legacy: false,
            root: PathBuf::from("/mc"),
        };
        let cmd = plan.processor_command(
            &p,
            std::path::Path::new("/j/bin/java"),
            std::path::Path::new("/mc"),
        );
        assert!(cmd.contains(&"Main".to_string()));
        assert!(cmd.iter().any(|a| a == "client//out.jar"));
    }
}
