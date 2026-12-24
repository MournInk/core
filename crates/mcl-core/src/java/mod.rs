//! Java runtime discovery, validation and provisioning.
//!
//! # Why this module is fast
//!
//! The naive way to find a usable JVM is to execute `java -version` for every
//! candidate directory — a process spawn plus JVM bootstrap (≈50–300 ms each) and
//! the JVM prints to stderr with a locale-dependent format. MCL instead reads the
//! JDK's `release` file (a tiny `key="value"` text file that every modern JDK
//! ships) and parses `JAVA_VERSION` from it: **zero processes spawned** for the
//! common case. `java -version` is only used as a last resort for exotic JDKs.
//!
//! `discover_javas()` itself always performs the directory walk; callers that
//! need repeat-launch caching should use the memoized `Launcher` path. The
//! launcher memo is invalidated explicitly via `Launcher::invalidate_java_cache`.

use crate::error::{Error, Result};
#[cfg(feature = "java-runtime")]
pub mod runtime;

use crate::util::fs::FileStamp;

#[cfg(feature = "java-runtime")]
pub use runtime::{Provisioner, RuntimePlan};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// A discovered Java installation.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JavaInstall {
    /// Path to the `java` executable.
    pub path: PathBuf,
    /// Java home (`bin/java`'s parent's parent).
    pub home: PathBuf,
    /// Major version (8, 11, 17, 21, 25, …).
    pub major: u32,
    /// Full version string (`21.0.5`).
    pub version: String,
    /// Vendor string from the `release` file, when available.
    pub vendor: Option<String>,
    /// Architecture (`x86_64`, `aarch64`), when available.
    pub arch: Option<String>,
    /// `true` when this is a JRE (no `javac`).
    pub is_jre: bool,
}

impl JavaInstall {
    /// True when this runtime can run a version requiring `required` Java.
    pub fn satisfies(&self, required: u32) -> bool {
        self.major >= required
    }

    /// Distance from the required major version (lower is a better match).
    pub fn fitness(&self, required: u32) -> i64 {
        let major = self.major as i64;
        let req = required as i64;
        if major < req {
            // Unusable, heavily penalised.
            (req - major) * 1000 + 5000
        } else {
            // Prefer the closest newer runtime, then newer-is-safer.
            (major - req) * 10
        }
    }
}

/// Parse a `release` file (`JAVA_VERSION="21.0.5"` style, one key per line).
pub fn parse_release_file(content: &str) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    for line in content.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some((k, v)) = line.split_once('=') {
            let v = v.trim().trim_matches('"').to_string();
            map.insert(k.trim().to_string(), v);
        }
    }
    map
}

/// Parse a Java version string into `(major, normalized)`.
///
/// Handles `1.8.0_402` (legacy), `8`, `17.0.10`, `21.0.5+11-LTS`, `25-ea`.
pub fn parse_java_version(s: &str) -> Option<(u32, String)> {
    let s = s.trim();
    if s.is_empty() {
        return None;
    }
    // Legacy 1.x versions: major is the second component.
    if let Some(rest) = s.strip_prefix("1.") {
        let major: u32 = rest.split(['.', '_', '-', '+']).next()?.parse().ok()?;
        return Some((major, s.to_string()));
    }
    let head = s.split(['.', '_', '-', '+']).next()?;
    let major: u32 = head.parse().ok()?;
    Some((major, s.to_string()))
}

