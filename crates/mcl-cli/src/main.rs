//! `mcl` — command line front-end for MCL Core.
//!
//! The CLI is intentionally thin: it wires a [`Launcher`] to clap and renders
//! progress. Every feature it exposes is available to library users through the
//! public API.

use anyhow::{Context, Result};
use clap::{Parser, Subcommand, ValueEnum};
use mcl_core::auth::GameSession;
use mcl_core::auth::microsoft::{DeviceCode, MicrosoftAuth};
use mcl_core::auth::store::AccountStore;
use mcl_core::install::InstallOptions;
use mcl_core::java;
use mcl_core::launch::command::{CommandSpec, GcChoice, JavaOptions};
use mcl_core::launch::process::{self, CrashScanner, LogStream};
use mcl_core::modloader::{LoaderInstallRequest, LoaderKind};
use mcl_core::progress::{ProgressEvent, ProgressSink};
use mcl_core::version::Features;
use mcl_core::{LaunchOptions, Launcher, LauncherConfig};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

/// MCL Core command line launcher.
#[derive(Parser, Debug)]
#[command(
    name = "mcl",
    version,
    about = "MCL Core — a fast Minecraft launcher core"
)]
struct Cli {
    /// Game directory (defaults to the platform Minecraft directory).
    #[arg(long, global = true, env = "MCL_GAME_DIR")]
    game_dir: Option<PathBuf>,

    /// Shared libraries/assets directory.
    #[arg(long, global = true, env = "MCL_SHARED_DIR")]
    shared_dir: Option<PathBuf>,

    /// Prefer the BMCLAPI mirror.
    #[arg(long, global = true)]
    bmclapi: bool,

    /// Maximum concurrent downloads.
    #[arg(long, global = true, default_value_t = 64)]
    concurrency: usize,

    /// Quiet mode: only errors.
    #[arg(long, short, global = true)]
    quiet: bool,

    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand, Debug)]
enum Command {
    /// List known Minecraft versions.
    Versions {
        /// Include snapshots and old versions.
        #[arg(long)]
        all: bool,
        /// Output JSON.
        #[arg(long)]
        json: bool,
    },
    /// Show resolved metadata for one version.
    Info {
        /// Version id (`latest`, `1.21.4`, `fabric-loader-…-1.21.4`, …).
        version: String,
        /// Output JSON.
        #[arg(long)]
        json: bool,
    },
    /// Install a version (download + verify + extract).
    Install {
        /// Version id.
        version: String,
        /// Skip asset downloads.
        #[arg(long)]
        no_assets: bool,
        /// Re-verify every file.
        #[arg(long)]
        force: bool,
    },
    /// Install and launch a version (offline account by default).
    Launch {
        /// Version id.
        version: String,
        /// Offline player name.
        #[arg(long, default_value = "Player")]
        username: String,
        /// Use a stored account (uuid or name) instead of an offline session.
        #[arg(long)]
        account: Option<String>,
        /// Java executable to use.
        #[arg(long)]
        java: Option<PathBuf>,
        /// Maximum heap in MiB.
        #[arg(long)]
        memory: Option<u32>,
        /// Initial heap in MiB.
        #[arg(long)]
        min_memory: Option<u32>,
        /// Garbage collector preset.
        #[arg(long, value_enum, default_value_t = GcArg::Auto)]
        gc: GcArg,
        /// Extra JVM argument (repeatable).
        #[arg(long = "jvm-arg")]
        jvm_args: Vec<String>,
        /// Extra game argument (repeatable).
        #[arg(long = "game-arg")]
        game_args: Vec<String>,
        /// Demo mode.
        #[arg(long)]
        demo: bool,
        /// Window width.
        #[arg(long)]
        width: Option<u32>,
        /// Window height.
        #[arg(long)]
        height: Option<u32>,
        /// Quick-play single-player world.
        #[arg(long)]
        quick_play_world: Option<String>,
        /// Quick-play multiplayer server.
        #[arg(long)]
        quick_play_server: Option<String>,
        /// Do not install missing files first.
        #[arg(long)]
        no_install: bool,
        /// Print the command line instead of launching.
        #[arg(long)]
        dry_run: bool,
        /// Do not echo the game log.
        #[arg(long)]
        no_log: bool,
    },
    /// Account management (Microsoft device-code login, offline accounts).
    Auth {
        #[command(subcommand)]
        command: AuthCommand,
    },
    /// Java runtime discovery and management.
    Java {
        #[command(subcommand)]
        command: JavaCommand,
    },
    /// Mod loader installation.
    Loader {
        #[command(subcommand)]
        command: LoaderCommand,
    },
    /// Print important paths.
    Paths {
        /// Output JSON.
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand, Debug)]
enum AuthCommand {
    /// Sign in with a Microsoft account using the device-code flow.
    Login {
        /// Azure application (client) id to use; defaults to MCL's public id.
        #[arg(long)]
        client_id: Option<String>,
    },
    /// List stored accounts.
    List,
    /// Select the account used by default.
    Select {
        /// Account UUID or name.
        account: String,
    },
    /// Remove a stored account.
    Logout {
        /// Account UUID or name.
        account: String,
    },
}

