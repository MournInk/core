//! Independent timing / CPU-spin / local end-to-end probe for MCL Core.
//!
//! Build:  cargo build --release -p mcl-bench --bin perf-probe
//!         cargo build --profile bench -p mcl-bench --bin perf-probe   (symbols for sample)
//!
//!   timing              robust per-op timings (warmup + 5 samples)
//!   hash <file> [reps]  sha1_file timing + digest
//!   cpu <op> [secs]     spin on one hot path for /usr/bin/sample
//!   e2e [flags]         cold+warm install against in-process loopback server
//!   zip-extract         reproduce zip.extract_512_entries + copy baseline
//!   storage             atomic_write variants (quantifies double ensure_parent)
//!   prepare-cli <dir>   offline CLI fixture (primed MetaCache + fake JDK 25)
//!
//! No internet access is used.

use mcl_core::auth::GameSession;
use mcl_core::install::InstallOptions;
use mcl_core::launch::command::{GcChoice, JavaOptions};
use mcl_core::net::download::DownloadConfig;
use mcl_core::net::http::HttpConfig;
use mcl_core::net::mirror::Mirrors;
use mcl_core::progress::{ProgressEvent, ProgressSink};
use mcl_core::version::rules::{Arch, Features, OsName, Platform};
use mcl_core::{Launcher, LauncherConfig};
use std::collections::HashMap;
use std::hint::black_box;
use std::io::{Read, Seek, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

fn fixture(name: &str) -> Vec<u8> {
    let p = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("fixtures")
        .join(name);
    std::fs::read(&p).unwrap_or_else(|e| panic!("missing fixture {}: {e}", p.display()))
}

fn bench_gen_index(n: usize) -> Vec<u8> {
    let mut s = String::with_capacity(n * 110 + 64);
    s.push_str("{\"objects\":{");
    for i in 0..n {
        if i > 0 {
            s.push(',');
        }
        let mut hash = String::with_capacity(40);
        for j in 0..40 {
            hash.push(char::from_digit(((i * 31 + j * 17) % 16) as u32, 16).unwrap());
        }
        s.push_str(&format!(
            "\"minecraft/sounds/dir{i}/{i}.ogg\":{{\"hash\":\"{hash}\",\"size\":{}}}",
            1024 + i
        ));
    }
    s.push_str("}}");
    s.into_bytes()
}

fn unique_index(n: usize) -> Vec<u8> {
    let mut s = String::with_capacity(n * 122 + 64);
    s.push_str("{\"objects\":{");
    for i in 0..n {
        if i > 0 {
            s.push(',');
        }
        let hash = format!(
            "{i:08x}{:032x}",
            (i as u128 + 1).wrapping_mul(0x9e37_79b9_7f4a_7c15_1234_5678_9abc_def1)
        );
        s.push_str(&format!(
            "\"minecraft/sounds/dir{}/{}.ogg\":{{\"hash\":\"{hash}\",\"size\":{}}}",
            i % 97,
            i,
            1024 + i
        ));
    }
    s.push_str("}}");
    s.into_bytes()
}

fn median(v: &[f64]) -> f64 {
    let mut s = v.to_vec();
    s.sort_by(|a, b| a.partial_cmp(b).unwrap());
    s[s.len() / 2]
}

// ---------------------------------------------------------------------------
// timing
// ---------------------------------------------------------------------------

struct TimingRow {
    name: &'static str,
    iters: u64,
    samples: Vec<f64>,
    note: &'static str,
}

fn time_op<F: FnMut()>(
    rows: &mut Vec<TimingRow>,
    name: &'static str,
    target: Duration,
    mut f: F,
    note: &'static str,
) {
    let est = {
        let t = Instant::now();
        f();
        t.elapsed().as_nanos().max(1) as u64
    };
    let iters = (target.as_nanos() as u64 / est).clamp(1, 1_000_000);
    for _ in 0..iters {
        f();
    }
    let mut samples = Vec::with_capacity(5);
    for _ in 0..5 {
        let t = Instant::now();
        for _ in 0..iters {
            f();
        }
        samples.push(t.elapsed().as_secs_f64() * 1e9 / iters as f64);
    }
    rows.push(TimingRow {
        name,
        iters,
        samples,
        note,
    });
}

macro_rules! t {
    ($rows:expr, $name:expr, $target:expr, $note:expr, $body:block) => {
        time_op(&mut $rows, $name, $target, || $body, $note)
    };
}

fn cmd_timing() {
    let version_bytes = fixture("version.json");
    let manifest_bytes = fixture("manifest.json");
    let bench_index = bench_gen_index(5000);
    let real_index = unique_index(5000);
    let paths = mcl_core::paths::GamePaths::new("/mc");
    let platform = Platform::new(OsName::Osx, Arch::Arm64, "14.2.1");
    let features = Features::default();
    let session = GameSession::offline("Steve");
    let parsed: mcl_core::version::model::VersionJson =
        serde_json::from_slice(&version_bytes).unwrap();
    let resolved = mcl_core::version::merge_chain(&[("26.3".to_string(), parsed)]).unwrap();
    let chain: Vec<(String, mcl_core::version::model::VersionJson)> = vec![(
        "26.3".to_string(),
        serde_json::from_slice(&version_bytes).unwrap(),
    )];
    let parsed_real: mcl_core::version::AssetIndex = serde_json::from_slice(&real_index).unwrap();
    let cp = resolved.classpath(&paths, &platform, &features).unwrap();
    let cp_string = cp
        .iter()
        .map(|p| p.to_string_lossy())
        .collect::<Vec<_>>()
        .join(":");
    let placeholders = mcl_core::resolve::build_placeholders(
        &resolved,
        &paths,
        &paths.root,
        "34",
        &session,
        "mcl-core",
        "0.1.0",
        &paths.version_natives_dir("26.3"),
        &cp_string,
    );
    let rules: Vec<mcl_core::version::rules::Rule> = serde_json::from_str(
        r#"[{"action":"allow","os":{"name":"osx"}},{"action":"disallow","os":{"arch":"x86"}},
            {"action":"allow","features":{"has_custom_resolution":true}}]"#,
    )
    .unwrap();
    let feat = Features {
        has_custom_resolution: true,
        ..Default::default()
    };
    let java = Path::new("/usr/bin/java");
    let java_opts = JavaOptions {
        max_memory_mb: Some(4096),
        gc: GcChoice::G1,
        ..Default::default()
    };
    let target = Duration::from_millis(40);
    let mut rows = Vec::new();

    t!(rows, "json.version_json", target, "44992 B real 26.3", {
        black_box(
            serde_json::from_slice::<mcl_core::version::model::VersionJson>(&version_bytes)
                .unwrap(),
        );
    });
    t!(rows, "json.version_manifest", target, "3791 B manifest", {
        black_box(
            serde_json::from_slice::<mcl_core::version::VersionManifest>(&manifest_bytes).unwrap(),
        );
    });
    t!(
        rows,
        "json.asset_index_5000_benchgen",
        target,
        "upstream generator (16 unique hashes)",
        {
            black_box(
                serde_json::from_slice::<mcl_core::version::AssetIndex>(&bench_index).unwrap(),
            );
        }
    );
    t!(
        rows,
        "json.asset_index_5000_unique",
        target,
        "5000 unique hashes",
        {
            black_box(
                serde_json::from_slice::<mcl_core::version::AssetIndex>(&real_index).unwrap(),
            );
        }
    );
    t!(
        rows,
        "version.merge_only",
        target,
        "already-parsed input",
        {
            black_box(mcl_core::version::merge_chain(&chain).unwrap());
        }
    );
    t!(
        rows,
        "version.resolve_single",
        target,
        "parse + merge (bench row)",
        {
            let v = mcl_core::version::parse_version(&version_bytes).unwrap();
            black_box(mcl_core::version::merge_chain(&[("26.3".to_string(), v)]).unwrap());
        }
    );
    t!(
        rows,
        "version.resolve_libraries",
        target,
        "114 applicable libs",
        {
            black_box(resolved.resolve_libraries(&platform, &features).unwrap());
        }
    );
    t!(
        rows,
        "version.classpath_build_only",
        target,
        "resolve_libraries + dedupe + client jar",
        {
            black_box(resolved.classpath(&paths, &platform, &features).unwrap());
        }
    );
    t!(
        rows,
        "version.classpath_build_incl_parse",
        target,
        "matches bench classpath_build row",
        {
            let v = mcl_core::version::parse_version(&version_bytes).unwrap();
            let r = mcl_core::version::merge_chain(&[("26.3".to_string(), v)]).unwrap();
            black_box(r.classpath(&paths, &platform, &features).unwrap());
        }
    );
    t!(
        rows,
        "launch.build_placeholders",
        target,
        "≈25 HashMap inserts",
        {
            black_box(mcl_core::resolve::build_placeholders(
                &resolved,
                &paths,
                &paths.root,
                "34",
                &session,
                "mcl-core",
                "0.1.0",
                &paths.version_natives_dir("26.3"),
                &cp_string,
            ));
        }
    );
    t!(
        rows,
        "launch.arguments_expand",
        target,
        "jvm + game args",
        {
            black_box(mcl_core::resolve::evaluate_launch_arguments(
                &resolved,
                &platform,
                &features,
                &placeholders,
            ));
        }
    );
    t!(
        rows,
        "launch.classpath_string",
        target,
        "81 entries joined",
        {
            black_box(
                cp.iter()
                    .map(|p| p.to_string_lossy())
                    .collect::<Vec<_>>()
                    .join(":"),
            );
        }
    );
    t!(rows, "launch.build_command", target, "full build_plan", {
        black_box(
            mcl_core::launch::command::build_plan(
                &resolved, &paths, &platform, &features, &session, java, 21, &java_opts, None,
            )
            .unwrap(),
        );
    });
    t!(rows, "rules.evaluate_3", target, "3 rules", {
        black_box(mcl_core::version::rules::rules_allow(
            &rules, &platform, &feat,
        ));
    });
    t!(
        rows,
        "asset_index.plan_5000",
        Duration::from_millis(80),
        "AssetPlan::from_index, unique hashes",
        {
            black_box(
                mcl_core::install::assets::AssetPlan::from_index(&parsed_real, &paths, "34")
                    .unwrap(),
            );
        }
    );
    t!(
        rows,
        "asset_index.parse_plan_5000",
        Duration::from_millis(80),
        "parse + plan, unique hashes",
        {
            let idx = mcl_core::version::parse_asset_index(&real_index).unwrap();
            black_box(
                mcl_core::install::assets::AssetPlan::from_index(&idx, &paths, "34").unwrap(),
            );
        }
    );
    {
        let plan =
            mcl_core::install::assets::AssetPlan::from_index(&parsed_real, &paths, "34").unwrap();
        t!(
            rows,
            "asset_index.plan_tasks_5000",
            target,
            "URL + PathBuf + hash clones",
            {
                black_box(plan.tasks());
            }
        );
    }
    t!(
        rows,
        "install.plan_build",
        target,
        "client + 114 libs, sorted",
        {
            black_box(
                mcl_core::install::plan::InstallPlan::build(
                    &resolved, &paths, &platform, &features,
                )
                .unwrap(),
            );
        }
    );

    let out = serde_json::json!({
        "probe": "perf-probe timing",
        "method": {"samples": 5, "warmup_batches": 1, "target_ms_per_batch": 40,
                   "value": "ns/op = median of 5 batches; each batch runs `iters` ops"},
        "rows": rows.iter().map(|r| {
            let med = median(&r.samples);
            let min = r.samples.iter().cloned().fold(f64::INFINITY, f64::min);
            let max = r.samples.iter().cloned().fold(0.0_f64, f64::max);
            let mut s = r.samples.clone(); s.sort_by(|a,b| a.partial_cmp(b).unwrap());
            serde_json::json!({
                "name": r.name, "iters_per_sample": r.iters,
                "samples_ns": r.samples.iter().map(|v| (v*1000.0).round()/1000.0).collect::<Vec<_>>(),
                "median_ns": (med*1000.0).round()/1000.0,
                "min_ns": (min*1000.0).round()/1000.0,
                "p95_ns": (s[s.len().saturating_sub(1)]*1000.0).round()/1000.0,
                "max_ns": (max*1000.0).round()/1000.0,
                "spread_pct": ((max-min)/med*100.0*1000.0).round()/1000.0,
                "note": r.note
            })
        }).collect::<Vec<_>>()
    });
    println!("{}", serde_json::to_string_pretty(&out).unwrap());
}

