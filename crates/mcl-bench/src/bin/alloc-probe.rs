//! Counting-global-allocator probe for MCL Core hot paths.
//!
//! Run with:
//!   cargo build --release -p mcl-bench --bin alloc-probe
//!   ./target/release/alloc-probe > target/alloc-profile.json
//!
//! The probe installs a `#[global_allocator]` that counts allocation events and
//! requested bytes for the whole process. Each operation is warmed up once,
//! counters are snapshotted, the operation is executed N times with its output
//! dropped, and the counter delta is divided by N.
//!
//! What is counted:
//!   * `alloc_events` = alloc + alloc_zeroed + realloc calls
//!   * `allocated_bytes` = sum of requested sizes (for realloc: the new size)
//!   * `dealloc_events` / `freed_bytes` = matching frees (for realloc: old size)
//!   * `live_delta_bytes` = process-wide live-byte counter delta across the run
//!
//! The allocator adds atomic bookkeeping to every allocation, so the elapsed
//! timings printed here are NOT authoritative; use `perf-probe timing` for
//! timing. Allocation counts are exact for this single-threaded probe process.
//!
//! The allocator is process-global: allocations performed by printing, fixture
//! loading or setup are excluded by the snapshot/reset around each operation.

use std::alloc::{GlobalAlloc, Layout, System};
use std::hint::black_box;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

// ---------------------------------------------------------------------------
// Counting allocator
// ---------------------------------------------------------------------------

struct CountingAllocator;

static ALLOC_CALLS: AtomicU64 = AtomicU64::new(0);
static REALLOC_CALLS: AtomicU64 = AtomicU64::new(0);
static DEALLOC_CALLS: AtomicU64 = AtomicU64::new(0);
static ALLOCATED_BYTES: AtomicU64 = AtomicU64::new(0);
static FREED_BYTES: AtomicU64 = AtomicU64::new(0);
static LIVE_BYTES: AtomicU64 = AtomicU64::new(0);
static PEAK_LIVE_BYTES: AtomicU64 = AtomicU64::new(0);

#[inline]
fn note_alloc(size: usize) {
    ALLOC_CALLS.fetch_add(1, Ordering::Relaxed);
    ALLOCATED_BYTES.fetch_add(size as u64, Ordering::Relaxed);
    let live = LIVE_BYTES.fetch_add(size as u64, Ordering::Relaxed) + size as u64;
    PEAK_LIVE_BYTES.fetch_max(live, Ordering::Relaxed);
}

#[inline]
fn note_free(size: usize) {
    DEALLOC_CALLS.fetch_add(1, Ordering::Relaxed);
    FREED_BYTES.fetch_add(size as u64, Ordering::Relaxed);
    LIVE_BYTES.fetch_sub(size as u64, Ordering::Relaxed);
}

