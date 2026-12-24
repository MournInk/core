//! MCL Core benchmark suite.
//!
//! Run with `cargo run --release -p mcl-bench --bin mcl-bench`. Every benchmark is deterministic
//! and self-contained: file-system benchmarks use a temporary directory, network
//! benchmarks use an in-process HTTP/1.1 server with Range support, so the numbers
//! measure *MCL* rather than the internet.
//!
//! Set MCL_BENCH_SAMPLES, MCL_BENCH_DELAY_MS and MCL_BENCH_OUTPUT to reproduce a run.

mod report;

use mcl_core::net::download::{DownloadConfig, DownloadTask, Downloader};
use mcl_core::net::http::{HttpClient, HttpConfig};
use mcl_core::progress::Progress;
use std::io::{Seek, Write};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

// ---------------------------------------------------------------------------
// Harness
// ---------------------------------------------------------------------------

#[derive(Default)]
struct Results {
    rows: Vec<Row>,
    traffic: Vec<serde_json::Value>,
}

struct Row {
    name: &'static str,
    unit: &'static str,
    value: f64,
    throughput: Option<f64>,
    note: String,
}

impl Results {
    fn row(
        &mut self,
        name: &'static str,
        unit: &'static str,
        value: f64,
        throughput: Option<f64>,
        note: impl Into<String>,
    ) {
        self.rows.push(Row {
            name,
            unit,
            value,
            throughput,
            note: note.into(),
        });
    }

    fn print(&self) {
        println!();
        println!(
            "{:<32} {:>12} {:>10} {:>14}  note",
            "benchmark", "value", "unit", "throughput"
        );
        println!("{}", "-".repeat(112));
        for r in &self.rows {
            let tp = r
                .throughput
                .map(|t| {
                    if t >= 1024.0 * 1024.0 * 1024.0 {
                        format!("{:.2} GiB/s", t / (1024.0 * 1024.0 * 1024.0))
                    } else if t >= 1024.0 * 1024.0 {
                        format!("{:.1} MiB/s", t / (1024.0 * 1024.0))
                    } else if t >= 1024.0 {
                        format!("{:.1} KiB/s", t / 1024.0)
                    } else {
                        format!("{t:.0} B/s")
                    }
                })
                .unwrap_or_default();
            println!(
                "{:<32} {:>12.3} {:>10} {:>14}  {}",
                r.name, r.value, r.unit, tp, r.note
            );
        }
        println!();
    }
}

/// Time `iters` iterations of `f`, returning seconds per iteration.
fn bench<F: FnMut()>(iters: u32, mut f: F) -> f64 {
    for _ in 0..3 {
        f();
    }
    let start = Instant::now();
    for _ in 0..iters {
        f();
    }
    start.elapsed().as_secs_f64() / iters as f64
}

// ---------------------------------------------------------------------------
// Fixtures
// ---------------------------------------------------------------------------

fn benches_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn read_fixture(name: &str) -> Vec<u8> {
    let p = benches_dir().join("fixtures").join(name);
    std::fs::read(&p).unwrap_or_else(|e| panic!("missing fixture {}: {e}", p.display()))
}

/// Build a synthetic asset index of `n` objects to measure large-index parsing.
fn synthetic_asset_index(n: usize) -> Vec<u8> {
    let mut s = String::with_capacity(n * 110 + 64);
    s.push_str("{\"objects\":{");
    for i in 0..n {
        if i > 0 {
            s.push(',');
        }
        let mut hash = String::with_capacity(40);
        for j in 0..40 {
            let v = (i * 31 + j * 17) % 16;
            hash.push(char::from_digit(v as u32, 16).unwrap());
        }
        s.push_str(&format!(
            "\"minecraft/sounds/dir{i}/{i}.ogg\":{{\"hash\":\"{hash}\",\"size\":{}}}",
            1024 + i
        ));
    }
    s.push_str("}}");
    s.into_bytes()
}

// ---------------------------------------------------------------------------
// Benchmarks
// ---------------------------------------------------------------------------

