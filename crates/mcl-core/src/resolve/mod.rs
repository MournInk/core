//! Resolved-version helpers: platform filtering, classpath construction, native
//! selection and argument expansion into a ready-to-spawn [`LaunchPlan`].

use crate::error::{Error, Result};
use crate::paths::GamePaths;
use crate::version::arguments::{Placeholders, evaluate_legacy};
use crate::version::library::{Coordinate, artifact_url};
use crate::version::merge::ResolvedVersion;
use crate::version::model::{DownloadArtifact, Library};
use crate::version::rules::{Features, OsName, Platform, rules_allow};
use std::path::{Path, PathBuf};

#[cfg(all(test, feature = "launcher"))]
std::thread_local! {
    pub(crate) static LIBRARY_SELECTIONS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Default Maven base URL for libraries without explicit URLs.
pub const DEFAULT_LIBRARY_BASE: &str = "https://libraries.minecraft.net";

/// One library turned into concrete filesystem/network facts.
#[derive(Debug, Clone)]
pub struct ResolvedLibrary {
    /// Maven coordinate.
    pub coord: Coordinate,
    /// Path relative to the libraries root.
    pub rel_path: String,
    /// Download URL (already resolved from metadata or Maven base).
    pub url: String,
    /// Expected SHA-1 (hex), if known.
    pub sha1: Option<String>,
    /// Expected size in bytes, if known.
    pub size: Option<u64>,
    /// Native classifier when this jar must be extracted.
    pub native: Option<NativeLib>,
}

/// How the launcher makes a library available to the game.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LibraryRole {
    /// A normal classpath entry, including Netty's platform-specific jars.
    Classpath,
    /// A modern native jar loaded from the classpath by the library itself.
    ClasspathNative,
    /// A legacy native archive extracted before launching the game.
    ExtractNative,
}

/// A native jar to extract at install time.
#[derive(Debug, Clone)]
pub struct NativeLib {
    /// Classifier used (`natives-linux`, `natives-macos-arm64`, …).
    pub classifier: String,
    /// Extraction exclusions (path prefixes).
    pub exclude: Vec<String>,
}

impl ResolvedLibrary {
    /// The metadata format determines whether the launcher extracts this jar.
    pub fn role(&self) -> LibraryRole {
        if self.native.is_some() {
            LibraryRole::ExtractNative
        } else if self
            .coord
            .classifier
            .as_deref()
            .is_some_and(|s| s.starts_with("natives-"))
        {
            LibraryRole::ClasspathNative
        } else {
            LibraryRole::Classpath
        }
    }

    fn from_artifact(
        library: &Library,
        coord: Coordinate,
        artifact: Option<&DownloadArtifact>,
        native: Option<NativeLib>,
    ) -> Result<Self> {
        let rel_path = artifact
            .and_then(|a| a.path.clone())
            .unwrap_or_else(|| coord.path());
        crate::domain::validate_relative_path(&rel_path)?;
        let base = library
            .url
            .as_deref()
            .filter(|s| !s.is_empty())
            .unwrap_or(DEFAULT_LIBRARY_BASE);
        let reference = artifact
            .map(|a| a.url.as_str())
            .filter(|s| !s.is_empty())
            .unwrap_or(&rel_path);
        let url = artifact_url(base, reference)?;
        let (sha1, size) = match artifact {
            Some(a) => (a.sha1.clone(), a.size),
            None => (library.sha1.clone(), library.size),
        };
        Ok(Self {
            coord,
            rel_path,
            url,
            sha1,
            size,
            native,
        })
    }
}

impl ResolvedVersion {
    /// Libraries that are applicable to `platform` and `features`.
    pub fn applicable_libraries(&self, platform: &Platform, features: &Features) -> Vec<&Library> {
        self.libraries
            .iter()
            .filter(|l| l.allowed(platform, features))
            .collect()
    }

