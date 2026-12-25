//! Version inheritance (`inheritsFrom`) merging.
//!
//! Mod loaders rarely ship a complete version JSON. Instead they ship a *patch*:
//! `inheritsFrom` points at the parent version, and only the changed fields are
//! present (main class, added libraries, extra arguments, …). Unwrapping that
//! chain is a hot path — it runs on every install/launch and on every version
//! list refresh — so the merge is allocation-conscious: libraries and arguments
//! are appended, scalars copied only when present.
//!
//! Semantics (verified against HMCL's `Snapshot.resolve` and Prism's
//! `VersionFile::applyTo`):
//!
//! * scalar fields: child wins when present, parent is the fallback;
//! * libraries: parent's first, then child's; duplicates are kept in order here
//!   and removed at classpath-build time with child precedence;
//! * arguments: parent's then child's (order preserved);
//! * legacy `minecraftArguments`: child wins entirely.

use crate::error::{Error, Result};
use crate::version::model::{
    Arguments, AssetIndexRef, JavaVersion, Library, LoggingClient, VersionDownloads, VersionJson,
};

/// A fully resolved version (inheritance chain unwrapped).
#[derive(Debug, Clone)]
pub struct ResolvedVersion {
    /// Effective version id (the child).
    pub id: String,
    /// Java main class.
    pub main_class: String,
    /// Asset index descriptor (from the most specific version that declares one).
    pub asset_index: Option<AssetIndexRef>,
    /// Asset index id override (`assets` field; `legacy` for old versions).
    pub assets: Option<String>,
    /// Merged library list (parent first, child appended).
    pub libraries: Vec<Library>,
    /// Merged modern arguments.
    pub arguments: Option<Arguments>,
    /// Legacy argument string.
    pub minecraft_arguments: Option<String>,
    /// Merged logging config.
    pub logging: Option<LoggingClient>,
    /// Merged Java requirement.
    pub java_version: Option<JavaVersion>,
    /// Client downloads (usually from the root vanilla version).
    pub downloads: Option<VersionDownloads>,
    /// Version type (`release`, `snapshot`, …).
    pub version_type: String,
    /// ISO-8601 release time.
    pub release_time: Option<String>,
    /// Explicit jar override or the version providing the effective client.
    pub jar_id: String,
    /// The inheritance chain from root to child, inclusive.
    pub chain: Vec<String>,
}

impl ResolvedVersion {
    /// Required Java major version, defaulting to 8 for ancient versions.
    pub fn required_java(&self) -> u32 {
        self.java_version
            .as_ref()
            .map(|j| j.major_version)
            .unwrap_or(8)
    }
}

/// Maximum supported number of documents in one inheritance chain.
pub const MAX_CHAIN_LENGTH: usize = 16;

impl VersionJson {
    /// Check identity and referenced filenames before persisting or merging a document.
    pub fn validate_identity(&self, id: &str) -> Result<()> {
        use crate::domain::validate_path_component;
        validate_path_component(id, "version id")?;
        if self.id != id {
            return Err(Error::InvalidVersion(format!(
                "expected version '{id}', found '{}'",
                self.id
            )));
        }
        if let Some(parent) = &self.inherits_from {
            validate_path_component(parent, "parent version id")?;
            if parent == id {
                return Err(Error::InvalidVersion(format!(
                    "version '{id}' inherits itself"
                )));
            }
        }
        if let Some(jar) = &self.jar {
            validate_path_component(jar, "version jar id")?;
        }
        Ok(())
    }
}