fn bench_json(results: &mut Results) {
    let version = read_fixture("version.json");
    let manifest = read_fixture("manifest.json");
    let big_index = synthetic_asset_index(5000);

    let t = bench(500, || {
        let v: mcl_core::version::model::VersionJson = serde_json::from_slice(&version).unwrap();
        std::hint::black_box(v);
    });
    results.row(
        "json.version_json",
        "ms/parse",
        t * 1000.0,
        Some(version.len() as f64 / t),
        format!("{} KiB, real 26.3", version.len() / 1024),
    );

    let t = bench(2_000, || {
        let v: mcl_core::version::VersionManifest = serde_json::from_slice(&manifest).unwrap();
        std::hint::black_box(v);
    });
    results.row(
        "json.version_manifest",
        "ms/parse",
        t * 1000.0,
        Some(manifest.len() as f64 / t),
        format!("{} KiB", manifest.len() / 1024),
    );

    let t = bench(50, || {
        let v: mcl_core::version::AssetIndex = serde_json::from_slice(&big_index).unwrap();
        std::hint::black_box(v);
    });
    results.row(
        "json.asset_index_5000",
        "ms/parse",
        t * 1000.0,
        Some(big_index.len() as f64 / t),
        format!("{} KiB, 5000 objects", big_index.len() / 1024),
    );
}

fn bench_metadata(results: &mut Results) {
    let version = read_fixture("version.json");
    let paths = mcl_core::paths::GamePaths::new("/mc");
    let platform = mcl_core::version::rules::Platform::new(
        mcl_core::version::rules::OsName::Osx,
        mcl_core::version::rules::Arch::Arm64,
        "14.2.1",
    );
    let features = mcl_core::version::rules::Features::default();

    let t = bench(2_000, || {
        let v = mcl_core::version::parse_version(&version).unwrap();
        let r = mcl_core::version::merge_chain(&[("26.3".to_string(), v)]).unwrap();
        std::hint::black_box(r);
    });
    results.row(
        "version.resolve_single",
        "ms/op",
        t * 1000.0,
        None,
        "parse + merge",
    );

    let t = bench(2_000, || {
        let v = mcl_core::version::parse_version(&version).unwrap();
        let r = mcl_core::version::merge_chain(&[("26.3".to_string(), v)]).unwrap();
        let cp = r.classpath(&paths, &platform, &features).unwrap();
        std::hint::black_box(cp);
    });
    results.row(
        "version.classpath_build",
        "ms/op",
        t * 1000.0,
        None,
        "114 libs → 81 entries",
    );

    let rules: Vec<mcl_core::version::rules::Rule> = serde_json::from_str(
        r#"[{"action":"allow","os":{"name":"osx"}},
            {"action":"disallow","os":{"arch":"x86"}},
            {"action":"allow","features":{"has_custom_resolution":true}}]"#,
    )
    .unwrap();
    let feat = mcl_core::version::rules::Features {
        has_custom_resolution: true,
        ..Default::default()
    };
    let t = bench(100_000, || {
        let ok = mcl_core::version::rules::rules_allow(&rules, &platform, &feat);
        std::hint::black_box(ok);
    });
    results.row(
        "rules.evaluate_3",
        "ns/op",
        t * 1e9,
        None,
        "3 rules, last-match-wins",
    );

    let v = mcl_core::version::parse_version(&version).unwrap();
    let r = mcl_core::version::merge_chain(&[("26.3".to_string(), v)]).unwrap();
    let session = mcl_core::auth::GameSession::offline("Steve");
    let natives = paths.version_natives_dir("26.3");
    let placeholders = mcl_core::resolve::build_placeholders(
        &r,
        &paths,
        &paths.root,
        "34",
        &session,
        "mcl-core",
        "0.1.0",
        &natives,
        "/cp",
    );
    let t = bench(5_000, || {
        let out =
            mcl_core::resolve::evaluate_launch_arguments(&r, &platform, &features, &placeholders);
        std::hint::black_box(out);
    });
    results.row(
        "launch.arguments_expand",
        "µs/op",
        t * 1e6,
        None,
        "jvm + game args of real 26.3",
    );

    let java = std::path::Path::new("/usr/bin/java");
    let opts = mcl_core::launch::command::JavaOptions {
        max_memory_mb: Some(4096),
        gc: mcl_core::launch::command::GcChoice::G1,
        ..Default::default()
    };
    let t = bench(5_000, || {
        let plan = mcl_core::launch::command::build_plan(
            &r, &paths, &platform, &features, &session, java, 21, &opts, None,
        )
        .unwrap();
        std::hint::black_box(plan);
    });
    results.row(
        "launch.build_command",
        "µs/op",
        t * 1e6,
        None,
        "full JVM command for 26.3",
    );

    // Classpath string building only (the part that grows with mod count).
    let cp = r.classpath(&paths, &platform, &features).unwrap();
    let t = bench(10_000, || {
        let mut s = String::new();
        for (i, p) in cp.iter().enumerate() {
            if i > 0 {
                s.push(':');
            }
            s.push_str(&p.to_string_lossy());
        }
        std::hint::black_box(s);
    });
    results.row(
        "launch.classpath_string",
        "µs/op",
        t * 1e6,
        None,
        format!("{} entries", cp.len()),
    );
}