/// Read the version information of a JDK home without spawning a process.
pub fn probe_java_home(home: &Path) -> Option<JavaInstall> {
    // Windows JREs sometimes only have bin/java.exe and no release file.
    let bin = home.join("bin");
    let exe = if cfg!(windows) {
        bin.join("java.exe")
    } else {
        bin.join("java")
    };
    if !exe.is_file() {
        return None;
    }
    let release_path = home.join("release");
    let mut version = None;
    let mut vendor = None;
    let mut arch = None;
    if let Ok(content) = std::fs::read_to_string(&release_path) {
        let map = parse_release_file(&content);
        version = map.get("JAVA_VERSION").cloned();
        vendor = map
            .get("IMPLEMENTOR")
            .cloned()
            .or_else(|| map.get("JAVA_VENDOR").cloned());
        arch = map.get("OS_ARCH").cloned();
    }
    let (major, full) = match version.as_deref().and_then(parse_java_version) {
        Some(v) => v,
        None => {
            // Fallback: execute `java -version` (stderr) — slow, so only here.
            let out = std::process::Command::new(&exe)
                .arg("-version")
                .output()
                .ok()?;
            let text = String::from_utf8_lossy(&out.stderr);
            let first = text.lines().next()?;
            // `openjdk version "21.0.5" 2024-10-15`
            let start = first.find('"')? + 1;
            let end = first[start..].find('"')? + start;
            let v = &first[start..end];
            let (major, full) = parse_java_version(v)?;
            // Vendor heuristic.
            let vendor = first.split_whitespace().next().map(|s| s.to_string());
            (major, full).pipe_vendor(vendor)
        }
    };
    let is_jre = !bin
        .join(if cfg!(windows) { "javac.exe" } else { "javac" })
        .exists();
    Some(JavaInstall {
        path: exe,
        home: home.to_path_buf(),
        major,
        version: full,
        vendor,
        arch,
        is_jre,
    })
}

/// Tiny helper to keep the fallback branch readable.
trait PipeVendor {
    fn pipe_vendor(self, vendor: Option<String>) -> (u32, String);
}

impl PipeVendor for (u32, String) {
    fn pipe_vendor(self, _vendor: Option<String>) -> (u32, String) {
        self
    }
}

/// Candidate Java homes for the current platform, cheapest first.
pub fn candidate_homes() -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = Vec::new();
    let mut push = |p: PathBuf| {
        if !out.contains(&p) {
            out.push(p);
        }
    };

    // 1. Explicit environment variables.
    if let Ok(home) = std::env::var("MCL_JAVA_HOME") {
        push(PathBuf::from(home));
    }
    if let Ok(home) = std::env::var("JAVA_HOME") {
        push(PathBuf::from(home));
    }

    // 2. The JVM running us (if any).
    if let Ok(home) = std::env::var("JAVA_HOME") {
        push(PathBuf::from(home));
    }

    // 3. Platform-specific install locations.
    #[cfg(target_os = "macos")]
    {
        for base in [
            "/Library/Java/JavaVirtualMachines",
            "/System/Library/Java/JavaVirtualMachines",
        ] {
            push_vm_bundles(Path::new(base), &mut push);
        }
        if let Some(home) = std::env::var_os("HOME") {
            let base = PathBuf::from(home).join("Library/Java/JavaVirtualMachines");
            push_vm_bundles(&base, &mut push);
        }
        for app in ["/Applications", "/Applications/Utilities"] {
            if let Ok(rd) = std::fs::read_dir(app) {
                for e in rd.flatten() {
                    let name = e.file_name().to_string_lossy().to_lowercase();
                    if name.contains("jdk")
                        || name.contains("java")
                        || name.contains("temurin")
                        || name.contains("zulu")
                        || name.contains("corretto")
                        || name.contains("graalvm")
                        || name.contains("liberica")
                    {
                        let home = e.path().join("Contents/Home");
                        if home.is_dir() {
                            push(home);
                        }
                    }
                }
            }
        }
        // Homebrew (both Intel and Apple Silicon prefixes).
        for base in ["/opt/homebrew/opt", "/usr/local/opt"] {
            if let Ok(rd) = std::fs::read_dir(base) {
                for e in rd.flatten() {
                    let name = e.file_name().to_string_lossy().to_string();
                    if name.starts_with("openjdk") {
                        let home = e.path().join("libexec/openjdk.jdk/Contents/Home");
                        if home.is_dir() {
                            push(home);
                        }
                    }
                }
            }
        }
    }

    #[cfg(target_os = "linux")]
    {
        for base in [
            "/usr/lib/jvm",
            "/usr/java",
            "/opt/java",
            "/opt/jdk",
            "/usr/local/jdk",
        ] {
            push_jvm_dirs(Path::new(base), &mut push);
        }
        if let Some(home) = std::env::var_os("HOME") {
            push_jvm_dirs(&PathBuf::from(&home).join(".jdks"), &mut push);
            push_jvm_dirs(
                &PathBuf::from(&home).join(".sdkman/candidates/java"),
                &mut push,
            );
            push_jvm_dirs(&PathBuf::from(&home).join(".gradle/jdks"), &mut push);
        }
    }

    #[cfg(target_os = "windows")]
    {
        for base in [
            r"C:\Program Files\Java",
            r"C:\Program Files (x86)\Java",
            r"C:\Program Files\Eclipse Adoptium",
            r"C:\Program Files\Microsoft",
            r"C:\Program Files\Zulu",
            r"C:\Program Files\BellSoft",
            r"C:\Program Files\Amazon Corretto",
            r"C:\Program Files\GraalVM",
        ] {
            push_jvm_dirs(Path::new(base), &mut push);
        }
        for var in ["ProgramFiles", "ProgramFiles(x86)", "LOCALAPPDATA"] {
            if let Some(dir) = std::env::var_os(var) {
                let base = PathBuf::from(dir).join("Programs");
                push_jvm_dirs(&base, &mut push);
            }
        }
        // Where the vanilla launcher and Mojang's runtime installer put JDKs.
        if let Some(dir) = std::env::var_os("LOCALAPPDATA") {
            push_jvm_dirs(
                &PathBuf::from(dir).join(
                    "Packages/Microsoft.4297127D64EC6_8wekyb3d8bbwe/LocalCache/Local/runtime",
                ),
                &mut push,
            );
        }
    }

    // 4. `PATH`.
    if let Ok(path) = std::env::var("PATH") {
        for dir in std::env::split_paths(&path) {
            let home = if dir.file_name().map(|n| n == "bin").unwrap_or(false) {
                dir.parent().map(|p| p.to_path_buf())
            } else {
                None
            };
            if let Some(home) = home {
                push(home);
            }
        }
    }
    out
}