// ---------------------------------------------------------------------------
// hash
// ---------------------------------------------------------------------------

fn cmd_hash(args: &[String]) {
    let path = PathBuf::from(&args[0]);
    let reps: usize = args.get(1).and_then(|s| s.parse().ok()).unwrap_or(5);
    let size = std::fs::metadata(&path).unwrap().len();
    let mut secs = Vec::new();
    let mut digest = String::new();
    for _ in 0..reps {
        let t = Instant::now();
        digest = mcl_core::util::hash::sha1_file(&path).unwrap();
        secs.push(t.elapsed().as_secs_f64());
    }
    let med = median(&secs);
    let min = secs.iter().cloned().fold(f64::INFINITY, f64::min);
    let max = secs.iter().cloned().fold(0.0_f64, f64::max);
    println!(
        "{}",
        serde_json::to_string_pretty(&serde_json::json!({
            "probe": "perf-probe hash", "file": path.display().to_string(),
            "size_bytes": size, "sha1": digest, "repeats": reps, "seconds": secs,
            "median_seconds": med, "min_seconds": min, "max_seconds": max,
            "median_gib_per_s": size as f64/med/(1024.0*1024.0*1024.0),
            "median_mib_per_s": size as f64/med/(1024.0*1024.0),
            "spread_pct": (max-min)/med*100.0
        }))
        .unwrap()
    );
}

