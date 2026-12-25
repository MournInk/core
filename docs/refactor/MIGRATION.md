# Host migration

The publication baseline keeps the three workspace packages and existing default launcher facade. Use an explicit game root and shared root for tests. Keep account and runtime files in place while testing upgrades against copies. Back up user data before testing recovery.

For each contract change, record the affected host entry point, the supported previous data representation, any migration on write and the rollback path. Verify the CLI and a separate Rust host with the same input.

## Cargo capabilities

Default builds enable full. For metadata-only use, set default-features to false. Enable capabilities individually in the dependency's features list.

| Feature | Entry point |
|---|---|
| verify, archive | util::hash, util::zip |
| http, download | net::http and net::download |
| install | install::Installer with download and archive support |
| java, java-runtime | Local discovery and optional online provisioning |
| auth | Account storage and Microsoft authentication |
| launch | Command construction and child supervision |
| launcher | Combined install, launch and runtime facade |
| fabric, quilt, forge, neoforge | Loader dispatch for enabled protocols |

The root GameSession type accepts host-provided session data. The auth module re-exports it for existing callers. Rule feature values are booleans in an ordered string map. Read standard error sources and HttpFailure status and retryability instead of depending on a concrete client error. Use the core HTTP methods for metadata and the downloader for streaming. The transport builder and raw response are internal. Supervise a child with pid, kill, wait and lines.recv(). The receiver now belongs to the core. These API changes preserve existing JSON representations for valid documents.

Run cargo fetch --locked and python3 ci/check-host.py to build the standalone host against the checked-out core with minimal, process-only and combined features.

## Version rules

OS version expressions are compiled during metadata parsing. Hosts constructing OsRule directly can set version with Some(pattern.parse()?) and read the original string with as_str(). Invalid expressions return a diagnostic naming os.version, including inside conditional JVM arguments. Stored JSON and boolean rule evaluation keep the same representation.

Platform::current() collects host facts once. Platform::new accepts a target JVM architecture and OS version including the Windows build. LaunchPlan now carries target_os. Use build_placeholders_for when preparing arguments for another OS.
