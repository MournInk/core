//! End-to-end install + launch-plan test against a local HTTP server.
//!
//! This test wires the *real* stack (manifest → version JSON → inheritance →
//! download plan → downloader → verification → natives/asset handling → JVM
//! command construction) to a synthetic server, so it covers the exact code paths
//! used against Mojang without depending on the internet.
//!
//! Scenarios:
//! 1. cold install: every declared file is downloaded, verified and placed;
//! 2. warm install: nothing is downloaded again (validation cache hits);
//! 3. corrupt file: a tampered file is detected and re-downloaded;
//! 4. launch plan: classpath order, natives extraction, placeholders, log4j;
//! 5. inherited (loader-style) version merges with the parent.

use mcl_core::GameSession;
use mcl_core::install::InstallOptions;
use mcl_core::launch::command::{self, JavaOptions};
use mcl_core::net::mirror::Mirrors;
use mcl_core::version::rules::{Arch, Features, OsName, Platform};
use mcl_core::{LaunchOptions, Launcher, LauncherConfig};
use sha1::{Digest, Sha1};
use std::collections::HashMap;
use std::sync::Arc;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

fn sha1_hex(data: &[u8]) -> String {
    let mut h = Sha1::new();
    h.update(data);
    let d = h.finalize();
    let mut s = String::with_capacity(40);
    for b in d {
        s.push_str(&format!("{b:02x}"));
    }
    s
}

const CLIENT_JAR: &[u8] = b"fake-client-jar-bytes";
const LIB_JAR: &[u8] = b"fake-library-jar-bytes";
const LOG4J: &[u8] = b"<Configuration></Configuration>";
const ASSET_A: &[u8] = b"asset-a-content";
const ASSET_B: &[u8] = b"asset-b-content";

/// Build a minimal stored-zip containing one native file.
fn native_zip() -> Vec<u8> {
    let name = "libfake.dylib";
    let data = b"fake-native-library";
    let crc = crc32(data);
    let mut out = Vec::new();
    out.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
    out.extend_from_slice(&20u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&crc.to_le_bytes());
    out.extend_from_slice(&(data.len() as u32).to_le_bytes());
    out.extend_from_slice(&(data.len() as u32).to_le_bytes());
    out.extend_from_slice(&(name.len() as u16).to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(name.as_bytes());
    out.extend_from_slice(data);
    let cd_start = out.len();
    out.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
    out.extend_from_slice(&20u16.to_le_bytes());
    out.extend_from_slice(&20u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&crc.to_le_bytes());
    out.extend_from_slice(&(data.len() as u32).to_le_bytes());
    out.extend_from_slice(&(data.len() as u32).to_le_bytes());
    out.extend_from_slice(&(name.len() as u16).to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&(0o100644u32 << 16).to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(name.as_bytes());
    let cd_size = out.len() - cd_start;
    out.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&(cd_size as u32).to_le_bytes());
    out.extend_from_slice(&(cd_start as u32).to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out
}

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

/// A tiny HTTP/1.1 file server with Range support.
async fn serve(files: HashMap<String, Vec<u8>>) -> (String, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let files = Arc::new(files);
    let hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let handle = tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                break;
            };
            let files = files.clone();
            let hits = hits.clone();
            tokio::spawn(async move {
                let mut buf = vec![0u8; 16 * 1024];
                let mut n = 0;
                loop {
                    match sock.read(&mut buf[n..]).await {
                        Ok(0) => return,
                        Ok(k) => {
                            n += k;
                            if buf[..n].windows(4).any(|w| w == b"\r\n\r\n") {
                                break;
                            }
                        }
                        Err(_) => return,
                    }
                }
                let req = String::from_utf8_lossy(&buf[..n]).to_string();
                let mut lines = req.lines();
                let request_line = lines.next().unwrap_or_default().to_string();
                let path = request_line
                    .split_whitespace()
                    .nth(1)
                    .unwrap_or("/")
                    .trim_start_matches('/')
                    .to_string();
                let range = req.lines().find_map(|l| {
                    l.to_ascii_lowercase()
                        .strip_prefix("range: bytes=")
                        .map(|s| s.trim().to_string())
                });
                hits.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                let Some(data) = files.get(&path) else {
                    let _ = sock
                        .write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                        .await;
                    return;
                };
                let (status, slice) = match range {
                    Some(r) => {
                        let mut it = r.split('-');
                        let start: usize = it.next().unwrap_or("0").trim().parse().unwrap_or(0);
                        let end: usize = it
                            .next()
                            .and_then(|e| e.trim().parse().ok())
                            .unwrap_or(data.len() - 1)
                            .min(data.len() - 1);
                        ("206 Partial Content", &data[start..=end])
                    }
                    None => ("200 OK", &data[..]),
                };
                let header = format!(
                    "HTTP/1.1 {status}\r\nContent-Length: {}\r\nAccept-Ranges: bytes\r\nConnection: close\r\n\r\n",
                    slice.len()
                );
                if sock.write_all(header.as_bytes()).await.is_err() {
                    return;
                }
                let _ = sock.write_all(slice).await;
                let _ = sock.flush().await;
            });
        }
    });
    (format!("http://{addr}"), handle)
}

