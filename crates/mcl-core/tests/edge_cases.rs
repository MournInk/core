//! Launcher semantics and regression cases. See docs/protocols.md.

use mcl_core::GameSession;
use mcl_core::install::plan::{InstallPlan, ItemKind};
use mcl_core::launch::command::{self, JavaOptions};
use mcl_core::paths::GamePaths;
use mcl_core::resolve::{build_placeholders, build_placeholders_with, evaluate_launch_arguments};
use mcl_core::util::fs::FileStamp;
use mcl_core::util::md5::{md5_hex, offline_uuid};
use mcl_core::util::zip::ZipArchive;
use mcl_core::version::arguments::Placeholders;
use mcl_core::version::library::{Coordinate, join_maven_url};
use mcl_core::version::merge::merge_chain;
use mcl_core::version::model::VersionJson;
use mcl_core::version::rules::{Arch, Features, OsName, Platform, Rule, rules_allow};
use mcl_core::version::{Arguments, ResolvedVersion};
use std::io::Write;
use std::path::Path;
use std::time::{Duration, UNIX_EPOCH};

const VERSION_26_3: &str = include_str!("fixtures/version.json");

fn platform(os: OsName, arch: Arch, version: &str) -> Platform {
    Platform::new(os, arch, version)
}

fn linux() -> Platform {
    platform(OsName::Linux, Arch::X86_64, "6.8.0")
}

fn resolved(json: &str) -> ResolvedVersion {
    let v: VersionJson = serde_json::from_str(json).unwrap();
    let id = v.id.clone();
    merge_chain(&[(id, v)]).unwrap()
}

fn rules(json: &str) -> Vec<Rule> {
    serde_json::from_str(json).unwrap()
}

// ---------------------------------------------------------------------------
// version::rules
// ---------------------------------------------------------------------------

