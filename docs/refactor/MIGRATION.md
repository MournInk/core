# Host migration

The publication baseline keeps the three workspace packages and existing default launcher facade. Use an explicit game root and shared root for tests. Keep account and runtime files in place while testing upgrades against copies. Back up user data before testing recovery.

For each contract change, record the affected host entry point, the supported previous data representation, any migration on write and the rollback path. Verify the CLI and a separate Rust host with the same input.