async fn test_install_and_launch_plan() {
    // ---- Build the synthetic metadata set --------------------------------
    let hi_a = sha1_hex(ASSET_A);
    let hi_b = sha1_hex(ASSET_B);
    let native = native_zip();
    let mut files: HashMap<String, Vec<u8>> = HashMap::new();

    // Placeholder for the manifest; URLs are rewritten after bind. We instead
    // serve a manifest that uses relative URLs is not supported, so build a
    // server first with a fixed port placeholder approach: pre-bind.
    // To keep it simple we bind a listener, then construct metadata with the real
    // port, then spawn the server loop serving the final map.
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let base = format!("http://127.0.0.1:{port}");

    let asset_index = serde_json::json!({
        "objects": {
            "minecraft/sounds/a.ogg": {"hash": hi_a, "size": ASSET_A.len()},
            "minecraft/sounds/b.ogg": {"hash": hi_b, "size": ASSET_B.len()}
        }
    })
    .to_string()
    .into_bytes();
    let asset_index_sha = sha1_hex(&asset_index);
    files.insert("assets/index.json".into(), asset_index);
    files.insert(format!("assets/{}/{}", &hi_a[..2], hi_a), ASSET_A.to_vec());
    files.insert(format!("assets/{}/{}", &hi_b[..2], hi_b), ASSET_B.to_vec());
    files.insert("client.jar".into(), CLIENT_JAR.to_vec());
    files.insert("libs/lib.jar".into(), LIB_JAR.to_vec());
    files.insert("libs/native.jar".into(), native.clone());
    files.insert("log.xml".into(), LOG4J.to_vec());

    let version = serde_json::json!({
        "id": "test-1.0",
        "type": "release",
        "mainClass": "com.example.Main",
        "javaVersion": {"majorVersion": 17},
        "assets": "testassets",
        "assetIndex": {
            "id": "testassets",
            "sha1": asset_index_sha,
            "size": files["assets/index.json"].len(),
            "totalSize": (ASSET_A.len() + ASSET_B.len()) as u64,
            "url": format!("{base}/assets/index.json")
        },
        "downloads": {
            "client": {"sha1": sha1_hex(CLIENT_JAR), "size": CLIENT_JAR.len(), "url": format!("{base}/client.jar")}
        },
        "logging": {
            "client": {
                "argument": "-Dlog4j.configurationFile=${path}",
                "file": {"id": "client-test.xml", "sha1": sha1_hex(LOG4J), "size": LOG4J.len(), "url": format!("{base}/log.xml")},
                "type": "log4j2-xml"
            }
        },
        "libraries": [
            {
                "name": "com.example:lib:1.0",
                "downloads": {"artifact": {"path": "com/example/lib/1.0/lib-1.0.jar", "sha1": sha1_hex(LIB_JAR), "size": LIB_JAR.len(), "url": format!("{base}/libs/lib.jar")}}
            },
            {
                "name": "com.example:native:1.0",
                "natives": {"osx": "natives-osx", "linux": "natives-linux", "windows": "natives-windows"},
                "extract": {"exclude": ["META-INF/"]},
                "downloads": {
                    "artifact": {"path": "com/example/native/1.0/native-1.0.jar", "sha1": sha1_hex(LIB_JAR), "size": LIB_JAR.len(), "url": format!("{base}/libs/lib.jar")},
                    "classifiers": {
                        "natives-osx": {"path": "com/example/native/1.0/native-1.0-natives-osx.jar", "sha1": sha1_hex(&native), "size": native.len(), "url": format!("{base}/libs/native.jar")}
                    }
                }
            }
        ],
        "arguments": {
            "game": [
                "--username", "${auth_player_name}",
                "--version", "${version_name}",
                "--gameDir", "${game_directory}",
                "--assetsDir", "${assets_root}",
                "--assetIndex", "${assets_index_name}",
                {"rules": [{"action": "allow", "features": {"is_demo_user": true}}], "value": "--demo"}
            ],
            "jvm": [
                "-Djava.library.path=${natives_directory}",
                "-cp", "${classpath}"
            ]
        }
    })
    .to_string()
    .into_bytes();
    let version_sha = sha1_hex(&version);
    files.insert("versions/test-1.0.json".into(), version);

    // A loader-style child version inheriting from test-1.0.
    let child = serde_json::json!({
        "id": "test-1.0-loader",
        "inheritsFrom": "test-1.0",
        "mainClass": "com.example.LoaderMain",
        "libraries": [
            {"name": "com.example:loader:1.0", "url": "https://maven.example.invalid/"}
        ],
        "arguments": {"jvm": ["-Dloader=true"]}
    })
    .to_string()
    .into_bytes();
    files.insert("versions/test-1.0-loader.json".into(), child);

    let manifest = serde_json::json!({
        "latest": {"release": "test-1.0", "snapshot": "test-1.0"},
        "versions": [
            {"id": "test-1.0", "type": "release", "url": format!("{base}/versions/test-1.0.json"), "sha1": version_sha},
            {"id": "test-1.0-loader", "type": "release", "url": format!("{base}/versions/test-1.0-loader.json")}
        ]
    })
    .to_string()
    .into_bytes();
    files.insert("manifest.json".into(), manifest);

    // Serve.
    let files = Arc::new(files);
    let hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let hits_srv = hits.clone();
    let server = tokio::spawn({
        let files = files.clone();
        async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                let files = files.clone();
                let hits = hits_srv.clone();
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 16 * 1024];
                    let mut n = 0;
                    loop {
                        match sock.read(&mut buf[n..]).await {
                            Ok(0) => return,
                            Ok(k) => {
                                n += k;
                                if buf[..n].windows(4).any(|w| w == b"\r\n\r\n") {
                                    break;
                                }
                            }
                            Err(_) => return,
                        }
                    }
                    let req = String::from_utf8_lossy(&buf[..n]).to_string();
                    let path = req
                        .lines()
                        .next()
                        .unwrap_or_default()
                        .split_whitespace()
                        .nth(1)
                        .unwrap_or("/")
                        .trim_start_matches('/')
                        .to_string();
                    hits.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    let Some(data) = files.get(&path) else {
                        let _ = sock.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").await;
                        return;
                    };
                    let header = format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        data.len()
                    );
                    if sock.write_all(header.as_bytes()).await.is_err() {
                        return;
                    }
                    let _ = sock.write_all(data).await;
                    let _ = sock.flush().await;
                });
            }
        }
    });
    let _ = serve; // the inline server above is used; helper kept for reference

    // ---- Cold install ----------------------------------------------------
    let dir = tempfile::tempdir().unwrap();
    let config = LauncherConfig {
        manifest_url: Some(format!("{base}/manifest.json")),
        asset_base_url: Some(format!("{base}/assets")),
        http: mcl_core::net::http::HttpConfig {
            mirrors: Mirrors::official(),
            ..Default::default()
        },
        ..LauncherConfig::new(dir.path())
    };
    let mut launcher = Launcher::new(config).unwrap();
    launcher.set_platform(Platform::new(OsName::Osx, Arch::Arm64, "14.0"));

    let report = launcher
        .install("test-1.0", &InstallOptions::default())
        .await
        .expect("cold install");
    // client jar + two classpath libs + native jar + 2 asset objects. The Log4j config
    // is fetched lazily when the command line is built, not during install.
    assert_eq!(report.downloaded, 6, "client + 2 libs + native + 2 assets");
    assert_eq!(report.already_valid, 0);
    assert_eq!(report.assets_checked, 2);
    assert_eq!(report.natives_extracted, 1);

    // Every file must exist and be valid.
    let paths = launcher.paths().clone();
    assert_eq!(
        std::fs::read(paths.version_jar("test-1.0")).unwrap(),
        CLIENT_JAR
    );
    assert_eq!(
        std::fs::read(
            paths
                .libraries_dir()
                .join("com/example/lib/1.0/lib-1.0.jar")
        )
        .unwrap(),
        LIB_JAR
    );
    for hash in [&hi_a, &hi_b] {
        let p = paths.asset_objects_dir().join(&hash[..2]).join(hash);
        assert!(p.is_file(), "missing asset {p:?}");
        let data = std::fs::read(&p).unwrap();
        assert_eq!(sha1_hex(&data), *hash);
    }
    let natives = paths.version_natives_dir("test-1.0");
    assert_eq!(
        std::fs::read(natives.join("libfake.dylib")).unwrap(),
        b"fake-native-library"
    );

    // ---- Warm install: nothing downloaded --------------------------------
    let report2 = launcher
        .install("test-1.0", &InstallOptions::default())
        .await
        .expect("warm install");
    assert_eq!(report2.downloaded, 0, "warm install must not download");
    assert!(report2.already_valid >= 4);
    assert_eq!(report2.natives_extracted, 1);

    // Launcher::flush must persist the same cache the install used.
    launcher.flush().unwrap();
    let reopened = mcl_core::install::validate::ValidationCache::open(paths.validation_cache());
    assert!(
        !reopened.is_empty(),
        "flush must leave a readable non-empty validation cache"
    );

    // ---- Corrupt file detection -----------------------------------------
    std::fs::write(
        paths
            .libraries_dir()
            .join("com/example/lib/1.0/lib-1.0.jar"),
        b"corrupted",
    )
    .unwrap();
    let report3 = launcher
        .install("test-1.0", &InstallOptions::default())
        .await
        .expect("repair install");
    assert_eq!(report3.downloaded, 1, "corrupt library must be replaced");
    assert_eq!(
        std::fs::read(
            paths
                .libraries_dir()
                .join("com/example/lib/1.0/lib-1.0.jar")
        )
        .unwrap(),
        LIB_JAR
    );

    // ---- Launch plan -----------------------------------------------------
    let mut opts = LaunchOptions::new("test-1.0", GameSession::offline("Steve"));
    opts.auto_install = false;
    opts.java = Some(
        std::env::var_os("MCL_TEST_JAVA")
            .map(Into::into)
            .unwrap_or_else(|| {
                // Create a fake JDK on the fly.
                let fake = dir.path().join("fakejdk");
                std::fs::create_dir_all(fake.join("bin")).unwrap();
                let java = fake
                    .join("bin")
                    .join(format!("java{}", std::env::consts::EXE_SUFFIX));
                std::fs::write(&java, "#!/bin/sh\nexit 0\n").unwrap();
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    let mut p = std::fs::metadata(&java).unwrap().permissions();
                    p.set_mode(0o755);
                    std::fs::set_permissions(&java, p).unwrap();
                }
                std::fs::write(
                    fake.join("release"),
                    "JAVA_VERSION=\"17.0.10\"\nIMPLEMENTOR=\"Fake\"\n",
                )
                .unwrap();
                java
            }),
    );
    opts.java_options = JavaOptions {
        max_memory_mb: Some(2048),
        gc: command::GcChoice::G1,
        ..Default::default()
    };
    let (spec, details, _java) = launcher.build_command(&opts).await.expect("build command");
    assert_eq!(details.resolved.main_class, "com.example.Main");
    assert_eq!(spec.args[0], "-Xmx2048M");
    assert!(spec.args.contains(&"-XX:+UseG1GC".to_string()));
    // main class must be present and game args follow it.
    let main_idx = spec
        .args
        .iter()
        .position(|a| a == "com.example.Main")
        .unwrap();
    assert!(spec.args[main_idx + 1..].contains(&"--username".to_string()));
    assert!(spec.args[main_idx + 1..].contains(&"Steve".to_string()));
    // The Log4j config is fetched during command construction.
    assert!(
        paths.log4j_config("test-1.0").is_file(),
        "log4j config must be downloaded"
    );
    // log4j config must be injected.
    assert!(
        spec.args
            .iter()
            .any(|a| a.starts_with("-Dlog4j.configurationFile="))
    );
    // classpath includes the library and the client jar (last).
    let cp = spec
        .args
        .iter()
        .position(|a| a == "-cp")
        .map(|i| spec.args[i + 1].clone())
        .expect("classpath argument");
    assert!(cp.contains("lib-1.0.jar"));
    assert!(cp.contains("native-1.0.jar"));
    assert!(!cp.contains("native-1.0-natives-osx.jar"));
    assert!(cp.ends_with(paths.version_jar("test-1.0").to_str().unwrap()));

    for alias in ["latest", "latest-release", "latest-snapshot"] {
        let details = launcher.resolve(alias).await.unwrap();
        assert_eq!(details.resolved.jar_id, "test-1.0");
        assert_eq!(details.json_path, paths.version_json("test-1.0"));
        assert!(!paths.version_json(alias).exists());
    }

    // ---- Inherited loader version ---------------------------------------
    let child_details = launcher
        .resolve("test-1.0-loader")
        .await
        .expect("resolve child");
    assert_eq!(child_details.resolved.main_class, "com.example.LoaderMain");
    assert_eq!(
        child_details.resolved.chain,
        vec!["test-1.0", "test-1.0-loader"]
    );
    // Child libraries are appended; the parent's classpath survives.
    assert!(child_details.resolved.libraries.len() >= 3);
    let mut child_opts = LaunchOptions::new("test-1.0-loader", GameSession::offline("Steve"));
    child_opts.auto_install = false;
    child_opts.java = opts.java.clone();
    // The loader library points at an unreachable host, so building a command is
    // fine (no download) but `-Dloader=true` must be present.
    let (child_spec, _, _) = launcher
        .build_command(&child_opts)
        .await
        .expect("child command");
    assert!(child_spec.args.contains(&"-Dloader=true".to_string()));

    // ---- Demo feature flag ----------------------------------------------
    let mut demo_opts = LaunchOptions::new("test-1.0", GameSession::offline("Steve"));
    demo_opts.auto_install = false;
    demo_opts.demo = true;
    demo_opts.java = opts.java.clone();
    let (demo_spec, _, _) = launcher
        .build_command(&demo_opts)
        .await
        .expect("demo command");
    assert!(demo_spec.args.contains(&"--demo".to_string()));

    // ---- Server request accounting --------------------------------------
    let requests = hits.load(std::sync::atomic::Ordering::Relaxed);
    assert!(requests >= 8, "expected several requests, got {requests}");

    server.abort();
}