#[cfg(target_os = "macos")]
fn push_vm_bundles(base: &Path, push: &mut impl FnMut(PathBuf)) {
    if let Ok(rd) = std::fs::read_dir(base) {
        for e in rd.flatten() {
            let home = e.path().join("Contents/Home");
            if home.is_dir() {
                push(home);
            }
        }
    }
}

#[cfg(any(target_os = "linux", target_os = "windows"))]
fn push_jvm_dirs(base: &Path, push: &mut impl FnMut(PathBuf)) {
    if let Ok(rd) = std::fs::read_dir(base) {
        for e in rd.flatten() {
            let p = e.path();
            if p.is_dir() {
                push(p.clone());
                // Some vendors nest the home one level deeper.
                let nested = p.join("Contents/Home");
                if nested.is_dir() {
                    push(nested);
                }
            }
        }
    }
}

/// Discover installed Java runtimes, filtered to usable ones.
///
/// Probes homes in parallel with scoped threads: with a dozen JDKs installed this
/// turns ~12 × (several stat calls) into one scheduler round.
pub fn discover_javas() -> Vec<JavaInstall> {
    let homes = candidate_homes();
    if homes.is_empty() {
        return Vec::new();
    }
    let threads = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4)
        .min(homes.len())
        .max(1);
    let mut found: Vec<JavaInstall> = Vec::new();
    if threads == 1 {
        for h in &homes {
            if let Some(j) = probe_java_home(h) {
                found.push(j);
            }
        }
    } else {
        let chunk = homes.len().div_ceil(threads);
        std::thread::scope(|scope| {
            let mut handles = Vec::with_capacity(threads);
            for part in homes.chunks(chunk) {
                handles.push(scope.spawn(move || {
                    part.iter()
                        .filter_map(|h| probe_java_home(h))
                        .collect::<Vec<_>>()
                }));
            }
            for h in handles {
                if let Ok(v) = h.join() {
                    found.extend(v);
                }
            }
        });
    }
    // Deduplicate by real path (symlinked JDKs appear twice on macOS).
    let mut seen = std::collections::HashSet::new();
    found.retain(|j| {
        let key = std::fs::canonicalize(&j.path).unwrap_or_else(|_| j.path.clone());
        seen.insert(key)
    });
    found.sort_by_key(|j| (std::cmp::Reverse(j.major), j.path.clone()));
    found
}