// ---------------------------------------------------------------------------
// CPU spin
// ---------------------------------------------------------------------------

fn cmd_cpu(op: &str, secs: u64) {
    let version_bytes = fixture("version.json");
    let real_index = unique_index(5000);
    let paths = mcl_core::paths::GamePaths::new("/mc");
    let platform = Platform::new(OsName::Osx, Arch::Arm64, "14.2.1");
    let features = Features::default();
    let session = GameSession::offline("Steve");
    let parsed: mcl_core::version::model::VersionJson =
        serde_json::from_slice(&version_bytes).unwrap();
    let resolved = mcl_core::version::merge_chain(&[("26.3".to_string(), parsed)]).unwrap();
    let parsed_real: mcl_core::version::AssetIndex = serde_json::from_slice(&real_index).unwrap();
    let cp_string = resolved
        .classpath(&paths, &platform, &features)
        .unwrap()
        .iter()
        .map(|p| p.to_string_lossy())
        .collect::<Vec<_>>()
        .join(":");
    let placeholders = mcl_core::resolve::build_placeholders(
        &resolved,
        &paths,
        &paths.root,
        "34",
        &session,
        "mcl-core",
        "0.1.0",
        &paths.version_natives_dir("26.3"),
        &cp_string,
    );
    let rules: Vec<mcl_core::version::rules::Rule> = serde_json::from_str(
        r#"[{"action":"allow","os":{"name":"osx"}},{"action":"disallow","os":{"arch":"x86"}},
            {"action":"allow","features":{"has_custom_resolution":true}}]"#,
    )
    .unwrap();
    let feat = Features {
        has_custom_resolution: true,
        ..Default::default()
    };
    let java = Path::new("/usr/bin/java");
    let java_opts = JavaOptions {
        max_memory_mb: Some(4096),
        gc: GcChoice::G1,
        ..Default::default()
    };
    let deadline = Instant::now() + Duration::from_secs(secs.max(1));
    let mut iters = 0u64;
    eprintln!("spinning op={op} for {secs}s");
    while Instant::now() < deadline {
        match op {
            "parse" => {
                let v =
                    serde_json::from_slice::<mcl_core::version::model::VersionJson>(&version_bytes)
                        .unwrap();
                black_box(v);
            }
            "resolve" => {
                let v = mcl_core::version::parse_version(&version_bytes).unwrap();
                let r = mcl_core::version::merge_chain(&[("26.3".to_string(), v)]).unwrap();
                black_box(r.classpath(&paths, &platform, &features).unwrap());
            }
            "launch" => {
                let p = mcl_core::launch::command::build_plan(
                    &resolved, &paths, &platform, &features, &session, java, 21, &java_opts, None,
                )
                .unwrap();
                black_box(p);
            }
            "asset-plan" => {
                let p =
                    mcl_core::install::assets::AssetPlan::from_index(&parsed_real, &paths, "34")
                        .unwrap();
                black_box(p);
            }
            "asset-full" => {
                let idx = mcl_core::version::parse_asset_index(&real_index).unwrap();
                let p =
                    mcl_core::install::assets::AssetPlan::from_index(&idx, &paths, "34").unwrap();
                black_box(p.tasks());
            }
            "rules" => {
                black_box(mcl_core::version::rules::rules_allow(
                    &rules, &platform, &feat,
                ));
            }
            "args" => {
                let a = mcl_core::resolve::evaluate_launch_arguments(
                    &resolved,
                    &platform,
                    &features,
                    &placeholders,
                );
                black_box(a);
            }
            other => {
                eprintln!("unknown op {other}");
                std::process::exit(2);
            }
        }
        iters += 1;
    }
    eprintln!("iterations={iters}");
    println!(
        "{}",
        serde_json::json!({"op": op, "seconds": secs, "iterations": iters})
    );
}