    /// Resolve all applicable libraries to download descriptors.
    ///
    /// Classpath and natives are returned together; the caller decides which
    /// files to download. Natives are selected through the legacy `natives` map
    /// (`${arch}` substituted with the platform bitness).
    pub fn resolve_libraries(
        &self,
        platform: &Platform,
        features: &Features,
    ) -> Result<Vec<ResolvedLibrary>> {
        #[cfg(all(test, feature = "launcher"))]
        LIBRARY_SELECTIONS.set(LIBRARY_SELECTIONS.get() + 1);
        let mut out = Vec::with_capacity(self.libraries.len());
        let mut slots = std::collections::HashMap::with_capacity(self.libraries.len());
        let mut insert = |item: ResolvedLibrary| {
            let key = (item.coord.dedupe_key(), item.coord.extension.clone());
            if let Some(&slot) = slots.get(&key) {
                out[slot] = item;
            } else {
                slots.insert(key, out.len());
                out.push(item);
            }
        };
        for lib in self
            .libraries
            .iter()
            .filter(|lib| lib.allowed(platform, features))
        {
            let mut coord = Coordinate::parse(&lib.name)
                .ok_or_else(|| Error::InvalidVersion(format!("bad library name '{}'", lib.name)))?;
            let downloads = lib.downloads.as_ref();
            let main = downloads.and_then(|d| d.artifact.as_ref());
            let Some(native) = native_descriptor(lib, platform) else {
                if lib.natives.is_none() || main.is_some() {
                    insert(ResolvedLibrary::from_artifact(lib, coord, main, None)?);
                }
                continue;
            };
            crate::domain::validate_path_component(&native.classifier, "native classifier")?;
            let classifier = downloads.and_then(|d| d.classifiers.get(&native.classifier));
            if let Some(artifact) = main {
                if downloads.is_some_and(|d| d.classifiers.is_empty()) {
                    // Some legacy documents describe just the extraction archive.
                    insert(ResolvedLibrary::from_artifact(
                        lib,
                        coord,
                        main,
                        Some(native),
                    )?);
                    continue;
                }
                // LWJGL 3.2 and text2speech ship both a Java library and a
                // separate native archive in one declaration.
                insert(ResolvedLibrary::from_artifact(
                    lib,
                    coord.clone(),
                    Some(artifact),
                    None,
                )?);
            }
            if classifier.is_none() && downloads.is_some_and(|d| !d.classifiers.is_empty()) {
                return Err(Error::InvalidVersion(format!(
                    "missing classifier '{}' for '{}'",
                    native.classifier, lib.name
                )));
            }
            coord.classifier = Some(native.classifier.clone());
            insert(ResolvedLibrary::from_artifact(
                lib,
                coord,
                classifier,
                Some(native),
            )?);
        }
        Ok(out)
    }

    /// Build the classpath (libraries first, client jar last) with
    /// child-wins deduplication.
    pub fn classpath(
        &self,
        paths: &GamePaths,
        platform: &Platform,
        features: &Features,
    ) -> Result<Vec<PathBuf>> {
        let resolved = self.resolve_libraries(platform, features)?;
        self.classpath_from(paths, &resolved)
    }

    pub(crate) fn classpath_from(
        &self,
        paths: &GamePaths,
        resolved: &[ResolvedLibrary],
    ) -> Result<Vec<PathBuf>> {
        crate::domain::validate_path_component(self.jar_id(), "version jar id")?;
        let root = paths.libraries_dir();
        let mut entries = Vec::with_capacity(resolved.len() + 1);
        entries.extend(
            resolved
                .iter()
                .filter(|lib| lib.native.is_none())
                .map(|lib| root.join(&lib.rel_path)),
        );
        entries.push(paths.version_jar(&self.jar_id));
        Ok(entries)
    }

    /// Natives to extract: (jar path, extraction exclusions).
    pub fn natives(
        &self,
        paths: &GamePaths,
        platform: &Platform,
        features: &Features,
    ) -> Result<Vec<(PathBuf, Vec<String>)>> {
        let resolved = self.resolve_libraries(platform, features)?;
        Ok(Self::natives_from(paths, &resolved))
    }

    pub(crate) fn natives_from(
        paths: &GamePaths,
        resolved: &[ResolvedLibrary],
    ) -> Vec<(PathBuf, Vec<String>)> {
        let root = paths.libraries_dir();
        resolved
            .iter()
            .filter_map(|lib| {
                let native = lib.native.as_ref()?;
                Some((root.join(&lib.rel_path), native.exclude.clone()))
            })
            .collect()
    }

    /// The client jar download descriptor, if the version declares one.
    pub fn client_download(&self) -> Option<&DownloadArtifact> {
        self.downloads.as_ref().and_then(|d| d.client.as_ref())
    }