#[test]
fn rules_ordered_last_match_wins_and_empty_is_allowed() {
    assert!(rules_allow(&[], &linux(), &Features::default()));

    // A lone disallow means "not allowed": the initial value is disallow, and
    // there is no allow rule to flip it.
    let only_disallow = rules(r#"[{"action":"disallow","os":{"name":"linux"}}]"#);
    assert!(!rules_allow(&only_disallow, &linux(), &Features::default()));

    // Rules are all evaluated; a later matching disallow overrides an earlier allow.
    let ordered = rules(r#"[{"action":"allow"},{"action":"disallow","os":{"name":"linux"}}]"#);
    assert!(!rules_allow(&ordered, &linux(), &Features::default()));
    let ordered_win = rules(r#"[{"action":"disallow"},{"action":"allow","os":{"name":"linux"}}]"#);
    assert!(rules_allow(&ordered_win, &linux(), &Features::default()));
}

#[test]
fn rules_os_and_arch_and_unknown_features() {
    let win_x86 = rules(r#"[{"action":"allow","os":{"name":"windows","arch":"x86"}}]"#);
    assert!(!rules_allow(&win_x86, &linux(), &Features::default()));
    assert!(rules_allow(
        &win_x86,
        &platform(OsName::Windows, Arch::X86, "10.0"),
        &Features::default()
    ));

    // Unknown feature keys are missing from the environment and therefore never match.
    let unknown = rules(r#"[{"action":"allow","features":{"some_future_feature":true}}]"#);
    assert!(!rules_allow(&unknown, &linux(), &Features::default()));
    // A false constraint on an unknown feature must also not match.
    let unknown_false = rules(r#"[{"action":"allow","features":{"some_future_feature":false}}]"#);
    assert!(!rules_allow(&unknown_false, &linux(), &Features::default()));
}

#[test]
fn rules_version_regex_patterns_used_by_mojang() {
    let cases: &[(&str, &str, bool)] = &[
        // 1.6.4 lwjgl-platform: macOS 10.5.x must be excluded.
        ("^10\\.5\\.\\d$", "10.5.8", true),
        // The classic Windows 10 gate.
        ("^10\\.", "10.0.19045", true),
        ("^10\\.", "11.0.0", false),
        // Prefix-style dotted version, as used by many old snapshots.
        ("10.0", "10.0.19045", true),
        ("^\\d+\\.\\d+", "14.2.1", true),
    ];
    for (pattern, actual, expected) in cases {
        let json = format!(
            r#"[{{"action":"allow","os":{{"version":{}}}}}]"#,
            serde_json::to_string(pattern).unwrap()
        );
        let rule = rules(&json);
        let p = platform(OsName::Linux, Arch::X86_64, actual);
        assert_eq!(
            rules_allow(&rule, &p, &Features::default()),
            *expected,
            "os.version pattern {pattern:?} against {actual:?}"
        );
    }
}

#[test]
fn rules_os_version_range_is_supported() {
    // 26.3's default-user-jvm rules use {"versionRange":{"min":"10.0.17134"}}.
    let rule = rules(
        r#"[{"action":"allow","os":{"name":"windows","versionRange":{"min":"10.0.17134"}}}]"#,
    );
    // 10.0.10240 is older than the advertised minimum and must not match.
    assert!(!rules_allow(
        &rule,
        &platform(OsName::Windows, Arch::X86_64, "10.0.10240"),
        &Features::default()
    ));
    // 10.0.19045 is newer and must match.
    assert!(rules_allow(
        &rule,
        &platform(OsName::Windows, Arch::X86_64, "10.0.19045"),
        &Features::default()
    ));
}

#[test]
fn rules_plain_version_pattern_has_regex_semantics() {
    // The spec says os.version is a regex. "." is a wildcard in a regex, so
    // "10.0" must match "10X0"; the fast path treats it as a literal prefix.
    let rule = rules(r#"[{"action":"allow","os":{"version":"10.0"}}]"#);
    assert!(rules_allow(
        &rule,
        &platform(OsName::Linux, Arch::X86_64, "10X0"),
        &Features::default()
    ));
}

#[test]
fn rules_dollar_anchor_requires_full_match() {
    // `^10\.5\.\d$` must not match 10.5.10: the trailing `$` requires the whole
    // string to be consumed, but `run()` returns true as soon as the pattern is
    // exhausted, leaving "0" unconsumed.
    let rule = rules(r#"[{"action":"allow","os":{"version":"^10\\.5\\.\\d$"}}]"#);
    assert!(!rules_allow(
        &rule,
        &platform(OsName::Linux, Arch::X86_64, "10.5.10"),
        &Features::default()
    ));
}

#[test]
fn rules_escaped_dot_star_quantifies_over_the_literal_dot() {
    // `^10\.*$` means "10" followed by zero or more literal dots. It must not
    // match "10abc"; the mini-regex rewrites `\.` to a dot wildcard first.
    let rule = rules(r#"[{"action":"allow","os":{"version":"^10\\.*$"}}]"#);
    assert!(!rules_allow(
        &rule,
        &platform(OsName::Linux, Arch::X86_64, "10abc"),
        &Features::default()
    ));
}

// ---------------------------------------------------------------------------
// version::arguments / placeholders
// ---------------------------------------------------------------------------

#[test]
fn placeholders_preserve_unknown_unclosed_empty_and_adjacent() {
    let mut p = Placeholders::new();
    p.set("a", "X");
    p.set("b", "Y");

    assert_eq!(p.expand("${a}${b}").into_string(), "XY");
    assert_eq!(p.expand("${}").into_string(), "${}");
    assert_eq!(p.expand("${unknown}").into_string(), "${unknown}");
    assert_eq!(p.expand("${unclosed").into_string(), "${unclosed");
    assert_eq!(p.expand("plain $ text").into_string(), "plain $ text");
    assert_eq!(p.expand("$${a}").into_string(), "$X");
    // An empty placeholder name cannot accidentally consume the following text.
    assert_eq!(p.expand("${}tail${a}").into_string(), "${}tailX");
}

#[test]
fn placeholder_values_are_never_recursively_expanded() {
    let mut p = Placeholders::new();
    p.set("a", "${b}");
    p.set("b", "should-not-appear");
    assert_eq!(p.expand("<${a}>").into_string(), "<${b}>");
}

#[test]
fn placeholder_expansion_is_linear_for_many_markers() {
    let mut p = Placeholders::new();
    p.set("a", "0123456789");
    let input = "${a}".repeat(50_000);
    let started = std::time::Instant::now();
    let out = p.expand(&input).into_string();
    assert_eq!(out.len(), 500_000);
    // Generous bound: the release build finishes this in a few milliseconds; a
    // quadratic implementation would take minutes.
    assert!(
        started.elapsed() < Duration::from_secs(3),
        "expansion took {:?}",
        started.elapsed()
    );
}

#[test]
fn modern_arguments_conditional_rules_and_legacy_split() {
    let args: Arguments = serde_json::from_str(
        r#"{"game":[
            "--username","${auth_player_name}",
            {"rules":[{"action":"allow","os":{"name":"linux"}}],"value":["--linux"]},
            {"rules":[{"action":"allow","os":{"name":"windows"}}],"value":"--windows"}
        ],"jvm":[]}"#,
    )
    .unwrap();
    let mut p = Placeholders::new();
    p.set("auth_player_name", "Steve");
    let out = mcl_core::version::arguments::evaluate_arguments(
        &args.game,
        &linux(),
        &Features::default(),
        &p,
    );
    assert_eq!(out, vec!["--username", "Steve", "--linux"]);

    // The legacy string is split on ASCII spaces; empty segments are dropped.
    let mut p = Placeholders::new();
    p.set("player", "Alex");
    let legacy =
        mcl_core::version::arguments::evaluate_legacy("--username  ${player}   --demo ", &p);
    assert_eq!(legacy, vec!["--username", "Alex", "--demo"]);
}

// ---------------------------------------------------------------------------
// version::merge + classpath ordering
// ---------------------------------------------------------------------------

fn lib_json(name: &str, path: &str) -> String {
    format!(
        r#"{{"name":"{name}","downloads":{{"artifact":{{"url":"https://example.invalid/{path}","path":"{path}","sha1":"0000000000000000000000000000000000000000","size":1}}}}}}"#
    )
}

#[test]
fn three_deep_inheritance_merges_arguments_and_libraries() {
    let root: VersionJson = serde_json::from_str(&format!(
        r#"{{"id":"root","mainClass":"Root","libraries":[{}],
            "arguments":{{"game":["--root"],"jvm":["-Xroot"]}},
            "downloads":{{"client":{{"url":"https://x/client.jar","size":3,"sha1":"aa"}}}}}}"#,
        lib_json("g:a:1", "g/a/1/a-1.jar")
    ))
    .unwrap();
    let middle: VersionJson = serde_json::from_str(&format!(
        r#"{{"id":"middle","inheritsFrom":"root","mainClass":"Middle",
            "libraries":[{}],"arguments":{{"game":["--middle"]}}}}"#,
        lib_json("g:b:1", "g/b/1/b-1.jar")
    ))
    .unwrap();
    let child: VersionJson = serde_json::from_str(&format!(
        r#"{{"id":"child","inheritsFrom":"middle","mainClass":"Child","jar":"root",
            "libraries":[{}],"arguments":{{"game":["--child"]}},
            "minecraftArguments":"--legacy"}}"#,
        lib_json("g:a:2", "g/a/2/a-2.jar")
    ))
    .unwrap();
    let rv = merge_chain(&[
        ("root".to_string(), root),
        ("middle".to_string(), middle),
        ("child".to_string(), child),
    ])
    .unwrap();

    assert_eq!(rv.id, "child");
    assert_eq!(rv.main_class, "Child");
    assert_eq!(rv.jar_id, "root");
    assert_eq!(rv.chain, vec!["root", "middle", "child"]);
    let args = rv.arguments.as_ref().unwrap();
    assert_eq!(args.game.len(), 3);
    assert_eq!(args.jvm.len(), 1);
    assert!(serde_json::to_string(&args.jvm).unwrap().contains("-Xroot"));
    // Parent-first, child-last as required for classpath child-wins dedupe.
    assert_eq!(rv.libraries.len(), 3);

    // Classpath must dedupe g:a to the child version in its original slot, keep
    // g:b, and always put the (root) client jar last.
    let paths = GamePaths::new("/mc");
    let cp = rv
        .classpath(&paths, &linux(), &Features::default())
        .unwrap();
    assert_eq!(cp.len(), 3);
    assert!(cp[0].ends_with("g/a/2/a-2.jar"));
    assert!(cp[1].ends_with("g/b/1/b-1.jar"));
    assert!(cp[2].ends_with("versions/root/root.jar"));
}

#[test]
fn merge_child_downloads_preserve_parent_counterpart() {
    let parent: VersionJson = serde_json::from_str(
        r#"{"id":"p","mainClass":"M","downloads":{
            "client":{"url":"https://x/client","size":1,"sha1":"aa"},
            "server":{"url":"https://x/server","size":2,"sha1":"bb"}}}"#,
    )
    .unwrap();
    let child: VersionJson = serde_json::from_str(
        r#"{"id":"c","inheritsFrom":"p","downloads":{
            "client":{"url":"https://x/client2","size":3,"sha1":"cc"}}}"#,
    )
    .unwrap();
    let rv = merge_chain(&[("p".to_string(), parent), ("c".to_string(), child)]).unwrap();
    let paths = GamePaths::new("game");
    let plan = InstallPlan::build(&rv, &paths, &linux(), &Features::default()).unwrap();
    assert_eq!(plan.items[0].task.dest, paths.version_jar("c"));
    assert_eq!(plan.items[0].task.sha1.as_deref(), Some("cc"));
    let dl = rv.downloads.unwrap();
    assert_eq!(dl.client.unwrap().size, Some(3));
    assert_eq!(dl.server.unwrap().size, Some(2));
}

