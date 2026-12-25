//! Rule evaluation and platform detection.
//!
//! Mojang's version metadata gates libraries and arguments with `rules` arrays.
//! Getting this wrong breaks every non-trivial version, so the evaluator here is
//! a direct, tested transcription of the official launcher semantics:
//!
//! * rules are evaluated in order; the **last** matching rule decides,
//! * an empty rule list means "allowed",
//! * `os.version` is a **regex** matched against the OS version string,
//! * `os.arch` is matched against the JVM architecture (`x86`, `x86_64`, `arm64`),
//! * `features` are keyed by launcher-provided capabilities (demo mode, custom
//!   resolution, quick play support, …).

use serde::{Deserialize, Serialize};

/// Operating system family as used in `rules[].os.name`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum OsName {
    /// Microsoft Windows.
    Windows,
    /// Apple macOS.
    Osx,
    /// Linux.
    Linux,
    /// Anything else.
    Unknown,
}

impl OsName {
    /// Detected OS of the running process.
    pub const fn current() -> Self {
        #[cfg(target_os = "windows")]
        {
            OsName::Windows
        }
        #[cfg(target_os = "macos")]
        {
            OsName::Osx
        }
        #[cfg(all(not(target_os = "windows"), not(target_os = "macos")))]
        {
            OsName::Linux
        }
    }

    /// The string Mojang uses in metadata.
    pub const fn as_str(self) -> &'static str {
        match self {
            OsName::Windows => "windows",
            OsName::Osx => "osx",
            OsName::Linux => "linux",
            OsName::Unknown => "unknown",
        }
    }

    /// Parse from metadata; unknown values are preserved as `Unknown`.
    pub fn parse(s: &str) -> Self {
        match s {
            "windows" => OsName::Windows,
            "osx" => OsName::Osx,
            "linux" => OsName::Linux,
            _ => OsName::Unknown,
        }
    }
}

/// JVM architecture as used in `rules[].os.arch`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Arch {
    /// 32-bit x86.
    X86,
    /// 64-bit x86.
    X86_64,
    /// 64-bit ARM.
    Arm64,
    /// 32-bit ARM.
    Arm32,
    /// Anything else.
    Unknown,
}

impl Arch {
    /// Detected architecture of the running process.
    pub const fn current() -> Self {
        #[cfg(target_arch = "x86")]
        {
            Arch::X86
        }
        #[cfg(target_arch = "x86_64")]
        {
            Arch::X86_64
        }
        #[cfg(target_arch = "aarch64")]
        {
            Arch::Arm64
        }
        #[cfg(target_arch = "arm")]
        {
            Arch::Arm32
        }
        #[cfg(not(any(
            target_arch = "x86",
            target_arch = "x86_64",
            target_arch = "aarch64",
            target_arch = "arm"
        )))]
        {
            Arch::Unknown
        }
    }

    /// The string Mojang uses in metadata.
    pub const fn as_str(self) -> &'static str {
        match self {
            Arch::X86 => "x86",
            Arch::X86_64 => "x86_64",
            Arch::Arm64 => "arm64",
            Arch::Arm32 => "arm",
            Arch::Unknown => "unknown",
        }
    }

    /// Parse from metadata (`arm64` and `aarch64` are both accepted).
    pub fn parse(s: &str) -> Self {
        match s {
            "x86" | "i386" | "i686" => Arch::X86,
            "x86_64" | "amd64" => Arch::X86_64,
            "arm64" | "aarch64" => Arch::Arm64,
            "arm" | "arm32" => Arch::Arm32,
            _ => Arch::Unknown,
        }
    }

    /// Mojang's bitness for this architecture (used in library `natives` names).
    pub const fn bits(self) -> u8 {
        match self {
            Arch::X86 | Arch::Arm32 => 32,
            _ => 64,
        }
    }
}