fn bench_hashing(results: &mut Results) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("blob.bin");
    let size = 256 * 1024 * 1024u64;
    {
        let mut f = std::fs::File::create(&path).unwrap();
        let chunk = vec![0x5Au8; 1024 * 1024];
        for _ in 0..(size / chunk.len() as u64) {
            f.write_all(&chunk).unwrap();
        }
    }
    let start = Instant::now();
    let hex = mcl_core::util::hash::sha1_file(&path).unwrap();
    let secs = start.elapsed().as_secs_f64();
    assert_eq!(hex.len(), 40);
    results.row(
        "hash.sha1_file_256MiB",
        "s",
        secs,
        Some(size as f64 / secs),
        "single-threaded, 256 KiB buffer",
    );

    let mut paths = Vec::new();
    for i in 0..32 {
        let p = dir.path().join(format!("blob{i}.bin"));
        std::fs::write(&p, vec![i as u8; 8 * 1024 * 1024]).unwrap();
        paths.push(p);
    }
    let start = Instant::now();
    let digests = mcl_core::util::hash::sha1_files_parallel(&paths, 8);
    let secs = start.elapsed().as_secs_f64().max(1e-9);
    assert!(digests.iter().all(|d| d.is_ok()));
    results.row(
        "hash.parallel_32x8MiB",
        "s",
        secs,
        Some(256.0 * 1024.0 * 1024.0 / secs),
        "8 threads",
    );
}

fn bench_validation(results: &mut Results) {
    let dir = tempfile::tempdir().unwrap();
    let cache_path = dir.path().join("validation.json");
    let cache = mcl_core::install::validate::ValidationCache::open(&cache_path);
    let validator = mcl_core::install::validate::Validator::new(cache);
    let mut files = Vec::new();
    for i in 0..2000 {
        let p = dir.path().join(format!("f{i}.bin"));
        std::fs::write(&p, vec![(i % 251) as u8; 2048]).unwrap();
        files.push(p);
    }
    let tasks: Vec<DownloadTask> = files
        .iter()
        .map(|p| DownloadTask {
            url: "unused".into(),
            dest: p.clone(),
            size: Some(2048),
            sha1: Some(mcl_core::util::hash::sha1_file(p).unwrap()),
            executable: false,
        })
        .collect();
    let start = Instant::now();
    let valid = tasks
        .iter()
        .filter(|t| validator.force_check(t).unwrap())
        .count();
    let cold = start.elapsed().as_secs_f64();
    assert_eq!(valid, tasks.len());
    validator.persist().unwrap();
    let start = Instant::now();
    let valid = tasks.iter().filter(|t| validator.check(t).unwrap()).count();
    let warm = start.elapsed().as_secs_f64();
    assert_eq!(valid, tasks.len());
    results.row(
        "validate.2000_cold_hash",
        "ms",
        cold * 1000.0,
        None,
        "SHA-1 of every file",
    );
    results.row(
        "validate.2000_warm_stat",
        "ms",
        warm * 1000.0,
        None,
        "primed validation cache",
    );
}