#[test]
fn merge_without_main_class_errors() {
    let parent: VersionJson = serde_json::from_str(r#"{"id":"p","libraries":[]}"#).unwrap();
    let child: VersionJson = serde_json::from_str(r#"{"id":"c","inheritsFrom":"p"}"#).unwrap();
    let err = merge_chain(&[("p".to_string(), parent), ("c".to_string(), child)]).unwrap_err();
    assert!(
        format!("{err}").contains("mainClass"),
        "unexpected error: {err}"
    );
}

#[test]
fn library_coordinates_and_url_libraries() {
    let c = Coordinate::parse("org.lwjgl:lwjgl:3.3.3:natives-macos-arm64@zip").unwrap();
    assert_eq!(c.group, "org.lwjgl");
    assert_eq!(c.artifact, "lwjgl");
    assert_eq!(c.version, "3.3.3");
    assert_eq!(c.classifier.as_deref(), Some("natives-macos-arm64"));
    assert_eq!(c.extension, "zip");
    assert_eq!(
        c.path(),
        "org/lwjgl/lwjgl/3.3.3/lwjgl-3.3.3-natives-macos-arm64.zip"
    );
    assert_eq!(c.dedupe_key(), "org.lwjgl:lwjgl:natives-macos-arm64");
    assert!(Coordinate::parse("a:b").is_none());
    assert!(Coordinate::parse("a::1").is_none());
    assert_eq!(
        join_maven_url("https://maven.fabricmc.net/", "a/b.jar"),
        "https://maven.fabricmc.net/a/b.jar"
    );

    // Fabric-style libraries carry only a Maven base URL; it must be resolved.
    let rv = resolved(
        r#"{"id":"fabric","mainClass":"M","libraries":[
            {"name":"net.fabricmc:fabric-loader:0.16.0","url":"https://maven.fabricmc.net/","sha1":"00","size":1}
        ]}"#,
    );
    let libs = rv
        .resolve_libraries(&linux(), &Features::default())
        .unwrap();
    assert_eq!(libs.len(), 1);
    assert_eq!(
        libs[0].url,
        "https://maven.fabricmc.net/net/fabricmc/fabric-loader/0.16.0/fabric-loader-0.16.0.jar"
    );
    assert!(libs[0].native.is_none());
}

