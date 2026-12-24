//! Spawning and supervising the Minecraft process.

use crate::error::{Error, Result};
use crate::launch::command::CommandSpec;
use std::path::PathBuf;
use std::process::Stdio;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::sync::mpsc;

/// Which stream a log line came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogStream {
    /// Standard output.
    Stdout,
    /// Standard error (the JVM logs everything here by default).
    Stderr,
}

/// One line of game output.
#[derive(Debug, Clone)]
pub struct LogLine {
    /// Stream of origin.
    pub stream: LogStream,
    /// Line content without the trailing newline.
    pub line: String,
}

/// How the process ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExitStatus {
    /// OS exit code (or `-1` when terminated by a signal).
    pub code: i32,
    /// `true` when the process was killed by a signal.
    pub signal: bool,
}

/// A stream of child process output owned by the host.
pub struct LogReceiver(mpsc::Receiver<LogLine>);

impl LogReceiver {
    /// Receive the next available line or None when both pipes are closed.
    pub async fn recv(&mut self) -> Option<LogLine> {
        self.0.recv().await
    }
}

/// A spawned, supervised child process.
pub struct ChildHandle {
    /// Child handle (needed for `kill`).
    child: tokio::process::Child,
    /// Channel of log lines; `None` when the stream ended.
    pub lines: LogReceiver,
    /// Full command for diagnostics.
    pub spec: CommandSpec,
}

/// Spawn the JVM described by `spec`.
///
/// `line_capacity` bounds the log channel: when the consumer is slower than the
/// game, the reader tasks block instead of buffering unbounded output in memory.
pub async fn spawn(spec: CommandSpec, line_capacity: usize) -> Result<ChildHandle> {
    let mut cmd = tokio::process::Command::new(&spec.java);
    cmd.args(&spec.args)
        .current_dir(&spec.working_dir)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for (k, v) in &spec.env {
        cmd.env(k, v);
    }
    let mut child = cmd.spawn().map_err(|e| {
        Error::Process(format!(
            "failed to start {}: {e}",
            spec.java.to_string_lossy()
        ))
    })?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| Error::Process("no stdout pipe".into()))?;
    let stderr = child
        .stderr
        .take()
        .ok_or_else(|| Error::Process("no stderr pipe".into()))?;

    let (tx, rx) = mpsc::channel(line_capacity.max(64));
    let tx_err = tx.clone();
    tokio::spawn(async move {
        let mut reader = BufReader::new(stdout).lines();
        while let Ok(Some(line)) = reader.next_line().await {
            if tx
                .send(LogLine {
                    stream: LogStream::Stdout,
                    line,
                })
                .await
                .is_err()
            {
                break;
            }
        }
    });
    tokio::spawn(async move {
        let mut reader = BufReader::new(stderr).lines();
        while let Ok(Some(line)) = reader.next_line().await {
            if tx_err
                .send(LogLine {
                    stream: LogStream::Stderr,
                    line,
                })
                .await
                .is_err()
            {
                break;
            }
        }
    });

    Ok(ChildHandle {
        child,
        lines: LogReceiver(rx),
        spec,
    })
}

impl ChildHandle {
    /// Wait for the process to exit, returning its status.
    pub async fn wait(&mut self) -> Result<ExitStatus> {
        let status = self
            .child
            .wait()
            .await
            .map_err(|e| Error::Process(format!("waiting for the game failed: {e}")))?;
        Ok(ExitStatus {
            code: status.code().unwrap_or(-1),
            signal: status.code().is_none(),
        })
    }

    /// Kill the process.
    pub async fn kill(&mut self) -> Result<()> {
        self.child
            .kill()
            .await
            .map_err(|e| Error::Process(format!("kill failed: {e}")))
    }

    /// PID of the child, when still known.
    pub fn pid(&self) -> Option<u32> {
        self.child.id()
    }

    /// Log file path for this launch (`logs/mcl-latest.log`).
    pub fn log_path(game_dir: &std::path::Path) -> PathBuf {
        game_dir.join("logs").join("mcl-latest.log")
    }
}

/// Scans game log lines for the first well-known crash signal.
#[derive(Debug, Default)]
pub struct CrashScanner {
    signal: Option<CrashSignal>,
}

impl CrashScanner {
    /// Feed one log line; only the first recognised signal is kept.
    #[inline]
    pub fn feed(&mut self, line: &str) {
        if self.signal.is_none() {
            self.signal = classify_line(line);
        }
    }

    /// The first recognised crash signal, if any.
    pub fn signal(&self) -> Option<CrashSignal> {
        self.signal
    }

    /// True when a signal was detected.
    pub fn is_failing(&self) -> bool {
        self.signal.is_some()
    }
}

/// Heuristic classifier for well-known failure output.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CrashSignal {
    /// The chosen Java is too old for the version.
    JavaTooOld,
    /// Out of memory.
    OutOfMemory,
    /// A mod loader / mixin failure.
    ModLoader,
    /// The main class could not be found (broken install).
    MissingMainClass,
    /// Graphics driver / OpenGL failure.
    Graphics,
    /// Anything else.
    Unknown,
}

/// Classify a log line into a crash signal, if any.
///
/// This mirrors the patterns launchers use to turn "exit code 1" into actionable
/// advice. Matching is case-insensitive and allocation-free on the miss path.
pub fn classify_line(line: &str) -> Option<CrashSignal> {
    let lower = line.to_ascii_lowercase();
    if lower.contains("unsupportedclassversionerror")
        || lower.contains("has been compiled by a more recent version")
    {
        return Some(CrashSignal::JavaTooOld);
    }
    if lower.contains("outofmemoryerror") || lower.contains("java heap space") {
        return Some(CrashSignal::OutOfMemory);
    }
    if lower.contains("mixin apply failed")
        || lower.contains("mixinapplyerror")
        || lower.contains("failed to start forge")
        || lower.contains("modlauncher")
    {
        return Some(CrashSignal::ModLoader);
    }
    if lower.contains("could not find or load main class")
        || lower.contains("classnotfoundexception: net.minecraft")
    {
        return Some(CrashSignal::MissingMainClass);
    }
    // Graphics failures only when the line actually reports an error: the JVM
    // command line itself contains "opengl"/"lwjgl" jar names.
    let graphics_error = lower.contains("glfw error")
        || lower.contains("failed to create window")
        || (lower.contains("opengl") && (lower.contains("error") || lower.contains("failed")));
    if graphics_error {
        return Some(CrashSignal::Graphics);
    }
    if lower.contains("exception in thread") || lower.contains("fatal error") {
        return Some(CrashSignal::Unknown);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifiers() {
        assert_eq!(
            classify_line("java.lang.UnsupportedClassVersionError: foo"),
            Some(CrashSignal::JavaTooOld)
        );
        assert_eq!(
            classify_line("java.lang.OutOfMemoryError: Java heap space"),
            Some(CrashSignal::OutOfMemory)
        );
        assert_eq!(
            classify_line("Mixin apply failed modid"),
            Some(CrashSignal::ModLoader)
        );
        assert_eq!(
            classify_line(
                "Error: Could not find or load main class net.minecraft.client.main.Main"
            ),
            Some(CrashSignal::MissingMainClass)
        );
        assert_eq!(
            classify_line("[LWJGL] GLFW error 65542"),
            Some(CrashSignal::Graphics)
        );
        assert_eq!(
            classify_line("[12:00:00] [main/INFO]: Loading 42 mods"),
            None
        );
    }

    #[test]
    fn log_path_shape() {
        assert!(
            ChildHandle::log_path(std::path::Path::new("/mc")).ends_with("logs/mcl-latest.log")
        );
    }
}
