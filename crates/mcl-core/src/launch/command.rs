//! JVM command-line construction.
//!
//! This module is the "slowest 100 µs" of a launch: it expands every argument,
//! dedupes the classpath, chooses a Java runtime, applies the recommended JVM
//! flags and produces a [`CommandSpec`] that can either be executed or printed.
//!
//! # Argument ordering
//!
//! The JVM accepts options in any order, but two orderings matter:
//!
//! * **before `-jar`/main class**: `-cp` must precede the main class;
//! * **after the main class**: everything is a *game* argument and is passed to
//!   `Main`, so `-Xmx` placed after the main class would break.
//!
//! The user-supplied JVM arguments are inserted **after** the launcher's defaults,
//! so a user can override `-Xmx` (later wins) but cannot accidentally drop the
//! classpath.

use crate::domain::GameSession;
use crate::error::Result;
use crate::paths::GamePaths;
use crate::resolve::{
    LaunchPlan, build_placeholders_for, ensure_jvm_defaults, evaluate_launch_arguments,
    join_classpath,
};
use crate::version::ResolvedVersion;
use crate::version::model::LoggingClient;
use crate::version::rules::{Features, Platform};
use std::path::{Path, PathBuf};

/// JVM tuning knobs exposed to front-ends.
#[derive(Debug, Clone, Default)]
pub struct JavaOptions {
    /// Initial heap (`-Xms`), in MiB.
    pub min_memory_mb: Option<u32>,
    /// Maximum heap (`-Xmx`), in MiB.
    pub max_memory_mb: Option<u32>,
    /// Extra JVM arguments placed **last** (user precedence).
    pub extra_jvm_args: Vec<String>,
    /// Garbage collector choice (`None` → JVM default for that version).
    pub gc: GcChoice,
    /// Pre-touch the heap (`-XX:+AlwaysPreTouch`).
    pub always_pre_touch: bool,
    /// Environment variables for the child.
    pub env: Vec<(String, String)>,
    /// Working directory override.
    pub working_dir: Option<PathBuf>,
}

/// Garbage collector presets.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum GcChoice {
    /// Let the JVM decide (G1 on modern JDKs, Parallel on Java 8).
    #[default]
    Default,
    /// G1 (best general choice for client-side Minecraft ≥ 9).
    G1,
    /// ZGC generational (huge heaps, low pauses; needs ≥ 17/21+).
    Zgc,
    /// Shenandoah (large heaps, JDK builds with Shenandoah).
    Shenandoah,
    /// Serial (tiny heap / ancient versions).
    Serial,
}

impl GcChoice {
    /// JVM flags for this collector, according to the Java major version.
    pub fn flags(self, java_major: u32) -> Vec<String> {
        match self {
            GcChoice::Default => Vec::new(),
            GcChoice::G1 => vec!["-XX:+UseG1GC".to_string()],
            GcChoice::Zgc => {
                if java_major >= 21 {
                    vec!["-XX:+UseZGC".to_string(), "-XX:+ZGenerational".to_string()]
                } else if java_major >= 17 {
                    vec!["-XX:+UseZGC".to_string()]
                } else {
                    Vec::new()
                }
            }
            GcChoice::Shenandoah => vec!["-XX:+UseShenandoahGC".to_string()],
            GcChoice::Serial => vec!["-XX:+UseSerialGC".to_string()],
        }
    }
}

/// Recommended maximum heap for a machine with `total_mb` of RAM.
///
/// Conservative on purpose: the game, the JVM itself, the driver and the OS all
/// share RAM. Values follow the community consensus (and the auto-configuration in
/// HMCL/PCL2): ~1/4 of physical memory, clamped to [1 GiB, 8 GiB] for unmodded
/// play; modpacks get up to 12 GiB when the machine can afford it.
pub fn recommended_max_heap_mb(total_mb: u64, modded: bool) -> u32 {
    let quarter = (total_mb / 4) as u32;
    let floor = 1024u32;
    let cap = if modded { 12 * 1024 } else { 8 * 1024 };
    quarter.clamp(floor, cap)
}