#[test]
fn library_empty_classifier_is_malformed() {
    assert!(Coordinate::parse("g:a:1:").is_none());
}

#[test]
fn library_artifact_paths_cannot_escape_libraries_root() {
    for unsafe_path in ["../../outside.jar", "/tmp/outside.jar", "C:\\\\outside.jar"] {
        let json = format!(
            r#"{{"id":"unsafe","mainClass":"M","libraries":[{{"name":"g:a:1","downloads":{{"artifact":{{"url":"https://example.invalid/a.jar","path":"{unsafe_path}"}}}}}}]}}"#
        );
        let version = resolved(&json);
        assert!(
            version
                .resolve_libraries(&linux(), &Features::default())
                .is_err(),
            "accepted unsafe library path {unsafe_path:?}"
        );
    }

    let coordinate_traversal =
        resolved(r#"{"id":"unsafe","mainClass":"M","libraries":[{"name":"g:../../outside:1"}]}"#);
    assert!(
        coordinate_traversal
            .resolve_libraries(&linux(), &Features::default())
            .is_err()
    );
}

#[test]
fn legacy_natives_are_selected_and_excluded_from_classpath() {
    let rv = resolved(
        r#"{"id":"old","mainClass":"M","libraries":[
            {"name":"org.lwjgl.lwjgl:lwjgl-platform:2.9.4",
             "natives":{"linux":"natives-linux","osx":"natives-osx"},
             "extract":{"exclude":["META-INF/"]},
             "downloads":{"classifiers":{
                "natives-linux":{"url":"https://x/nl.jar","path":"org/lwjgl/lwjgl-platform/2.9.4/lwjgl-platform-2.9.4-natives-linux.jar","sha1":"11","size":1}
             }}}
        ]}"#,
    );
    let libs = rv
        .resolve_libraries(&linux(), &Features::default())
        .unwrap();
    assert_eq!(libs.len(), 1);
    assert!(libs[0].native.is_some());
    let paths = GamePaths::new("/mc");
    let cp = rv
        .classpath(&paths, &linux(), &Features::default())
        .unwrap();
    assert_eq!(cp.len(), 1, "native jars must not be on the classpath");
    assert!(cp[0].ends_with("versions/old/old.jar"));
    let natives = rv.natives(&paths, &linux(), &Features::default()).unwrap();
    assert_eq!(natives.len(), 1);
    assert!(
        natives[0]
            .0
            .ends_with("lwjgl-platform-2.9.4-natives-linux.jar")
    );
    assert_eq!(natives[0].1, vec!["META-INF/"]);
}

#[test]
fn modern_classifier_natives_are_classpath_only() {
    // 1.19+ metadata lists native jars as ordinary `downloads.artifact` entries
    // (no `natives` map) and relies on LWJGL extracting them from the classpath
    // via `-Dorg.lwjgl.system.SharedLibraryExtractPath`. They must therefore be
    // classpath entries, not extraction items.
    let rv = resolved(
        r#"{"id":"modern","mainClass":"M","libraries":[
            {"name":"org.lwjgl:lwjgl:3.4.3:natives-linux",
             "rules":[{"action":"allow","os":{"name":"linux"}}],
             "downloads":{"artifact":{"url":"https://x/n.jar","path":"org/lwjgl/lwjgl/3.4.3/lwjgl-3.4.3-natives-linux.jar","sha1":"11","size":1}}},
            {"name":"org.lwjgl:lwjgl:3.4.3",
             "downloads":{"artifact":{"url":"https://x/l.jar","path":"org/lwjgl/lwjgl/3.4.3/lwjgl-3.4.3.jar","sha1":"22","size":1}}}
        ]}"#,
    );
    let paths = GamePaths::new("/mc");

    assert!(
        rv.natives(&paths, &linux(), &Features::default())
            .unwrap()
            .is_empty(),
        "modern classifier natives must not be extraction items"
    );

    let cp = rv
        .classpath(&paths, &linux(), &Features::default())
        .unwrap();
    assert!(
        cp.iter()
            .any(|p| p.ends_with("lwjgl-3.4.3-natives-linux.jar"))
    );

    let plan = InstallPlan::build(&rv, &paths, &linux(), &Features::default()).unwrap();
    assert_eq!(
        plan.items
            .iter()
            .filter(|i| i.kind == ItemKind::Native)
            .count(),
        0
    );
}

// ---------------------------------------------------------------------------
// resolve::build_placeholders + launch argument construction
// ---------------------------------------------------------------------------