// ---------------------------------------------------------------------------
// zip extract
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

fn build_stored_zip(path: &Path, entries: usize, entry_size: usize) -> u64 {
    let data = vec![0x42u8; entry_size];
    let crc = crc32(&data);
    let mut w = std::io::BufWriter::new(std::fs::File::create(path).unwrap());
    let mut cd = Vec::new();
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
    w.flush().unwrap();
    (entries * entry_size) as u64
}

fn cmd_zip_extract() {
    let dir = tempfile::tempdir().unwrap();
    let zip_path = dir.path().join("test.zip");
    let (entries, entry_size) = (512usize, 128 * 1024usize);
    let total = build_stored_zip(&zip_path, entries, entry_size);
    let mut extracts = Vec::new();
    for r in 0..3 {
        let out = dir.path().join(format!("out{r}"));
        let t = Instant::now();
        let n = mcl_core::util::zip::ZipArchive::open(&zip_path)
            .unwrap()
            .extract_all(&out, &["META-INF/"])
            .unwrap();
        assert_eq!(n, entries);
        let s = t.elapsed().as_secs_f64();
        extracts.push(serde_json::json!({"seconds": s,
            "gib_per_s": total as f64/s/(1024.0*1024.0*1024.0),
            "mib_per_s": total as f64/s/(1024.0*1024.0)}));
    }
    let mut copies = Vec::new();
    for r in 0..3 {
        let out = dir.path().join(format!("copy{r}.bin"));
        let t = Instant::now();
        let mut src = std::fs::File::open(&zip_path).unwrap();
        let mut dst = std::fs::File::create(&out).unwrap();
        let mut buf = vec![0u8; 128 * 1024];
        loop {
            let n = src.read(&mut buf).unwrap();
            if n == 0 {
                break;
            }
            dst.write_all(&buf[..n]).unwrap();
        }
        dst.flush().unwrap();
        let s = t.elapsed().as_secs_f64();
        copies.push(
            serde_json::json!({"seconds": s, "gib_per_s": total as f64/s/(1024.0*1024.0*1024.0)}),
        );
    }
    println!(
        "{}",
        serde_json::to_string_pretty(&serde_json::json!({
            "probe": "perf-probe zip-extract",
            "input": {"entries": entries, "entry_size_bytes": entry_size, "total_bytes": total,
                      "compression": "stored (method 0)", "crc_verified_by_reader": false,
                      "page_cache_state": "warm (archive just written)"},
            "extract_runs": extracts, "sequential_copy_baseline_runs": copies
        }))
        .unwrap()
    );
}

// ---------------------------------------------------------------------------
// storage
// ---------------------------------------------------------------------------

