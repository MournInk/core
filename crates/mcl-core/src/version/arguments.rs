//! Argument evaluation and `${...}` placeholder expansion.
//!
//! Minecraft's metadata contains two parallel argument systems:
//!
//! * modern (`arguments.game` / `arguments.jvm`) since 1.13, where each entry may
//!   carry `rules` and a `value` that is a string or array of strings,
//! * legacy (`minecraftArguments`) for everything older, a single whitespace
//!   separated string (with quoted segments in a few snapshots).
//!
//! Both go through the same placeholder substitution step. Substitution is a
//! single left-to-right scan: no regex, no intermediate `Vec<String>` per
//! argument, one output allocation per expanded argument.

use crate::version::model::{Argument, ArgumentValue, Arguments};
use crate::version::rules::{Features, Platform, rules_allow};
use std::collections::HashMap;

/// Placeholder key/value pairs used to expand launch arguments.
///
/// The table is small (≈20 entries) and built once per launch, then shared by all
/// argument expansions.
#[derive(Debug, Clone, Default)]
pub struct Placeholders {
    map: HashMap<String, String>,
}

impl Placeholders {
    /// Empty table.
    pub fn new() -> Self {
        Self::default()
    }

    /// Insert a value. Keys are used without the `${`/`}` wrapper.
    pub fn set(&mut self, key: impl Into<String>, value: impl Into<String>) {
        self.map.insert(key.into(), value.into());
    }

    /// Get a value by key.
    pub fn get(&self, key: &str) -> Option<&str> {
        self.map.get(key).map(|s| s.as_str())
    }

    /// Number of registered placeholders.
    pub fn len(&self) -> usize {
        self.map.len()
    }

    /// True when no placeholder is registered.
    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }

    /// Expand `${key}` occurrences in `input`.
    ///
    /// Unknown placeholders are left untouched (this mirrors the vanilla
    /// launcher, which substitutes only known values and lets the JVM/game see
    /// the raw text).
    pub fn expand<'a>(&'a self, input: &'a str) -> Expanded<'a> {
        Expanded {
            placeholders: self,
            input,
        }
    }
}

/// Result of [`Placeholders::expand`], materialised with [`Expanded::to_string`]
/// or [`Expanded::write_to`].
pub struct Expanded<'a> {
    placeholders: &'a Placeholders,
    input: &'a str,
}

impl Expanded<'_> {
    /// Materialise the expanded string (faster than `Display`'s format machinery).
    pub fn into_string(&self) -> String {
        let mut out = String::with_capacity(self.input.len() + 32);
        self.write_to(&mut out);
        out
    }

    /// Append the expanded string to `out`.
    pub fn write_to(&self, out: &mut String) {
        let input = self.input;
        let mut rest = input;
        while let Some(start) = rest.find("${") {
            out.push_str(&rest[..start]);
            let after = &rest[start + 2..];
            match after.find('}') {
                Some(end) => {
                    let key = &after[..end];
                    match self.placeholders.get(key) {
                        Some(v) => out.push_str(v),
                        None => {
                            out.push_str("${");
                            out.push_str(key);
                            out.push('}');
                        }
                    }
                    rest = &after[end + 1..];
                }
                None => {
                    out.push_str(&rest[start..]);
                    return;
                }
            }
        }
        out.push_str(rest);
    }
}

impl std::fmt::Display for Expanded<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut s = String::new();
        self.write_to(&mut s);
        f.write_str(&s)
    }
}

/// Expand one argument value into `out`.
fn expand_value(value: &ArgumentValue, placeholders: &Placeholders, out: &mut Vec<String>) {
    match value {
        ArgumentValue::Single(s) => {
            if s.contains("${") {
                out.push(placeholders.expand(s).into_string());
            } else {
                out.push(s.clone());
            }
        }
        ArgumentValue::Many(list) => {
            out.reserve(list.len());
            for s in list {
                if s.contains("${") {
                    out.push(placeholders.expand(s).into_string());
                } else {
                    out.push(s.clone());
                }
            }
        }
    }
}

/// Evaluate a modern argument list for a platform/feature set.
pub fn evaluate_arguments(
    args: &[Argument],
    platform: &Platform,
    features: &Features,
    placeholders: &Placeholders,
) -> Vec<String> {
    let mut out = Vec::with_capacity(args.len() + 8);
    for arg in args {
        match arg {
            Argument::Plain(s) => {
                if s.contains("${") {
                    out.push(placeholders.expand(s).into_string());
                } else {
                    out.push(s.clone());
                }
            }
            Argument::Conditional { rules, value } => {
                if rules_allow(rules, platform, features) {
                    expand_value(value, placeholders, &mut out);
                }
            }
        }
    }
    out
}