/// Pick the best install for `required_major`, preferring the closest version.
pub fn select_java(javas: &[JavaInstall], required_major: u32) -> Option<&JavaInstall> {
    javas
        .iter()
        .filter(|j| j.satisfies(required_major))
        .min_by_key(|j| j.fitness(required_major))
}

/// Mojang's Java runtime manifest entry for one file.
#[derive(Debug, Clone, Deserialize)]
pub struct RuntimeFile {
    /// `file`, `directory` or `link`.
    #[serde(rename = "type")]
    pub file_type: String,
    /// Executable flag (Unix).
    #[serde(default)]
    pub executable: bool,
    /// Download descriptor when `type == "file"`.
    #[serde(default)]
    pub downloads: Option<RuntimeDownload>,
    /// Symlink target when `type == "link"`.
    #[serde(default)]
    pub target: Option<String>,
}

/// Download descriptor inside the runtime manifest.
#[derive(Debug, Clone, Deserialize)]
pub struct RuntimeDownload {
    /// Raw file descriptor.
    #[serde(default)]
    pub raw: Option<RuntimeRaw>,
}

/// Raw artifact descriptor of a runtime file.
#[derive(Debug, Clone, Deserialize)]
pub struct RuntimeRaw {
    /// SHA-1 hex.
    pub sha1: String,
    /// Size in bytes.
    pub size: u64,
    /// URL.
    pub url: String,
}

/// One Mojang Java runtime component (`java-runtime-gamma`, …).
#[derive(Debug, Clone, Deserialize)]
pub struct RuntimeComponent {
    /// Availability per platform (`mac-os-arm64`, `windows-x64`, …).
    #[serde(default)]
    pub availability: BTreeMap<String, serde_json::Value>,
    /// Files to materialise, keyed by relative path.
    #[serde(default)]
    pub manifest: BTreeMap<String, RuntimeFile>,
    /// Component version descriptor.
    #[serde(default)]
    pub version: Option<serde_json::Value>,
}

/// Platform key used in the Mojang runtime manifest.
pub fn runtime_platform_key() -> &'static str {
    #[cfg(target_os = "macos")]
    {
        if cfg!(target_arch = "aarch64") {
            "mac-os-arm64"
        } else {
            "mac-os"
        }
    }
    #[cfg(target_os = "windows")]
    {
        if cfg!(target_arch = "x86_64") {
            "windows-x64"
        } else if cfg!(target_arch = "aarch64") {
            "windows-arm64"
        } else {
            "windows-x86"
        }
    }
    #[cfg(all(not(target_os = "windows"), not(target_os = "macos")))]
    {
        if cfg!(target_arch = "aarch64") {
            "linux-arm64"
        } else if cfg!(target_arch = "x86") {
            "linux-i386"
        } else {
            "linux"
        }
    }
}

/// Path (relative to the component dir) of the `java` executable.
///
/// macOS Mojang runtimes are real `.jre` bundles: the launcher-visible home is
/// `<component>/jre.bundle/Contents/Home`, not `<component>` itself. Hardcoding
/// `bin/java` here makes provisioning install a runtime it can never detect.
pub fn runtime_java_relpath() -> &'static str {
    #[cfg(windows)]
    {
        "bin/java.exe"
    }
    #[cfg(target_os = "macos")]
    {
        "jre.bundle/Contents/Home/bin/java"
    }
    #[cfg(all(not(windows), not(target_os = "macos")))]
    {
        "bin/java"
    }
}

/// Candidate Java homes inside a component dir, most likely first.
///
/// Older manifests (and flat archive layouts) put `bin/` directly in the
/// component dir; macOS bundles nest it under `jre.bundle/Contents/Home`.
pub fn runtime_home_relpaths() -> &'static [&'static str] {
    #[cfg(target_os = "macos")]
    {
        &["jre.bundle/Contents/Home", ""]
    }
    #[cfg(not(target_os = "macos"))]
    {
        &[""]
    }
}

/// Verify an installed Mojang runtime by checking its `release` file.
///
/// Tries every plausible layout so a runtime installed by an older build (flat
/// `bin/java`) is still recognised after the macOS bundle fix.
pub fn probe_runtime(component_dir: &Path) -> Option<JavaInstall> {
    for rel in runtime_home_relpaths() {
        let home = if rel.is_empty() {
            component_dir.to_path_buf()
        } else {
            component_dir.join(rel)
        };
        if let Some(mut install) = probe_java_home(&home) {
            if install.path.exists() {
                install.home = home;
                return Some(install);
            }
        }
    }
    None
}

