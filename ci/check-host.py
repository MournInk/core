"""Compile a standalone consumer without workspace feature unification."""

from pathlib import Path
from shutil import copyfile
import subprocess
import tempfile

ROOT = Path(__file__).resolve().parents[1]
FIXTURES = ROOT / ".mcl-refactor" / "fixtures"
MANIFEST = """
[workspace]

[package]
name = "mcl-host-check"
version = "0.0.0"
edition = "2024"
rust-version = "1.85"
publish = false

[dependencies]
mcl-core = { path = "../../../crates/mcl-core", default-features = false }

[features]
launch = ["mcl-core/launch"]
launcher = ["launch", "mcl-core/launcher"]
verify = ["mcl-core/verify"]
"""

HOST = r'''
use mcl_core::{GameSession, version};

fn main() -> mcl_core::Result<()> {
    let raw = br#"{"id":"example","mainClass":"game.Main","libraries":[
        {"name":"test:api:1","rules":[{"action":"allow","os":{"name":"linux","version":"^6[.]"}}]},
        {"name":"test:other:1","rules":[{"action":"allow","os":{"name":"windows"}}]}
    ]}"#;
    let parsed = version::parse_version(raw)?;
    let resolved = version::merge_chain(&[("example".into(), parsed)])?;
    assert_eq!(resolved.main_class, "game.Main");
    let platform = version::Platform::new(version::OsName::Linux, version::Arch::Arm64, "6.8");
    let paths = mcl_core::paths::GamePaths::new("uncreated");
    let cp = resolved.classpath(&paths, &platform, &version::Features::default())?;
    assert_eq!(cp.len(), 2);
    assert!(cp[0].ends_with("test/api/1/api-1.jar"));
    assert_eq!(cp[1], paths.version_jar("example"));
    assert!(!paths.root.exists());
    let session = GameSession::offline("Steve");
    assert_eq!(session.username, "Steve");
    #[cfg(feature = "launch")]
    let _ = mcl_core::launch::JavaOptions::default();
    #[cfg(feature = "launcher")]
    {
        let launcher = mcl_core::Launcher::new(mcl_core::LauncherConfig::new("instance"))?;
        let options = mcl_core::LaunchOptions::new("example", session);
        assert_eq!(options.version_id, "example");
        assert!(launcher.paths().root.ends_with("instance"));
    }
    #[cfg(feature = "verify")]
    {
        use mcl_core::integrity::{FileDescriptor, verify_file};
        let path = std::path::Path::new("integrity-fixture.bin");
        std::fs::write(path, b"abc").map_err(|error| mcl_core::Error::io(path, error))?;
        let mut file = std::fs::File::open(path)
            .map_err(|error| mcl_core::Error::io(path, error))?;
        let descriptor = FileDescriptor {
            size: Some(3),
            sha1: Some("a9993e364706816aba3e25717850c26c9cd0d89d".into()),
        };
        assert!(verify_file(&mut file, &descriptor)
            .map_err(|error| mcl_core::Error::io(path, error))?);
        std::fs::remove_file(path).map_err(|error| mcl_core::Error::io(path, error))?;
    }
    Ok(())
}
'''


def check():
    FIXTURES.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=FIXTURES) as folder:
        project = Path(folder)
        (project / "src").mkdir()
        (project / "Cargo.toml").write_text(MANIFEST, encoding="utf-8")
        (project / "src/main.rs").write_text(HOST, encoding="utf-8")
        copyfile(ROOT / "Cargo.lock", project / "Cargo.lock")
        # The temporary host has its own root package. Resolve that single change offline.
        subprocess.run(["cargo", "metadata", "--format-version=1", "--offline"],
                       cwd=project, check=True, stdout=subprocess.DEVNULL)
        for features in [
            [],
            ["--features", "launch"],
            ["--features", "launcher"],
            ["--features", "verify"],
        ]:
            subprocess.run(["cargo", "run", "--frozen", *features], cwd=project, check=True)


if __name__ == "__main__":
    check()