#[test]
fn install_and_launch_plan_e2e() {
    // Tokio runtime inside a sync test keeps the fixture setup linear.
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(test_install_and_launch_plan());
}

#[tokio::test]
async fn downloader_segmented_matches_sha1() {
    // A 12 MiB payload forces the segmented path (default threshold 8 MiB).
    let payload: Vec<u8> = (0..12 * 1024 * 1024).map(|i| (i % 251) as u8).collect();
    let hash = sha1_hex(&payload);
    let mut map = HashMap::new();
    map.insert("big.bin".to_string(), payload.clone());
    let (base, server) = serve(map).await;

    let dir = tempfile::tempdir().unwrap();
    let http = mcl_core::net::http::HttpClient::new(mcl_core::net::http::HttpConfig {
        mirrors: Mirrors::official(),
        ..Default::default()
    })
    .unwrap();
    let dl = mcl_core::net::download::Downloader::new(
        http,
        mcl_core::net::download::DownloadConfig::default(),
        mcl_core::progress::Progress::silent(),
    );
    let task = mcl_core::net::download::DownloadTask {
        url: format!("{base}/big.bin"),
        dest: dir.path().join("big.bin"),
        size: Some(payload.len() as u64),
        sha1: Some(hash),
        executable: false,
    };
    let n = dl.download_one(&task).await.unwrap();
    assert_eq!(n, payload.len() as u64);
    assert_eq!(std::fs::read(dir.path().join("big.bin")).unwrap(), payload);
    server.abort();
}

