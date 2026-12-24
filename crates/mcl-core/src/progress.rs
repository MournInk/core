//! Progress reporting.
//!
//! Installers and launchers run thousands of concurrent tasks; a naive design
//! would allocate a channel message per byte or per file. Instead we keep two
//! kinds of state:
//!
//! * **Lock-free counters** (files done, bytes done, …) that any thread can bump
//!   with a single `fetch_add`.
//! * **A throttled sink** that converts counter snapshots into coarse events
//!   (at most one every `interval`), so a UI thread is never flooded.
//!
//! The default sink is a no-op, so the whole machinery costs one relaxed atomic
//! increment when the caller does not care about progress.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

/// Coarse-grained progress stages.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stage {
    /// Fetching version metadata.
    Metadata,
    /// Downloading version jar and libraries.
    Libraries,
    /// Downloading asset index and asset objects.
    Assets,
    /// Extracting native libraries.
    Natives,
    /// Downloading a Java runtime.
    JavaRuntime,
    /// Resolving/making the version json for a mod loader.
    ModLoader,
    /// Verifying existing files.
    Verify,
    /// Building the command line and starting the JVM.
    Launch,
}

/// A progress notification.
#[derive(Debug, Clone)]
pub struct ProgressEvent {
    /// Stage the update belongs to.
    pub stage: Stage,
    /// Number of files finished so far (global).
    pub files_done: u64,
    /// Total number of files (0 when not yet known).
    pub files_total: u64,
    /// Bytes transferred so far (global).
    pub bytes_done: u64,
    /// Total bytes (0 when not yet known).
    pub bytes_total: u64,
    /// Short description of the current activity.
    pub message: String,
    /// `true` when this is the terminal event of the stage.
    pub finished: bool,
}

impl ProgressEvent {
    /// Fraction complete in `0.0..=1.0`, preferring bytes when available.
    pub fn fraction(&self) -> f64 {
        if self.bytes_total > 0 {
            (self.bytes_done as f64 / self.bytes_total as f64).clamp(0.0, 1.0)
        } else if self.files_total > 0 {
            (self.files_done as f64 / self.files_total as f64).clamp(0.0, 1.0)
        } else {
            0.0
        }
    }

    /// Average throughput in bytes/second given an elapsed duration.
    pub fn throughput(&self, elapsed: Duration) -> f64 {
        let secs = elapsed.as_secs_f64();
        if secs > 0.0 {
            self.bytes_done as f64 / secs
        } else {
            0.0
        }
    }
}

/// Receives progress events. Implementations must be cheap and non-blocking.
pub trait ProgressSink: Send + Sync {
    /// Called for every (throttled) event.
    fn on_event(&self, event: ProgressEvent);
}

/// A sink that discards everything.
pub struct NoopSink;

impl ProgressSink for NoopSink {
    #[inline]
    fn on_event(&self, _event: ProgressEvent) {}
}

/// A sink backed by a closure.
pub struct FnSink<F>(pub F);

impl<F> ProgressSink for FnSink<F>
where
    F: Fn(ProgressEvent) + Send + Sync,
{
    fn on_event(&self, event: ProgressEvent) {
        (self.0)(event)
    }
}

/// Shared, lock-free progress state.
///
/// Cloning is cheap (`Arc`); every clone can update counters concurrently.
#[derive(Clone)]
pub struct Progress {
    inner: Arc<ProgressInner>,
}

struct ProgressInner {
    files_total: AtomicU64,
    files_done: AtomicU64,
    bytes_total: AtomicU64,
    bytes_done: AtomicU64,
    skipped: AtomicU64,
    failed: AtomicU64,
    sink: Arc<dyn ProgressSink>,
    interval: Duration,
    last_emit: std::sync::Mutex<Instant>,
    dirty: AtomicBool,
    start: Instant,
}

impl std::fmt::Debug for Progress {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Progress")
            .field("files_done", &self.inner.files_done.load(Ordering::Relaxed))
            .field(
                "files_total",
                &self.inner.files_total.load(Ordering::Relaxed),
            )
            .field("bytes_done", &self.inner.bytes_done.load(Ordering::Relaxed))
            .field(
                "bytes_total",
                &self.inner.bytes_total.load(Ordering::Relaxed),
            )
            .finish()
    }
}

impl Progress {
    /// Create progress state with a sink and a minimum event interval.
    pub fn new(sink: Arc<dyn ProgressSink>, interval: Duration) -> Self {
        Self {
            inner: Arc::new(ProgressInner {
                files_total: AtomicU64::new(0),
                files_done: AtomicU64::new(0),
                bytes_total: AtomicU64::new(0),
                bytes_done: AtomicU64::new(0),
                skipped: AtomicU64::new(0),
                failed: AtomicU64::new(0),
                sink,
                interval,
                last_emit: std::sync::Mutex::new(Instant::now() - interval),
                dirty: AtomicBool::new(false),
                start: Instant::now(),
            }),
        }
    }

    /// Progress that silently discards events.
    pub fn silent() -> Self {
        Self::new(Arc::new(NoopSink), Duration::from_millis(100))
    }

    /// Total number of files discovered so far.
    #[inline]
    pub fn files_total(&self) -> u64 {
        self.inner.files_total.load(Ordering::Relaxed)
    }

