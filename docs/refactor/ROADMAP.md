# Refactor roadmap

Each row specifies its direct prerequisites. Follow the dependency chain within each phase. Remote publication can be retried independently of local tests. Live acceptance rows require separate evidence.

## R00 Repository and delivery

| ID | Requires | Target | Completion condition | Verification |
|---|---|---|---|---|
| R00.01 | — | local/pre-refactor | Preserve history, 21 changes and 7 review files | bundle verify and archive hash comparison |
| R00.02 | R00.01 | AGENTS.md, docs/refactor | Persist task graph, register and resume procedure | validate dependencies, IDs and ignored paths |
| R00.03 | R00.02 | main | Isolate 66 reviewed files with zero ancestors | check manifest, content scan, rev-list and test snapshot |
| R00.04 | R00.03 | origin/main | Publish isolated root | ls-remote and record push run by SHA |
| R00.05 | R00.03 | refactor/core | Integrate roadmap on independent branch | remote tip, merge-base and resume verification |

## R01 Reproducibility

| ID | Requires | Target | Completion condition | Verification |
|---|---|---|---|---|
| R01.01 | R00.03 | workspace, CI | Reproduce locked build and smoke binary | format, lint, test and smoke from clean root |
| R01.02 | R01.01 | tests/HTTP | Inject ignored or malformed ranges and truncation | loopback fixture counters and negative checks |
| R01.03 | R01.02 | tests/protocols | Pin metadata, runtime, loader, account and process cases | parse fixtures and run child offline |
| R01.04 | R01.03 | mcl-bench | Record commit, configuration, samples, median and P95 outside tracked tree | validate benchmark JSON and clean diff |
| R01.05 | R01.04 | benchmarks | Capture before measurements and transfer counters | fixed workload, CPU, RSS and allocation probe |

## R02 Core contracts

| ID | Requires | Target | Completion condition | Verification |
|---|---|---|---|---|
| R02.01 | R01.01, R01.02, R01.03, R01.04, R01.05 | error | Hide transport types and preserve causes and retry classification | conversion and signature checks |
| R02.02 | R02.01 | paths, version | Constrain identifiers and relative paths | unsafe inputs and supported metadata |
| R02.03 | R02.02 | Cargo.toml, lib | Build minimal and single capabilities | locked matrix and dependency tree |
| R02.04 | R02.03 | launcher | Allow hosts to compose features without client or cache lock types | standalone host and public signature scan |
| R02.05 | R02.04 | CI, Cargo.lock | Check Rust 1.85, feature groups and three platforms | locked build jobs and license texts |

## R03 Pure resolution

| ID | Requires | Target | Completion condition | Verification |
|---|---|---|---|---|
| R03.01 | R02.01, R02.02, R02.03, R02.04, R02.05 | version/rules | Full regex semantics and explicit pattern errors | regex 1.12.2 escape and invalid tests |
| R03.02 | R03.01 | platform | Inject host build and architecture externally | Windows build boundaries and platform fixtures |
| R03.03 | R03.02 | version/merge | Resolve parent chain, jar, overrides and cycles | multilevel and malformed fixtures |
| R03.04 | R03.03 | version/library | Parse Maven extensions, classifiers and relative URLs | coordinate and override table |
| R03.05 | R03.04 | resolve | Preserve classpath and both native formats | 26.3, legacy and Netty negative cases |
| R03.06 | R03.05 | resolve, install | Share parsed values per operation | count calls and compare plan outputs |
| R03.07 | R03.06 | version, resolve | Exclude I/O, auth, process and async from resolution | minimum host and dependency guard |

## R04 Storage and integrity

| ID | Requires | Target | Completion condition | Verification |
|---|---|---|---|---|
| R04.01 | R03.01, R03.02, R03.03, R03.04, R03.05, R03.06, R03.07 | storage | Stage unique writes and remove abandoned files | concurrency, interruption and rollback |
| R04.02 | R04.01 | integrity | Verify file descriptors independent of transfer tasks | standalone build and known hashes |
| R04.03 | R04.02 | validation | Read old stamps, flush updates and prune | concurrent writes, corrupt cache and migration |
| R04.04 | R04.03 | validation | Use one metadata read per hot hit with strict fallback | same-size corruption and cold/hot counters |
| R04.05 | R04.04 | archive | Read stored, deflate and ZIP64 archives | zip 6.0.0, Rust 1.85, CRC and invalid entries |
| R04.06 | R04.05 | archive | Reject traversal, unsafe links and excess output | real extraction of malformed fixtures |
| R04.07 | R04.06 | storage, integrity | Bound hashing and extraction off async workers | heartbeat and concurrency tests |