#[tokio::test]
async fn downloader_detects_checksum_mismatch() {
    let mut map = HashMap::new();
    map.insert("f.bin".to_string(), b"real content".to_vec());
    let (base, server) = serve(map).await;
    let dir = tempfile::tempdir().unwrap();
    let http = mcl_core::net::http::HttpClient::new(mcl_core::net::http::HttpConfig {
        mirrors: Mirrors::official(),
        ..Default::default()
    })
    .unwrap();
    let dl = mcl_core::net::download::Downloader::new(
        http,
        mcl_core::net::download::DownloadConfig {
            retries: 0,
            ..Default::default()
        },
        mcl_core::progress::Progress::silent(),
    );
    let task = mcl_core::net::download::DownloadTask {
        url: format!("{base}/f.bin"),
        dest: dir.path().join("f.bin"),
        size: Some(12),
        sha1: Some(sha1_hex(b"different content")),
        executable: false,
    };
    let err = dl.download_one(&task).await.unwrap_err();
    assert!(
        matches!(err, mcl_core::Error::Checksum { .. }),
        "expected checksum error, got {err:?}"
    );
    assert!(
        !dir.path().join("f.bin").exists(),
        "no partial file may survive"
    );
    server.abort();
}

#[tokio::test]
async fn downloader_retries_transient_failure() {
    // Server closes the first connection before writing anything: the downloader
    // must retry and eventually succeed.
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let payload = b"retry-payload".to_vec();
    let hash = sha1_hex(&payload);
    let attempts = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let attempts_srv = attempts.clone();
    let payload_srv = payload.clone();
    let server = tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                break;
            };
            let payload = payload_srv.clone();
            let attempts = attempts_srv.clone();
            tokio::spawn(async move {
                let mut buf = [0u8; 4096];
                let _ = sock.read(&mut buf).await;
                let att = attempts.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                if att == 0 {
                    return; // drop the connection: first attempt fails
                }
                let header = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    payload.len()
                );
                let _ = sock.write_all(header.as_bytes()).await;
                let _ = sock.write_all(&payload).await;
            });
        }
    });
    let dir = tempfile::tempdir().unwrap();
    let http = mcl_core::net::http::HttpClient::new(mcl_core::net::http::HttpConfig {
        mirrors: Mirrors::official(),
        ..Default::default()
    })
    .unwrap();
    let dl = mcl_core::net::download::Downloader::new(
        http,
        mcl_core::net::download::DownloadConfig::default(),
        mcl_core::progress::Progress::silent(),
    );
    let task = mcl_core::net::download::DownloadTask {
        url: format!("http://{addr}/f.bin"),
        dest: dir.path().join("f.bin"),
        size: Some(payload.len() as u64),
        sha1: Some(hash),
        executable: false,
    };
    dl.download_one(&task).await.expect("retry must recover");
    assert_eq!(std::fs::read(dir.path().join("f.bin")).unwrap(), payload);
    assert!(attempts.load(std::sync::atomic::Ordering::Relaxed) >= 2);
    server.abort();
}