/// Total physical memory in MiB (best effort, no dependency).
pub fn total_memory_mb() -> u64 {
    #[cfg(target_os = "linux")]
    {
        if let Ok(s) = std::fs::read_to_string("/proc/meminfo") {
            for line in s.lines() {
                if let Some(rest) = line.strip_prefix("MemTotal:") {
                    let kb: u64 = rest
                        .split_whitespace()
                        .next()
                        .and_then(|v| v.parse().ok())
                        .unwrap_or(0);
                    return kb / 1024;
                }
            }
        }
        8192
    }
    #[cfg(target_os = "macos")]
    {
        // sysctl is the only portable source without libc; `hw.memsize` is cheap.
        std::process::Command::new("sysctl")
            .args(["-n", "hw.memsize"])
            .output()
            .ok()
            .and_then(|o| String::from_utf8(o.stdout).ok())
            .and_then(|s| s.trim().parse::<u64>().ok())
            .map(|b| b / (1024 * 1024))
            .unwrap_or(8192)
    }
    #[cfg(target_os = "windows")]
    {
        std::process::Command::new("wmic")
            .args(["ComputerSystem", "get", "TotalPhysicalMemory"])
            .output()
            .ok()
            .and_then(|o| String::from_utf8(o.stdout).ok())
            .and_then(|s| s.lines().nth(1).and_then(|l| l.trim().parse::<u64>().ok()))
            .map(|b| b / (1024 * 1024))
            .unwrap_or(8192)
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
    {
        8192
    }
}

/// The final, executable launch specification.
#[derive(Debug, Clone)]
pub struct CommandSpec {
    /// Java executable.
    pub java: PathBuf,
    /// Full argument vector (excluding the executable).
    pub args: Vec<String>,
    /// Working directory.
    pub working_dir: PathBuf,
    /// Environment variables.
    pub env: Vec<(String, String)>,
    /// Version id (for logging/telemetry).
    pub version_id: String,
}

impl CommandSpec {
    /// Render as a shell-ish string (for logs and bug reports).
    pub fn to_display_string(&self) -> String {
        let mut s = String::new();
        s.push_str(&self.java.to_string_lossy());
        for a in &self.args {
            s.push(' ');
            if a.contains(' ') {
                s.push('"');
                s.push_str(a);
                s.push('"');
            } else {
                s.push_str(a);
            }
        }
        s
    }

    /// Total length of the command line in bytes, which matters on Windows
    /// (32 767 character limit) and macOS (`ARG_MAX`, usually 1 MiB).
    pub fn command_line_len(&self) -> usize {
        let mut n = self.java.as_os_str().len();
        for a in &self.args {
            n += a.len() + 1;
        }
        n
    }

    /// Platform command-line limit in bytes (best effort; Windows: UTF-16 chars
    /// converted to bytes, rounded down conservatively).
    pub fn platform_limit() -> usize {
        if cfg!(windows) { 32_767 } else { 1024 * 1024 }
    }

    /// True when the command line is close to the platform limit.
    pub fn exceeds_safe_length(&self) -> bool {
        self.command_line_len() > Self::platform_limit() * 9 / 10
    }
}

/// Build the complete command for launching `version`.
#[allow(clippy::too_many_arguments)]
pub fn build_plan(
    version: &ResolvedVersion,
    paths: &GamePaths,
    platform: &Platform,
    features: &Features,
    session: &GameSession,
    java: &Path,
    java_major: u32,
    options: &JavaOptions,
    log_config: Option<(&LoggingClient, &Path)>,
) -> Result<LaunchPlan> {
    build_plan_with_placeholders(
        version,
        paths,
        platform,
        features,
        session,
        java,
        java_major,
        options,
        log_config,
        &[],
    )
}

/// Like [`build_plan`], with extra placeholder values.
///
/// `extra_placeholders` supplies the optional keys the version metadata uses in
/// feature-gated arguments (`resolution_width`, `quickPlaySingleplayer`, …).
#[allow(clippy::too_many_arguments)]
pub fn build_plan_with_placeholders(
    version: &ResolvedVersion,
    paths: &GamePaths,
    platform: &Platform,
    features: &Features,
    session: &GameSession,
    java: &Path,
    java_major: u32,
    options: &JavaOptions,
    log_config: Option<(&LoggingClient, &Path)>,
    extra_placeholders: &[(String, String)],
) -> Result<LaunchPlan> {
    let classpath = version.classpath(paths, platform, features)?;
    build_plan_with_classpath(
        version,
        paths,
        platform,
        features,
        session,
        java,
        java_major,
        options,
        log_config,
        extra_placeholders,
        classpath,
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn build_plan_with_classpath(
    version: &ResolvedVersion,
    paths: &GamePaths,
    platform: &Platform,
    features: &Features,
    session: &GameSession,
    java: &Path,
    java_major: u32,
    options: &JavaOptions,
    log_config: Option<(&LoggingClient, &Path)>,
    extra_placeholders: &[(String, String)],
    classpath: Vec<PathBuf>,
) -> Result<LaunchPlan> {
    let game_dir = options
        .working_dir
        .clone()
        .unwrap_or_else(|| paths.root.clone());
    let natives_dir = paths.version_natives_dir(&version.id);
    let assets_index = version.asset_index_id();

    let classpath_string = join_classpath(&classpath, platform.os);
    let placeholders = build_placeholders_for(
        platform.os,
        version,
        paths,
        &game_dir,
        &assets_index,
        session,
        crate::BRAND,
        crate::VERSION,
        &natives_dir,
        &classpath_string,
        extra_placeholders,
    );

    let (game_args, mut jvm_args) =
        evaluate_launch_arguments(version, platform, features, &placeholders);

    // Heap and GC defaults, before metadata-provided JVM args so the metadata
    // can still override them (Forge sometimes does).
    let mut defaults: Vec<String> = Vec::new();
    if let Some(min) = options.min_memory_mb {
        defaults.push(format!("-Xms{min}M"));
    }
    if let Some(max) = options.max_memory_mb {
        defaults.push(format!("-Xmx{max}M"));
    }
    defaults.extend(options.gc.flags(java_major));
    if options.always_pre_touch {
        defaults.push("-XX:+AlwaysPreTouch".to_string());
    }
    if !defaults.is_empty() {
        defaults.extend(std::mem::take(&mut jvm_args));
        jvm_args = defaults;
    }

    // Mojang's launcher-side JVM defaults (`arguments.default-user-jvm`, 26.x+).
    // These are *defaults*: any explicit user choice wins, and they must not
    // silently replace the heap/GC flags the caller asked for.
    for arg in crate::version::arguments::evaluate_default_user_jvm(
        version.arguments.as_ref(),
        platform,
        features,
        &placeholders,
    ) {
        if user_overrides(&arg, options) {
            continue;
        }
        jvm_args.push(arg);
    }

    // Logging configuration (`-Dlog4j.configurationFile=…`).
    if let Some((logging, config_path)) = log_config {
        let arg = logging
            .argument
            .replace("${path}", &config_path.to_string_lossy());
        jvm_args.push(arg);
    }

    // User arguments last so they can override everything above.
    jvm_args.extend(options.extra_jvm_args.iter().cloned());

    ensure_jvm_defaults(&mut jvm_args, &natives_dir, &classpath_string);

    let env = options.env.clone();

    Ok(LaunchPlan {
        target_os: platform.os,
        java: java.to_path_buf(),
        jvm_args,
        main_class: version.main_class.clone(),
        game_args,
        classpath,
        natives_dir,
        game_dir,
        env,
        version_id: version.id.clone(),
    })
}

/// True when `arg` would override a choice the caller made explicitly.
fn user_overrides(arg: &str, options: &JavaOptions) -> bool {
    if arg.starts_with("-Xmx") && options.max_memory_mb.is_some() {
        return true;
    }
    if arg.starts_with("-Xms") && options.min_memory_mb.is_some() {
        return true;
    }
    if arg.starts_with("-XX:+Use") && arg.ends_with("GC") && options.gc != GcChoice::Default {
        return true;
    }
    false
}

/// Convert a [`LaunchPlan`] into an executable [`CommandSpec`].
pub fn to_command_spec(plan: LaunchPlan) -> CommandSpec {
    let args = plan.command_args();
    CommandSpec {
        java: plan.java,
        args,
        working_dir: plan.game_dir,
        env: plan.env,
        version_id: plan.version_id,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classpath_and_placeholders_follow_target_platform() {
        use crate::version::{self, Arch, OsName};
        let json = version::parse_version(
            br#"{
            "id":"test","mainClass":"Main","libraries":[{"name":"g:a:1"}],
            "arguments":{"jvm":["-Dsep=${classpath_separator}","-cp","${classpath}"]}
        }"#,
        )
        .unwrap();
        let resolved = version::merge_chain(&[("test".into(), json)]).unwrap();
        for (os, sep) in [
            (OsName::Windows, ";"),
            (OsName::Linux, ":"),
            (OsName::Osx, ":"),
        ] {
            let plan = build_plan(
                &resolved,
                &GamePaths::new("game"),
                &Platform::new(os, Arch::X86_64, ""),
                &Features::default(),
                &GameSession::offline("Alex"),
                Path::new("java"),
                21,
                &JavaOptions::default(),
                None,
            )
            .unwrap();
            assert!(plan.jvm_args.contains(&format!("-Dsep={sep}")));
            let cp = plan.classpath_string();
            assert!(cp.contains(&format!(".jar{sep}")));
            assert!(plan.jvm_args.contains(&cp));
        }
    }

    #[test]
    fn heap_recommendation_is_clamped() {
        assert_eq!(recommended_max_heap_mb(4 * 1024, false), 1024);
        assert_eq!(recommended_max_heap_mb(16 * 1024, false), 4096);
        assert_eq!(recommended_max_heap_mb(64 * 1024, false), 8 * 1024);
        assert_eq!(recommended_max_heap_mb(64 * 1024, true), 12 * 1024);
    }

    #[test]
    fn gc_flags_by_version() {
        assert!(GcChoice::Zgc.flags(17).contains(&"-XX:+UseZGC".to_string()));
        assert!(
            GcChoice::Zgc
                .flags(21)
                .contains(&"-XX:+ZGenerational".to_string())
        );
        assert!(GcChoice::Zgc.flags(8).is_empty());
        assert_eq!(GcChoice::G1.flags(21), vec!["-XX:+UseG1GC"]);
    }

    #[test]
    fn command_length_accounting() {
        let spec = CommandSpec {
            java: PathBuf::from("/usr/bin/java"),
            args: vec!["-Xmx2G".into(), "-cp".into(), "a:b:c".into()],
            working_dir: PathBuf::from("/mc"),
            env: vec![],
            version_id: "1.21".into(),
        };
        assert!(spec.command_line_len() > 4 + 5 + 3 + 5 + 1);
        assert!(!spec.exceeds_safe_length());
    }
}