/// Minimal HTTP/1.1 server supporting Range requests, for the download benchmark.
async fn spawn_mock_server(
    files: Vec<(String, Vec<u8>)>,
    sent: Arc<AtomicU64>,
    delay_ms: u64,
) -> (String, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let files = Arc::new(files);
    let handle = tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                break;
            };
            let files = files.clone();
            let sent = sent.clone();
            tokio::spawn(async move {
                let mut buf = vec![0u8; 16 * 1024];
                let mut read = 0usize;
                loop {
                    match socket.read(&mut buf[read..]).await {
                        Ok(0) => return,
                        Ok(n) => {
                            read += n;
                            if buf[..read].windows(4).any(|w| w == b"\r\n\r\n") {
                                break;
                            }
                            if read == buf.len() {
                                return;
                            }
                        }
                        Err(_) => return,
                    }
                }
                let req = String::from_utf8_lossy(&buf[..read]).to_string();
                let mut lines = req.lines();
                let request_line = lines.next().unwrap_or_default();
                let mut parts = request_line.split_whitespace();
                let _method = parts.next().unwrap_or_default();
                let path = parts
                    .next()
                    .unwrap_or("/")
                    .trim_start_matches('/')
                    .to_string();
                let range = req.lines().find_map(|l| {
                    let lower = l.to_ascii_lowercase();
                    lower
                        .strip_prefix("range: bytes=")
                        .map(|r| r.trim().to_string())
                });
                let Some((_, data)) = files.iter().find(|(name, _)| name == &path) else {
                    let _ = socket
                        .write_all(
                            b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                        )
                        .await;
                    return;
                };
                let (status, slice, content_range) = match range {
                    Some(r) => {
                        let mut it = r.split('-');
                        let start: usize = it.next().unwrap_or("0").trim().parse().unwrap_or(0);
                        let end: usize = it
                            .next()
                            .and_then(|e| e.trim().parse().ok())
                            .unwrap_or(data.len() - 1)
                            .min(data.len() - 1);
                        if start > end {
                            return;
                        }
                        (
                            "206 Partial Content",
                            &data[start..=end],
                            format!("Content-Range: bytes {start}-{end}/{}\r\n", data.len()),
                        )
                    }
                    None => ("200 OK", &data[..], String::new()),
                };
                let header = format!(
                    "HTTP/1.1 {status}\r\n{content_range}Content-Length: {}\r\nAccept-Ranges: bytes\r\nConnection: close\r\n\r\n",
                    slice.len()
                );
                if delay_ms != 0 {
                    tokio::time::sleep(std::time::Duration::from_millis(delay_ms)).await;
                }
                if socket.write_all(header.as_bytes()).await.is_err() {
                    return;
                }
                // Count payload selected by the server, independent of the downloader report.
                sent.fetch_add(slice.len() as u64, Ordering::Relaxed);
                for chunk in slice.chunks(256 * 1024) {
                    if socket.write_all(chunk).await.is_err() {
                        return;
                    }
                }
                let _ = socket.flush().await;
            });
        }
    });
    (format!("http://{addr}"), handle)
}

