//! Integration tests against real Mojang metadata fixtures.
//!
//! The fixtures in `tests/fixtures/` are byte-for-byte copies of the live
//! documents (trimmed where noted):
//!
//! * `version.json` — the complete `26.3` version JSON (114 libraries),
//! * `manifest.json` — the first 12 entries of `version_manifest_v2.json`,
//! * `assetindex.json` — the first 300 objects of the `26.3` asset index,
//! * `fabric-profile.json` — a real Fabric loader profile for `26.3`.
//!
//! These tests are the contract that keeps the parser honest as real metadata
//! evolves.

use mcl_core::paths::GamePaths;
use mcl_core::version::{
    self, AssetIndex, VERSION_MANIFEST_URL, VersionManifest, rules::Features, rules::Platform,
};

fn fixture(name: &str) -> Vec<u8> {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name);
    std::fs::read(&path).unwrap_or_else(|e| panic!("cannot read {}: {e}", path.display()))
}

#[test]
fn real_version_json_parses_and_resolves() {
    let json = version::parse_version(&fixture("version.json")).unwrap();
    assert_eq!(json.id, "26.3");
    assert_eq!(
        json.main_class.as_deref(),
        Some("net.minecraft.client.main.Main")
    );
    assert!(json.libraries.len() > 100);
    let resolved = version::merge_chain(&[("26.3".to_string(), json)]).unwrap();
    // Real 26.3 requires Java 25.
    assert_eq!(resolved.required_java(), 25);
    // Modern versions use a numeric asset-index id ("34"), not the version id.
    assert_eq!(resolved.asset_index_id(), "34");
    let client = resolved.client_download().expect("client jar descriptor");
    assert!(client.size.unwrap_or(0) > 1_000_000);
}

#[test]
fn real_version_classpath_is_complete() {
    let json = version::parse_version(&fixture("version.json")).unwrap();
    let resolved = version::merge_chain(&[("26.3".to_string(), json)]).unwrap();
    let paths = GamePaths::new("/mc");
    let platform = Platform::new(
        version::rules::OsName::Osx,
        version::rules::Arch::Arm64,
        "14.2.1",
    );
    let features = Features::default();
    let cp = resolved.classpath(&paths, &platform, &features).unwrap();
    // 26.3 has no legacy `natives` map, so every OS-applicable library is on the
    // classpath; macOS arm64 uses 80 of the 114 declared libraries.
    assert_eq!(cp.len(), 81, "classpath has {} entries", cp.len());
    // The client jar must be last.
    assert!(cp.last().unwrap().ends_with("26.3/26.3.jar"));
    // No duplicates.
    let mut set = std::collections::HashSet::new();
    for p in &cp {
        assert!(set.insert(p.clone()), "duplicate classpath entry {p:?}");
    }
}

#[test]
fn modern_natives_and_netty_follow_the_declared_os_rules() {
    use mcl_core::resolve::LibraryRole;
    use version::{Arch, OsName};
    let json = version::parse_version(&fixture("version.json")).unwrap();
    let resolved = version::merge_chain(&[(json.id.clone(), json)]).unwrap();
    for (os, cp_count, native_count) in [
        (OsName::Osx, 81, 24),
        (OsName::Windows, 75, 21),
        (OsName::Linux, 67, 11),
    ] {
        for arch in [Arch::X86_64, Arch::Arm64] {
            let platform = Platform::new(os, arch, "");
            let libs = resolved
                .resolve_libraries(&platform, &Features::default())
                .unwrap();
            assert_eq!(libs.len() + 1, cp_count, "{os:?} {arch:?}");
            assert_eq!(
                libs.iter()
                    .filter(|l| l.role() == LibraryRole::ClasspathNative)
                    .count(),
                native_count
            );
            assert!(libs.iter().all(|l| l.native.is_none()));
            let netty: Vec<_> = libs
                .iter()
                .filter(|l| l.coord.group == "io.netty")
                .collect();
            assert!(!netty.is_empty());
            assert!(netty.iter().all(|l| l.role() == LibraryRole::Classpath));
        }
    }
}

#[test]
fn real_arguments_expand_without_unknown_placeholders() {
    let json = version::parse_version(&fixture("version.json")).unwrap();
    let resolved = version::merge_chain(&[("26.3".to_string(), json)]).unwrap();
    let paths = GamePaths::new("/mc");
    let session = mcl_core::GameSession::offline("Steve");
    let platform = Platform::new(
        version::rules::OsName::Osx,
        version::rules::Arch::Arm64,
        "14.2.1",
    );
    let natives = paths.version_natives_dir("26.3");
    let placeholders = mcl_core::resolve::build_placeholders(
        &resolved,
        &paths,
        std::path::Path::new("/mc"),
        "26.3",
        &session,
        "mcl-core",
        "0.1.0",
        &natives,
        "/cp/a.jar:/cp/b.jar",
    );
    let (game, jvm) = mcl_core::resolve::evaluate_launch_arguments(
        &resolved,
        &platform,
        &Features::default(),
        &placeholders,
    );
    assert!(!game.is_empty());
    assert!(!jvm.is_empty());
    // `-XstartOnFirstThread` is macOS-only and must be present here.
    assert!(jvm.contains(&"-XstartOnFirstThread".to_string()));
    // Every placeholder must have been substituted.
    for arg in game.iter().chain(jvm.iter()) {
        assert!(
            !arg.contains("${"),
            "unsubstituted placeholder in argument: {arg}"
        );
    }
    // The username must appear verbatim.
    assert!(
        game.windows(2)
            .any(|w| w[0] == "--username" && w[1] == "Steve")
    );
    // Classpath placeholder is replaced with our value.
    assert!(jvm.contains(&"/cp/a.jar:/cp/b.jar".to_string()));
}