unsafe impl GlobalAlloc for CountingAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        note_alloc(layout.size());
        unsafe { System.alloc(layout) }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        note_alloc(layout.size());
        unsafe { System.alloc_zeroed(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        note_free(layout.size());
        unsafe { System.dealloc(ptr, layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        REALLOC_CALLS.fetch_add(1, Ordering::Relaxed);
        ALLOCATED_BYTES.fetch_add(new_size as u64, Ordering::Relaxed);
        FREED_BYTES.fetch_add(layout.size() as u64, Ordering::Relaxed);
        let live = LIVE_BYTES.load(Ordering::Relaxed);
        let next = live.saturating_sub(layout.size() as u64) + new_size as u64;
        LIVE_BYTES.store(next, Ordering::Relaxed);
        PEAK_LIVE_BYTES.fetch_max(next, Ordering::Relaxed);
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

#[global_allocator]
static GLOBAL: CountingAllocator = CountingAllocator;

#[derive(Clone, Copy, Debug, Default)]
struct Counters {
    alloc_calls: u64,
    realloc_calls: u64,
    dealloc_calls: u64,
    allocated_bytes: u64,
    freed_bytes: u64,
    live_bytes: u64,
    peak_live_bytes: u64,
}

impl Counters {
    fn snapshot() -> Self {
        Self {
            alloc_calls: ALLOC_CALLS.load(Ordering::Relaxed),
            realloc_calls: REALLOC_CALLS.load(Ordering::Relaxed),
            dealloc_calls: DEALLOC_CALLS.load(Ordering::Relaxed),
            allocated_bytes: ALLOCATED_BYTES.load(Ordering::Relaxed),
            freed_bytes: FREED_BYTES.load(Ordering::Relaxed),
            live_bytes: LIVE_BYTES.load(Ordering::Relaxed),
            peak_live_bytes: PEAK_LIVE_BYTES.load(Ordering::Relaxed),
        }
    }

    fn delta(before: Self, after: Self) -> Self {
        Self {
            alloc_calls: after.alloc_calls.saturating_sub(before.alloc_calls),
            realloc_calls: after.realloc_calls.saturating_sub(before.realloc_calls),
            dealloc_calls: after.dealloc_calls.saturating_sub(before.dealloc_calls),
            allocated_bytes: after.allocated_bytes.saturating_sub(before.allocated_bytes),
            freed_bytes: after.freed_bytes.saturating_sub(before.freed_bytes),
            live_bytes: after.live_bytes as i64 as u64,
            peak_live_bytes: after.peak_live_bytes,
        }
    }

    fn alloc_events(&self) -> u64 {
        self.alloc_calls + self.realloc_calls
    }
}

// ---------------------------------------------------------------------------
// Harness
// ---------------------------------------------------------------------------

struct Row {
    name: &'static str,
    n: u64,
    alloc_events: f64,
    allocated_bytes: f64,
    dealloc_per_op: f64,
    realloc_per_op: f64,
    live_delta_bytes: i64,
    elapsed_us_per_op: f64,
    note: &'static str,
}

/// Run `f` `n` times, returning counters and elapsed time. `f`'s return value
/// must be droppable inside the loop so temporary output allocations are counted.
fn measure<F: FnMut()>(n: u64, mut f: F) -> (Counters, Duration, u64, i64) {
    // Warmup: one full execution (fills caches and lazily-initialised maps).
    f();
    let before = Counters::snapshot();
    let start = Instant::now();
    for _ in 0..n {
        f();
    }
    let elapsed = start.elapsed();
    let after = Counters::snapshot();
    let live_delta = after.live_bytes as i128 - before.live_bytes as i128;
    (
        Counters::delta(before, after),
        elapsed,
        n,
        live_delta.clamp(i64::MIN as i128, i64::MAX as i128) as i64,
    )
}

fn push_row(
    rows: &mut Vec<Row>,
    name: &'static str,
    n: u64,
    c: Counters,
    elapsed: Duration,
    live_delta: i64,
    note: &'static str,
) {
    let denom = n.max(1) as f64;
    rows.push(Row {
        name,
        n,
        alloc_events: c.alloc_events() as f64 / denom,
        allocated_bytes: c.allocated_bytes as f64 / denom,
        dealloc_per_op: c.dealloc_calls as f64 / denom,
        realloc_per_op: c.realloc_calls as f64 / denom,
        live_delta_bytes: live_delta,
        elapsed_us_per_op: elapsed.as_secs_f64() * 1e6 / denom,
        note,
    });
}

fn benches_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn read_fixture(name: &str) -> Vec<u8> {
    let p = benches_dir().join("fixtures").join(name);
    std::fs::read(&p).unwrap_or_else(|e| panic!("missing fixture {}: {e}", p.display()))
}

/// Same synthetic 5,000-object asset index the main benchmark parses.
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

/// Asset index with globally-unique SHA-1-shaped hashes. The upstream benchmark
/// generator produces only 16 distinct hashes for 5,000 objects (`(i*31)%16`
/// repeats), which is harmless for parse timing but collapses `AssetPlan`'s
/// dedupe to 16 objects. Use this for plan measurements.
fn realistic_asset_index(n: usize) -> Vec<u8> {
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
            (i % 97),
            i,
            1024 + i
        ));
    }
    s.push_str("}}");
    s.into_bytes()
}

fn main() {
    let version_bytes = read_fixture("version.json");
    let manifest_bytes = read_fixture("manifest.json");
    let asset_index_bytes = synthetic_asset_index(5000);
    let realistic_asset_bytes = realistic_asset_index(5000);

    let paths = mcl_core::paths::GamePaths::new("/mc");
    let platform = mcl_core::version::rules::Platform::new(
        mcl_core::version::rules::OsName::Osx,
        mcl_core::version::rules::Arch::Arm64,
        "14.2.1",
    );
    let features = mcl_core::version::rules::Features::default();
    let session = mcl_core::auth::GameSession::offline("Steve");

    // Pre-parsed / pre-resolved inputs for the "steady-state" measurements.
    let parsed_version: mcl_core::version::model::VersionJson =
        serde_json::from_slice(&version_bytes).unwrap();
    let parsed_index: mcl_core::version::AssetIndex =
        serde_json::from_slice(&realistic_asset_bytes).unwrap();
    let resolved = mcl_core::version::merge_chain(&[("26.3".to_string(), parsed_version)]).unwrap();
    let merge_chain_owned: Vec<(String, mcl_core::version::model::VersionJson)> = vec![(
        "26.3".to_string(),
        serde_json::from_slice(&version_bytes).unwrap(),
    )];
    let cp = resolved.classpath(&paths, &platform, &features).unwrap();
    let cp_string = {
        let mut s = String::new();
        for (i, p) in cp.iter().enumerate() {
            if i > 0 {
                s.push(':');
            }
            s.push_str(&p.to_string_lossy());
        }
        s
    };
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
        r#"[{"action":"allow","os":{"name":"osx"}},
            {"action":"disallow","os":{"arch":"x86"}},
            {"action":"allow","features":{"has_custom_resolution":true}}]"#,
    )
    .unwrap();
    let feat = mcl_core::version::rules::Features {
        has_custom_resolution: true,
        ..Default::default()
    };
    let java = std::path::Path::new("/usr/bin/java");
    let java_opts = mcl_core::launch::command::JavaOptions {
        max_memory_mb: Some(4096),
        gc: mcl_core::launch::command::GcChoice::G1,
        ..Default::default()
    };
    let mut rows: Vec<Row> = Vec::new();

    // 1. Version JSON parse (real 26.3, 43.9 KiB).
    {
        let (c, e, n, live) = measure(2_000, || {
            let v: mcl_core::version::model::VersionJson =
                serde_json::from_slice(&version_bytes).unwrap();
            black_box(v);
        });
        push_row(
            &mut rows,
            "json.version_json",
            n,
            c,
            e,
            live,
            "44992-byte real 26.3 VersionJson",
        );
    }

    // 2. Manifest parse (3.7 KiB).
    {
        let (c, e, n, live) = measure(5_000, || {
            let v: mcl_core::version::VersionManifest =
                serde_json::from_slice(&manifest_bytes).unwrap();
            black_box(v);
        });
        push_row(
            &mut rows,
            "json.version_manifest",
            n,
            c,
            e,
            live,
            "3791-byte VersionManifest",
        );
    }

    // 3. Asset index parse (5,000 objects).
    {
        let (c, e, n, live) = measure(200, || {
            let v: mcl_core::version::AssetIndex =
                serde_json::from_slice(&asset_index_bytes).unwrap();
            black_box(v);
        });
        push_row(
            &mut rows,
            "json.asset_index_5000",
            n,
            c,
            e,
            live,
            "upstream-style synthetic 5000-object index (16 unique hashes by construction)",
        );
    }

    // 4. merge_chain only (input parsed once outside the loop).
    {
        let chain = merge_chain_owned.clone();
        let (c, e, n, live) = measure(1_000, || {
            let r = mcl_core::version::merge_chain(&chain).unwrap();
            black_box(r);
        });
        push_row(
            &mut rows,
            "version.merge_only",
            n,
            c,
            e,
            live,
            "inheritance merge of one already-parsed version",
        );
    }

    // 5. Existing benchmark's resolve_single: parse + merge.
    {
        let (c, e, n, live) = measure(1_000, || {
            let v = mcl_core::version::parse_version(&version_bytes).unwrap();
            let r = mcl_core::version::merge_chain(&[("26.3".to_string(), v)]).unwrap();
            black_box(r);
        });
        push_row(
            &mut rows,
            "version.resolve_single",
            n,
            c,
            e,
            live,
            "parse + merge (matches mcl-bench row)",
        );
    }

    // 6. classpath build only (resolved version prepared outside).
    {
        let (c, e, n, live) = measure(500, || {
            let out = resolved.classpath(&paths, &platform, &features).unwrap();
            black_box(out);
        });
        push_row(
            &mut rows,
            "version.classpath_build_only",
            n,
            c,
            e,
            live,
            "resolve_libraries + dedupe + client jar, 114 libs",
        );
    }

    // 7. resolve_libraries only.
    {
        let (c, e, n, live) = measure(500, || {
            let out = resolved.resolve_libraries(&platform, &features).unwrap();
            black_box(out);
        });
        push_row(
            &mut rows,
            "version.resolve_libraries",
            n,
            c,
            e,
            live,
            "114 applicable libs → ResolvedLibrary descriptors",
        );
    }

    // 8. Placeholder table construction.
    {
        let (c, e, n, live) = measure(2_000, || {
            let p = mcl_core::resolve::build_placeholders(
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
            black_box(p);
        });
        push_row(
            &mut rows,
            "launch.build_placeholders",
            n,
            c,
            e,
            live,
            "≈25 String keys/values inserted into a HashMap",
        );
    }

    // 9. Argument expansion.
    {
        let (c, e, n, live) = measure(2_000, || {
            let out = mcl_core::resolve::evaluate_launch_arguments(
                &resolved,
                &platform,
                &features,
                &placeholders,
            );
            black_box(out);
        });
        push_row(
            &mut rows,
            "launch.arguments_expand",
            n,
            c,
            e,
            live,
            "jvm + game args of real 26.3",
        );
    }

    // 10. Classpath string join only.
    {
        let (c, e, n, live) = measure(2_000, || {
            let mut s = String::new();
            for (i, p) in cp.iter().enumerate() {
                if i > 0 {
                    s.push(':');
                }
                s.push_str(&p.to_string_lossy());
            }
            black_box(s);
        });
        push_row(
            &mut rows,
            "launch.classpath_string",
            n,
            c,
            e,
            live,
            "81 entries joined with ':'",
        );
    }

    // 11. Full JVM command plan.
    {
        let (c, e, n, live) = measure(200, || {
            let plan = mcl_core::launch::command::build_plan(
                &resolved, &paths, &platform, &features, &session, java, 21, &java_opts, None,
            )
            .unwrap();
            black_box(plan);
        });
        push_row(
            &mut rows,
            "launch.build_command",
            n,
            c,
            e,
            live,
            "full build_plan (classpath + placeholders + args + defaults)",
        );
    }

    // 12. Rules evaluation (zero-allocation fast path).
    {
        let (c, e, n, live) = measure(100_000, || {
            let ok = mcl_core::version::rules::rules_allow(&rules, &platform, &feat);
            black_box(ok);
        });
        push_row(
            &mut rows,
            "rules.evaluate_3",
            n,
            c,
            e,
            live,
            "3 rules, last-match-wins",
        );
    }

    // 13. 5,000-entry asset plan from an already-parsed index.
    {
        let (c, e, n, live) = measure(50, || {
            let plan =
                mcl_core::install::assets::AssetPlan::from_index(&parsed_index, &paths, "34")
                    .unwrap();
            black_box(plan);
        });
        push_row(
            &mut rows,
            "asset_index.plan_5000",
            n,
            c,
            e,
            live,
            "unique-hash 5000-object index: dedupe + virtual map + URLs + sort",
        );
    }

    // 14. Parse + plan (what the installer actually pays).
    {
        let (c, e, n, live) = measure(30, || {
            let index = mcl_core::version::parse_asset_index(&realistic_asset_bytes).unwrap();
            let plan =
                mcl_core::install::assets::AssetPlan::from_index(&index, &paths, "34").unwrap();
            black_box(plan);
        });
        push_row(
            &mut rows,
            "asset_index.parse_plan_5000",
            n,
            c,
            e,
            live,
            "parse + plan on unique-hash 5000-object index",
        );
    }

    // 15. AssetPlan::tasks(): the clone-heavy conversion the installer runs.
    {
        let big_plan =
            mcl_core::install::assets::AssetPlan::from_index(&parsed_index, &paths, "34").unwrap();
        let (c, e, n, live) = measure(200, || {
            let tasks = big_plan.tasks();
            black_box(tasks);
        });
        push_row(
            &mut rows,
            "asset_index.plan_tasks_5000",
            n,
            c,
            e,
            live,
            "5000 unique objects: URL + PathBuf + hash clones",
        );
    }

    // 16. InstallPlan::build (client + libraries + natives; no assets).
    {
        let (c, e, n, live) = measure(500, || {
            let plan = mcl_core::install::plan::InstallPlan::build(
                &resolved, &paths, &platform, &features,
            )
            .unwrap();
            black_box(plan);
        });
        push_row(
            &mut rows,
            "install.plan_build",
            n,
            c,
            e,
            live,
            "client jar + 114 libraries, sorted",
        );
    }

    let out = serde_json::json!({
        "probe": "alloc-probe",
        "method": {
            "allocator": "counting #[global_allocator] wrapping System",
            "unit": "per operation (average over n iterations after 1 warmup)",
            "alloc_events": "alloc + alloc_zeroed + realloc calls",
            "allocated_bytes": "sum of requested sizes; realloc contributes its new size",
            "dealloc_per_op": "dealloc calls / n (realloc excluded)",
            "live_delta_bytes": "process-wide LIVE_BYTES delta over the measured run (should be ~0 when output is dropped)",
            "peak_live_bytes_global": PEAK_LIVE_BYTES.load(Ordering::Relaxed),
            "caveat": "allocator bookkeeping perturbs timing; use perf-probe timing for elapsed time"
        },
        "rows": rows.iter().map(|r| serde_json::json!({
            "name": r.name,
            "n": r.n,
            "alloc_events_per_op": round(r.alloc_events),
            "allocated_bytes_per_op": round(r.allocated_bytes),
            "dealloc_calls_per_op": round(r.dealloc_per_op),
            "realloc_calls_per_op": round(r.realloc_per_op),
            "alloc_event_bytes_mean": round(if r.alloc_events > 0.0 { r.allocated_bytes / r.alloc_events } else { 0.0 }),
            "live_delta_bytes": r.live_delta_bytes,
            "elapsed_us_per_op_instrumented": round(r.elapsed_us_per_op),
            "note": r.note
        })).collect::<Vec<_>>()
    });
    println!("{}", serde_json::to_string_pretty(&out).unwrap());
}

fn round(v: f64) -> f64 {
    (v * 1000.0).round() / 1000.0
}
