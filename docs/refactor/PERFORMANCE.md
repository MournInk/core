# Measurement protocol

Use the same machine, release profile, Rust toolchain, fixture sizes, cache policy and concurrency on both revisions. Save exact revisions, commands, run counts and raw samples in the local benchmarks directory. Warm up first. Record median, nearest-rank P95, process CPU time, peak RSS, allocator calls and retransmitted bytes for the relevant workloads. Check outputs outside timed intervals. Mark missing counters explicitly.

| Workload | Experiment target | Control |
|---|---|---|
| Single SHA-1 | +10% throughput | Same file and buffer policy |
| Batch SHA-1 | −25% elapsed | Same file set and worker limit |
| Hot validation | −15% elapsed | Primed stamps, single metadata read |
| High-latency downloads | +15% throughput | Equal delay and connection budget |
| Interrupted segments | Fewer repeated bytes | Same interruption offsets |
| Asset planning | −40% allocations | Equal object count |
| Version resolution | One parse per distinct document | Same chain |
| Archive | −10% elapsed | Stored and deflate, equal payload |
| Commands | −20% allocations | Equal arguments and redaction |
| Async responsiveness | Lower scheduling delay | Same work and runtime threads |

Retain changes with repeatable gains or measured resource improvements. Report misses and variance alongside gains. Keep smoke runs separate from performance comparisons.

## Local reproduction

Build with `cargo build --locked --release -p mcl-bench --bins` and run `target/release/mcl-bench` from a clean checkout immediately after the build. The report records the checkout at execution time. MCL_BENCH_SAMPLES defaults to five measured suites after one warmup. One sample selects CI smoke mode. Use MCL_BENCH_DELAY_MS for the loopback server delay per response and MCL_BENCH_OUTPUT for the JSON destination. The default is an ignored local benchmarks file. The traffic field counts scheduled HTTP payload bytes, excluding headers. Record delivered bytes separately in interruption tests.

Measure process resources with the platform time utility. Run the separate alloc-probe binary for allocator events. Allocation instrumentation perturbs elapsed time. Capture raw values and the Git revision together.

## Initial comparison point

Revision fcf8d5e5c789c17798786f86c85550e593083704 on macOS arm64, Rust 1.99.1, release profile. Each suite used one warmup and seven samples. Both loopback runs scheduled exactly the requested payload. Delayed responses waited 80 ms per request. The P95 column uses the same unit as the median, including for throughput.

| Scenario | Metric | Median | P95 | Unit |
|---|---|---:|---:|---|
| local | json.version_json | 0.0825 | 0.0858 | ms/parse |
| local | json.version_manifest | 0.0048 | 0.0049 | ms/parse |
| local | json.asset_index_5000 | 0.8818 | 0.8985 | ms/parse |
| local | version.resolve_single | 0.1006 | 0.1016 | ms/op |
| local | version.classpath_build | 0.1541 | 0.1566 | ms/op |
| local | rules.evaluate_3 | 31.5158 | 35.0350 | ns/op |
| local | launch.arguments_expand | 2.3888 | 2.4249 | µs/op |
| local | launch.build_command | 64.9980 | 65.6161 | µs/op |
| local | launch.classpath_string | 4.0998 | 4.1400 | µs/op |
| local | hash.sha1_file_256MiB | 0.3247 | 0.3298 | s |
| local | hash.parallel_32x8MiB | 0.0405 | 0.0419 | s |
| local | validate.2000_cold_hash | 43.2856 | 47.0279 | ms |
| local | validate.2000_warm_stat | 2.9662 | 3.2514 | ms |
| local | storage.5000_atomic_writes | 0.7710 | 0.8107 | s |
| local | storage.5000_stats | 9.4041 | 13.4311 | ms |
| local | zip.extract_512_entries | 1108.7571 | 1127.3171 | MiB/s |
| local | download.64x2MiB_single | 2561.2465 | 3636.0839 | MiB/s |
| local | download.64x2MiB_segmented8 | 1740.6283 | 1932.6370 | MiB/s |
| latency | download.64x2MiB_single | 937.8704 | 1059.5157 | MiB/s |
| latency | download.64x2MiB_segmented8 | 847.7865 | 904.4493 | MiB/s |

| Process | Wall seconds | CPU seconds | Peak RSS bytes |
|---|---:|---:|---:|
| local | 27.35 | 37.68 | 491339776 |
| latency | 28.31 | 38.69 | 410746880 |
| alloc | 1.94 | 1.03 | 17170432 |

| Allocation probe | Events per operation |
|---|---:|
| json.version_json | 920.0 |
| json.version_manifest | 77.0 |
| json.asset_index_5000 | 10012.0 |
| version.merge_only | 778.0 |
| version.resolve_single | 1699.0 |
| version.classpath_build_only | 1424.0 |
| version.resolve_libraries | 619.0 |
| launch.build_placeholders | 63.0 |
| launch.arguments_expand | 36.0 |
| launch.classpath_string | 8.0 |
| launch.build_command | 1549.0 |
| rules.evaluate_3 | 0.0 |
| asset_index.plan_5000 | 85039.0 |
| asset_index.parse_plan_5000 | 95051.0 |
| asset_index.plan_tasks_5000 | 15001.0 |
| install.plan_build | 1116.0 |