    /// Asset index id: modern `assetIndex.id`, else legacy `assets`, else `legacy`.
    pub fn asset_index_id(&self) -> String {
        self.asset_index
            .as_ref()
            .map(|a| a.id.clone())
            .or_else(|| self.assets.clone())
            .unwrap_or_else(|| "legacy".to_string())
    }

    /// Effective client jar id.
    pub fn jar_id(&self) -> &str {
        &self.jar_id
    }
}

/// Determine whether a library is a native for this platform and build its
/// extraction descriptor.
fn native_descriptor(lib: &Library, platform: &Platform) -> Option<NativeLib> {
    let natives = lib.natives.as_ref()?;
    let template = natives.get(platform.os.as_str())?;
    let classifier = Coordinate::classifier_with_arch(template, platform.arch.bits());
    Some(NativeLib {
        classifier,
        exclude: lib
            .extract
            .as_ref()
            .map(|e| e.exclude.clone())
            .unwrap_or_default(),
    })
}

/// Everything needed to start the JVM, independent of the auth/session details.
#[derive(Debug, Clone)]
pub struct LaunchPlan {
    /// Target OS for JVM path list formatting.
    pub target_os: OsName,
    /// Java executable.
    pub java: PathBuf,
    /// JVM arguments, including `-cp`, `-Djava.library.path`, Log4j config, etc.
    pub jvm_args: Vec<String>,
    /// Main class.
    pub main_class: String,
    /// Game (application) arguments.
    pub game_args: Vec<String>,
    /// Classpath entries in order.
    pub classpath: Vec<PathBuf>,
    /// Extracted natives directory.
    pub natives_dir: PathBuf,
    /// Working directory (`--gameDir`).
    pub game_dir: PathBuf,
    /// Extra environment variables.
    pub env: Vec<(String, String)>,
    /// Version id this plan was built for.
    pub version_id: String,
}

impl LaunchPlan {
    /// Build the final argument vector: `[jvm args..., main class, game args...]`.
    pub fn command_args(&self) -> Vec<String> {
        let mut args = Vec::with_capacity(self.jvm_args.len() + self.game_args.len() + 1);
        args.extend(self.jvm_args.iter().cloned());
        args.push(self.main_class.clone());
        args.extend(self.game_args.iter().cloned());
        args
    }

    /// Join the classpath with the platform separator.
    pub fn classpath_string(&self) -> String {
        join_classpath(&self.classpath, self.target_os)
    }
}

pub(crate) fn join_classpath(entries: &[PathBuf], os: OsName) -> String {
    let mut value = String::new();
    for (index, path) in entries.iter().enumerate() {
        if index > 0 {
            value.push_str(os.classpath_separator());
        }
        value.push_str(&path.to_string_lossy());
    }
    value
}

/// Expand placeholder values for a launch.
///
/// The exact set is defined by the launcher spec; every key used by any known
/// version JSON is provided here. The wide signature is intentional: this is the
/// single place where the spec's placeholder table is assembled, and grouping the
/// arguments would just move the coupling into a struct.
#[allow(clippy::too_many_arguments)]
pub fn build_placeholders(
    version: &ResolvedVersion,
    paths: &GamePaths,
    game_dir: &Path,
    assets_index: &str,
    auth: &crate::domain::GameSession,
    launcher_name: &str,
    launcher_version: &str,
    natives_dir: &Path,
    classpath: &str,
) -> Placeholders {
    build_placeholders_with(
        version,
        paths,
        game_dir,
        assets_index,
        auth,
        launcher_name,
        launcher_version,
        natives_dir,
        classpath,
        &[],
    )
}

/// Like [`build_placeholders`], plus caller-supplied keys.
///
/// Used for the optional `resolution_*` / `quickPlay*` placeholders that the
/// version metadata references inside feature-gated game arguments. Extra keys
/// never override a core placeholder.
#[allow(clippy::too_many_arguments)]
pub fn build_placeholders_with(
    version: &ResolvedVersion,
    paths: &GamePaths,
    game_dir: &Path,
    assets_index: &str,
    auth: &crate::domain::GameSession,
    launcher_name: &str,
    launcher_version: &str,
    natives_dir: &Path,
    classpath: &str,
    extra: &[(String, String)],
) -> Placeholders {
    build_placeholders_for(
        OsName::current(),
        version,
        paths,
        game_dir,
        assets_index,
        auth,
        launcher_name,
        launcher_version,
        natives_dir,
        classpath,
        extra,
    )
}