## R05 Transfer

| ID | Requires | Target | Completion condition | Verification |
|---|---|---|---|---|
| R05.01 | R04.01, R04.02, R04.03, R04.04, R04.05, R04.06, R04.07 | net/http | Classify failures and limit retries across mirrors | 404, timeout, 429 and fallback |
| R05.02 | R05.01 | net/meta | Retain valid conditional and offline entries | ETag, 304, broken response and cold miss |
| R05.03 | R05.02 | net/download | Budget streams globally and per host with fair dispatch | measure high-water marks and starvation |
| R05.04 | R05.03 | net/download | Check range offsets, totals and body bounds | wrong 206, overrun, truncation and 416 |
| R05.05 | R05.04 | net/download | Resume verified prefix or cleanly restart on 200 | interrupted, changed and ignored Range |
| R05.06 | R05.05 | net/download | Recover completed segments and downgrade incompatible hosts | out-of-order errors and retransmission counters |
| R05.07 | R05.06 | net, progress | Cancel in flight and report partial success | stall, cancellation, retry and terminal events |
| R05.08 | R05.07 | net | Apply speed and timeout limits independent of game domain | loopback suite and dependency check |

## R06 Installation and recovery

| ID | Requires | Target | Completion condition | Verification |
|---|---|---|---|---|
| R06.01 | R05.01, R05.02, R05.03, R05.04, R05.05, R05.06, R05.07, R05.08 | install/plan | Unify installation, repair and loader tasks | deduplication, collisions and missing links |
| R06.02 | R06.01 | install/metadata | Verify metadata and index before activation | bad digest, broken chain and offline fallback |
| R06.03 | R06.02 | install/assets | Repair virtual and resources mapping safely | legacy, malicious keys and modified copies |
| R06.04 | R06.03 | install/natives | Replace stale natives transactionally | reinstall, bad archive and staging cleanup |
| R06.05 | R06.04 | install | Persist successes on partial failure | one failed file then warm retry |
| R06.06 | R06.05 | install | Serialize competing installs and recover activation | concurrent cold start and rollback |
| R06.07 | R06.06 | launcher, install | Converge after tampering with zero-transfer warm install | end-to-end repair and force tests |

## R07 Java

| ID | Requires | Target | Completion condition | Verification |
|---|---|---|---|---|
| R07.01 | R06.01, R06.02, R06.03, R06.04, R06.05, R06.06, R06.07 | java | Probe releases with bounded fallback and cache invalidation | fake homes and changed binaries |
| R07.02 | R07.01 | java | Honor major, host and explicit path | 8, 17, 21, 25 and incompatible cases |
| R07.03 | R07.02 | java/runtime | Read real index, hashed files, directories and links | network and cached protocol fixtures |
| R07.04 | R07.03 | java/runtime | Deploy validated files, permissions and links | hash, traversal and executable tests |
| R07.05 | R07.04 | launcher, java | Repair interrupted homes and reuse offline | partial home and same-size corruption |

## R08 Accounts

| ID | Requires | Target | Completion condition | Verification |
|---|---|---|---|---|
| R08.01 | R07.01, R07.02, R07.03, R07.04, R07.05 | auth | Stable offline identity and redaction | known UUIDs and debug tests |
| R08.02 | R08.01 | auth/store | Preserve corrupt stores, restrict access and serialize updates | old data, permissions and races |
| R08.03 | R08.02 | auth/microsoft | Handle device consent, delay, expiry and cancellation | mock OAuth state machine |
| R08.04 | R08.03 | auth/microsoft | Carry XUID and map service errors safely | mock Xbox and profile chain |
| R08.05 | R08.04 | auth, launcher | Rotate expired sessions and persist before use | clock, refresh races and invalid grant |
| R08.06 | R08.05 | launcher, CLI | Select, restart and sign out | CLI round trip and simulated Microsoft session |

## R09 Loader protocols

| ID | Requires | Target | Completion condition | Verification |
|---|---|---|---|---|
| R09.01 | R08.01, R08.02, R08.03, R08.04, R08.05, R08.06 | modloader | Produce common artifacts and ordered processor steps | synthetic adapter plan and execution |
| R09.02 | R09.01 | modloader/fabric | Select stable and pinned versions numerically | metadata, profile and inherited install |
| R09.03 | R09.02 | modloader/quilt | Handle Quilt endpoints and versions independently | ordered, pinned and malformed responses |
| R09.04 | R09.03 | modloader/forge | Use promotions and Maven fallback for exact game | version list and missing promotion |
| R09.05 | R09.04 | modloader/forge | Install legacy versionInfo and bundled jar | old installer and repeat installation |
| R09.06 | R09.05 | modloader/forge | Expand client jar, Maven references and embedded data | modern installer and checksum tests |
| R09.07 | R09.06 | modloader/neoforge | Isolate metadata and dotted version matching | 21.1 vs 21.11 and processor profile |
| R09.08 | R09.07 | modloader, install | Execute client processors with bounded time and verified outputs | real JVM tool, timeout, rerun and skip |
| R09.09 | R09.08 | launcher, install | Publish loader after success | damaged installer, bad output and retry |