#[derive(Subcommand, Debug)]
enum JavaCommand {
    /// List discovered Java runtimes.
    List {
        /// Output JSON.
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand, Debug)]
enum LoaderCommand {
    /// Install a loader for a Minecraft version.
    Install {
        /// Loader name: fabric, quilt, forge, neoforge.
        loader: String,
        /// Minecraft version.
        #[arg(long)]
        mc: String,
        /// Loader version (defaults to the latest stable).
        #[arg(long)]
        loader_version: Option<String>,
    },
}

#[derive(Copy, Clone, Debug, ValueEnum)]
enum GcArg {
    Auto,
    G1,
    Zgc,
    Shenandoah,
    Serial,
}

impl GcArg {
    fn to_choice(self) -> GcChoice {
        match self {
            GcArg::Auto => GcChoice::Default,
            GcArg::G1 => GcChoice::G1,
            GcArg::Zgc => GcChoice::Zgc,
            GcArg::Shenandoah => GcChoice::Shenandoah,
            GcArg::Serial => GcChoice::Serial,
        }
    }
}

/// Progress renderer: a single stderr line, updated in place.
///
/// When stderr is not a terminal (CI logs, pipes) the in-place updates are
/// suppressed entirely: they would otherwise produce thousands of lines.
struct ConsoleProgress {
    quiet: bool,
    started: Instant,
    interactive: bool,
}

impl ProgressSink for ConsoleProgress {
    fn on_event(&self, event: ProgressEvent) {
        if self.quiet || !self.interactive {
            return;
        }
        let elapsed = self.started.elapsed().as_secs_f64().max(0.001);
        let mb = event.bytes_done as f64 / (1024.0 * 1024.0);
        let speed = mb / elapsed;
        eprint!(
            "\r  {:?}: {}/{}  {:.1} MiB  {:.1} MiB/s  {}    ",
            event.stage, event.files_done, event.files_total, mb, speed, event.message
        );
        if event.finished {
            eprintln!();
        }
    }
}

fn build_launcher(cli: &Cli) -> Result<Launcher> {
    let game_dir = cli
        .game_dir
        .clone()
        .unwrap_or_else(mcl_core::paths::default_game_dir);
    let mut config = LauncherConfig::new(game_dir);
    if cli.shared_dir.is_some() {
        config.shared_dir = cli.shared_dir.clone();
    }
    if cli.bmclapi {
        config = config.with_bmclapi_first();
    }
    config.download.concurrency = cli.concurrency;
    config.progress = Arc::new(ConsoleProgress {
        quiet: cli.quiet,
        started: Instant::now(),
        interactive: std::io::IsTerminal::is_terminal(&std::io::stderr()),
    });
    Launcher::new(config).context("failed to initialise the launcher")
}

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();
    let launcher = build_launcher(&cli)?;
    match cli.command {
        Command::Versions { all, json } => cmd_versions(&launcher, all, json).await?,
        Command::Info { version, json } => cmd_info(&launcher, &version, json).await?,
        Command::Install {
            version,
            no_assets,
            force,
        } => cmd_install(&launcher, &version, no_assets, force).await?,
        Command::Launch {
            version,
            username,
            account,
            java,
            memory,
            min_memory,
            gc,
            jvm_args,
            game_args,
            demo,
            width,
            height,
            quick_play_world,
            quick_play_server,
            no_install,
            dry_run,
            no_log,
        } => {
            let session = match &account {
                Some(acc) => {
                    let store = open_account_store(&launcher)?;
                    let account = store
                        .accounts()
                        .iter()
                        .find(|a| &a.uuid == acc || &a.name == acc)
                        .or_else(|| store.selected())
                        .ok_or_else(|| anyhow::anyhow!("no stored account matches '{acc}'"))?;
                    account.session()
                }
                None => GameSession::offline(&username),
            };
            let options = LaunchOptions {
                version_id: version,
                session,
                java,
                java_options: JavaOptions {
                    min_memory_mb: min_memory,
                    max_memory_mb: memory,
                    extra_jvm_args: jvm_args,
                    gc: gc.to_choice(),
                    ..JavaOptions::default()
                },
                extra_game_args: game_args,
                demo,
                resolution: match (width, height) {
                    (Some(w), Some(h)) => Some((w, h)),
                    _ => None,
                },
                quick_play: quick_play_world
                    .map(mcl_core::launcher::QuickPlay::Singleplayer)
                    .or_else(|| quick_play_server.map(mcl_core::launcher::QuickPlay::Multiplayer)),
                auto_install: !no_install,
                force_verify: false,
            };
            cmd_launch(&launcher, options, dry_run, no_log).await?;
        }
        Command::Auth { command } => cmd_auth(&launcher, command).await?,
        Command::Java { command } => match command {
            JavaCommand::List { json } => cmd_java_list(json)?,
        },
        Command::Loader { command } => match command {
            LoaderCommand::Install {
                loader,
                mc,
                loader_version,
            } => cmd_loader_install(&launcher, &loader, &mc, loader_version).await?,
        },
        Command::Paths { json } => cmd_paths(&launcher, json)?,
    }
    launcher.flush()?;
    Ok(())
}