/// Expand launch placeholders for a specific target, including cross-target installs.
#[allow(clippy::too_many_arguments)]
pub fn build_placeholders_for(
    target: OsName,
    version: &ResolvedVersion,
    paths: &GamePaths,
    game_dir: &Path,
    assets_index: &str,
    auth: &crate::domain::GameSession,
    launcher_name: &str,
    launcher_version: &str,
    natives_dir: &Path,
    classpath: &str,
    extra: &[(String, String)],
) -> Placeholders {
    let mut p = Placeholders::new();
    p.set("auth_player_name", auth.username.clone());
    // The launcher spec passes the UUID without dashes (32 hex chars); the
    // client's UUIDTypeAdapter accepts both, but match the official form.
    p.set("auth_uuid", auth.uuid.replace('-', ""));
    p.set("auth_access_token", auth.access_token.clone());
    p.set(
        "auth_session",
        format!("token:{}:{}", auth.access_token, auth.uuid),
    );
    p.set("auth_xuid", auth.xuid.clone().unwrap_or_default());
    p.set("clientid", auth.client_id.clone());
    p.set("user_type", auth.user_type.clone());
    p.set("user_properties", "{}");
    p.set("version_name", version.id.clone());
    p.set("version_type", version.version_type.clone());
    p.set("game_directory", game_dir.to_string_lossy().to_string());
    p.set(
        "game_assets",
        paths
            .virtual_assets_dir(assets_index)
            .to_string_lossy()
            .to_string(),
    );
    p.set(
        "assets_root",
        paths.assets_dir().to_string_lossy().to_string(),
    );
    p.set("assets_index_name", assets_index.to_string());
    p.set(
        "natives_directory",
        natives_dir.to_string_lossy().to_string(),
    );
    p.set("launcher_name", launcher_name.to_string());
    p.set("launcher_version", launcher_version.to_string());
    p.set("classpath", classpath.to_string());
    p.set("classpath_separator", target.classpath_separator());
    p.set(
        "library_directory",
        paths.libraries_dir().to_string_lossy().to_string(),
    );
    for (key, value) in extra {
        if p.get(key).is_none() {
            p.set(key.clone(), value.clone());
        }
    }
    p
}

/// Evaluate a version's JVM + game arguments into final strings.
pub fn evaluate_launch_arguments(
    version: &ResolvedVersion,
    platform: &Platform,
    features: &Features,
    placeholders: &Placeholders,
) -> (Vec<String>, Vec<String>) {
    let (mut game, jvm) = crate::version::arguments::evaluate(
        version.arguments.as_ref(),
        platform,
        features,
        placeholders,
    );
    if let Some(legacy) = &version.minecraft_arguments {
        if game.is_empty() {
            game = evaluate_legacy(legacy, placeholders);
        }
    }
    (game, jvm)
}

/// Insert defaults into an evaluated JVM argument list.
///
/// Adds `-Djava.library.path=…` and `-cp …` if the metadata did not already
/// provide them (pre-1.13 versions do not).
pub fn ensure_jvm_defaults(jvm_args: &mut Vec<String>, natives_dir: &Path, classpath: &str) {
    let has_library_path = jvm_args
        .iter()
        .any(|a| a.starts_with("-Djava.library.path="));
    if !has_library_path {
        jvm_args.push(format!(
            "-Djava.library.path={}",
            natives_dir.to_string_lossy()
        ));
    }
    let has_cp = jvm_args.iter().any(|a| a == "-cp" || a == "-classpath");
    if !has_cp {
        jvm_args.push("-cp".to_string());
        jvm_args.push(classpath.to_string());
    }
}

/// Evaluate rules for a list of optional arguments (used by log4j config).
pub fn feature_allowed(
    rules: &[crate::version::rules::Rule],
    platform: &Platform,
    features: &Features,
) -> bool {
    rules_allow(rules, platform, features)
}