#[test]
fn custom_resolution_and_quick_play_arguments_are_fully_expanded() {
    let v: VersionJson = serde_json::from_str(VERSION_26_3).unwrap();
    let rv = merge_chain(&[("26.3".to_string(), v)]).unwrap();
    let paths = GamePaths::new("/mc");
    let session = GameSession::offline("Steve");
    let extras = vec![
        ("resolution_width".to_string(), "1280".to_string()),
        ("resolution_height".to_string(), "720".to_string()),
        (
            "quickPlayPath".to_string(),
            "/mc/logs/quick-play.log".to_string(),
        ),
        ("quickPlaySingleplayer".to_string(), "world".to_string()),
    ];
    let p = build_placeholders_with(
        &rv,
        &paths,
        Path::new("/mc"),
        &rv.asset_index_id(),
        &session,
        "mcl",
        "0.1.0",
        Path::new("/mc/natives/26.3"),
        "/mc/a.jar",
        &extras,
    );
    // The 26.3 metadata contains conditional game args for both features.
    let features = Features {
        has_custom_resolution: true,
        has_quick_plays_support: true,
        is_quick_play_singleplayer: true,
        ..Features::default()
    };
    let (game_args, _) = evaluate_launch_arguments(&rv, &linux(), &features, &p);
    let unresolved: Vec<&str> = game_args
        .iter()
        .map(String::as_str)
        .filter(|a| a.contains("${"))
        .collect();
    assert!(
        unresolved.is_empty(),
        "game arguments still contain unresolved placeholders: {unresolved:?}"
    );

    // The full command builder must not leak those placeholders either.
    let options = JavaOptions {
        max_memory_mb: Some(1024),
        ..JavaOptions::default()
    };
    let plan = command::build_plan_with_placeholders(
        &rv,
        &paths,
        &linux(),
        &features,
        &session,
        Path::new("/fake/java"),
        21,
        &options,
        None,
        &extras,
    )
    .unwrap();
    let leaked: Vec<&str> = plan
        .game_args
        .iter()
        .map(String::as_str)
        .filter(|a| a.contains("${"))
        .collect();
    assert!(leaked.is_empty(), "leaked placeholders: {leaked:?}");
}

#[test]
fn default_user_jvm_is_applied_and_explicit_user_options_win() {
    let v: VersionJson = serde_json::from_str(VERSION_26_3).unwrap();
    let rv = merge_chain(&[("26.3".to_string(), v)]).unwrap();
    let paths = GamePaths::new("/mc");
    let session = GameSession::offline("Steve");
    let features = Features::default();

    let build = |opts: &JavaOptions| {
        command::build_plan_with_placeholders(
            &rv,
            &paths,
            &linux(),
            &features,
            &session,
            Path::new("/fake/java"),
            25,
            opts,
            None,
            &[],
        )
        .unwrap()
    };

    // The real 26.3 metadata carries Mojang's recommended defaults.
    let plan = build(&JavaOptions::default());
    assert!(
        plan.jvm_args.iter().any(|a| a == "-Xmx4G"),
        "default-user-jvm -Xmx4G missing: {:?}",
        plan.jvm_args
    );
    assert!(
        plan.jvm_args
            .iter()
            .any(|a| a == "-XX:+UseCompactObjectHeaders")
    );
    assert!(plan.jvm_args.iter().any(|a| a == "-XX:+AlwaysPreTouch"));

    // An explicit heap choice must win over the metadata default.
    let explicit = JavaOptions {
        max_memory_mb: Some(1024),
        ..JavaOptions::default()
    };
    let plan = build(&explicit);
    assert!(plan.jvm_args.iter().any(|a| a == "-Xmx1024M"));
    assert!(!plan.jvm_args.iter().any(|a| a == "-Xmx4G"));
}

#[test]
fn resolution_flags_are_expanded_once_and_not_duplicated() {
    let v: VersionJson = serde_json::from_str(VERSION_26_3).unwrap();
    let rv = merge_chain(&[("26.3".to_string(), v)]).unwrap();
    let paths = GamePaths::new("/mc");
    let session = GameSession::offline("Steve");
    let features = Features {
        has_custom_resolution: true,
        ..Features::default()
    };
    let extras = vec![
        ("resolution_width".to_string(), "1280".to_string()),
        ("resolution_height".to_string(), "720".to_string()),
    ];
    let plan = command::build_plan_with_placeholders(
        &rv,
        &paths,
        &linux(),
        &features,
        &session,
        Path::new("/fake/java"),
        25,
        &JavaOptions::default(),
        None,
        &extras,
    )
    .unwrap();

    assert_eq!(
        plan.game_args.iter().filter(|a| *a == "--width").count(),
        1,
        "duplicate --width: {:?}",
        plan.game_args
    );
    assert_eq!(
        plan.game_args.iter().filter(|a| *a == "--height").count(),
        1
    );
    assert!(plan.game_args.iter().any(|a| a == "1280"));
    assert!(plan.game_args.iter().any(|a| a == "720"));
    assert!(
        !plan.game_args.iter().any(|a| a.contains("${")),
        "unexpanded placeholders: {:?}",
        plan.game_args
    );
}