/// The platform a launch targets (usually [`Platform::current`]).
#[derive(Debug, Clone)]
pub struct Platform {
    /// OS family.
    pub os: OsName,
    /// CPU architecture.
    pub arch: Arch,
    /// OS version string used for regex matching (e.g. `10.0`, `14.2.1`).
    pub os_version: String,
}

impl Platform {
    /// Detect the current platform.
    pub fn current() -> Self {
        Self {
            os: OsName::current(),
            arch: Arch::current(),
            os_version: os_version_string(),
        }
    }

    /// Build a platform explicitly (used by tests and cross-target installs).
    pub fn new(os: OsName, arch: Arch, os_version: impl Into<String>) -> Self {
        Self {
            os,
            arch,
            os_version: os_version.into(),
        }
    }
}

/// Best-effort OS version string, without spawning a process.
fn os_version_string() -> String {
    #[cfg(target_os = "macos")]
    {
        // `uname -r` equivalent via sysctl would need libc; use the file that the
        // kernel exposes. Fall back to a permissive default.
        if let Ok(s) = std::fs::read_to_string("/System/Library/CoreServices/SystemVersion.plist") {
            if let Some(v) = plist_value(&s, "ProductVersion") {
                return v;
            }
        }
        "14.0".to_string()
    }
    #[cfg(target_os = "windows")]
    {
        // NT 10.0 covers Windows 10 and 11; Mojang rules rely on the major version.
        "10.0".to_string()
    }
    #[cfg(all(not(target_os = "windows"), not(target_os = "macos")))]
    {
        if let Ok(s) = std::fs::read_to_string("/proc/sys/kernel/osrelease") {
            return s.trim().to_string();
        }
        std::env::consts::OS.to_string()
    }
}

#[cfg(target_os = "macos")]
fn plist_value(xml: &str, key: &str) -> Option<String> {
    let needle = format!("<key>{key}</key>");
    let start = xml.find(&needle)? + needle.len();
    let rest = &xml[start..];
    let s = rest.find("<string>")? + "<string>".len();
    let e = rest.find("</string>")?;
    Some(rest[s..e].trim().to_string())
}

/// Launcher capabilities exposed to `rules[].features`.
#[derive(Debug, Clone, Default)]
pub struct Features {
    /// `is_demo_user`
    pub is_demo_user: bool,
    /// `has_custom_resolution`
    pub has_custom_resolution: bool,
    /// `has_quick_plays_support`
    pub has_quick_plays_support: bool,
    /// `is_quick_play_singleplayer`
    pub is_quick_play_singleplayer: bool,
    /// `is_quick_play_multiplayer`
    pub is_quick_play_multiplayer: bool,
    /// `is_quick_play_realms`
    pub is_quick_play_realms: bool,
}

impl Features {
    /// Look up a feature flag by its metadata name.
    /// Unknown features evaluate to `false` (required by the spec).
    pub fn get(&self, name: &str) -> Option<bool> {
        Some(match name {
            "is_demo_user" => self.is_demo_user,
            "has_custom_resolution" => self.has_custom_resolution,
            "has_quick_plays_support" => self.has_quick_plays_support,
            "is_quick_play_singleplayer" => self.is_quick_play_singleplayer,
            "is_quick_play_multiplayer" => self.is_quick_play_multiplayer,
            "is_quick_play_realms" => self.is_quick_play_realms,
            _ => return None,
        })
    }
}

/// One entry of a `rules` array.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Rule {
    /// `allow` or `disallow`.
    pub action: String,
    /// Optional OS constraint.
    #[serde(default)]
    pub os: Option<OsRule>,
    /// Optional feature constraints.
    #[serde(default)]
    pub features: Option<std::collections::BTreeMap<String, bool>>,
}

/// Numeric bounds used by `os.versionRange` (newer Mojang metadata, 26.x+).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VersionRange {
    /// Inclusive lower bound (`10.0.17134`).
    #[serde(default)]
    pub min: Option<String>,
    /// Inclusive upper bound.
    #[serde(default)]
    pub max: Option<String>,
}