## R10 Launch and hosts

| ID | Requires | Target | Completion condition | Verification |
|---|---|---|---|---|
| R10.01 | R09.01, R09.02, R09.03, R09.04, R09.05, R09.06, R09.07, R09.08, R09.09 | launch/command | Expand JVM flags once and redact sessions | legacy, modern, custom and display tests |
| R10.02 | R10.01 | launch | Pass only validated commands to process service | invalid arguments and real child spawn |
| R10.03 | R10.02 | launch/process | Drain pipes independently and persist logs | slow reader and excess output |
| R10.04 | R10.03 | launch/process | Wait, cancel, reap and classify crashes | normal Forge, crash, kill and drop |
| R10.05 | R10.04 | launcher | Coordinate account, Java, install and launch | external host and API checks |
| R10.06 | R10.05 | mcl-cli | Limit CLI to interaction, presentation and exit codes | help, install JSON, errors and dry run |
| R10.07 | R10.06 | examples, docs | Document feature entry points and migration | compile examples, docs and host |

## R11 Performance and acceptance

| ID | Requires | Target | Completion condition | Verification |
|---|---|---|---|---|
| R11.01 | R10.01, R10.02, R10.03, R10.04, R10.05, R10.06, R10.07 | integrity | Compare single, batch and hot paths | timing distributions, CPU and memory |
| R11.02 | R10.01, R10.02, R10.03, R10.04, R10.05, R10.06, R10.07 | net | Compare latency, fairness and duplicate traffic | loopback benchmark and byte counters |
| R11.03 | R10.01, R10.02, R10.03, R10.04, R10.05, R10.06, R10.07 | resolve, install, launch | Measure allocations and parse reuse | allocation probe and parse counts |
| R11.04 | R10.01, R10.02, R10.03, R10.04, R10.05, R10.06, R10.07 | archive, runtime | Measure extraction and scheduler delay | stored, deflate and heartbeat samples |
| R11.05 | R10.01, R10.02, R10.03, R10.04, R10.05, R10.06, R10.07 | macOS Java | Discover, select, deploy and repair 8, 17, 21, 25 | real java version and deployment evidence |
| R11.06 | R10.01, R10.02, R10.03, R10.04, R10.05, R10.06, R10.07 | macOS legacy | 1.5.2, 1.6.4 and 1.12.2 reach menu and exit | cold, hot, corruption repair and logs |
| R11.07 | R10.01, R10.02, R10.03, R10.04, R10.05, R10.06, R10.07 | macOS modern | 1.18.2, 1.21.11 and 26.3 reach menu and exit | cold, hot, repair, interruption and native logs |
| R11.08 | R10.01, R10.02, R10.03, R10.04, R10.05, R10.06, R10.07 | macOS loaders | Fabric, Quilt, old and modern Forge and NeoForge reach menu | installation and GUI exit evidence |
| R11.09 | R10.01, R10.02, R10.03, R10.04, R10.05, R10.06, R10.07 | Microsoft | Interactive login, persisted refresh and logout | redacted live service evidence |
| R11.10 | R10.01, R10.02, R10.03, R10.04, R10.05, R10.06, R10.07 | Linux | Modern vanilla and loader reach menu and exit | real Linux graphical session |
| R11.11 | R10.01, R10.02, R10.03, R10.04, R10.05, R10.06, R10.07 | Windows | Modern vanilla and loader reach menu and exit | real Windows graphical session |
| R11.12 | R11.01, R11.02, R11.03, R11.04 | Actions | Three platforms, MSRV, features and external hosts pass | SHA, run IDs, job outcomes and failure history |
| R11.13 | R11.01, R11.02, R11.03, R11.04, R11.05, R11.06, R11.07, R11.08, R11.09, R11.10, R11.11, R11.12 | workspace | Close 30 findings, P0 and P1 and verify architecture | full locked suites and independent review |
| R11.14 | R11.13, R00.04, R00.05 | main, docs | Align code, documentation, acceptance and public tips | ancestry, delivered SHA CI and clean tree |