/// Evaluate both game and JVM arguments of a version.
pub fn evaluate(
    arguments: Option<&Arguments>,
    platform: &Platform,
    features: &Features,
    placeholders: &Placeholders,
) -> (Vec<String>, Vec<String>) {
    match arguments {
        Some(a) => (
            evaluate_arguments(&a.game, platform, features, placeholders),
            evaluate_arguments(&a.jvm, platform, features, placeholders),
        ),
        None => (Vec::new(), Vec::new()),
    }
}

/// Evaluate the newer `arguments.default-user-jvm` list.
///
/// These are launcher-side defaults (heap, GC, JIT flags) rather than
/// version-side requirements, so callers apply them with lower precedence than
/// the user's own options.
pub fn evaluate_default_user_jvm(
    arguments: Option<&Arguments>,
    platform: &Platform,
    features: &Features,
    placeholders: &Placeholders,
) -> Vec<String> {
    match arguments {
        Some(a) => evaluate_arguments(&a.default_user_jvm, platform, features, placeholders),
        None => Vec::new(),
    }
}

/// Split a legacy `minecraftArguments` string into arguments.
///
/// The vanilla launcher splits on ASCII spaces only (double spaces produce empty
/// arguments, which the game ignores), and does **not** honor quoting; a couple of
/// ancient snapshots embedded `"` characters but no released version needs shell
/// semantics. We split on spaces and drop empty segments.
pub fn split_legacy_arguments(s: &str) -> Vec<&str> {
    s.split(' ').filter(|p| !p.is_empty()).collect()
}

/// Expand legacy arguments.
pub fn evaluate_legacy(minecraft_arguments: &str, placeholders: &Placeholders) -> Vec<String> {
    split_legacy_arguments(minecraft_arguments)
        .into_iter()
        .map(|s| {
            if s.contains("${") {
                placeholders.expand(s).into_string()
            } else {
                s.to_string()
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::version::rules::{Arch, OsName};

    fn platform() -> Platform {
        Platform::new(OsName::Osx, Arch::Arm64, "14.0")
    }

    #[test]
    fn expand_basic() {
        let mut p = Placeholders::new();
        p.set("auth_player_name", "Steve");
        p.set("version_name", "1.21");
        assert_eq!(
            p.expand("--username ${auth_player_name} --version ${version_name}")
                .to_string(),
            "--username Steve --version 1.21"
        );
        // Unknown placeholders are preserved verbatim.
        assert_eq!(p.expand("${nope}").into_string(), "${nope}");
        assert_eq!(p.expand("plain").into_string(), "plain");
        assert_eq!(p.expand("${unterminated").into_string(), "${unterminated");
    }

    #[test]
    fn expand_adjacent_and_empty_key() {
        let mut p = Placeholders::new();
        p.set("a", "x");
        assert_eq!(p.expand("${a}${a}").into_string(), "xx");
        assert_eq!(p.expand("${}").into_string(), "${}");
    }

    #[test]
    fn conditional_arguments_respect_rules() {
        let json = r#"[
            {"rules":[{"action":"allow","os":{"name":"osx"}}],"value":["-XstartOnFirstThread"]},
            {"rules":[{"action":"allow","os":{"name":"windows"}}],"value":"-Dwin"},
            {"rules":[{"action":"allow","features":{"is_demo_user":true}}],"value":"--demo"},
            "-XX:+AlwaysPreTouch"
        ]"#;
        let args: Vec<Argument> = serde_json::from_str(json).unwrap();
        let mut features = Features::default();
        let out = evaluate_arguments(&args, &platform(), &features, &Placeholders::new());
        assert_eq!(out, vec!["-XstartOnFirstThread", "-XX:+AlwaysPreTouch"]);
        features.is_demo_user = true;
        let out = evaluate_arguments(&args, &platform(), &features, &Placeholders::new());
        assert!(out.contains(&"--demo".to_string()));
    }

    #[test]
    fn legacy_split_and_expand() {
        let mut p = Placeholders::new();
        p.set("auth_player_name", "Alex");
        p.set("game_directory", "/tmp/mc");
        let out = evaluate_legacy(
            "--username ${auth_player_name} --gameDir ${game_directory}  --demo",
            &p,
        );
        assert_eq!(
            out,
            vec!["--username", "Alex", "--gameDir", "/tmp/mc", "--demo"]
        );
    }
}