/// Merge a version chain given as `[(id, json)]` ordered from the **root** to the
/// **child** (i.e. the last element is the version being resolved).
pub fn merge_chain(chain: &[(String, VersionJson)]) -> Result<ResolvedVersion> {
    let (root_id, root) = chain
        .first()
        .ok_or_else(|| Error::InvalidVersion("empty inheritance chain".into()))?;
    if chain.len() > MAX_CHAIN_LENGTH {
        return Err(Error::InvalidVersion(
            "inheritance chain is too deep".into(),
        ));
    }
    for (index, (id, version)) in chain.iter().enumerate() {
        version.validate_identity(id)?;
        if chain[..index].iter().any(|(seen, _)| seen == id) {
            return Err(Error::InvalidVersion(format!(
                "inheritance cycle at '{id}'"
            )));
        }
        // Hosts may explicitly layer standalone patches. Every declared link
        // must point to the preceding document in the supplied order.
        if let Some(parent) = &version.inherits_from {
            if index == 0 || &chain[index - 1].0 != parent {
                return Err(Error::InvalidVersion(format!(
                    "expected parent '{parent}' immediately before '{id}'"
                )));
            }
        }
    }

    // Start from the root, then apply each child as a patch.
    let id = chain[chain.len() - 1].0.clone();
    let mut main_class = root.main_class.clone();
    let mut asset_index = root.asset_index.clone();
    let mut assets = root.assets.clone();
    let mut libraries: Vec<Library> = root.libraries.clone();
    let mut arguments = root.arguments.clone();
    let mut minecraft_arguments = root.minecraft_arguments.clone();
    let mut logging = root.logging.as_ref().and_then(|l| l.client.clone());
    let mut java_version = root.java_version.clone();
    let mut downloads = root.downloads.clone();
    let mut version_type = root
        .version_type
        .clone()
        .unwrap_or_else(|| "release".to_string());
    let mut release_time = root.release_time.clone();
    let mut jar_id = root.jar.clone().unwrap_or_else(|| root_id.clone());

    for (index, (child_id, child)) in chain.iter().enumerate().skip(1) {
        if let Some(v) = &child.main_class {
            main_class = Some(v.clone());
        }
        if let Some(v) = &child.asset_index {
            asset_index = Some(v.clone());
        }
        if let Some(v) = &child.assets {
            assets = Some(v.clone());
        }
        if let Some(v) = child.arguments.as_ref() {
            let merged = arguments.get_or_insert_with(Arguments::default);
            merged.game.extend_from_slice(&v.game);
            merged.jvm.extend_from_slice(&v.jvm);
            merged
                .default_user_jvm
                .extend_from_slice(&v.default_user_jvm);
        }
        if let Some(v) = &child.minecraft_arguments {
            minecraft_arguments = Some(v.clone());
        }
        if let Some(v) = child.logging.as_ref().and_then(|l| l.client.clone()) {
            logging = Some(v);
        }
        if let Some(v) = &child.java_version {
            java_version = Some(v.clone());
        }
        if let Some(v) = &child.downloads {
            // A patch may provide either client or server; keep the parent's
            // counterparts when only one is overridden.
            let mut merged = downloads.take().unwrap_or_default();
            if v.client.is_some() {
                merged.client = v.client.clone();
                jar_id.clone_from(child_id);
            }
            if v.server.is_some() {
                merged.server = v.server.clone();
            }
            downloads = Some(merged);
        }
        if let Some(v) = &child.version_type {
            version_type = v.clone();
        }
        if let Some(v) = &child.release_time {
            release_time = Some(v.clone());
        }
        if let Some(v) = &child.jar {
            if &jar_id != v {
                // An explicit reference back to an ancestor must restore the
                // corresponding download too, preserving the original jar.
                if let Some((_, source)) = chain[..index].iter().find(|(id, _)| id == v) {
                    let client = source.downloads.as_ref().and_then(|d| d.client.as_ref());
                    downloads
                        .get_or_insert_with(VersionDownloads::default)
                        .client = client.cloned();
                }
                jar_id.clone_from(v);
            }
        }
        // Child libraries are appended after parent libraries; inheritance-aware
        // dedupe happens when the classpath is built.
        libraries.extend_from_slice(&child.libraries);
    }

    let main_class = main_class
        .filter(|name| !name.trim().is_empty())
        .ok_or_else(|| {
            Error::InvalidVersion(format!("version '{id}' has no mainClass (missing parent?)"))
        })?;

    let chain_ids = chain.iter().map(|(cid, _)| cid.clone()).collect();

    Ok(ResolvedVersion {
        id,
        main_class,
        asset_index,
        assets,
        libraries,
        arguments,
        minecraft_arguments,
        logging,
        java_version,
        downloads,
        version_type,
        release_time,
        jar_id,
        chain: chain_ids,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(json: &str) -> VersionJson {
        serde_json::from_str(json).unwrap()
    }

    #[test]
    fn child_overrides_scalars_and_appends_libraries() {
        let parent = parse(
            r#"{"id":"1.16.5","mainClass":"net.minecraft.client.main.Main",
                "libraries":[{"name":"a:b:1"},{"name":"c:d:1"}],
                "arguments":{"game":["--username"],"jvm":["-Xmx2G"]}}"#,
        );
        let child = parse(
            r#"{"id":"1.16.5-forge","inheritsFrom":"1.16.5",
                "mainClass":"cpw.mods.bootstraplauncher.BootstrapLauncher",
                "libraries":[{"name":"c:d:2"},{"name":"e:f:1"}],
                "arguments":{"game":["--fml"],"jvm":["-Dfml.ignorePatchDiscrepancies=true"]}}"#,
        );
        let rv = merge_chain(&[
            ("1.16.5".to_string(), parent),
            ("1.16.5-forge".to_string(), child),
        ])
        .unwrap();
        assert_eq!(rv.id, "1.16.5-forge");
        assert_eq!(
            rv.main_class,
            "cpw.mods.bootstraplauncher.BootstrapLauncher"
        );
        assert_eq!(rv.libraries.len(), 4);
        assert_eq!(rv.libraries[2].name, "c:d:2");
        let args = rv.arguments.unwrap();
        assert_eq!(args.game.len(), 2);
        assert_eq!(args.jvm.len(), 2);
        assert_eq!(rv.chain, vec!["1.16.5", "1.16.5-forge"]);
        assert_eq!(rv.jar_id, "1.16.5");
    }

    #[test]
    fn child_missing_main_class_inherits() {
        let parent = parse(r#"{"id":"1.21","mainClass":"Main"}"#);
        let child = parse(r#"{"id":"1.21-fabric","inheritsFrom":"1.21"}"#);
        let rv = merge_chain(&[("1.21".into(), parent), ("1.21-fabric".into(), child)]).unwrap();
        assert_eq!(rv.main_class, "Main");
    }

    #[test]
    fn jar_override() {
        let parent = parse(r#"{"id":"1.12.2","mainClass":"Main"}"#);
        let child = parse(r#"{"id":"1.12.2-forge","mainClass":"M","jar":"1.12.2"}"#);
        let rv = merge_chain(&[("1.12.2".into(), parent), ("1.12.2-forge".into(), child)]).unwrap();
        assert_eq!(rv.jar_id, "1.12.2");
    }

    fn entry(id: &str, parent: Option<&str>) -> (String, VersionJson) {
        let mut v = parse(r#"{"id":"x","mainClass":"Main"}"#);
        v.id = id.to_owned();
        v.inherits_from = parent.map(str::to_owned);
        (id.to_owned(), v)
    }

    #[test]
    fn reject_malformed_links_and_ids() {
        for chain in [
            vec![entry("a", Some("a"))],
            vec![entry("a", Some("missing"))],
            vec![entry("a", None), entry("b", Some("other"))],
            vec![
                entry("a", None),
                entry("b", Some("a")),
                entry("a", Some("b")),
            ],
            vec![entry("../a", None)],
            vec![("different".into(), entry("a", None).1)],
            vec![(
                "a".into(),
                parse(r#"{"id":"a","mainClass":"Main","jar":"../base"}"#),
            )],
            vec![("a".into(), parse(r#"{"id":"a","mainClass":" "}"#))],
        ] {
            assert!(merge_chain(&chain).is_err(), "{chain:?}");
        }
    }

    #[test]
    fn chain_depth_is_bounded_in_the_pure_api() {
        let mut chain = vec![entry("0", None)];
        for n in 1..=16 {
            chain.push(entry(&n.to_string(), Some(&(n - 1).to_string())));
        }
        assert_eq!(merge_chain(&chain[..16]).unwrap().chain.len(), 16);
        assert!(merge_chain(&chain).is_err());
    }

    #[test]
    fn client_and_jar_move_together_through_overrides() {
        let mut chain = vec![
            (
                "base".into(),
                parse(r#"{"id":"base","mainClass":"M","downloads":{"client":{"url":"base.jar"}}}"#),
            ),
            (
                "mod".into(),
                parse(
                    r#"{"id":"mod","inheritsFrom":"base","downloads":{"client":{"url":"mod.jar"}}}"#,
                ),
            ),
            (
                "child".into(),
                parse(
                    r#"{"id":"child","inheritsFrom":"mod","downloads":{"server":{"url":"other.jar"}}}"#,
                ),
            ),
        ];
        let resolved = merge_chain(&chain).unwrap();
        assert_eq!(resolved.jar_id, "mod");
        assert_eq!(resolved.client_download().unwrap().url, "mod.jar");
        chain[2].1.jar = Some("base".into());
        let resolved = merge_chain(&chain).unwrap();
        assert_eq!(resolved.jar_id, "base");
        assert_eq!(resolved.client_download().unwrap().url, "base.jar");
        assert_eq!(resolved.downloads.unwrap().server.unwrap().url, "other.jar");
    }

    #[test]
    fn empty_chain_errors() {
        assert!(merge_chain(&[]).is_err());
    }
}