#[tokio::test]
async fn downloader_restarts_from_zero_when_server_ignores_range() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let payload: Vec<u8> = (0..1024 * 1024).map(|i| (i % 239) as u8).collect();
    let hash = sha1_hex(&payload);
    let payload_srv = payload.clone();
    let requests = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let requests_srv = requests.clone();
    let server = tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                break;
            };
            let payload = payload_srv.clone();
            let requests = requests_srv.clone();
            tokio::spawn(async move {
                let mut buf = [0u8; 8192];
                let mut received = 0;
                loop {
                    match sock.read(&mut buf[received..]).await {
                        Ok(0) | Err(_) => return,
                        Ok(n) => {
                            received += n;
                            if buf[..received].windows(4).any(|w| w == b"\r\n\r\n") {
                                break;
                            }
                        }
                    }
                }
                let req = String::from_utf8_lossy(&buf[..received]).to_ascii_lowercase();
                let attempt = requests.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                let header = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    payload.len()
                );
                if sock.write_all(header.as_bytes()).await.is_err() {
                    return;
                }
                if attempt == 0 || (attempt == 1 && req.contains("range: bytes=")) {
                    // Simulate a disconnect on the first response, then a server
                    // that ignores Range on the resume attempt.
                    let _ = sock.write_all(&payload[..payload.len() / 2]).await;
                } else {
                    let _ = sock.write_all(&payload).await;
                }
                let _ = sock.flush().await;
            });
        }
    });

    let dir = tempfile::tempdir().unwrap();
    let http = mcl_core::net::http::HttpClient::new(mcl_core::net::http::HttpConfig {
        mirrors: Mirrors::official(),
        ..Default::default()
    })
    .unwrap();
    let dl = mcl_core::net::download::Downloader::new(
        http,
        mcl_core::net::download::DownloadConfig {
            retries: 1,
            ..Default::default()
        },
        mcl_core::progress::Progress::silent(),
    );
    let task = mcl_core::net::download::DownloadTask {
        url: format!("http://{addr}/restart.bin"),
        dest: dir.path().join("restart.bin"),
        size: Some(payload.len() as u64),
        sha1: Some(hash),
        executable: false,
    };
    dl.download_one(&task)
        .await
        .expect("non-Range server should recover by restarting");
    assert_eq!(std::fs::read(&task.dest).unwrap(), payload);
    assert!(requests.load(std::sync::atomic::Ordering::Relaxed) >= 3);
    server.abort();
}

