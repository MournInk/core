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