fn cmd_storage() {
    let dir = tempfile::tempdir().unwrap();
    let files = 5000usize;
    let mut out =
        serde_json::json!({"probe": "perf-probe storage", "files": files, "bytes_per_file": 1024});
    let variant = |label: &str, pre_ensure: bool, precreate: bool| -> serde_json::Value {
        let mut runs = Vec::new();
        for r in 0..3 {
            let root = dir.path().join(format!("{label}-{r}"));
            if precreate {
                for d in 0..100 {
                    std::fs::create_dir_all(root.join(format!("d{d}"))).unwrap();
                }
            }
            let t = Instant::now();
            for i in 0..files {
                let path = root.join(format!("d{}/f{i}.bin", i % 100));
                if pre_ensure {
                    mcl_core::util::fs::ensure_parent(&path).unwrap();
                }
                mcl_core::util::fs::atomic_write(&path, &[0u8; 1024]).unwrap();
            }
            let s = t.elapsed().as_secs_f64();
            runs.push(serde_json::json!({"seconds": s, "us_per_file": s*1e6/files as f64}));
        }
        serde_json::json!({"label": label, "runs": runs})
    };
    out["variants"] = serde_json::json!([
        variant("atomic_write_only", false, false),
        variant("ensure_parent_then_atomic_write", true, false),
        variant("precreated_dirs_atomic_write", false, true)
    ]);
    let root = dir.path().join("atomic_write_only-0");
    let mut stats = Vec::new();
    for _ in 0..3 {
        let t = Instant::now();
        let mut n = 0;
        for i in 0..files {
            if std::fs::metadata(root.join(format!("d{}/f{i}.bin", i % 100))).is_ok() {
                n += 1;
            }
        }
        let s = t.elapsed().as_secs_f64();
        assert_eq!(n, files);
        stats.push(serde_json::json!({"ms": s*1000.0, "us_per_stat": s*1e6/files as f64}));
    }
    out["stats_runs"] = serde_json::json!(stats);
    println!("{}", serde_json::to_string_pretty(&out).unwrap());
}

// ---------------------------------------------------------------------------
// e2e fixture + server
// ---------------------------------------------------------------------------

struct RecEvent {
    stage: String,
    t_ms: f64,
    finished: bool,
    message: String,
}

struct Recorder {
    start: Mutex<Instant>,
    events: Mutex<Vec<RecEvent>>,
}

impl Recorder {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            start: Mutex::new(Instant::now()),
            events: Mutex::new(Vec::new()),
        })
    }
    fn reset(&self) {
        *self.start.lock().unwrap() = Instant::now();
        self.events.lock().unwrap().clear();
    }
    fn take(&self) -> Vec<RecEvent> {
        std::mem::take(&mut *self.events.lock().unwrap())
    }
    fn elapsed_ms(&self) -> f64 {
        self.start.lock().unwrap().elapsed().as_secs_f64() * 1000.0
    }
}

impl ProgressSink for Recorder {
    fn on_event(&self, event: ProgressEvent) {
        let t_ms = self.elapsed_ms();
        self.events.lock().unwrap().push(RecEvent {
            stage: format!("{:?}", event.stage),
            t_ms,
            finished: event.finished,
            message: event.message,
        });
    }
}

fn build_native_zip(entries: usize, entry_size: usize) -> Vec<u8> {
    let data = vec![0x37u8; entry_size];
    let crc = crc32(&data);
    let mut out = Vec::new();
    let mut cd = Vec::new();
    for i in 0..entries {
        let name = format!("lib{i}.dylib");
        let off = out.len() as u32;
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
        out.extend_from_slice(&data);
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
        cd.extend_from_slice(&off.to_le_bytes());
        cd.extend_from_slice(name.as_bytes());
    }
    let cd_start = out.len() as u32;
    let cd_size = cd.len() as u32;
    out.extend_from_slice(&cd);
    out.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&(entries as u16).to_le_bytes());
    out.extend_from_slice(&(entries as u16).to_le_bytes());
    out.extend_from_slice(&cd_size.to_le_bytes());
    out.extend_from_slice(&cd_start.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out
}