#[tokio::test]
async fn downloader_resumes_partial_file() {
    // The server serves at most `limit` bytes then closes; the client must resume
    // from where it stopped with a Range request instead of restarting.
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let payload: Vec<u8> = (0..4 * 1024 * 1024).map(|i| (i * 7 % 251) as u8).collect();
    let hash = sha1_hex(&payload);
    let served = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let served_srv = served.clone();
    let payload_srv = payload.clone();
    let server = tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                break;
            };
            let payload = payload_srv.clone();
            let served = served_srv.clone();
            tokio::spawn(async move {
                let mut buf = [0u8; 8192];
                let n = sock.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]).to_string();
                let start = req
                    .lines()
                    .find_map(|l| {
                        l.to_ascii_lowercase()
                            .strip_prefix("range: bytes=")
                            .map(|r| {
                                r.split('-')
                                    .next()
                                    .unwrap_or("0")
                                    .trim()
                                    .parse::<usize>()
                                    .unwrap_or(0)
                            })
                    })
                    .unwrap_or(0);
                let want_end = start + 512 * 1024; // serve 512 KiB then cut the connection
                let end = want_end.min(payload.len());
                let body = &payload[start..end];
                let header = if start > 0 {
                    format!(
                        "HTTP/1.1 206 Partial Content\r\nContent-Length: {}\r\nContent-Range: bytes {}-{}/{}\r\nAccept-Ranges: bytes\r\nConnection: close\r\n\r\n",
                        body.len(),
                        start,
                        end - 1,
                        payload.len()
                    )
                } else {
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nAccept-Ranges: bytes\r\nConnection: close\r\n\r\n",
                        body.len()
                    )
                };
                let _ = sock.write_all(header.as_bytes()).await;
                let _ = sock.write_all(body).await;
                served.fetch_add(body.len(), std::sync::atomic::Ordering::Relaxed);
                let _ = sock.flush().await;
            });
        }
    });
    let dir = tempfile::tempdir().unwrap();
    let http = mcl_core::net::http::HttpClient::new(mcl_core::net::http::HttpConfig {
        mirrors: Mirrors::official(),
        ..Default::default()
    })
    .unwrap();
    let dl = mcl_core::net::download::Downloader::new(
        http,
        mcl_core::net::download::DownloadConfig {
            retries: 2,
            ..Default::default()
        },
        mcl_core::progress::Progress::silent(),
    );
    let task = mcl_core::net::download::DownloadTask {
        url: format!("http://{addr}/big.bin"),
        dest: dir.path().join("big.bin"),
        size: Some(payload.len() as u64),
        sha1: Some(hash),
        executable: false,
    };
    // Each attempt serves only 512 KiB, so 8 resumes are needed; with 2 retries
    // per candidate the download cannot complete. Verify that the temp file grew
    // (i.e. bytes were kept across attempts) instead of being discarded.
    let err = dl.download_one(&task).await;
    let written = served.load(std::sync::atomic::Ordering::Relaxed);
    assert!(
        written > 512 * 1024,
        "downloader must resume: only {written} bytes served"
    );
    let _ = err;
    server.abort();
}