#[test]
fn auth_uuid_placeholder_is_undashed() {
    let v: VersionJson = serde_json::from_str(VERSION_26_3).unwrap();
    let rv = merge_chain(&[("26.3".to_string(), v)]).unwrap();
    let paths = GamePaths::new("/mc");
    let p = build_placeholders(
        &rv,
        &paths,
        Path::new("/mc"),
        &rv.asset_index_id(),
        &GameSession::offline("Steve"),
        "mcl",
        "0.1.0",
        Path::new("/mc/natives/26.3"),
        "/mc/a.jar",
    );
    let uuid = p.get("auth_uuid").expect("auth_uuid must be set");
    assert_eq!(uuid.len(), 32, "auth_uuid was {uuid:?}");
    assert!(!uuid.contains('-'), "auth_uuid was {uuid:?}");
}

// ---------------------------------------------------------------------------
// util::md5 / util::hash / offline UUID
// ---------------------------------------------------------------------------

#[test]
fn md5_rfc1321_vectors_and_offline_uuid_reference_values() {
    assert_eq!(md5_hex(b""), "d41d8cd98f00b204e9800998ecf8427e");
    assert_eq!(md5_hex(b"abc"), "900150983cd24fb0d6963f7d28e17f72");
    assert_eq!(
        md5_hex(b"message digest"),
        "f96b697d7cb7938d525a2f31aaf161d0"
    );
    assert_eq!(
        md5_hex(b"abcdefghijklmnopqrstuvwxyz"),
        "c3fcd3d76192e4007dfb496cca67e13b"
    );

    // Reference values generated independently with Python hashlib + the Java
    // `UUID.nameUUIDFromBytes` bit rules (version 3, IETF variant).
    let vectors = [
        ("", "fc5bc365-aedf-30a8-8b89-04e462e29bde"),
        ("Notch", "b50ad385-829d-3141-a216-7e7d7539ba7f"),
        ("Steve", "5627dd98-e6be-3c21-b8a8-e92344183641"),
        ("jeb_", "a762f560-4fce-3236-812a-b80efff0b62b"),
        ("玩家", "511a6918-f669-3b23-ba72-decf60a9cb59"),
        ("naïve", "e1d91669-935f-3d98-afad-4583c4cb6ad3"),
        ("Alex_1234567890", "88e7000b-0f39-3d0c-bfdb-329a37d8da52"),
    ];
    for (name, expected) in vectors {
        assert_eq!(offline_uuid(name), expected, "offline UUID for {name:?}");
    }

    // Java's `UUID.toString()` shape: version nibble 3 and RFC 4122 variant.
    let uuid = offline_uuid("Steve");
    assert_eq!(uuid.as_bytes()[14], b'3');
    assert!(matches!(uuid.as_bytes()[19], b'8' | b'9' | b'a' | b'b'));
}

#[test]
fn sha1_known_vectors_and_file_boundaries() {
    use mcl_core::util::hash::{sha1_file, sha1_files_parallel, sha1_hex};

    assert_eq!(sha1_hex(b""), "da39a3ee5e6b4b0d3255bfef95601890afd80709");
    assert_eq!(sha1_hex(b"abc"), "a9993e364706816aba3e25717850c26c9cd0d89d");
    assert_eq!(
        sha1_hex(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"),
        "84983e441c3bd26ebaae4aa1f95129e5e54670f1"
    );

    let dir = tempfile::tempdir().unwrap();
    let mut paths = Vec::new();
    for size in [
        0usize,
        1,
        63,
        64,
        65,
        256 * 1024 - 1,
        256 * 1024,
        256 * 1024 + 1,
    ] {
        let data: Vec<u8> = (0..size).map(|i| (i % 251) as u8).collect();
        let p = dir.path().join(format!("f-{size}.bin"));
        std::fs::File::create(&p).unwrap().write_all(&data).unwrap();
        assert_eq!(sha1_file(&p).unwrap(), sha1_hex(&data), "file size {size}");
        paths.push(p);
    }
    let serial: Vec<_> = paths
        .iter()
        .map(|p| mcl_core::util::hash::sha1_file_raw(p).unwrap())
        .collect();
    for threads in [1usize, 2, 3, 8] {
        let parallel = sha1_files_parallel(&paths, threads);
        assert_eq!(parallel.len(), paths.len());
        for (want, got) in serial.iter().zip(parallel) {
            assert_eq!(*want, got.unwrap());
        }
    }
}

// ---------------------------------------------------------------------------
// install::validate cache
// ---------------------------------------------------------------------------

#[test]
fn validation_cache_trusts_same_size_and_restored_mtime() {
    use mcl_core::install::validate::{ValidationCache, Validator};
    use mcl_core::net::download::DownloadTask;

    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("lib.jar");
    std::fs::write(&p, b"AAAA").unwrap();
    let cache = ValidationCache::open(dir.path().join("validation.json"));
    let validator = Validator::new(cache);
    let task = DownloadTask {
        url: "https://example.invalid/lib.jar".to_string(),
        dest: p.clone(),
        size: Some(4),
        sha1: Some(mcl_core::util::hash::sha1_hex(b"AAAA")),
        executable: false,
    };

    assert!(
        validator.force_check(&task).unwrap(),
        "initial content is valid"
    );
    let stamp = FileStamp::read(&p).unwrap().unwrap();
    assert!(
        validator.check(&task).unwrap(),
        "cached validation must hit"
    );

    // Same size, different content. Restore the exact mtime captured before the
    // rewrite; the (size, mtime) cache has no way to notice this.
    let mtime = UNIX_EPOCH + Duration::from_nanos(stamp.mtime_ns as u64);
    std::fs::write(&p, b"BBBB").unwrap();
    let f = std::fs::OpenOptions::new().write(true).open(&p).unwrap();
    f.set_modified(mtime).unwrap();
    drop(f);

    let after = FileStamp::read(&p).unwrap().unwrap();
    assert_eq!(after.size, stamp.size);
    assert_eq!(after.mtime_ns, stamp.mtime_ns);
    assert_eq!(std::fs::read(&p).unwrap(), b"BBBB");
    assert!(
        validator.check(&task).unwrap(),
        "stale cache accepts a same-size, same-mtime rewrite"
    );
    // The slow path does catch it.
    assert!(!validator.force_check(&task).unwrap());
}

// ---------------------------------------------------------------------------
// util::zip
// ---------------------------------------------------------------------------

fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &b in data {
        crc ^= b as u32;
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    !crc
}

struct ZipSpec<'a> {
    name: &'a str,
    method: u16,
    /// Compressed payload stored in the local data area.
    compressed: &'a [u8],
    /// Uncompressed payload (used for CRC and sizes).
    original: &'a [u8],
    /// When true, write a deliberately wrong CRC to both headers.
    bad_crc: bool,
}

