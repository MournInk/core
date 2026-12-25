//! Typed model of Mojang's version metadata (`version_manifest_v2.json`,
//! `<version>.json`, asset indices).
//!
//! All structures are `serde`-derived with `#[serde(default)]` on optional
//! fields, so metadata from any era (2011 → today) parses without special cases.
//! Unknown fields are ignored, which keeps the core forward-compatible with new
//! Mojang additions.

use crate::version::rules::Rule;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// The `latest` object of the version manifest.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LatestVersions {
    /// Latest stable release id.
    pub release: String,
    /// Latest snapshot id.
    pub snapshot: String,
}

/// One entry of `versions[]` in the version manifest.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VersionSummary {
    /// Version id, e.g. `1.21.4`.
    pub id: String,
    /// `release`, `snapshot`, `old_beta`, `old_alpha`.
    #[serde(rename = "type")]
    pub version_type: String,
    /// URL of the version JSON.
    pub url: String,
    /// SHA-1 of the version JSON (manifest v2 only).
    #[serde(default)]
    pub sha1: Option<String>,
    /// ISO-8601 publication time.
    #[serde(default)]
    pub time: Option<String>,
    /// ISO-8601 release time.
    #[serde(default)]
    pub release_time: Option<String>,
    /// Launcher compliance level (1 = post-1.16 requirements).
    #[serde(default)]
    pub compliance_level: Option<u32>,
}

/// `version_manifest_v2.json`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VersionManifest {
    /// Latest release / snapshot pointers.
    pub latest: LatestVersions,
    /// All known versions, newest first.
    pub versions: Vec<VersionSummary>,
}

impl VersionManifest {
    /// Find a version by exact id.
    pub fn find(&self, id: &str) -> Option<&VersionSummary> {
        self.versions.iter().find(|v| v.id == id)
    }

    /// Find a version by id, or resolve the aliases `latest-release`,
    /// `latest-snapshot` / `latest`.
    pub fn resolve(&self, id: &str) -> Option<&VersionSummary> {
        self.find(self.canonical_id(id))
    }

    /// Expand manifest aliases while allowing local loader profile IDs.
    pub fn canonical_id<'a>(&'a self, id: &'a str) -> &'a str {
        match id {
            "latest" | "latest-release" | "release" => &self.latest.release,
            "latest-snapshot" | "snapshot" => &self.latest.snapshot,
            other => other,
        }
    }
}

/// Reference to an asset index.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AssetIndexRef {
    /// Index id (usually equal to the version id).
    pub id: String,
    /// SHA-1 of the index JSON.
    pub sha1: String,
    /// Size of the index JSON in bytes.
    pub size: u64,
    /// Total size of all objects referenced by the index (hint only).
    #[serde(default)]
    pub total_size: u64,
    /// URL of the index JSON.
    pub url: String,
}

/// A downloadable artifact (version jar, library jar, log config, …).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DownloadArtifact {
    /// Path relative to the libraries/assets root (libraries only).
    #[serde(default)]
    pub path: Option<String>,
    /// SHA-1 checksum.
    #[serde(default)]
    pub sha1: Option<String>,
    /// Size in bytes.
    #[serde(default)]
    pub size: Option<u64>,
    /// Absolute download URL.
    pub url: String,
}

/// `downloads` object of a version JSON.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct VersionDownloads {
    /// Client jar.
    #[serde(default)]
    pub client: Option<DownloadArtifact>,
    /// Server jar (unused at launch, kept for completeness).
    #[serde(default)]
    pub server: Option<DownloadArtifact>,
}

/// `javaVersion` object.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JavaVersion {
    /// Mojang runtime component, e.g. `java-runtime-gamma`.
    #[serde(default)]
    pub component: Option<String>,
    /// Required Java major version (8, 17, 21, 25, …).
    pub major_version: u32,
}

/// `logging.client.file`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LoggingFile {
    /// File id, e.g. `client-1.12.xml`.
    pub id: String,
    /// SHA-1 checksum.
    pub sha1: String,
    /// Size in bytes.
    pub size: u64,
    /// Download URL.
    pub url: String,
}

/// `logging.client`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LoggingClient {
    /// Argument template, usually `-Dlog4j.configurationFile=${path}`.
    pub argument: String,
    /// The config file to download.
    pub file: LoggingFile,
    /// Config type, e.g. `log4j2-xml`.
    #[serde(rename = "type")]
    pub log_type: String,
}

/// `logging` object.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Logging {
    /// Client logging configuration.
    #[serde(default)]
    pub client: Option<LoggingClient>,
}