/// Cheap check that a runtime directory still looks complete.
pub fn runtime_is_intact(component_dir: &Path) -> bool {
    runtime_home_relpaths().iter().any(|home| {
        let base = if home.is_empty() {
            component_dir.to_path_buf()
        } else {
            component_dir.join(home)
        };
        let rel = if cfg!(windows) {
            "bin/java.exe"
        } else {
            "bin/java"
        };
        matches!(FileStamp::read(&base.join(rel)), Ok(Some(s)) if s.size > 0)
    })
}

/// Errors returned by [`require_java`].
pub fn require_java(javas: &[JavaInstall], required: u32) -> Result<JavaInstall> {
    select_java(javas, required).cloned().ok_or_else(|| {
        Error::JavaNotFound(format!(
            "Minecraft requires Java {required}+, found: {}",
            if javas.is_empty() {
                "no Java installations".to_string()
            } else {
                javas
                    .iter()
                    .map(|j| format!("{} (Java {})", j.path.display(), j.major))
                    .collect::<Vec<_>>()
                    .join(", ")
            }
        ))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_parsing() {
        assert_eq!(
            parse_java_version("1.8.0_402"),
            Some((8, "1.8.0_402".into()))
        );
        assert_eq!(parse_java_version("17.0.10"), Some((17, "17.0.10".into())));
        assert_eq!(
            parse_java_version("21.0.5+11-LTS"),
            Some((21, "21.0.5+11-LTS".into()))
        );
        assert_eq!(parse_java_version("25-ea"), Some((25, "25-ea".into())));
        assert_eq!(parse_java_version(""), None);
    }

    #[test]
    fn release_file_parsing() {
        let content = r#"
IMPLEMENTOR="Eclipse Adoptium"
JAVA_VERSION="21.0.5"
OS_ARCH="aarch64"
"#;
        let map = parse_release_file(content);
        assert_eq!(map["JAVA_VERSION"], "21.0.5");
        assert_eq!(map["OS_ARCH"], "aarch64");
    }

    #[test]
    fn selection_prefers_closest() {
        let mk = |major: u32| JavaInstall {
            path: PathBuf::from(format!("/j/{major}/bin/java")),
            home: PathBuf::from(format!("/j/{major}")),
            major,
            version: format!("{major}.0"),
            vendor: None,
            arch: None,
            is_jre: false,
        };
        let javas = vec![mk(8), mk(17), mk(21), mk(25)];
        assert_eq!(select_java(&javas, 17).unwrap().major, 17);
        assert_eq!(select_java(&javas, 18).unwrap().major, 21);
        assert_eq!(select_java(&javas, 25).unwrap().major, 25);
        assert!(select_java(&javas, 30).is_none());
        assert!(require_java(&javas, 30).is_err());
    }

    #[test]
    fn runtime_keys_are_nonempty() {
        assert!(!runtime_platform_key().is_empty());
        assert!(
            runtime_java_relpath().ends_with("bin/java")
                || runtime_java_relpath().ends_with("bin/java.exe")
        );
        assert!(runtime_home_relpaths().iter().any(|p| p.is_empty()));
    }

    #[test]
    fn macos_runtime_bundle_layout_is_probed() {
        // Simulate the real Mojang macOS layout: <component>/jre.bundle/Contents/Home.
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("jre.bundle/Contents/Home");
        std::fs::create_dir_all(home.join("bin")).unwrap();
        std::fs::write(home.join("bin/java"), b"#!/bin/sh\n").unwrap();
        std::fs::write(home.join("release"), "JAVA_VERSION=\"25.0.1\"\n").unwrap();
        // Only meaningful where the bundle layout is one of the candidates.
        if runtime_home_relpaths().contains(&"jre.bundle/Contents/Home") {
            let found = probe_runtime(dir.path()).expect("bundle layout must be detected");
            assert_eq!(found.major, 25);
            assert!(runtime_is_intact(dir.path()));
        }
    }
}
