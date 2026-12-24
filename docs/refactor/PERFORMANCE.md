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