async fn cmd_versions(launcher: &Launcher, all: bool, json: bool) -> Result<()> {
    let manifest = launcher.manifest().await?;
    let versions: Vec<_> = if all {
        manifest.versions.clone()
    } else {
        manifest
            .versions
            .iter()
            .filter(|v| v.version_type == "release")
            .cloned()
            .collect()
    };
    if json {
        println!("{}", serde_json::to_string_pretty(&versions)?);
    } else {
        println!(
            "latest release: {}   latest snapshot: {}",
            manifest.latest.release, manifest.latest.snapshot
        );
        for v in &versions {
            println!(
                "  {:<20} {:<10} {}",
                v.id,
                v.version_type,
                v.release_time.as_deref().unwrap_or("")
            );
        }
    }
    Ok(())
}

async fn cmd_info(launcher: &Launcher, version: &str, json: bool) -> Result<()> {
    let details = launcher.resolve(version).await?;
    let resolved = &details.resolved;
    let platform = launcher.platform();
    let features = Features::default();
    let cp = resolved.classpath(launcher.paths(), platform, &features)?;
    if json {
        let out = serde_json::json!({
            "id": resolved.id,
            "mainClass": resolved.main_class,
            "versionType": resolved.version_type,
            "assets": resolved.asset_index_id(),
            "requiredJava": resolved.required_java(),
            "jar": resolved.jar_id,
            "chain": resolved.chain,
            "libraries": resolved.libraries.len(),
            "classpathEntries": cp.len(),
        });
        println!("{}", serde_json::to_string_pretty(&out)?);
    } else {
        println!("version:        {}", resolved.id);
        println!("chain:          {:?}", resolved.chain);
        println!("mainClass:      {}", resolved.main_class);
        println!("assets:         {}", resolved.asset_index_id());
        println!("required Java:  {}", resolved.required_java());
        println!("client jar:     {}", resolved.jar_id);
        println!("libraries:      {}", resolved.libraries.len());
        println!("classpath:      {} entries", cp.len());
    }
    Ok(())
}

async fn cmd_install(
    launcher: &Launcher,
    version: &str,
    no_assets: bool,
    force: bool,
) -> Result<()> {
    let started = Instant::now();
    let options = InstallOptions {
        assets: !no_assets,
        force_verify: force,
        ..InstallOptions::default()
    };
    let report = launcher.install(version, &options).await?;
    eprintln!(
        "installed {version}: {} downloaded, {} already valid, {:.1} MiB, {:.2} MiB/s, {:?}",
        report.downloaded,
        report.already_valid,
        report.bytes as f64 / (1024.0 * 1024.0),
        report.throughput_bps / (1024.0 * 1024.0),
        started.elapsed()
    );
    println!(
        "{}",
        serde_json::json!({
            "version": version,
            "downloaded": report.downloaded,
            "already_valid": report.already_valid,
            "assets_checked": report.assets_checked,
            "natives_extracted": report.natives_extracted,
            "bytes": report.bytes,
            "elapsed_ms": report.elapsed.as_millis() as u64,
        })
    );
    Ok(())
}

async fn cmd_launch(
    launcher: &Launcher,
    options: LaunchOptions,
    dry_run: bool,
    no_log: bool,
) -> Result<()> {
    let (spec, details, java) = launcher.build_command(&options).await?;
    if dry_run {
        println!("{}", spec.to_display_string());
        println!(
            "\ncommand line: {} bytes (platform limit {})",
            spec.command_line_len(),
            CommandSpec::platform_limit()
        );
        return Ok(());
    }
    println!(
        "launching {} with Java {} ({})",
        details.resolved.id,
        java.major,
        java.path.display()
    );
    let mut child = process::spawn(spec, 4096).await?;
    let mut scanner = CrashScanner::default();
    while let Some(line) = child.lines.recv().await {
        scanner.feed(&line.line);
        if !no_log {
            match line.stream {
                LogStream::Stdout => println!("{}", line.line),
                LogStream::Stderr => println!("{}", line.line),
            }
        }
    }
    let status = child.wait().await?;
    if let Some(signal) = scanner.signal() {
        eprintln!("hint: detected {signal:?} — see logs/mcl-latest.log");
    }
    println!(
        "game exited with code {} (signal: {})",
        status.code, status.signal
    );
    if status.code != 0 {
        std::process::exit(status.code.max(1));
    }
    Ok(())
}