async fn bench_download(results: &mut Results, delay_ms: u64) {
    let mut files = Vec::new();
    for i in 0..64 {
        let name = format!("f{i}.bin");
        files.push((name, vec![(i % 251) as u8; 2 * 1024 * 1024]));
    }
    let sent = Arc::new(AtomicU64::new(0));
    let (base, server) = spawn_mock_server(files.clone(), sent.clone(), delay_ms).await;
    let dir = tempfile::tempdir().unwrap();
    let http = HttpClient::new(HttpConfig {
        mirrors: mcl_core::net::mirror::Mirrors::official(),
        ..HttpConfig::default()
    })
    .unwrap();

    for (label, segments, concurrency) in [
        ("download.64x2MiB_single", 1usize, 64usize),
        ("download.64x2MiB_segmented8", 8usize, 64usize),
    ] {
        let d = Downloader::new(
            http.clone(),
            DownloadConfig {
                concurrency,
                max_segments: segments,
                segment_min_size: if segments > 1 { 0 } else { u64::MAX / 2 },
                segment_size: 512 * 1024,
                ..DownloadConfig::default()
            },
            Progress::silent(),
        );
        let tasks: Vec<DownloadTask> = files
            .iter()
            .map(|(name, data)| DownloadTask {
                url: format!("{base}/{name}"),
                dest: dir.path().join(name),
                size: Some(data.len() as u64),
                sha1: Some(mcl_core::net::download::sha1_hex(data)),
                executable: false,
            })
            .collect();
        let start = Instant::now();
        let report = d.download_all(tasks).await.unwrap();
        let secs = start.elapsed().as_secs_f64();
        assert_eq!(report.files, 64);
        let served = sent.swap(0, Ordering::Relaxed);
        let expected = files.iter().map(|(_, data)| data.len() as u64).sum::<u64>();
        assert_eq!(report.bytes, expected);
        assert!(served >= expected);
        results.traffic.push(serde_json::json!({
            "name": label, "payload_bytes": expected, "scheduled_body_bytes": served,
            "repeated_body_bytes": served - expected,
        }));
        results.row(
            label,
            "MiB/s",
            (report.bytes as f64 / (1024.0 * 1024.0)) / secs,
            Some(report.bytes as f64 / secs),
            format!("{} files", report.files),
        );
        for (name, _) in &files {
            let _ = std::fs::remove_file(dir.path().join(name));
        }
    }
    server.abort();
    let _ = server.await;
}

fn bench_storage(results: &mut Results) {
    let dir = tempfile::tempdir().unwrap();
    let start = Instant::now();
    for i in 0..5000 {
        let path = dir.path().join(format!("d{}/f{i}.bin", i % 100));
        mcl_core::util::fs::ensure_parent(&path).unwrap();
        mcl_core::util::fs::atomic_write(&path, &[0u8; 1024]).unwrap();
    }
    let secs = start.elapsed().as_secs_f64();
    results.row(
        "storage.5000_atomic_writes",
        "s",
        secs,
        Some(5000.0 * 1024.0 / secs),
        "temp+rename, 1 KiB each",
    );

    let start = Instant::now();
    let mut present = 0u32;
    for i in 0..5000 {
        let path = dir.path().join(format!("d{}/f{i}.bin", i % 100));
        if std::fs::metadata(&path).is_ok() {
            present += 1;
        }
    }
    let secs = start.elapsed().as_secs_f64();
    assert_eq!(present, 5000);
    results.row(
        "storage.5000_stats",
        "ms",
        secs * 1000.0,
        None,
        "metadata() per file",
    );
}