fn build_zip(specs: &[ZipSpec<'_>]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut cd = Vec::new();
    for spec in specs {
        let offset = out.len() as u32;
        let crc = if spec.bad_crc {
            crc32(spec.original) ^ 0xFFFF_FFFF
        } else {
            crc32(spec.original)
        };
        out.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
        out.extend_from_slice(&20u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&spec.method.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&crc.to_le_bytes());
        out.extend_from_slice(&(spec.compressed.len() as u32).to_le_bytes());
        out.extend_from_slice(&(spec.original.len() as u32).to_le_bytes());
        out.extend_from_slice(&(spec.name.len() as u16).to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(spec.name.as_bytes());
        out.extend_from_slice(spec.compressed);

        cd.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
        cd.extend_from_slice(&20u16.to_le_bytes());
        cd.extend_from_slice(&20u16.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&spec.method.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&crc.to_le_bytes());
        cd.extend_from_slice(&(spec.compressed.len() as u32).to_le_bytes());
        cd.extend_from_slice(&(spec.original.len() as u32).to_le_bytes());
        cd.extend_from_slice(&(spec.name.len() as u16).to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&0u16.to_le_bytes());
        cd.extend_from_slice(&(0o100644u32 << 16).to_le_bytes());
        cd.extend_from_slice(&offset.to_le_bytes());
        cd.extend_from_slice(spec.name.as_bytes());
    }
    let cd_offset = out.len() as u32;
    let cd_size = cd.len() as u32;
    out.extend_from_slice(&cd);
    out.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&(specs.len() as u16).to_le_bytes());
    out.extend_from_slice(&(specs.len() as u16).to_le_bytes());
    out.extend_from_slice(&cd_size.to_le_bytes());
    out.extend_from_slice(&cd_offset.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out
}

/// Raw DEFLATE stream for `b"hello"` (zlib `compressobj(wbits=-15)`).
const HELLO_DEFLATE: &[u8] = &[0xcb, 0x48, 0xcd, 0xc9, 0xc9, 0x07, 0x00];

#[test]
fn zip_stored_deflate_directory_and_excludes() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("t.zip");
    let specs = [
        ZipSpec {
            name: "hello.txt",
            method: 8,
            compressed: HELLO_DEFLATE,
            original: b"hello",
            bad_crc: false,
        },
        ZipSpec {
            name: "dir/data.bin",
            method: 0,
            compressed: b"\x00\x01\x02",
            original: b"\x00\x01\x02",
            bad_crc: false,
        },
        ZipSpec {
            name: "META-INF/MANIFEST.MF",
            method: 0,
            compressed: b"manifest",
            original: b"manifest",
            bad_crc: false,
        },
        ZipSpec {
            name: "empty/",
            method: 0,
            compressed: b"",
            original: b"",
            bad_crc: false,
        },
    ];
    std::fs::write(&path, build_zip(&specs)).unwrap();
    let mut z = ZipArchive::open(&path).unwrap();
    assert_eq!(z.entries().len(), 4);
    assert_eq!(z.read_entry("hello.txt").unwrap(), b"hello");
    assert!(z.entries()[3].is_dir());

    let out = dir.path().join("out");
    let n = z.extract_all(&out, &["META-INF/"]).unwrap();
    assert_eq!(n, 2, "directory and excluded entry are not written");
    assert_eq!(std::fs::read(out.join("hello.txt")).unwrap(), b"hello");
    assert_eq!(
        std::fs::read(out.join("dir/data.bin")).unwrap(),
        vec![0, 1, 2]
    );
    assert!(!out.join("META-INF/MANIFEST.MF").exists());
    assert!(!out.join("empty").exists());
}

fn build_zip64_one_file() -> Vec<u8> {
    let name = b"hello64.txt";
    let data = b"zip64";
    let mut out = Vec::new();
    // Local header (the reader only reads name/extra lengths from it).
    out.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
    out.extend_from_slice(&45u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&crc32(data).to_le_bytes());
    out.extend_from_slice(&(data.len() as u32).to_le_bytes());
    out.extend_from_slice(&(data.len() as u32).to_le_bytes());
    out.extend_from_slice(&(name.len() as u16).to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(name);
    out.extend_from_slice(data);

    let cd_offset = out.len() as u64;
    let cd_start = out.len();
    out.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
    out.extend_from_slice(&45u16.to_le_bytes());
    out.extend_from_slice(&45u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&crc32(data).to_le_bytes());
    out.extend_from_slice(&0xFFFF_FFFFu32.to_le_bytes()); // compressed = ZIP64 sentinel
    out.extend_from_slice(&0xFFFF_FFFFu32.to_le_bytes()); // uncompressed = ZIP64 sentinel
    out.extend_from_slice(&(name.len() as u16).to_le_bytes());
    out.extend_from_slice(&20u16.to_le_bytes()); // extra length
    out.extend_from_slice(&0u16.to_le_bytes()); // comment
    out.extend_from_slice(&0u16.to_le_bytes()); // disk
    out.extend_from_slice(&0u16.to_le_bytes()); // internal
    out.extend_from_slice(&(0o100644u32 << 16).to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes()); // local header offset (not sentinel)
    out.extend_from_slice(name);
    out.extend_from_slice(&0x0001u16.to_le_bytes()); // ZIP64 extra id
    out.extend_from_slice(&16u16.to_le_bytes());
    out.extend_from_slice(&(data.len() as u64).to_le_bytes());
    out.extend_from_slice(&(data.len() as u64).to_le_bytes());
    let cd_size = (out.len() - cd_start) as u64;

    let z64_offset = out.len() as u64;
    out.extend_from_slice(&0x0606_4b50u32.to_le_bytes());
    out.extend_from_slice(&44u64.to_le_bytes());
    out.extend_from_slice(&45u16.to_le_bytes());
    out.extend_from_slice(&45u16.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&1u64.to_le_bytes());
    out.extend_from_slice(&1u64.to_le_bytes());
    out.extend_from_slice(&cd_size.to_le_bytes());
    out.extend_from_slice(&cd_offset.to_le_bytes());

    out.extend_from_slice(&0x0706_4b50u32.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&z64_offset.to_le_bytes());
    out.extend_from_slice(&1u32.to_le_bytes());

    // Classic EOCD with sentinel values.
    out.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&0xFFFFu16.to_le_bytes());
    out.extend_from_slice(&0xFFFFu16.to_le_bytes());
    out.extend_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
    out.extend_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out
}

#[test]
fn zip64_sizes_are_read_from_the_extra_field() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("z64.zip");
    std::fs::write(&path, build_zip64_one_file()).unwrap();
    let mut z = ZipArchive::open(&path).unwrap();
    assert_eq!(z.entries().len(), 1);
    assert_eq!(z.entries()[0].uncompressed_size, 5);
    assert_eq!(z.read_entry("hello64.txt").unwrap(), b"zip64");
}