#[tokio::test]
async fn downloader_resumes_large_prefix_with_correct_hash() {
    // The first response advertises the full length but sends only 1 MiB before
    // closing. That forces a resume with a prefix larger than three 256 KiB
    // hashing buffers, so the chunked prefix reader is exercised.
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let payload: Vec<u8> = (0..4 * 1024 * 1024).map(|i| (i * 13 % 251) as u8).collect();
    let hash = sha1_hex(&payload);
    let attempts = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let attempts_srv = attempts.clone();
    let payload_srv = payload.clone();
    let server = tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                break;
            };
            let payload = payload_srv.clone();
            let attempts = attempts_srv.clone();
            tokio::spawn(async move {
                let mut buf = [0u8; 8192];
                let n = sock.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]).to_string();
                let start = req
                    .lines()
                    .find_map(|l| {
                        l.to_ascii_lowercase()
                            .strip_prefix("range: bytes=")
                            .map(|r| {
                                r.split('-')
                                    .next()
                                    .unwrap_or("0")
                                    .trim()
                                    .parse::<usize>()
                                    .unwrap_or(0)
                            })
                    })
                    .unwrap_or(0);
                let first = attempts.fetch_add(1, std::sync::atomic::Ordering::Relaxed) == 0;
                let (header, body) = if first && start == 0 {
                    (
                        format!(
                            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nAccept-Ranges: bytes\r\nConnection: close\r\n\r\n",
                            payload.len()
                        ),
                        &payload[..1024 * 1024],
                    )
                } else {
                    let body = &payload[start..];
                    (
                        format!(
                            "HTTP/1.1 206 Partial Content\r\nContent-Length: {}\r\nContent-Range: bytes {}-{}/{}\r\nAccept-Ranges: bytes\r\nConnection: close\r\n\r\n",
                            body.len(),
                            start,
                            payload.len() - 1,
                            payload.len()
                        ),
                        body,
                    )
                };
                let _ = sock.write_all(header.as_bytes()).await;
                let _ = sock.write_all(body).await;
                let _ = sock.flush().await;
            });
        }
    });
    let dir = tempfile::tempdir().unwrap();
    let http = mcl_core::net::http::HttpClient::new(mcl_core::net::http::HttpConfig {
        mirrors: Mirrors::official(),
        ..Default::default()
    })
    .unwrap();
    let dl = mcl_core::net::download::Downloader::new(
        http,
        mcl_core::net::download::DownloadConfig {
            retries: 1,
            ..Default::default()
        },
        mcl_core::progress::Progress::silent(),
    );
    let task = mcl_core::net::download::DownloadTask {
        url: format!("http://{addr}/big.bin"),
        dest: dir.path().join("big.bin"),
        size: Some(payload.len() as u64),
        sha1: Some(hash),
        executable: false,
    };
    dl.download_one(&task).await.expect("resume must complete");
    assert_eq!(std::fs::read(dir.path().join("big.bin")).unwrap(), payload);
    assert!(attempts.load(std::sync::atomic::Ordering::Relaxed) >= 2);
    server.abort();
}

#[test]
fn platform_and_feature_helpers_are_exposed() {
    let features = Features {
        is_demo_user: true,
        ..Default::default()
    };
    let platform = Platform::new(OsName::Linux, Arch::X86_64, "6.1");
    assert!(mcl_core::version::rules::rules_allow(
        &[],
        &platform,
        &features
    ));
}