fn make_fixture(
    base: &str,
    assets: usize,
    libs: usize,
    client_bytes: usize,
    native_entries: usize,
    native_entry_bytes: usize,
) -> HashMap<String, Vec<u8>> {
    let mut files = HashMap::new();
    let mut lib_meta = Vec::new();
    for i in 0..libs {
        let data: Vec<u8> = (0..16 * 1024)
            .map(|j| ((i * 31 + j * 17 + 7) % 251) as u8)
            .collect();
        let sha1 = mcl_core::util::hash::sha1_hex(&data);
        files.insert(format!("libs/lib{i}.jar"), data.clone());
        lib_meta.push(serde_json::json!({
            "name": format!("com.example:lib{i}:1.0"),
            "downloads": {"artifact": {
                "path": format!("com/example/lib{i}/1.0/lib{i}-1.0.jar"),
                "sha1": sha1, "size": data.len(), "url": format!("{base}/libs/lib{i}.jar")}}
        }));
    }
    let native = build_native_zip(native_entries, native_entry_bytes);
    let native_sha = mcl_core::util::hash::sha1_hex(&native);
    files.insert("native.jar".into(), native.clone());
    lib_meta.push(serde_json::json!({
        "name": "com.example:native:1.0",
        "natives": {"osx": "natives-osx"},
        "extract": {"exclude": ["META-INF/"]},
        "downloads": {"classifiers": {"natives-osx": {
            "path": "com/example/native/1.0/native-1.0-natives-osx.jar",
            "sha1": native_sha, "size": native.len(), "url": format!("{base}/native.jar")}}}
    }));
    let client = vec![0x5Au8; client_bytes];
    let client_sha = mcl_core::util::hash::sha1_hex(&client);
    files.insert("client.jar".into(), client.clone());
    let mut objects = serde_json::Map::new();
    for i in 0..assets {
        let size = 64 + (i % 256);
        let data: Vec<u8> = (0..size)
            .map(|j| ((i * 13 + j * 7 + 3) % 251) as u8)
            .collect();
        let hash = mcl_core::util::hash::sha1_hex(&data);
        files.insert(format!("assets/{}/{}", &hash[..2], hash), data.clone());
        objects.insert(
            format!("minecraft/sounds/group{}/{i}.ogg", i % 97),
            serde_json::json!({"hash": hash, "size": data.len()}),
        );
    }
    let index_bytes = serde_json::to_vec(&serde_json::json!({"objects": objects})).unwrap();
    let index_sha = mcl_core::util::hash::sha1_hex(&index_bytes);
    let version = serde_json::json!({
        "id": "perf-test", "type": "release", "mainClass": "com.example.perf.Main",
        "javaVersion": {"majorVersion": 17}, "assets": "perfassets",
        "assetIndex": {"id": "perfassets", "sha1": index_sha, "size": index_bytes.len(),
                       "url": format!("{base}/assets/index.json")},
        "downloads": {"client": {"sha1": client_sha, "size": client.len(),
                                 "url": format!("{base}/client.jar")}},
        "libraries": lib_meta,
        "arguments": {
            "game": ["--username", "${auth_player_name}", "--version", "${version_name}",
                     "--gameDir", "${game_directory}"],
            "jvm": ["-Djava.library.path=${natives_directory}", "-cp", "${classpath}"]
        }
    });
    files.insert(
        "versions/perf-test.json".into(),
        serde_json::to_vec(&version).unwrap(),
    );
    let manifest = serde_json::json!({
        "latest": {"release": "perf-test", "snapshot": "perf-test"},
        "versions": [{"id": "perf-test", "type": "release", "url": format!("{base}/versions/perf-test.json")}]
    });
    files.insert(
        "manifest.json".into(),
        serde_json::to_vec(&manifest).unwrap(),
    );
    files
}

async fn spawn_server(
    files: Arc<HashMap<String, Vec<u8>>>,
    hits: Arc<AtomicUsize>,
) -> (String, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let base = format!("http://{addr}");
    let handle = tokio::spawn(async move {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                break;
            };
            let files = files.clone();
            let hits = hits.clone();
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
                let path = req
                    .lines()
                    .next()
                    .unwrap_or_default()
                    .split_whitespace()
                    .nth(1)
                    .unwrap_or("/")
                    .trim_start_matches('/')
                    .to_string();
                let range = req.lines().find_map(|l| {
                    l.to_ascii_lowercase()
                        .strip_prefix("range: bytes=")
                        .map(|r| r.trim().to_string())
                });
                hits.fetch_add(1, Ordering::Relaxed);
                let Some(data) = files.get(&path) else {
                    let _ = socket.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").await;
                    return;
                };
                let (status, slice) = match range {
                    Some(r) => {
                        let mut it = r.split('-');
                        let start: usize = it.next().unwrap_or("0").trim().parse().unwrap_or(0);
                        let end = it
                            .next()
                            .and_then(|e| e.trim().parse().ok())
                            .unwrap_or(data.len() - 1)
                            .min(data.len() - 1);
                        if start > end {
                            return;
                        }
                        ("206 Partial Content", &data[start..=end])
                    }
                    None => ("200 OK", &data[..]),
                };
                let header = format!(
                    "HTTP/1.1 {status}\r\nContent-Length: {}\r\nAccept-Ranges: bytes\r\nConnection: close\r\n\r\n",
                    slice.len()
                );
                if socket.write_all(header.as_bytes()).await.is_err() {
                    return;
                }
                for c in slice.chunks(256 * 1024) {
                    if socket.write_all(c).await.is_err() {
                        return;
                    }
                }
                let _ = socket.flush().await;
            });
        }
    });
    (base, handle)
}

fn phases(events: &[RecEvent], total_ms: f64) -> serde_json::Value {
    let find = |stage: &str, finished: bool| {
        events
            .iter()
            .find(|e| e.stage == stage && e.finished == finished)
            .map(|e| e.t_ms)
    };
    let vs = find("Verify", false).unwrap_or(0.0);
    let ve = find("Verify", true).unwrap_or(vs);
    let ls = find("Libraries", false);
    let ns = find("Natives", false).unwrap_or(ve);
    let ne = find("Natives", true).unwrap_or(ns);
    let as_ = find("Assets", false).unwrap_or(ne);
    let ae = find("Assets", true).unwrap_or(total_ms);
    serde_json::json!({
        "pre_verify_metadata_and_plan_ms": vs,
        "verify_ms": ve - vs,
        "libraries_download_ms": ls.map(|x| ns - x).unwrap_or(0.0),
        "natives_extract_ms": ne - ns,
        "assets_check_and_download_ms": ae - as_,
        "tail_after_assets_ms": (total_ms - ae).max(0.0),
        "events": events.iter().map(|e| serde_json::json!({
            "stage": e.stage, "t_ms": (e.t_ms*1000.0).round()/1000.0,
            "finished": e.finished, "message": e.message
        })).collect::<Vec<_>>()
    })
}

