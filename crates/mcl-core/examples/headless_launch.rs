//! Minimal headless launcher: install + launch a version with a progress bar.
//!
//! Run with:
//!
//! ```bash
//! cargo run --release --example headless_launch -- 1.21.11 Steve
//! ```
//!
//! This example proves that the whole pipeline is usable from ~60 lines of
//! application code: no assumptions about UI, no global state.

use mcl_core::auth::GameSession;
use mcl_core::install::InstallOptions;
use mcl_core::progress::{ProgressEvent, ProgressSink};
use mcl_core::{LaunchOptions, Launcher, LauncherConfig};
use std::sync::Arc;
use std::time::Instant;

struct Bar;

impl ProgressSink for Bar {
    fn on_event(&self, e: ProgressEvent) {
        let pct = e.fraction() * 100.0;
        eprint!(
            "\r[{:>3.0}%] {:?} {}/{} files  {:.1} MiB   ",
            pct,
            e.stage,
            e.files_done,
            e.files_total,
            e.bytes_done as f64 / 1048576.0
        );
        if e.finished {
            eprintln!();
        }
    }
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let version = args.next().unwrap_or_else(|| "latest-release".to_string());
    let username = args.next().unwrap_or_else(|| "Player".to_string());

    let started = Instant::now();
    let mut config = LauncherConfig::new(mcl_core::paths::default_game_dir());
    config.progress = Arc::new(Bar);
    let launcher = Launcher::new(config)?;

    println!("installing {version} ...");
    let report = launcher
        .install(&version, &InstallOptions::default())
        .await?;
    println!(
        "installed in {:?}: {} files downloaded ({} MiB), {} already valid",
        started.elapsed(),
        report.downloaded,
        report.bytes / 1048576,
        report.already_valid
    );

    let opts = LaunchOptions::new(&version, GameSession::offline(&username));
    let (mut child, spec) = launcher.launch(&opts).await?;
    println!(
        "spawned pid={:?}\ncommand: {}",
        child.pid(),
        spec.to_display_string()
    );
    while let Some(line) = child.lines.recv().await {
        println!("{}", line.line);
    }
    let status = child.wait().await?;
    println!("game exited with code {}", status.code);
    Ok(())
}