/// A single argument entry: either a plain string or a conditional list.
#[derive(Debug, Clone, Serialize)]
#[serde(untagged)]
pub enum Argument {
    /// Always included.
    Plain(String),
    /// Included only when its rules match.
    Conditional {
        /// Rules deciding inclusion. Absent means "always included" (the
        /// official metadata uses `{"value": …}` entries in
        /// `arguments.default-user-jvm`).
        rules: Vec<Rule>,
        /// One or more argument values.
        value: ArgumentValue,
    },
}

// Derived untagged decoding discards errors from nested rules. Dispatch on
// the JSON shape first so a malformed expression retains its diagnostic.
impl<'de> Deserialize<'de> for Argument {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct ArgumentVisitor;

        impl<'de> serde::de::Visitor<'de> for ArgumentVisitor {
            type Value = Argument;

            fn expecting(&self, fmt: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                fmt.write_str("a string or a conditional argument")
            }

            fn visit_str<E>(self, value: &str) -> Result<Argument, E> {
                Ok(Argument::Plain(value.to_owned()))
            }

            fn visit_string<E>(self, value: String) -> Result<Argument, E> {
                Ok(Argument::Plain(value))
            }

            fn visit_map<M: serde::de::MapAccess<'de>>(self, map: M) -> Result<Argument, M::Error> {
                #[derive(Deserialize)]
                struct Conditional {
                    #[serde(default)]
                    rules: Vec<Rule>,
                    value: ArgumentValue,
                }

                let Conditional { rules, value } =
                    Conditional::deserialize(serde::de::value::MapAccessDeserializer::new(map))?;
                Ok(Argument::Conditional { rules, value })
            }
        }
        deserializer.deserialize_any(ArgumentVisitor)
    }
}

/// The value of a conditional argument.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(untagged)]
pub enum ArgumentValue {
    /// A single argument.
    Single(String),
    /// Several arguments.
    Many(Vec<String>),
}

/// `arguments` object.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Arguments {
    /// Game (application) arguments.
    #[serde(default)]
    pub game: Vec<Argument>,
    /// JVM arguments.
    #[serde(default)]
    pub jvm: Vec<Argument>,
    /// Launcher-provided default user JVM arguments (newer metadata, 26.x+).
    /// These are the values the vanilla launcher shows in its editable
    /// "JVM arguments" field, so they are *defaults*, not hard requirements.
    #[serde(default, rename = "default-user-jvm")]
    pub default_user_jvm: Vec<Argument>,
}

impl Arguments {
    /// Merge two argument lists: parent first, then child. Used for inheritance.
    pub fn merge(parent: Option<&Arguments>, child: Option<&Arguments>) -> Option<Arguments> {
        match (parent, child) {
            (None, None) => None,
            (Some(p), None) => Some(p.clone()),
            (None, Some(c)) => Some(c.clone()),
            (Some(p), Some(c)) => {
                let mut game = Vec::with_capacity(p.game.len() + c.game.len());
                game.extend_from_slice(&p.game);
                game.extend_from_slice(&c.game);
                let mut jvm = Vec::with_capacity(p.jvm.len() + c.jvm.len());
                jvm.extend_from_slice(&p.jvm);
                jvm.extend_from_slice(&c.jvm);
                let mut default_user_jvm =
                    Vec::with_capacity(p.default_user_jvm.len() + c.default_user_jvm.len());
                default_user_jvm.extend_from_slice(&p.default_user_jvm);
                default_user_jvm.extend_from_slice(&c.default_user_jvm);
                Some(Arguments {
                    game,
                    jvm,
                    default_user_jvm,
                })
            }
        }
    }
}

/// `extract` object of a native library.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Extract {
    /// Path prefixes to skip while extracting.
    #[serde(default)]
    pub exclude: Vec<String>,
}

/// `downloads` object of a library.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct LibraryDownloads {
    /// The main artifact (classpath jar).
    #[serde(default)]
    pub artifact: Option<DownloadArtifact>,
    /// Per-classifier artifacts (natives).
    #[serde(default)]
    pub classifiers: BTreeMap<String, DownloadArtifact>,
}

/// One entry of `libraries[]`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Library {
    /// Maven coordinate `group:artifact:version[:classifier][@ext]`.
    pub name: String,
    /// Download descriptors.
    #[serde(default)]
    pub downloads: Option<LibraryDownloads>,
    /// Legacy natives mapping: OS name → classifier (may contain `${arch}`).
    #[serde(default)]
    pub natives: Option<BTreeMap<String, String>>,
    /// Extraction rules for native jars.
    #[serde(default)]
    pub extract: Option<Extract>,
    /// Platform rules gating this library.
    #[serde(default)]
    pub rules: Option<Vec<Rule>>,
    /// Maven repository base URL (Fabric/Quilt use this instead of `downloads`).
    #[serde(default)]
    pub url: Option<String>,
    /// SHA-1 for `url`-style libraries (Fabric/Quilt).
    #[serde(default)]
    pub sha1: Option<String>,
    /// Size for `url`-style libraries (Fabric/Quilt).
    #[serde(default)]
    pub size: Option<u64>,
}

