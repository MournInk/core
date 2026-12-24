# MCL Core engineering

The workspace contains mcl-core, mcl-cli and mcl-bench. Keep Rust 1.85 compatibility. See [the roadmap](docs/refactor/ROADMAP.md) and [contracts](docs/refactor/CONTRACTS.md). Keep parsing pure, filesystem and networking effects explicit, and protocol decisions in the core. CLI owns input, presentation and exit codes. Validate each supported feature independently.

## Resuming an active refactor

1. Read the ignored .mcl-refactor/STATE.json when available. It is authoritative. CURRENT.md and HANDOFF.md are generated views. Compare head, active worktree and status with Git, inspect recent commits and evidence, and refresh Actions by exact pushed SHA. Reconcile drift before repeating any mutation.
2. Work through eligible tasks in phase order, reusing at most one existing helper agent across the entire run. Preserve existing edits. Capture targeted validation and a reversible commit for each task. Record failed attempts and retry recoverable failures. Continue independent tasks during external waits.
3. Update the local ledger at task completion, phase changes, blockers and at least every 15 minutes of active work. Keep test instances, raw measurements and snapshots under .mcl-refactor. Set both MCL_GAME_DIR and MCL_SHARED_DIR explicitly when running the CLI.
4. Stage reviewed paths explicitly. Keep private history, receipts, credentials, generated reports and binaries outside public refs. Check the public root and destination before pushing. Record job outcomes by SHA. A fixture, a dry run, a graphical launch and a sign-in each require their own evidence.

## Checks

Run cargo fmt --all --check, cargo clippy --workspace --all-targets --locked -- -D warnings and cargo test --workspace --locked. Recheck the minimum library, the affected feature combinations, examples and affected host entry points. Use the explicit mcl-bench binary for performance checks. Review [acceptance](docs/refactor/ACCEPTANCE.md) before delivery.
