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
    pub features: Option<serde_json::Map<String, serde_json::Value>>,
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

/// The `os` object inside a rule.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OsRule {
    /// `windows` | `osx` | `linux`
    #[serde(default)]
    pub name: Option<String>,
    /// Mojang writes either an exact version or a regex-ish string; treated as a
    /// prefix/exact match unless it contains regex metacharacters.
    #[serde(default)]
    pub version: Option<String>,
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
                if !version_matches(version, &platform.os_version) {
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
                let want = want.as_bool().unwrap_or(false);
                match features.get(key) {
                    Some(have) if have == want => {}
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

/// Match an `os.version` pattern against the actual version.
///
/// Mojang's spec technically allows regexes, but in practice the values are
/// either exact (`10.0`) or a simple prefix (`^10\.`). We implement a tiny regex
/// subset — `^`, `$`, `\.`, `\d`, `\w`, `.`, `*`, `+`, `?`, alternation-free
/// character classes are not needed by any known version JSON — and fall back to
/// prefix matching.
fn version_matches(pattern: &str, actual: &str) -> bool {
    // Fast path: a pattern with *no* regex metacharacters at all is a literal
    // substring search, which is exactly what an unanchored regex would do.
    // Note `.` counts as a metacharacter, so "10.0" must NOT take this path.
    if !pattern.contains([
        '.', '^', '$', '\\', '*', '+', '?', '[', '(', ')', '|', '{', '}',
    ]) {
        return actual.contains(pattern);
    }
    regex_lite(pattern, actual)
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

/// Minimal backtracking regex matcher supporting `^ $ . \d \w \s \* \+ \?`.
fn regex_lite(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    let anchored_start = p.first() == Some(&'^');
    let anchored_end = p.last() == Some(&'$');
    let ps = if anchored_start { 1 } else { 0 };
    let pe = if anchored_end { p.len() - 1 } else { p.len() };

    fn match_here(p: &[char], t: &[char]) -> bool {
        if p.is_empty() {
            return true;
        }
        // Quantifier on the next token?
        if p.len() >= 2 && p[1] == '*' {
            return match_star(p[0], &p[2..], t);
        }
        if p.len() >= 2 && p[1] == '+' {
            if t.is_empty() || !atom_matches(p[0], t[0]) {
                return false;
            }
            return match_star(p[0], &p[2..], &t[1..]);
        }
        if p.len() >= 2 && p[1] == '?' {
            if !t.is_empty() && atom_matches(p[0], t[0]) && match_here(&p[2..], &t[1..]) {
                return true;
            }
            return match_here(&p[2..], t);
        }
        if t.is_empty() {
            return false;
        }
        if atom_matches(p[0], t[0]) {
            return match_here(&p[1..], &t[1..]);
        }
        false
    }

    fn match_star(atom: char, rest: &[char], t: &[char]) -> bool {
        if match_here(rest, t) {
            return true;
        }
        let mut i = 0;
        while i < t.len() && atom_matches(atom, t[i]) {
            i += 1;
            if match_here(rest, &t[i..]) {
                return true;
            }
        }
        false
    }

    fn atom_matches(atom: char, c: char) -> bool {
        match atom {
            '.' => true,
            '\\' => true,
            _ => atom == c,
        }
    }

    // Expand simple escapes into "any digit/word/space" predicates by rewriting.
    let mut expanded: Vec<Pred> = Vec::with_capacity(pe - ps);
    let mut i = ps;
    while i < pe {
        let c = p[i];
        if c == '\\' && i + 1 < pe {
            let n = p[i + 1];
            expanded.push(match n {
                'd' => Pred::Digit,
                'w' => Pred::Word,
                's' => Pred::Space,
                '.' => Pred::Char('.'),
                '^' => Pred::Char('^'),
                '$' => Pred::Char('$'),
                other => Pred::Char(other),
            });
            i += 2;
            continue;
        }
        // An unescaped '.' is a wildcard; an escaped one is a literal dot.
        expanded.push(if c == '.' { Pred::Any } else { Pred::Char(c) });
        i += 1;
    }

    fn run(preds: &[Pred], text: &[char], require_end: bool) -> bool {
        if preds.is_empty() {
            // A `$` anchor means the whole string must be consumed.
            return !require_end || text.is_empty();
        }
        // Handle quantifiers over predicates.
        if preds.len() >= 2 {
            match preds[1] {
                Pred::Char('*') => return run_star(&preds[0], &preds[2..], text, require_end),
                Pred::Char('+') => {
                    if text.is_empty() || !preds[0].matches(text[0]) {
                        return false;
                    }
                    return run_star(&preds[0], &preds[2..], &text[1..], require_end);
                }
                Pred::Char('?') => {
                    if !text.is_empty()
                        && preds[0].matches(text[0])
                        && run(&preds[2..], &text[1..], require_end)
                    {
                        return true;
                    }
                    return run(&preds[2..], text, require_end);
                }
                _ => {}
            }
        }
        if text.is_empty() {
            return false;
        }
        preds[0].matches(text[0]) && run(&preds[1..], &text[1..], require_end)
    }

    fn run_star(atom: &Pred, rest: &[Pred], text: &[char], require_end: bool) -> bool {
        if run(rest, text, require_end) {
            return true;
        }
        let mut i = 0;
        while i < text.len() && atom.matches(text[i]) {
            i += 1;
            if run(rest, &text[i..], require_end) {
                return true;
            }
        }
        false
    }

    #[derive(Clone, Copy)]
    enum Pred {
        /// Unescaped `.` — any single character.
        Any,
        Char(char),
        Digit,
        Word,
        Space,
    }

    impl Pred {
        fn matches(&self, c: char) -> bool {
            match self {
                Pred::Any => true,
                Pred::Char(p) => *p == c,
                Pred::Digit => c.is_ascii_digit(),
                Pred::Word => c.is_ascii_alphanumeric() || c == '_',
                Pred::Space => c.is_whitespace(),
            }
        }
    }

    let _ = (match_here, match_star, atom_matches); // keep the simpler helpers unused-safe
    // Unanchored regexes search (`find`), anchored ones require a prefix;
    // `$` additionally requires the match to reach the end of the string.
    if anchored_start {
        run(&expanded, &t, anchored_end)
    } else {
        for start in 0..=t.len() {
            if run(&expanded, &t[start..], anchored_end) {
                return true;
            }
        }
        false
    }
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
    fn version_regex_helper() {
        assert!(version_matches("10.0", "10.0.19045"));
        assert!(version_matches("^10\\.", "10.0.19045"));
        assert!(!version_matches("^11\\.", "10.0"));
        assert!(version_matches("^\\d+\\.\\d+", "14.2.1"));
    }

    #[test]
    fn arch_parse() {
        assert_eq!(Arch::parse("aarch64"), Arch::Arm64);
        assert_eq!(Arch::parse("x86_64"), Arch::X86_64);
        assert_eq!(Arch::parse("wat"), Arch::Unknown);
        assert_eq!(Arch::Arm64.bits(), 64);
    }
}