impl Library {
    /// Evaluate the library's rules (empty rules ⇒ included).
    pub fn allowed(
        &self,
        platform: &crate::version::rules::Platform,
        features: &crate::version::rules::Features,
    ) -> bool {
        match &self.rules {
            Some(rules) => crate::version::rules::rules_allow(rules, platform, features),
            None => true,
        }
    }
}

/// The full `<version>.json` document.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VersionJson {
    /// Version id.
    pub id: String,
    /// `release` / `snapshot` / `old_beta` / `old_alpha`.
    #[serde(rename = "type", default)]
    pub version_type: Option<String>,
    /// Java main class.
    #[serde(default)]
    pub main_class: Option<String>,
    /// Asset index id override (legacy versions use `"assets": "legacy"`).
    #[serde(default)]
    pub assets: Option<String>,
    /// Asset index descriptor.
    #[serde(default)]
    pub asset_index: Option<AssetIndexRef>,
    /// Version jar descriptor.
    #[serde(default)]
    pub downloads: Option<VersionDownloads>,
    /// Required Java runtime.
    #[serde(default)]
    pub java_version: Option<JavaVersion>,
    /// Logging configuration.
    #[serde(default)]
    pub logging: Option<Logging>,
    /// Libraries.
    #[serde(default)]
    pub libraries: Vec<Library>,
    /// Modern argument format.
    #[serde(default)]
    pub arguments: Option<Arguments>,
    /// Legacy argument string (pre-1.13), space separated.
    #[serde(default)]
    pub minecraft_arguments: Option<String>,
    /// Parent version for inheritance (mod loaders).
    #[serde(default)]
    pub inherits_from: Option<String>,
    /// Minimum launcher version (legacy launchers rejected older specs).
    #[serde(default)]
    pub minimum_launcher_version: Option<u16>,
    /// Compliance level (1 = post-1.16 launcher requirements).
    #[serde(default)]
    pub compliance_level: Option<u32>,
    /// ISO-8601 release time.
    #[serde(default)]
    pub release_time: Option<String>,
    /// ISO-8601 last-modified time.
    #[serde(default)]
    pub time: Option<String>,
    /// Jar id override used by Forge for `1.16.5-forge-...` style versions.
    #[serde(default)]
    pub jar: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_modern_arguments() {
        let json = r#"{
            "id": "1.21",
            "arguments": {
                "game": ["--username", "${auth_player_name}"],
                "jvm": [
                    {"rules":[{"action":"allow","os":{"name":"osx"}}], "value": ["-XstartOnFirstThread"]},
                    {"rules":[{"action":"allow","features":{"is_demo_user":true}}], "value": "--demo"}
                ]
            }
        }"#;
        let v: VersionJson = serde_json::from_str(json).unwrap();
        let args = v.arguments.unwrap();
        assert_eq!(args.game.len(), 2);
        assert_eq!(args.jvm.len(), 2);
        match &args.jvm[0] {
            Argument::Conditional { rules, value } => {
                assert_eq!(rules.len(), 1);
                match value {
                    ArgumentValue::Many(v) => assert_eq!(v[0], "-XstartOnFirstThread"),
                    _ => panic!("expected many"),
                }
            }
            _ => panic!("expected conditional"),
        }
    }

    #[test]
    fn parses_legacy_manifest() {
        let json = r#"{"latest":{"release":"1.21","snapshot":"24w14a"},
            "versions":[{"id":"1.21","type":"release","url":"https://x","time":"t","releaseTime":"r","sha1":"aa"},
                        {"id":"24w14a","type":"snapshot","url":"https://y","time":"t","releaseTime":"r","sha1":"bb"}]}"#;
        let m: VersionManifest = serde_json::from_str(json).unwrap();
        assert_eq!(m.resolve("release").unwrap().id, "1.21");
        assert_eq!(m.resolve("latest-snapshot").unwrap().id, "24w14a");
        assert!(m.resolve("nope").is_none());
    }

    #[test]
    fn arguments_merge_order() {
        let p: Arguments = serde_json::from_str(r#"{"game":["-p"],"jvm":["-Xp"]}"#).unwrap();
        let c: Arguments = serde_json::from_str(r#"{"game":["-c"],"jvm":[]}"#).unwrap();
        let m = Arguments::merge(Some(&p), Some(&c)).unwrap();
        assert_eq!(m.game.len(), 2);
        assert_eq!(m.jvm.len(), 1);
    }
}
