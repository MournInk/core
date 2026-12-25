# Architecture targets

The Rust host calls a core coordinator with paths, policies, session and event sink. The coordinator asks version and resolve for a pure effective version, applicable artifacts and command inputs. A single operation shares the parsed chain and decisions. Host discovery supplies platform data. No file reads, network, processes, accounts or runtime handles enter the parser.

Installer and loader adapters produce a common plan of verified inputs, generated outputs and ordered processor steps. The executor stages, validates and activates outputs. Repairs consume the same plan. The transfer service sees URLs, destination paths, sizes and digests. Validation consumes file descriptors and can run independently. Storage owns locks, partial identity and atomic replacement. Expensive work uses bounded blocking workers.

Account, Java and launch services provide the session, runtime and validated command. The process service drains pipes, records logs and reaps children. Secrets stay out of events, Debug and display strings. CLI and benchmarks consume the core as hosts. Keep the default facade available while making individual capabilities opt-in for minimal builds.

## Resolution boundary

Run python3 ci/check-resolution.py to check source dependencies in version and resolve and inspect the minimal normal dependency graph for all targets. The host test supplies a target platform and builds a classpath against an absent game directory. Host detection lives in platform.rs. The launcher reuses one feature-filtered selection for downloads, legacy extraction and the command. Libraries with a legacy natives map may also declare an ordinary Java artifact. Modern native classifiers stay on the JVM classpath. Graphical acceptance is tracked separately in B2.