#[test]
fn zip_slip_is_rejected_without_writing_outside_destination() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("evil.zip");
    let specs = [
        ZipSpec {
            name: "safe.txt",
            method: 0,
            compressed: b"safe",
            original: b"safe",
            bad_crc: false,
        },
        ZipSpec {
            name: "../escaped.txt",
            method: 0,
            compressed: b"owned",
            original: b"owned",
            bad_crc: false,
        },
    ];
    std::fs::write(&path, build_zip(&specs)).unwrap();
    let mut z = ZipArchive::open(&path).unwrap();
    let out = dir.path().join("dest");
    let err = z.extract_all(&out, &[]).unwrap_err();
    assert!(
        format!("{err}").contains("unsafe"),
        "unexpected error: {err}"
    );
    assert!(!dir.path().join("escaped.txt").exists());
    assert!(!out.join("escaped.txt").exists());
    assert!(!out.join("safe.txt").exists());
}

#[test]
fn zip_corrupt_stored_entry_is_rejected() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("badcrc.zip");
    let specs = [ZipSpec {
        name: "bad.bin",
        method: 0,
        compressed: b"corrupted",
        original: b"corrupted",
        bad_crc: true,
    }];
    std::fs::write(&path, build_zip(&specs)).unwrap();
    let mut z = ZipArchive::open(&path).unwrap();
    let out = dir.path().join("out");
    assert!(
        z.extract_all(&out, &[]).is_err(),
        "CRC mismatch must be reported"
    );
    assert!(!out.join("bad.bin").exists());
}

#[test]
fn zip_name_containing_dotdot_is_not_a_traversal() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("dots.zip");
    let specs = [ZipSpec {
        name: "foo..bar.txt",
        method: 0,
        compressed: b"legit",
        original: b"legit",
        bad_crc: false,
    }];
    std::fs::write(&path, build_zip(&specs)).unwrap();
    let mut z = ZipArchive::open(&path).unwrap();
    let out = dir.path().join("out");
    assert_eq!(z.extract_all(&out, &[]).unwrap(), 1);
    assert!(out.join("foo..bar.txt").is_file());
}