/// A version expression compiled once when metadata is loaded.
#[derive(Debug, Clone)]
pub struct VersionPattern(std::sync::Arc<regex::Regex>);

impl std::str::FromStr for VersionPattern {
    type Err = crate::Error;

    fn from_str(pattern: &str) -> crate::Result<Self> {
        regex::Regex::new(pattern)
            .map(|regex| Self(regex.into()))
            .map_err(|err| {
                crate::Error::InvalidVersion(format!("invalid os.version pattern: {err}"))
            })
    }
}

impl VersionPattern {
    /// Original pattern as written in the version document.
    pub fn as_str(&self) -> &str {
        self.0.as_str()
    }
}

impl Serialize for VersionPattern {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for VersionPattern {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        String::deserialize(deserializer)?
            .parse()
            .map_err(serde::de::Error::custom)
    }
}

/// The `os` object inside a rule.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OsRule {
    /// `windows` | `osx` | `linux`
    #[serde(default)]
    pub name: Option<String>,
    /// Validated expression applied to the supplied OS version.
    #[serde(default)]
    pub version: Option<VersionPattern>,
    /// `x86` | `x86_64` | `arm64` | `arm`
    #[serde(default)]
    pub arch: Option<String>,
    /// Inclusive numeric range for the OS version (`versionRange`).
    #[serde(default, rename = "versionRange")]
    pub version_range: Option<VersionRange>,
}

impl Rule {
    /// Evaluate this single rule against the platform and features.
    pub fn matches(&self, platform: &Platform, features: &Features) -> bool {
        if let Some(os) = &self.os {
            if let Some(name) = &os.name {
                if OsName::parse(name) != platform.os {
                    return false;
                }
            }
            if let Some(arch) = &os.arch {
                if Arch::parse(arch) != platform.arch {
                    return false;
                }
            }
            if let Some(version) = &os.version {
                if !version.0.is_match(&platform.os_version) {
                    return false;
                }
            }
            if let Some(range) = &os.version_range {
                if !version_in_range(&platform.os_version, range) {
                    return false;
                }
            }
        }
        if let Some(features_req) = &self.features {
            for (key, want) in features_req {
                match features.get(key) {
                    Some(have) if have == *want => {}
                    // Unknown feature keys must make the rule not match.
                    _ => return false,
                }
            }
        }
        true
    }
}

/// Evaluate a full rules array. Empty rules ⇒ allowed.
pub fn rules_allow(rules: &[Rule], platform: &Platform, features: &Features) -> bool {
    if rules.is_empty() {
        return true;
    }
    let mut allowed = false;
    for rule in rules {
        if rule.matches(platform, features) {
            allowed = rule.action == "allow";
        }
    }
    allowed
}

/// Parse a dotted version into numeric components (`1.8.0_402` → `[1, 8, 0, 402]`).
fn version_key(v: &str) -> Vec<u64> {
    let mut out: Vec<u64> = v
        .split(|c: char| !c.is_ascii_digit())
        .filter(|s| !s.is_empty())
        .map(|s| s.parse().unwrap_or(0))
        .collect();
    // `10.0` and `10.0.0` are the same version.
    while out.len() > 1 && out.last() == Some(&0) {
        out.pop();
    }
    out
}