fn cmd_e2e(args: &[String]) {
    let mut assets = 2000usize;
    let mut libs = 128usize;
    let mut client_mib = 8usize;
    let mut native_entries = 12usize;
    let mut native_entry_bytes = 8 * 1024usize;
    let mut runs = 3usize;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--assets" => {
                assets = args[i + 1].parse().unwrap();
                i += 2;
            }
            "--libs" => {
                libs = args[i + 1].parse().unwrap();
                i += 2;
            }
            "--client-mib" => {
                client_mib = args[i + 1].parse().unwrap();
                i += 2;
            }
            "--native-entries" => {
                native_entries = args[i + 1].parse().unwrap();
                i += 2;
            }
            "--native-entry-kib" => {
                native_entry_bytes = args[i + 1].parse::<usize>().unwrap() * 1024;
                i += 2;
            }
            "--runs" => {
                runs = args[i + 1].parse().unwrap();
                i += 2;
            }
            other => {
                eprintln!("unknown e2e arg {other}");
                std::process::exit(2);
            }
        }
    }
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async move {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let files = Arc::new(make_fixture(&base, assets, libs, client_mib*1024*1024,
                                          native_entries, native_entry_bytes));
        let hits = Arc::new(AtomicUsize::new(0));
        let server = tokio::spawn({
            let files = files.clone();
            let hits = hits.clone();
            async move {
                // Reuse the same handler as spawn_server by accepting on this listener.
                use tokio::io::{AsyncReadExt, AsyncWriteExt};
                loop {
                    let Ok((mut socket, _)) = listener.accept().await else { break; };
                    let files = files.clone();
                    let hits = hits.clone();
                    tokio::spawn(async move {
                        let mut buf = vec![0u8; 16 * 1024];
                        let mut read = 0usize;
                        loop {
                            match socket.read(&mut buf[read..]).await {
                                Ok(0) => return,
                                Ok(n) => {
                                    read += n;
                                    if buf[..read].windows(4).any(|w| w == b"\r\n\r\n") { break; }
                                    if read == buf.len() { return; }
                                }
                                Err(_) => return,
                            }
                        }
                        let req = String::from_utf8_lossy(&buf[..read]).to_string();
                        let path = req.lines().next().unwrap_or_default().split_whitespace()
                            .nth(1).unwrap_or("/").trim_start_matches('/').to_string();
                        let range = req.lines().find_map(|l| {
                            l.to_ascii_lowercase().strip_prefix("range: bytes=").map(|r| r.trim().to_string())
                        });
                        hits.fetch_add(1, Ordering::Relaxed);
                        let Some(data) = files.get(&path) else {
                            let _ = socket.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").await;
                            return;
                        };
                        let (status, slice) = match range {
                            Some(r) => {
                                let mut it = r.split('-');
                                let start: usize = it.next().unwrap_or("0").trim().parse().unwrap_or(0);
                                let end = it.next().and_then(|e| e.trim().parse().ok())
                                    .unwrap_or(data.len()-1).min(data.len()-1);
                                if start > end { return; }
                                ("206 Partial Content", &data[start..=end])
                            }
                            None => ("200 OK", &data[..]),
                        };
                        let header = format!("HTTP/1.1 {status}\r\nContent-Length: {}\r\nAccept-Ranges: bytes\r\nConnection: close\r\n\r\n", slice.len());
                        if socket.write_all(header.as_bytes()).await.is_err() { return; }
                        for c in slice.chunks(256*1024) {
                            if socket.write_all(c).await.is_err() { return; }
                        }
                        let _ = socket.flush().await;
                    });
                }
            }
        });
        let _ = spawn_server; // referenced to keep the helper compiled

        let config = LauncherConfig {
            manifest_url: Some(format!("{base}/manifest.json")),
            asset_base_url: Some(format!("{base}/assets")),
            http: HttpConfig { mirrors: Mirrors::official(), ..HttpConfig::default() },
            download: DownloadConfig { concurrency: 64, ..DownloadConfig::default() },
            ..LauncherConfig::new("/tmp/unused")
        };
        let mut results = Vec::new();
        for run in 0..runs {
            let dir = tempfile::tempdir().unwrap();
            let sink = Recorder::new();
            let mut cfg = config.clone();
            cfg.game_dir = dir.path().to_path_buf();
            cfg.shared_dir = None;
            cfg.progress = sink.clone();
            cfg.progress_interval = Duration::ZERO;
            let mut launcher = Launcher::new(cfg).unwrap();
            launcher.set_platform(Platform::new(OsName::Osx, Arch::Arm64, "14.0"));

            hits.store(0, Ordering::Relaxed);
            sink.reset();
            let t = Instant::now();
            let cold = launcher.install("perf-test", &InstallOptions::default()).await.unwrap();
            let cold_ms = t.elapsed().as_secs_f64()*1000.0;
            let cold_ev = sink.take();
            let cold_req = hits.swap(0, Ordering::Relaxed);

            sink.reset();
            let t = Instant::now();
            let warm = launcher.install("perf-test", &InstallOptions::default()).await.unwrap();
            let warm_ms = t.elapsed().as_secs_f64()*1000.0;
            let warm_ev = sink.take();
            let warm_req = hits.swap(0, Ordering::Relaxed);

            results.push(serde_json::json!({
                "run": run,
                "cold": {"total_ms": cold_ms, "requests": cold_req,
                    "downloaded": cold.downloaded, "already_valid": cold.already_valid,
                    "assets_checked": cold.assets_checked, "natives_extracted": cold.natives_extracted,
                    "bytes": cold.bytes, "throughput_mib_s": cold.throughput_bps/(1024.0*1024.0),
                    "phases": phases(&cold_ev, cold_ms)},
                "warm": {"total_ms": warm_ms, "requests": warm_req,
                    "downloaded": warm.downloaded, "already_valid": warm.already_valid,
                    "assets_checked": warm.assets_checked, "natives_extracted": warm.natives_extracted,
                    "bytes": warm.bytes, "phases": phases(&warm_ev, warm_ms)}
            }));
            eprintln!("run {run}: cold {cold_ms:.2} ms / {cold_req} req / {} dl; warm {warm_ms:.2} ms / {warm_req} req / {} dl",
                cold.downloaded, warm.downloaded);
        }
        server.abort();
        println!("{}", serde_json::to_string_pretty(&serde_json::json!({
            "probe": "perf-probe e2e",
            "fixture": {"assets": assets, "libraries": libs, "client_bytes": client_mib*1024*1024,
                "native_entries": native_entries, "native_entry_bytes": native_entry_bytes,
                "server": "in-process tokio HTTP/1.1, Range support, Connection: close",
                "network": "127.0.0.1 loopback only", "filesystem": "tempfile::tempdir on APFS"},
            "runs": results
        })).unwrap());
    });
}