fn account_store_path(launcher: &Launcher) -> std::path::PathBuf {
    mcl_core::paths::launcher_data_dir(&launcher.paths().root).join("accounts.json")
}

fn open_account_store(launcher: &Launcher) -> Result<AccountStore> {
    Ok(AccountStore::open(account_store_path(launcher))?)
}

async fn cmd_auth(launcher: &Launcher, command: AuthCommand) -> Result<()> {
    match command {
        AuthCommand::Login { client_id } => {
            let auth = match client_id {
                Some(id) => MicrosoftAuth::new(id),
                None => MicrosoftAuth::default(),
            };
            let code: DeviceCode = auth.begin_device_code().await?;
            println!("{}", code.message);
            println!("  open: {}", code.verification_uri);
            println!("  code: {}", code.user_code);
            println!("waiting for sign-in ...");
            let account = auth.login_with_device_code(&code).await?;
            println!("signed in as {} ({})", account.name, account.uuid);
            let mut store = open_account_store(launcher)?;
            let uuid = account.uuid.clone();
            store.upsert(account)?;
            store.select(&uuid)?;
            Ok(())
        }
        AuthCommand::List => {
            let store = open_account_store(launcher)?;
            if store.accounts().is_empty() {
                println!("no stored accounts (use `mcl auth login`)");
                return Ok(());
            }
            let selected = store.selected().map(|a| a.uuid.clone());
            for a in store.accounts() {
                let mark = if Some(&a.uuid) == selected.as_ref() {
                    "*"
                } else {
                    " "
                };
                println!(
                    "{mark} {:<18} {:<10} {}",
                    a.name,
                    format!("{:?}", a.kind),
                    a.uuid
                );
            }
            Ok(())
        }
        AuthCommand::Select { account } => {
            let mut store = open_account_store(launcher)?;
            let uuid = store
                .accounts()
                .iter()
                .find(|a| a.uuid == account || a.name == account)
                .map(|a| a.uuid.clone())
                .ok_or_else(|| anyhow::anyhow!("no stored account matches '{account}'"))?;
            store.select(&uuid)?;
            println!("selected {uuid}");
            Ok(())
        }
        AuthCommand::Logout { account } => {
            let mut store = open_account_store(launcher)?;
            let uuid = store
                .accounts()
                .iter()
                .find(|a| a.uuid == account || a.name == account)
                .map(|a| a.uuid.clone())
                .ok_or_else(|| anyhow::anyhow!("no stored account matches '{account}'"))?;
            store.remove(&uuid)?;
            println!("removed {uuid}");
            Ok(())
        }
    }
}

fn cmd_java_list(json: bool) -> Result<()> {
    let javas = java::discover_javas();
    if json {
        println!("{}", serde_json::to_string_pretty(&javas)?);
    } else if javas.is_empty() {
        println!("no Java installations found");
    } else {
        for j in &javas {
            println!("Java {:<3} {:<24} {}", j.major, j.version, j.path.display());
        }
    }
    Ok(())
}

async fn cmd_loader_install(
    launcher: &Launcher,
    loader: &str,
    mc: &str,
    loader_version: Option<String>,
) -> Result<()> {
    let kind = LoaderKind::parse(loader).ok_or_else(|| {
        anyhow::anyhow!("unknown loader '{loader}' (fabric|quilt|forge|neoforge)")
    })?;
    let request = LoaderInstallRequest {
        minecraft: mc.to_string(),
        kind,
        loader_version,
    };
    let result = launcher.install_loader(&request).await?;
    println!(
        "installed {} for Minecraft {} as version '{}'",
        kind.as_str(),
        mc,
        result.version_id
    );
    let report = launcher
        .install(&result.version_id, &InstallOptions::default())
        .await?;
    println!(
        "libraries: {} downloaded, {} already valid",
        report.downloaded, report.already_valid
    );
    Ok(())
}

fn cmd_paths(launcher: &Launcher, json: bool) -> Result<()> {
    let p = launcher.paths();
    if json {
        println!(
            "{}",
            serde_json::json!({
                "root": p.root,
                "shared": p.shared,
                "versions": p.versions_dir(),
                "libraries": p.libraries_dir(),
                "assets": p.assets_dir(),
            })
        );
    } else {
        println!("root:      {}", p.root.display());
        println!("shared:    {}", p.shared.display());
        println!("versions:  {}", p.versions_dir().display());
        println!("libraries: {}", p.libraries_dir().display());
        println!("assets:    {}", p.assets_dir().display());
    }
    Ok(())
}
