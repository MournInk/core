//! Filesystem layout of a launcher installation (`.minecraft` style).
//!
//! All path derivation lives here so the rest of the core never concatenates
//! strings by hand. The layout is identical to the vanilla launcher, which means
//! MCL can adopt an existing `.minecraft` directory without migrations.

use crate::error::Result;
use crate::util::fs::ensure_dir;
use std::path::{Path, PathBuf};

/// Root paths of one game directory plus the shared library/asset trees.
#[derive(Debug, Clone)]
pub struct GamePaths {
    /// Game directory (`.../.minecraft`).
    pub root: PathBuf,
    /// Shared root that holds `libraries/` and `assets/`.
    ///
    /// Vanilla keeps these outside the game directory by default; MCL keeps them
    /// inside the game root unless a custom shared root is configured.
    pub shared: PathBuf,
}

impl GamePaths {
    /// Build the layout for `root`, using `root` itself as the shared root.
    pub fn new(root: impl Into<PathBuf>) -> Self {
        let root = root.into();
        Self {
            shared: root.clone(),
            root,
        }
    }

    /// Build the layout with an explicit shared root (libraries + assets).
    pub fn with_shared(root: impl Into<PathBuf>, shared: impl Into<PathBuf>) -> Self {
        Self {
            root: root.into(),
            shared: shared.into(),
        }
    }

    /// `<root>/versions`
    pub fn versions_dir(&self) -> PathBuf {
        self.root.join("versions")
    }

    /// `<root>/versions/<id>`
    pub fn version_dir(&self, id: &str) -> PathBuf {
        self.versions_dir().join(id)
    }

    /// `<root>/versions/<id>/<id>.json`
    pub fn version_json(&self, id: &str) -> PathBuf {
        self.version_dir(id).join(format!("{id}.json"))
    }

    /// `<root>/versions/<id>/<id>.jar`
    pub fn version_jar(&self, id: &str) -> PathBuf {
        self.version_dir(id).join(format!("{id}.jar"))
    }

    /// `<root>/libraries`
    pub fn libraries_dir(&self) -> PathBuf {
        self.shared.join("libraries")
    }

    /// `<root>/assets`
    pub fn assets_dir(&self) -> PathBuf {
        self.shared.join("assets")
    }

    /// `<root>/assets/indexes`
    pub fn asset_indexes_dir(&self) -> PathBuf {
        self.assets_dir().join("indexes")
    }

    /// `<root>/assets/objects`
    pub fn asset_objects_dir(&self) -> PathBuf {
        self.assets_dir().join("objects")
    }

    /// `<root>/assets/virtual/<index>` for legacy (pre-1.7) asset trees.
    pub fn virtual_assets_dir(&self, index: &str) -> PathBuf {
        self.assets_dir().join("virtual").join(index)
    }

    /// `<root>/natives` — the extracted native libraries for one launch.
    pub fn natives_dir(&self) -> PathBuf {
        self.root.join("natives")
    }

    /// A per-version natives directory (preferred: parallel launches do not clash).
    pub fn version_natives_dir(&self, id: &str) -> PathBuf {
        self.root.join("natives").join(id)
    }

    /// `<root>/mods`
    pub fn mods_dir(&self) -> PathBuf {
        self.root.join("mods")
    }

    /// `<root>/logs`
    pub fn logs_dir(&self) -> PathBuf {
        self.root.join("logs")
    }

    /// `<root>/launcher_profiles.json` — written so that Forge/NeoForge installers
    /// accept the directory as a valid launcher location.
    pub fn launcher_profiles(&self) -> PathBuf {
        self.root.join("launcher_profiles.json")
    }

    /// Path of the version manifest cache.
    pub fn version_manifest_cache(&self) -> PathBuf {
        self.root.join("mcl").join("version_manifest_v2.json")
    }

    /// Path of the downloaded Log4j configuration for a version.
    pub fn log4j_config(&self, version_id: &str) -> PathBuf {
        self.root
            .join("mcl")
            .join("log4j")
            .join(format!("{version_id}.xml"))
    }

    /// Path of the persistent file-validation cache.
    pub fn validation_cache(&self) -> PathBuf {
        self.root.join("mcl").join("validation.json")
    }

    /// Path of the Java runtime manifest cache.
    pub fn java_runtime_cache(&self) -> PathBuf {
        self.root.join("mcl").join("java-runtime-all.json")
    }

    /// Create the directory skeleton required for installing/launching.
    pub fn ensure_skeleton(&self) -> Result<()> {
        ensure_dir(self.versions_dir())?;
        ensure_dir(self.libraries_dir())?;
        ensure_dir(self.asset_objects_dir())?;
        ensure_dir(self.asset_indexes_dir())?;
        ensure_dir(self.root.join("mcl"))?;
        Ok(())
    }

    /// Extract `--gameDir`-style path as a `&Path`.
    pub fn as_path(&self) -> &Path {
        &self.root
    }
}

/// The platform's conventional Minecraft directory.
///
/// * macOS: `~/Library/Application Support/minecraft`
/// * Windows: `%APPDATA%\.minecraft`
/// * Linux/other: `~/.minecraft`
pub fn default_game_dir() -> PathBuf {
    #[cfg(target_os = "macos")]
    {
        if let Some(home) = std::env::var_os("HOME") {
            return PathBuf::from(home).join("Library/Application Support/minecraft");
        }
    }
    #[cfg(target_os = "windows")]
    {
        if let Some(appdata) = std::env::var_os("APPDATA") {
            return PathBuf::from(appdata).join(".minecraft");
        }
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        if let Some(home) = std::env::var_os("HOME") {
            return PathBuf::from(home).join(".minecraft");
        }
    }
    PathBuf::from(".minecraft")
}

/// Directory where MCL stores its own data (accounts, caches) for a game dir.
pub fn launcher_data_dir(game_dir: &Path) -> PathBuf {
    game_dir.join("mcl")
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layout() {
        let p = GamePaths::new("/games/.minecraft");
        assert_eq!(
            p.version_json("1.21"),
            PathBuf::from("/games/.minecraft/versions/1.21/1.21.json")
        );
        assert_eq!(
            p.libraries_dir(),
            PathBuf::from("/games/.minecraft/libraries")
        );
        assert_eq!(
            p.asset_objects_dir(),
            PathBuf::from("/games/.minecraft/assets/objects")
        );
        let q = GamePaths::with_shared("/instances/a", "/shared");
        assert_eq!(q.libraries_dir(), PathBuf::from("/shared/libraries"));
        assert_eq!(q.versions_dir(), PathBuf::from("/instances/a/versions"));
    }
}