// ---------------------------------------------------------------------------
// offline CLI fixture
// ---------------------------------------------------------------------------

fn fnv1a(s: &str) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in s.as_bytes() {
        h ^= *b as u64;
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

fn cmd_prepare_cli(dir: &Path) {
    let url = "https://launchermeta.mojang.com/mc/game/version_manifest_v2.json";
    std::fs::create_dir_all(dir.join("versions/26.3")).unwrap();
    std::fs::create_dir_all(dir.join("mcl/meta")).unwrap();
    let mut version: serde_json::Value = serde_json::from_slice(&fixture("version.json")).unwrap();
    let obj = version.as_object_mut().unwrap();
    obj.remove("logging");
    obj.insert("id".into(), serde_json::json!("26.3"));
    if let Some(j) = obj.get_mut("javaVersion").and_then(|v| v.as_object_mut()) {
        j.insert("majorVersion".into(), serde_json::json!(25));
    }
    std::fs::write(
        dir.join("versions/26.3/26.3.json"),
        serde_json::to_vec(&version).unwrap(),
    )
    .unwrap();

    let jdk = dir.join("fakejdk");
    std::fs::create_dir_all(jdk.join("bin")).unwrap();
    std::fs::write(jdk.join("bin/java"), b"#!/bin/sh\nexit 0\n").unwrap();
    std::fs::write(
        jdk.join("release"),
        "JAVA_VERSION=\"25.0.1\"\nIMPLEMENTOR=\"Fake\"\nOS_ARCH=\"aarch64\"\n",
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut p = std::fs::metadata(jdk.join("bin/java"))
            .unwrap()
            .permissions();
        p.set_mode(0o755);
        std::fs::set_permissions(jdk.join("bin/java"), p).unwrap();
    }

    let manifest = serde_json::json!({
        "latest": {"release": "26.3", "snapshot": "26.3"},
        "versions": [{"id": "26.3", "type": "release", "url": "offline://26.3"}]
    });
    let bytes = serde_json::to_vec(&manifest).unwrap();
    let meta = dir.join("mcl/meta");
    let body = meta.join(format!("{:016x}.bin", fnv1a(url)));
    std::fs::write(&body, &bytes).unwrap();
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs();
    std::fs::write(
        meta.join("index.json"),
        serde_json::to_vec(&serde_json::json!({
            url: {"etag": null, "last_modified": null, "saved_at": now, "size": bytes.len()}
        }))
        .unwrap(),
    )
    .unwrap();
    println!(
        "{}",
        serde_json::json!({"dir": dir.display().to_string(),
        "jdk": jdk.display().to_string(), "saved_at": now, "ttl_seconds": 60})
    );
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("timing") => cmd_timing(),
        Some("hash") => cmd_hash(&args[1..]),
        Some("cpu") => cmd_cpu(
            args.get(1).map(String::as_str).unwrap_or("launch"),
            args.get(2).and_then(|s| s.parse().ok()).unwrap_or(8),
        ),
        Some("e2e") => cmd_e2e(&args[1..]),
        Some("zip-extract") => cmd_zip_extract(),
        Some("storage") => cmd_storage(),
        Some("prepare-cli") => cmd_prepare_cli(Path::new(args.get(1).expect("prepare-cli <dir>"))),
        _ => {
            eprintln!(
                "usage: perf-probe <timing|hash <file> [reps]|cpu <op> [secs]|e2e [flags]|zip-extract|storage|prepare-cli <dir>>"
            );
            std::process::exit(2);
        }
    }
}