/// `os.versionRange` is an inclusive numeric range.
fn version_in_range(actual: &str, range: &VersionRange) -> bool {
    let a = version_key(actual);
    if let Some(min) = range.min.as_deref() {
        if a < version_key(min) {
            return false;
        }
    }
    if let Some(max) = range.max.as_deref() {
        if a > version_key(max) {
            return false;
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    fn osx() -> Platform {
        Platform::new(OsName::Osx, Arch::Arm64, "14.2.1")
    }
    fn win() -> Platform {
        Platform::new(OsName::Windows, Arch::X86_64, "10.0")
    }

    #[test]
    fn empty_rules_allow() {
        assert!(rules_allow(&[], &osx(), &Features::default()));
    }

    #[test]
    fn allow_os_specific() {
        let rules: Vec<Rule> =
            serde_json::from_str(r#"[{"action":"allow","os":{"name":"osx"}}]"#).unwrap();
        assert!(rules_allow(&rules, &osx(), &Features::default()));
        assert!(!rules_allow(&rules, &win(), &Features::default()));
    }

    #[test]
    fn disallow_wins_when_last() {
        let rules: Vec<Rule> = serde_json::from_str(
            r#"[{"action":"allow"},{"action":"disallow","os":{"name":"osx"}}]"#,
        )
        .unwrap();
        assert!(!rules_allow(&rules, &osx(), &Features::default()));
        assert!(rules_allow(&rules, &win(), &Features::default()));
    }

    #[test]
    fn arch_and_version() {
        let rules: Vec<Rule> =
            serde_json::from_str(r#"[{"action":"allow","os":{"arch":"x86"}}]"#).unwrap();
        assert!(!rules_allow(&rules, &osx(), &Features::default()));
        let v: Vec<Rule> =
            serde_json::from_str(r#"[{"action":"allow","os":{"version":"^10\\."}}]"#).unwrap();
        assert!(rules_allow(&v, &win(), &Features::default()));
    }

    #[test]
    fn features_gate() {
        let rules: Vec<Rule> =
            serde_json::from_str(r#"[{"action":"allow","features":{"is_demo_user":true}}]"#)
                .unwrap();
        let mut f = Features::default();
        assert!(!rules_allow(&rules, &osx(), &f));
        f.is_demo_user = true;
        assert!(rules_allow(&rules, &osx(), &f));
    }

    #[test]
    fn compiled_patterns_round_trip_and_match() {
        for (pattern, input, expected) in [
            (r"^(10|11)\.[0-9]{1,2}$", "10.12", true),
            (r"^(10|11)\.[0-9]{1,2}$", "10.120", false),
            (r"\bbuild\b\s+\S+$", "os build β", true),
            (r"\bbuild\b\s+\S+$", "rebuild 2", false),
            (r"^\w+\.\d+$", "系统.１２", true),
            (r"^a\*b\+c\?\$$", "a*b+c?$", true),
            (r"^a\*b\+c\?\$$", "aaaabcc", false),
            (r"^10\.*$", "10..", true),
            (r"^10\.*$", "10abc", false),
        ] {
            let raw = serde_json::json!({"action":"allow","os":{"version":pattern}});
            let rule: Rule = serde_json::from_value(raw).unwrap();
            let platform = Platform::new(OsName::Linux, Arch::Arm64, input);
            assert_eq!(
                rule.matches(&platform, &Features::default()),
                expected,
                "{pattern}"
            );
            assert_eq!(
                serde_json::to_value(rule).unwrap()["os"]["version"],
                pattern
            );
        }
    }

    #[test]
    fn invalid_patterns_fail_before_rule_evaluation() {
        for metadata in [
            br#"{"id":"x","libraries":[{"name":"g:a:1","rules":[{"action":"allow","os":{"version":"["}}]}]}"#.as_slice(),
            br#"{"id":"x","arguments":{"jvm":[{"value":"-X","rules":[{"action":"allow","os":{"version":"("}}]}]}}"#,
        ] {
            let err = crate::version::parse_version(metadata).unwrap_err();
            assert!(err.to_string().contains("os.version"), "{err}");
        }
        assert!(r"a{3,1}".parse::<VersionPattern>().is_err());
    }

    #[test]
    fn arch_parse() {
        assert_eq!(Arch::parse("aarch64"), Arch::Arm64);
        assert_eq!(Arch::parse("x86_64"), Arch::X86_64);
        assert_eq!(Arch::parse("wat"), Arch::Unknown);
        assert_eq!(Arch::Arm64.bits(), 64);
    }
}
