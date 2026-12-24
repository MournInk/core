//! Offline protocol and process boundary fixtures for the full host.
use mcl_core::auth::store::AccountStore;
use mcl_core::java::{RuntimePlan, runtime, runtime_platform_key};
use mcl_core::launch::{CommandSpec, LogStream, spawn};
use mcl_core::modloader::forge::InstallProfile;
use mcl_core::paths::GamePaths;
use mcl_core::version::parse_version;
use std::time::Duration;

#[test]
fn legacy_parent_and_modern_profile_have_distinct_artifacts() {
    let old = parse_version(
        br#"{
        "id":"1.6.4", "assets":"legacy", "mainClass":"net.minecraft.client.main.Main",
        "minecraftArguments":"--username ${auth_player_name}",
        "libraries":[{"name":"org.lwjgl.lwjgl:lwjgl-platform:2.9.0",
                       "natives":{"linux":"natives-linux"}}]
    }"#,
    )
    .unwrap();
    assert_eq!(old.assets.as_deref(), Some("legacy"));
    assert_eq!(
        old.libraries[0].natives.as_ref().unwrap()["linux"],
        "natives-linux"
    );
    let modern = parse_version(include_bytes!("fixtures/version.json")).unwrap();
    assert!(modern.arguments.is_some());
    assert!(
        modern
            .libraries
            .iter()
            .any(|l| l.name.contains(":natives-"))
    );
}

#[test]
fn legacy_and_modern_installer_shapes() {
    let legacy: InstallProfile = serde_json::from_str(
        r#"{
        "install":{"minecraft":"1.6.4","path":"net.minecraftforge:forge:1.6.4-9.11.1.965",
                   "filePath":"forge-universal.jar"},
        "versionInfo":{"id":"forge-legacy","inheritsFrom":"1.6.4"}
    }"#,
    )
    .unwrap();
    assert_eq!(legacy.install.unwrap().minecraft.as_deref(), Some("1.6.4"));
    let modern: InstallProfile = serde_json::from_str(
        r#"{
        "spec":1, "json":"/version.json",
        "data":{"PATCH":{"client":"/data/client.lzma","server":"/data/server.lzma"},
                "OUTPUT":{"client":"[example:client:1:patched]"}},
        "processors":[{"sides":["client"],"jar":"example:tool:1",
                       "args":["{MINECRAFT_JAR}","{PATCH}","{OUTPUT}"]}]
    }"#,
    )
    .unwrap();
    assert_eq!(modern.data["PATCH"].client(), "/data/client.lzma");
    assert_eq!(modern.processors[0].args[0], "{MINECRAFT_JAR}");
}

#[test]
fn previously_cached_inline_runtime_keeps_executable_and_links() {
    let temp = tempfile::tempdir().unwrap();
    let index = serde_json::json!({"java-runtime-gamma": {(runtime_platform_key()): {
        "manifest": {
            "bin": {"type":"directory"},
            "bin/java": {"type":"file","executable":true,"downloads":{"raw":{
                "url":"https://example.invalid/java","size":3,
                "sha1":"a9993e364706816aba3e25717850c26c9cd0d89d"}}},
            "bin/tool": {"type":"link","target":"java"}
        }
    }}});
    let index = runtime::parse_index(&serde_json::to_vec(&index).unwrap()).unwrap();
    let plan =
        RuntimePlan::build(&index, "java-runtime-gamma", &GamePaths::new(temp.path())).unwrap();
    assert_eq!(plan.total_bytes, 3);
    assert!(plan.downloads[0].executable);
    assert_eq!(plan.links, [("bin/tool".to_owned(), "java".to_owned())]);
    assert!(!plan.root.exists());
}

#[test]
fn legacy_offline_account_survives_round_trip() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("accounts.json");
    std::fs::write(
        &file,
        br#"{"accounts":[{"kind":"Offline","name":"Steve",
        "uuid":"5627dd98-e6be-3c21-b8a8-e92344183641"}]}"#,
    )
    .unwrap();
    let mut store = AccountStore::open(&file).unwrap();
    let id = store.selected().unwrap().uuid.clone();
    store.select(&id).unwrap();
    let restored = AccountStore::open(&file).unwrap();
    assert_eq!(restored.selected().unwrap().session().username, "Steve");
}

#[test]
fn child_output_fixture() {
    if std::env::var_os("MCL_TEST_CHILD").is_some() {
        println!("fixture stdout");
        eprintln!("fixture stderr");
    }
}

#[tokio::test]
async fn child_exposes_stdout_stderr_and_status() {
    let dir = tempfile::tempdir().unwrap();
    let spec = CommandSpec {
        java: std::env::current_exe().unwrap(),
        args: vec![
            "--exact".into(),
            "child_output_fixture".into(),
            "--nocapture".into(),
        ],
        working_dir: dir.path().into(),
        env: vec![("MCL_TEST_CHILD".into(), "1".into())],
        version_id: "fixture".into(),
    };
    let mut child = spawn(spec, 64).await.unwrap();
    tokio::time::timeout(Duration::from_secs(15), async {
        let (mut stdout, mut stderr) = (false, false);
        while let Some(line) = child.lines.recv().await {
            stdout |= line.stream == LogStream::Stdout && line.line.contains("fixture stdout");
            stderr |= line.stream == LogStream::Stderr && line.line.contains("fixture stderr");
        }
        assert!(stdout && stderr);
        assert_eq!(child.wait().await.unwrap().code, 0);
    })
    .await
    .expect("child and both readers must finish");
}