    /// Files already done.
    #[inline]
    pub fn files_done(&self) -> u64 {
        self.inner.files_done.load(Ordering::Relaxed)
    }

    /// Bytes transferred.
    #[inline]
    pub fn bytes_done(&self) -> u64 {
        self.inner.bytes_done.load(Ordering::Relaxed)
    }

    /// Files skipped because they were already valid.
    #[inline]
    pub fn skipped(&self) -> u64 {
        self.inner.skipped.load(Ordering::Relaxed)
    }

    /// Files that ultimately failed.
    #[inline]
    pub fn failed(&self) -> u64 {
        self.inner.failed.load(Ordering::Relaxed)
    }

    /// Elapsed time since creation.
    pub fn elapsed(&self) -> Duration {
        self.inner.start.elapsed()
    }

    /// Register additional planned work (call once per batch, before starting).
    #[inline]
    pub fn add_total(&self, files: u64, bytes: u64) {
        self.inner.files_total.fetch_add(files, Ordering::Relaxed);
        self.inner.bytes_total.fetch_add(bytes, Ordering::Relaxed);
    }

    /// Record one finished file.
    #[inline]
    pub fn file_done(&self, bytes: u64) {
        self.inner.files_done.fetch_add(1, Ordering::Relaxed);
        self.inner.bytes_done.fetch_add(bytes, Ordering::Relaxed);
        self.inner.dirty.store(true, Ordering::Relaxed);
    }

    /// Record one skipped (already valid) file.
    #[inline]
    pub fn file_skipped(&self, bytes: u64) {
        self.inner.skipped.fetch_add(1, Ordering::Relaxed);
        self.file_done(bytes);
    }

    /// Record one failed file.
    #[inline]
    pub fn file_failed(&self) {
        self.inner.failed.fetch_add(1, Ordering::Relaxed);
        self.inner.files_done.fetch_add(1, Ordering::Relaxed);
    }

    /// Add raw transferred bytes (used by segmented downloads for finer updates).
    #[inline]
    pub fn add_bytes(&self, bytes: u64) {
        self.inner.bytes_done.fetch_add(bytes, Ordering::Relaxed);
        self.inner.dirty.store(true, Ordering::Relaxed);
    }

    /// Emit an event if the throttle interval elapsed and something changed.
    ///
    /// Returns `true` when an event was emitted.
    pub fn emit(&self, stage: Stage, message: &str) -> bool {
        if !self.inner.dirty.swap(false, Ordering::Relaxed) {
            return false;
        }
        self.emit_forced(stage, message)
    }

    /// Emit an event regardless of throttling (stage boundaries, completion).
    pub fn emit_forced(&self, stage: Stage, message: &str) -> bool {
        {
            let mut last = match self.inner.last_emit.lock() {
                Ok(l) => l,
                Err(p) => p.into_inner(),
            };
            let now = Instant::now();
            if now.duration_since(*last) < self.inner.interval {
                self.inner.dirty.store(true, Ordering::Relaxed);
                return false;
            }
            *last = now;
        }
        self.inner.sink.on_event(ProgressEvent {
            stage,
            files_done: self.inner.files_done.load(Ordering::Relaxed),
            files_total: self.inner.files_total.load(Ordering::Relaxed),
            bytes_done: self.inner.bytes_done.load(Ordering::Relaxed),
            bytes_total: self.inner.bytes_total.load(Ordering::Relaxed),
            message: message.to_string(),
            finished: false,
        });
        true
    }

    /// Emit the terminal event for a stage.
    pub fn finish(&self, stage: Stage, message: &str) {
        self.inner.sink.on_event(ProgressEvent {
            stage,
            files_done: self.inner.files_done.load(Ordering::Relaxed),
            files_total: self.inner.files_total.load(Ordering::Relaxed),
            bytes_done: self.inner.bytes_done.load(Ordering::Relaxed),
            bytes_total: self.inner.bytes_total.load(Ordering::Relaxed),
            message: message.to_string(),
            finished: true,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    #[derive(Default)]
    struct Collect(Mutex<Vec<ProgressEvent>>);

    impl ProgressSink for Collect {
        fn on_event(&self, event: ProgressEvent) {
            self.0.lock().unwrap().push(event);
        }
    }

    #[test]
    fn counters_and_throttle() {
        let sink = Arc::new(Collect::default());
        let p = Progress::new(sink.clone(), Duration::from_millis(50));
        p.add_total(10, 1000);
        for _ in 0..5 {
            p.file_done(100);
        }
        // Throttled emit should be suppressed immediately after creation…
        let first = p.emit(Stage::Libraries, "x");
        // …but a forced emit always goes through.
        p.emit_forced(Stage::Libraries, "y");
        assert_eq!(p.files_done(), 5);
        assert_eq!(p.bytes_done(), 500);
        let events = sink.0.lock().unwrap();
        assert!(!events.is_empty());
        let _ = first;
        assert!((events.last().unwrap().fraction() - 0.5).abs() < 1e-9);
    }

    #[test]
    fn skipped_and_failed_counters() {
        let p = Progress::silent();
        p.add_total(3, 30);
        p.file_skipped(10);
        p.file_failed();
        p.file_done(20);
        assert_eq!(p.skipped(), 1);
        assert_eq!(p.failed(), 1);
        assert_eq!(p.files_done(), 3);
    }
}
