# Review register

The original blocking and high-priority identifiers are preserved. M01–M18 separate grouped review topics into observable outcomes. L01 covers the missing archive extraction regression. These are tracking identifiers. Close a row with a verified revision and test or live evidence. A previously edited implementation still needs a regression check.

| ID | Priority | Required outcome | Tasks | Evidence |
|---|---|---|---|---|
| B1 | P0 | CI benchmark selects the named binary and exits successfully | R01.01 | e16bfdb, Actions 51647323079 and 51648336822 passed all three OS jobs |
| B2 | P1 | Legacy and modern natives work on real 1.21.11 and 26.3 launches | R03.05, R11.07 | Open |
| H1 | P1 | Invalid account JSON survives reads and failed saves | R08.02 | Open |
| H2 | P1 | Windows account permissions match documented protection | R08.02 | Open |
| H3 | P1 | MINECRAFT_JAR points to the vanilla client | R09.06 | Open |
| H4 | P1 | Ordinary ModLauncher output raises no crash event | R10.04 | Open |
| H5 | P1 | Rule timings trace to the measured revision or are removed | R00.03 | 12d4c8a removed historical timings, fcf8d5e measured rules.evaluate_3 |
| H6 | P1 | Warm validation timings and speed ratios share a source or are removed | R00.03 | 12d4c8a removed conflicting ratios, fcf8d5e measured both validation paths |
| H7 | P1 | Metadata throughput claims trace to samples or are removed | R00.03 | 12d4c8a removed mixed sources, fcf8d5e measured the metadata fixtures |
| H8 | P1 | An ignored resume range restarts cleanly | R05.05 | e1028e3 resumed and ignored-range regression, Actions 51648336822 |
| H9 | P1 | Fabric quick start uses an installed profile ID | R00.03, R10.06 | Open |
| M01 | P2 | Range bounds and Content-Range are checked | R05.04 | Open |
| M02 | P2 | Segment requests consume global and host permits | R05.03 | Open |
| M03 | P2 | A partial batch retains successful stamps | R06.05 | Open |
| M04 | P2 | Slow streams honor speed and timeout settings | R05.08 | Open |
| M05 | P2 | Native replacement removes stale files and rolls back failure | R06.04 | Open |
| M06 | P2 | Cache persistence, pruning and strict verification handle races | R04.03, R04.04 | Open |
| M07 | P2 | Legacy virtual and map_to_resources indices materialize | R06.03 | Open |
| M08 | P2 | Abandoned temporary names cannot seed unrelated files | R04.01, R05.05 | Open |
| M09 | P2 | Mirror retries are classified and bounded | R05.01 | Open |
| M10 | P2 | Forge data, cache checks, processor deadlines and bad outputs recover | R09.06, R09.08, R09.09 | Open |
| M11 | P2 | Loader ordering, Forge fallback and legacy installers work | R09.02, R09.03, R09.04, R09.05 | Open |
| M12 | P2 | Runtime repair checks content and reads cached manifests | R07.03, R07.05 | Open |
| M13 | P2 | Log backpressure, exit supervision and log paths work | R10.03, R10.04 | Open |
| M14 | P2 | Refresh persists, XUID reaches the session | R08.04, R08.05 | Open |
| M15 | P2 | Patterns support expressions and escaped quantifiers | R03.01 | bede009, compiled_patterns_round_trip_and_match and invalid_patterns_fail_before_rule_evaluation |
| M16 | P2 | Real Windows builds select matching JVM rules | R03.02 | 418d1c6, Windows host build and 26.3 JVM range tests passed on Actions 51697317833 |
| M17 | P2 | CI honors the lockfile, Rust minimum and licensing | R02.05 | f68d2b8, Actions 51651160218 passed all eight jobs, both license texts present |
| M18 | P2 | CLI install supports explicit JSON and tested output modes | R10.06 | Open |
| L01 | P3 | Traversal regression exercises extraction and checks the filesystem | R04.06 | Open |