/// Expand a single placeholder string.
pub fn expand(placeholders: &Placeholders, input: &str) -> String {
    placeholders.expand(input).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::version::merge::merge_chain;

    fn resolved(json: &str, parent: Option<&str>) -> ResolvedVersion {
        match parent {
            None => {
                let v: crate::version::model::VersionJson = serde_json::from_str(json).unwrap();
                merge_chain(&[(v.id.clone(), v)]).unwrap()
            }
            Some(pj) => {
                let p: crate::version::model::VersionJson = serde_json::from_str(pj).unwrap();
                let c: crate::version::model::VersionJson = serde_json::from_str(json).unwrap();
                merge_chain(&[("base".to_string(), p), ("child".to_string(), c)]).unwrap()
            }
        }
    }

    #[test]
    fn classpath_dedupes_child_wins() {
        let rv = resolved(
            r#"{"id":"child","mainClass":"M",
                "libraries":[
                  {"name":"g:a:1","downloads":{"artifact":{"url":"https://x/a1.jar","path":"g/a/1/a-1.jar","sha1":"aa","size":1}}},
                  {"name":"g:b:1","downloads":{"artifact":{"url":"https://x/b1.jar","path":"g/b/1/b-1.jar","sha1":"bb","size":1}}}
                ]}"#,
            Some(
                r#"{"id":"base","mainClass":"Base","libraries":[
                  {"name":"g:a:0","downloads":{"artifact":{"url":"https://x/a0.jar","path":"g/a/0/a-0.jar","sha1":"cc","size":1}}}
                ]}"#,
            ),
        );
        let paths = GamePaths::new("/mc");
        let platform = Platform::new(
            crate::version::rules::OsName::Linux,
            crate::version::rules::Arch::X86_64,
            "",
        );
        let cp = rv
            .classpath(&paths, &platform, &Features::default())
            .unwrap();
        assert_eq!(cp.len(), 3); // parent slot re-bound to the child version, then b, then client jar
        assert!(cp[0].ends_with("g/a/1/a-1.jar"));
        assert!(cp[1].ends_with("g/b/1/b-1.jar"));
        assert!(cp[2].ends_with("versions/base/base.jar"));
    }

    #[test]
    fn overrides_respect_platform_classifier_and_extension() {
        let rv = resolved(
            r#"{"id":"child","inheritsFrom":"base","libraries":[
            {"name":"g:a:2","url":"https://repo.invalid/maven","downloads":{"artifact":{"url":"remote/a.jar","path":"local/a.jar"}}},
            {"name":"g:a:3","rules":[{"action":"allow","os":{"name":"windows"}}]},
            {"name":"g:a:4:sources"},{"name":"g:a:5@zip"}
        ]}"#,
            Some(
                r#"{"id":"base","mainClass":"M","libraries":[{"name":"g:a:1"},{"name":"g:b:1"}]}"#,
            ),
        );
        let platform = Platform::new(OsName::Linux, crate::version::Arch::X86_64, "");
        let libs = rv
            .resolve_libraries(&platform, &Features::default())
            .unwrap();
        assert_eq!(libs.len(), 4);
        assert_eq!(libs[0].url, "https://repo.invalid/maven/remote/a.jar");
        assert_eq!(libs[0].rel_path, "local/a.jar");
        assert_eq!(libs[1].coord.artifact, "b");
        assert_eq!(libs[2].coord.classifier.as_deref(), Some("sources"));
        assert_eq!(libs[3].coord.extension, "zip");
    }

    #[test]
    fn fabric_url_libraries_resolve() {
        let rv = resolved(
            r#"{"id":"fabric","mainClass":"M","libraries":[
                {"name":"net.fabricmc:fabric-loader:0.16.0","url":"https://maven.fabricmc.net/"}
            ]}"#,
            None,
        );
        let libs = rv
            .resolve_libraries(
                &Platform::new(
                    crate::version::rules::OsName::Linux,
                    crate::version::rules::Arch::X86_64,
                    "",
                ),
                &Features::default(),
            )
            .unwrap();
        assert_eq!(libs.len(), 1);
        assert_eq!(
            libs[0].url,
            "https://maven.fabricmc.net/net/fabricmc/fabric-loader/0.16.0/fabric-loader-0.16.0.jar"
        );
    }

    #[test]
    fn legacy_coordinates_expand_arch_and_skip_unsupported_platforms() {
        use crate::version::Arch;
        let rv = resolved(
            r#"{"id":"old","mainClass":"M","libraries":[
            {"name":"org.example:platform:1","natives":{"windows":"natives-windows-${arch}"},
             "extract":{"exclude":["META-INF/"]}}
        ]}"#,
            None,
        );
        for (arch, bits) in [(Arch::X86, 32), (Arch::X86_64, 64)] {
            let platform = Platform::new(OsName::Windows, arch, "10.0");
            let libs = rv
                .resolve_libraries(&platform, &Features::default())
                .unwrap();
            assert_eq!(libs.len(), 1);
            assert_eq!(libs[0].role(), LibraryRole::ExtractNative);
            assert_eq!(
                libs[0].url,
                format!(
                    "https://libraries.minecraft.net/org/example/platform/1/platform-1-natives-windows-{bits}.jar"
                )
            );
            assert_eq!(libs[0].native.as_ref().unwrap().exclude, ["META-INF/"]);
        }
        let linux = Platform::new(OsName::Linux, Arch::X86_64, "");
        assert!(
            rv.resolve_libraries(&linux, &Features::default())
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn legacy_java_and_native_artifacts_are_independent() {
        use crate::version::Arch;
        let rv = resolved(
            r#"{"id":"legacy","mainClass":"M","libraries":[
            {"name":"org.lwjgl:lwjgl:3.2.2","natives":{"linux":"natives-linux"},
             "downloads":{"artifact":{"url":"java.jar","sha1":"aa"},
                          "classifiers":{"natives-linux":{"url":"native.jar","sha1":"bb"}}}}
        ]}"#,
            None,
        );
        let linux = Platform::new(OsName::Linux, Arch::X86_64, "");
        let libs = rv.resolve_libraries(&linux, &Features::default()).unwrap();
        assert_eq!(libs.len(), 2);
        assert_eq!(libs[0].role(), LibraryRole::Classpath);
        assert_eq!(libs[0].sha1.as_deref(), Some("aa"));
        assert_eq!(libs[1].role(), LibraryRole::ExtractNative);
        assert_eq!(libs[1].sha1.as_deref(), Some("bb"));
        let mac = Platform::new(OsName::Osx, Arch::Arm64, "");
        let libs = rv.resolve_libraries(&mac, &Features::default()).unwrap();
        assert_eq!(libs.len(), 1);
        assert_eq!(libs[0].role(), LibraryRole::Classpath);
    }

    #[test]
    fn natives_old_style() {
        let rv = resolved(
            r#"{"id":"1.7.10","mainClass":"M","libraries":[
                {"name":"org.lwjgl.lwjgl:lwjgl-platform:2.9.4",
                 "natives":{"linux":"natives-linux","osx":"natives-osx","windows":"natives-windows"},
                 "extract":{"exclude":["META-INF/"]},
                 "downloads":{"classifiers":{
                    "natives-linux":{"url":"https://x/nl.jar","path":"org/lwjgl/lwjgl-platform/2.9.4/lwjgl-platform-2.9.4-natives-linux.jar","sha1":"11","size":1}
                 }},
                 "rules":[{"action":"allow"}]}
            ]}"#,
            None,
        );
        let paths = GamePaths::new("/mc");
        let platform = Platform::new(
            crate::version::rules::OsName::Linux,
            crate::version::rules::Arch::X86_64,
            "",
        );
        let natives = rv.natives(&paths, &platform, &Features::default()).unwrap();
        assert_eq!(natives.len(), 1);
        assert!(
            natives[0]
                .0
                .ends_with("lwjgl-platform-2.9.4-natives-linux.jar")
        );
        assert_eq!(natives[0].1, vec!["META-INF/"]);
    }

    #[test]
    fn ensure_defaults_adds_cp_and_library_path() {
        let mut args = vec!["-Xmx2G".to_string()];
        ensure_jvm_defaults(&mut args, Path::new("/mc/natives"), "/cp");
        assert!(args.contains(&"-Djava.library.path=/mc/natives".to_string()));
        assert!(args.contains(&"-cp".to_string()));
        // Idempotent.
        let len = args.len();
        ensure_jvm_defaults(&mut args, Path::new("/mc/natives"), "/cp");
        assert_eq!(args.len(), len);
    }
}