#[test]
fn real_manifest_resolves_aliases() {
    let manifest: VersionManifest = version::parse_manifest(&fixture("manifest.json")).unwrap();
    assert!(manifest.resolve("latest").is_some());
    assert!(manifest.resolve("latest-release").is_some());
    assert_eq!(
        manifest.resolve("latest").unwrap().id,
        manifest.latest.release
    );
    assert!(manifest.resolve("definitely-not-a-version").is_none());
    assert!(VERSION_MANIFEST_URL.starts_with("https://"));
}

#[test]
fn real_asset_index_plans_objects() {
    let index: AssetIndex = version::parse_asset_index(&fixture("assetindex.json")).unwrap();
    assert_eq!(index.objects.len(), 300);
    let paths = GamePaths::new("/mc");
    let plan = mcl_core::install::assets::AssetPlan::from_index(&index, &paths, "26.3").unwrap();
    // Objects are deduplicated by hash but the virtual map keeps every name.
    assert!(plan.objects.len() <= 300);
    assert_eq!(plan.virtual_map.len(), 300);
    let total: u64 = plan.objects.iter().map(|o| o.size).sum();
    assert_eq!(total, plan.total_bytes());
    for o in &plan.objects {
        assert_eq!(o.hash.len(), 40);
        assert!(o.dest.to_string_lossy().contains(&o.hash[..2]));
        assert!(
            o.url
                .starts_with("https://resources.download.minecraft.net/")
        );
    }
}

#[test]
fn fabric_profile_inherits_and_merges() {
    let profile = version::parse_version(&fixture("fabric-profile.json")).unwrap();
    assert_eq!(profile.inherits_from.as_deref(), Some("26.3"));
    let parent = version::parse_version(&fixture("version.json")).unwrap();
    let resolved =
        version::merge_chain(&[("26.3".to_string(), parent), (profile.id.clone(), profile)])
            .unwrap();
    assert!(resolved.main_class.contains("knot"));
    assert!(resolved.libraries.len() > 100);
    // Fabric's own libraries are appended after the vanilla ones (the loader
    // profile adds mixin/asm/intermediary jars).
    assert!(
        resolved
            .libraries
            .iter()
            .any(|l| l.name.starts_with("net.fabricmc:"))
    );
}

#[test]
fn rules_filter_by_platform() {
    let json = version::parse_version(&fixture("version.json")).unwrap();
    let resolved1 = version::merge_chain(&[("26.3".to_string(), json.clone())]).unwrap();
    let paths = GamePaths::new("/mc");
    let mac = Platform::new(
        version::rules::OsName::Osx,
        version::rules::Arch::Arm64,
        "14.0",
    );
    let win = Platform::new(
        version::rules::OsName::Windows,
        version::rules::Arch::X86_64,
        "10.0",
    );
    let features = Features::default();
    let (_, jvm_mac) = mcl_core::resolve::evaluate_launch_arguments(
        &resolved1,
        &mac,
        &features,
        &mcl_core::resolve::build_placeholders(
            &resolved1,
            &paths,
            &paths.root,
            "26.3",
            &mcl_core::GameSession::offline("Steve"),
            "mcl-core",
            "0.1.0",
            &paths.natives_dir(),
            "/cp",
        ),
    );
    let (_, jvm_win) = mcl_core::resolve::evaluate_launch_arguments(
        &resolved1,
        &win,
        &features,
        &mcl_core::resolve::build_placeholders(
            &resolved1,
            &paths,
            &paths.root,
            "26.3",
            &mcl_core::GameSession::offline("Steve"),
            "mcl-core",
            "0.1.0",
            &paths.natives_dir(),
            "/cp",
        ),
    );
    assert!(jvm_mac.iter().any(|a| a == "-XstartOnFirstThread"));
    assert!(!jvm_win.iter().any(|a| a == "-XstartOnFirstThread"));
}

#[test]
fn offline_uuid_matches_java_semantics() {
    // UUID.nameUUIDFromBytes("OfflinePlayer:Notch") — verified against Java output.
    let uuid = mcl_core::util::md5::offline_uuid("Notch");
    assert_eq!(uuid.len(), 36);
    assert_eq!(uuid.as_bytes()[14], b'3');
    assert!(
        matches!(uuid.as_bytes()[19], b'8' | b'9' | b'a' | b'b'),
        "variant nibble must be RFC 4122"
    );
    // Deterministic.
    assert_eq!(uuid, mcl_core::util::md5::offline_uuid("Notch"));
}