fn bench_zip(results: &mut Results) {
    let dir = tempfile::tempdir().unwrap();
    let zip_path = dir.path().join("test.zip");
    let entries = 512usize;
    let data = vec![0x42u8; 128 * 1024];
    {
        let f = std::fs::File::create(&zip_path).unwrap();
        let mut w = std::io::BufWriter::new(f);
        let mut cd = Vec::new();
        let crc = crc32(&data);
        for i in 0..entries {
            let name = format!("dir{}/file{i}.bin", i % 16);
            let offset = w.stream_position().unwrap();
            w.write_all(&0x0403_4b50u32.to_le_bytes()).unwrap();
            w.write_all(&20u16.to_le_bytes()).unwrap();
            w.write_all(&0u16.to_le_bytes()).unwrap();
            w.write_all(&0u16.to_le_bytes()).unwrap();
            w.write_all(&0u16.to_le_bytes()).unwrap();
            w.write_all(&0u16.to_le_bytes()).unwrap();
            w.write_all(&crc.to_le_bytes()).unwrap();
            w.write_all(&(data.len() as u32).to_le_bytes()).unwrap();
            w.write_all(&(data.len() as u32).to_le_bytes()).unwrap();
            w.write_all(&(name.len() as u16).to_le_bytes()).unwrap();
            w.write_all(&0u16.to_le_bytes()).unwrap();
            w.write_all(name.as_bytes()).unwrap();
            w.write_all(&data).unwrap();
            cd.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
            cd.extend_from_slice(&20u16.to_le_bytes());
            cd.extend_from_slice(&20u16.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&crc.to_le_bytes());
            cd.extend_from_slice(&(data.len() as u32).to_le_bytes());
            cd.extend_from_slice(&(data.len() as u32).to_le_bytes());
            cd.extend_from_slice(&(name.len() as u16).to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&(0o100644u32 << 16).to_le_bytes());
            cd.extend_from_slice(&(offset as u32).to_le_bytes());
            cd.extend_from_slice(name.as_bytes());
        }
        let cd_offset = w.stream_position().unwrap();
        let cd_size = cd.len() as u32;
        w.write_all(&cd).unwrap();
        w.write_all(&0x0605_4b50u32.to_le_bytes()).unwrap();
        w.write_all(&0u16.to_le_bytes()).unwrap();
        w.write_all(&0u16.to_le_bytes()).unwrap();
        w.write_all(&(entries as u16).to_le_bytes()).unwrap();
        w.write_all(&(entries as u16).to_le_bytes()).unwrap();
        w.write_all(&cd_size.to_le_bytes()).unwrap();
        w.write_all(&(cd_offset as u32).to_le_bytes()).unwrap();
        w.write_all(&0u16.to_le_bytes()).unwrap();
    }
    let out = dir.path().join("out");
    let start = Instant::now();
    let mut archive = mcl_core::util::zip::ZipArchive::open(&zip_path).unwrap();
    let n = archive.extract_all(&out, &["META-INF/"]).unwrap();
    let secs = start.elapsed().as_secs_f64();
    assert_eq!(n, 512);
    let total = (entries as f64) * 128.0 * 1024.0;
    results.row(
        "zip.extract_512_entries",
        "MiB/s",
        total / secs / (1024.0 * 1024.0),
        Some(total / secs),
        "64 MiB stored zip",
    );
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

async fn suite(delay_ms: u64) -> Results {
    let mut results = Results::default();
    bench_json(&mut results);
    bench_metadata(&mut results);
    bench_hashing(&mut results);
    bench_validation(&mut results);
    bench_storage(&mut results);
    bench_zip(&mut results);
    bench_download(&mut results, delay_ms).await;
    results
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let count = std::env::var("MCL_BENCH_SAMPLES")
        .unwrap_or_else(|_| "5".into())
        .parse::<std::num::NonZeroUsize>()?
        .get();
    let delay_ms = std::env::var("MCL_BENCH_DELAY_MS")
        .unwrap_or_else(|_| "0".into())
        .parse()?;
    let out = std::env::var_os("MCL_BENCH_OUTPUT")
        .map(PathBuf::from)
        .unwrap_or_else(|| benches_dir().join("../../.mcl-refactor/benchmarks/latest.json"));
    let warmups = usize::from(count > 1);
    if warmups > 0 {
        suite(delay_ms).await;
    }
    let mut runs = Vec::new();
    for round in 1..=count {
        println!("MCL Core {} sample {round}/{count}", mcl_core::VERSION);
        let run = suite(delay_ms).await;
        run.print();
        runs.push(run);
    }
    let report = report::report(&runs, warmups, delay_ms);
    if let Some(parent) = out.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(&out, serde_json::to_vec_pretty(&report)?)?;
    println!("Results written to {}", out.display());
    Ok(())
}
