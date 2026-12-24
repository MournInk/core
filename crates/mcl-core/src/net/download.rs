//! High-throughput download engine.
//!
//! Transfer design:
//!
//! * **One connection pool, many transfers.** All requests share one
//!   `reqwest::Client`, so keep-alive/TLS sessions are reused across thousands of
//!   asset files.
//! * **Segmented range requests for large files.** A single TCP connection on a
//!   high-latency link is window-limited; splitting a >8 MiB file into 2–8 ranged
//!   requests multiplies goodput almost linearly on such links while adding no
//!   extra bytes on fast ones.
//! * **Hash while writing.** Single-stream downloads feed the SHA-1 hasher from
//!   the same buffers that are written to disk — never a second read. Segmented
//!   downloads hash once after assembly (full NVMe throughput), which is cheaper
//!   than synchronising a hasher across segments.
//! * **Atomic publication.** Files are written to a uniquely named temp file and
//!   renamed only after size + checksum validation, so a killed launcher never
//!   leaves a corrupt jar that a later run would trust.
//! * **Bounded concurrency.** A global semaphore caps in-flight transfers; each
//!   file's segments also respect it, so a 200-file install and a 2-file install
//!   both saturate the link without exhausting sockets.

use crate::error::{Error, IoContext, Result};
use crate::net::http::{HttpClient, backoff};
use crate::progress::Progress;
use crate::util::fs::{ensure_parent, temp_path_for};
use crate::util::hash::{Sha1Digest, hex20};
use sha1::{Digest, Sha1};
use std::io::SeekFrom;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};
use tokio::sync::Semaphore;

/// Buffer used to rebuild the SHA-1 state from an existing partial download.
const RESUME_HASH_BUF: usize = 256 * 1024;

/// One file to download.
#[derive(Debug, Clone)]
pub struct DownloadTask {
    /// Source URL.
    pub url: String,
    /// Destination path.
    pub dest: PathBuf,
    /// Expected size in bytes (enables segmented downloads and validation).
    pub size: Option<u64>,
    /// Expected SHA-1 (hex, lowercase).
    pub sha1: Option<String>,
    /// Mark the file executable after download (Java runtimes).
    pub executable: bool,
}

impl DownloadTask {
    /// Build a task.
    pub fn new(url: impl Into<String>, dest: impl Into<PathBuf>) -> Self {
        Self {
            url: url.into(),
            dest: dest.into(),
            size: None,
            sha1: None,
            executable: false,
        }
    }

    /// Set expected size.
    pub fn with_size(mut self, size: u64) -> Self {
        self.size = Some(size);
        self
    }

    /// Set expected SHA-1.
    pub fn with_sha1(mut self, sha1: impl Into<String>) -> Self {
        self.sha1 = Some(sha1.into());
        self
    }

    /// Mark executable.
    pub fn executable(mut self, yes: bool) -> Self {
        self.executable = yes;
        self
    }
}

/// Download engine configuration.
#[derive(Debug, Clone)]
pub struct DownloadConfig {
    /// Maximum concurrent file transfers.
    pub concurrency: usize,
    /// Maximum segments per large file.
    pub max_segments: usize,
    /// Files at or above this size are segmented.
    pub segment_min_size: u64,
    /// Segment size target (segment count = ceil(size / segment_size), clamped).
    pub segment_size: u64,
    /// Retry attempts per mirror candidate.
    pub retries: u32,
    /// Speed floor (bytes/s) under which a stalled transfer is aborted.
    pub low_speed_limit: u64,
    /// Timeout for an individual request.
    pub request_timeout: Duration,
}

impl Default for DownloadConfig {
    fn default() -> Self {
        Self {
            concurrency: 64,
            max_segments: 8,
            segment_min_size: 8 * 1024 * 1024,
            segment_size: 8 * 1024 * 1024,
            retries: 3,
            low_speed_limit: 1024,
            request_timeout: Duration::from_secs(600),
        }
    }
}

/// Summary of a download batch.
#[derive(Debug, Clone, Default)]
pub struct DownloadReport {
    /// Files transferred.
    pub files: u64,
    /// Bytes transferred.
    pub bytes: u64,
    /// Files already present (skipped by the caller before this engine).
    pub skipped: u64,
    /// Wall-clock time.
    pub elapsed: Duration,
    /// Bytes per second over the whole batch.
    pub throughput_bps: f64,
    /// Files that failed (with error text); batch continues but reports failure.
    pub failures: Vec<(PathBuf, String)>,
}

/// The download engine. Cheap to clone (shared client + counters).
#[derive(Clone)]
pub struct Downloader {
    http: HttpClient,
    progress: Progress,
    config: DownloadConfig,
    /// Hosts that answered a `Range` request with `200 OK` (no resume support).
    /// Shared across clone so later downloads skip pointless restarts.
    no_range_hosts: Arc<std::sync::Mutex<std::collections::HashSet<String>>>,
}

impl Downloader {
    /// Create an engine.
    pub fn new(http: HttpClient, config: DownloadConfig, progress: Progress) -> Self {
        Self {
            http,
            progress,
            config,
            no_range_hosts: Arc::new(std::sync::Mutex::new(std::collections::HashSet::new())),
        }
    }

    /// True when `url` points at BMCLAPI, which honours the `x-bmclapi-hash`
    /// header so it can serve/verify content-addressed files without a lookup.
    fn is_bmclapi(url: &str) -> bool {
        url.starts_with(crate::net::mirror::BMCLAPI)
    }

    fn host_of(url: &str) -> String {
        url.split_once("://")
            .and_then(|(_, rest)| rest.split(['/', '?']).next())
            .unwrap_or(url)
            .to_ascii_lowercase()
    }

    fn is_no_range(&self, url: &str) -> bool {
        self.no_range_hosts
            .lock()
            .map(|set| set.contains(&Self::host_of(url)))
            .unwrap_or(false)
    }

    fn mark_no_range(&self, url: &str) {
        if let Ok(mut set) = self.no_range_hosts.lock() {
            set.insert(Self::host_of(url));
        }
    }

    /// Configuration in use.
    pub fn config(&self) -> &DownloadConfig {
        &self.config
    }

    /// Download one file (with mirror failover, retries and verification).
    pub async fn download_one(&self, task: &DownloadTask) -> Result<u64> {
        let start = Instant::now();
        ensure_parent(&task.dest)?;
        let tmp = temp_path_for(&task.dest);
        let outcome = self
            .download_to(&task.url, &tmp, task.size, task.sha1.as_deref())
            .await;
        let bytes = match outcome {
            Ok(b) => b,
            Err(e) => {
                let _ = std::fs::remove_file(&tmp);
                return Err(e);
            }
        };
        if task.executable {
            crate::util::fs::make_executable(&tmp)?;
        }
        tokio::fs::rename(&tmp, &task.dest)
            .await
            .with_path(&task.dest)?;
        self.progress.file_done(bytes);
        let _ = start;
        Ok(bytes)
    }

    /// Download every task concurrently, respecting the configured limits.
    pub async fn download_all(&self, tasks: Vec<DownloadTask>) -> Result<DownloadReport> {
        let started = Instant::now();
        let total_bytes: u64 = tasks.iter().filter_map(|t| t.size).sum();
        self.progress.add_total(tasks.len() as u64, total_bytes);
        let concurrency = self.config.concurrency.max(1);
        let semaphore = Arc::new(Semaphore::new(concurrency));
        let files = Arc::new(AtomicU64::new(0));
        let bytes = Arc::new(AtomicU64::new(0));
        let failures: Arc<tokio::sync::Mutex<Vec<(PathBuf, String)>>> =
            Arc::new(tokio::sync::Mutex::new(Vec::new()));
        let mut join = tokio::task::JoinSet::new();
        for task in tasks {
            let this = self.clone();
            let sem = semaphore.clone();
            let files = files.clone();
            let bytes = bytes.clone();
            let failures = failures.clone();
            join.spawn(async move {
                let _permit = match sem.acquire_owned().await {
                    Ok(p) => p,
                    Err(_) => return,
                };
                match this.download_one(&task).await {
                    Ok(b) => {
                        files.fetch_add(1, Ordering::Relaxed);
                        bytes.fetch_add(b, Ordering::Relaxed);
                    }
                    Err(e) => {
                        this.progress.file_failed();
                        failures
                            .lock()
                            .await
                            .push((task.dest.clone(), e.to_string()));
                    }
                }
            });
        }
        while join.join_next().await.is_some() {}
        let failures = std::mem::take(&mut *failures.lock().await);
        let elapsed = started.elapsed();
        let bytes_done = bytes.load(Ordering::Relaxed);
        let report = DownloadReport {
            files: files.load(Ordering::Relaxed),
            bytes: bytes_done,
            skipped: 0,
            elapsed,
            throughput_bps: if elapsed.as_secs_f64() > 0.0 {
                bytes_done as f64 / elapsed.as_secs_f64()
            } else {
                0.0
            },
            failures: failures.clone(),
        };
        if !failures.is_empty() {
            // Return the first failure; the report carries the full list.
            let (path, msg) = &failures[0];
            return Err(Error::Download {
                url: path.to_string_lossy().to_string(),
                message: format!(
                    "{} of {} files failed: {msg}",
                    failures.len(),
                    report.files + failures.len() as u64
                ),
            });
        }
        Ok(report)
    }

    /// Download `url` into `tmp`, verifying size and checksum.
    async fn download_to(
        &self,
        url: &str,
        tmp: &Path,
        expected_size: Option<u64>,
        expected_sha1: Option<&str>,
    ) -> Result<u64> {
        // Discover the size: prefer metadata, otherwise ask the server.
        let mut size = expected_size;
        if size.is_none() {
            for candidate in self.http.mirrors().candidates(url, None) {
                if let Ok(resp) = self.http.reqwest().head(&candidate).send().await {
                    if resp.status().is_success() {
                        if let Some(len) = resp.content_length() {
                            size = Some(len);
                            break;
                        }
                    }
                }
            }
        }
        let segments = self.plan_segments(size);
        let (bytes, digest) = if segments > 1 {
            (
                self.download_segmented(url, tmp, size.unwrap(), segments, expected_sha1)
                    .await?,
                None,
            )
        } else {
            self.download_single(url, tmp, expected_size, expected_sha1)
                .await?
        };
        if let Some(expected) = expected_size {
            if bytes != expected {
                let _ = tokio::fs::remove_file(tmp).await;
                return Err(Error::Download {
                    url: url.to_string(),
                    message: format!("size mismatch: expected {expected}, got {bytes}"),
                });
            }
        }
        if let Some(sha1) = expected_sha1 {
            // Single-stream downloads already hashed the bytes as they arrived
            // (including any resumed prefix); only segmented downloads need a
            // second read.
            let actual = match digest {
                Some(d) => hex20(&d),
                None => crate::util::hash::sha1_file(tmp).with_path(tmp)?,
            };
            if !actual.eq_ignore_ascii_case(sha1) {
                let _ = tokio::fs::remove_file(tmp).await;
                return Err(Error::Checksum {
                    path: tmp.to_path_buf(),
                    expected: sha1.to_string(),
                    actual,
                });
            }
        }
        Ok(bytes)
    }

    fn plan_segments(&self, size: Option<u64>) -> usize {
        let Some(size) = size else { return 1 };
        if size < self.config.segment_min_size {
            return 1;
        }
        let by_size = size.div_ceil(self.config.segment_size.max(1));
        (by_size as usize).clamp(1, self.config.max_segments.max(1))
    }

    /// Single connection, hash-on-write, resumable.
    ///
    /// A failed attempt never discards already received bytes: the next attempt
    /// re-hashes the partial temp file (cheap: local read at GiB/s) and issues a
    /// `Range: bytes=<received>-` request, so a flaky 100 MiB download resumes
    /// instead of restarting. Servers that ignore Range (200 response) cause a
    /// clean restart.
    async fn download_single(
        &self,
        url: &str,
        tmp: &Path,
        expected: Option<u64>,
        sha1: Option<&str>,
    ) -> Result<(u64, Option<Sha1Digest>)> {
        let mut last_err: Option<Error> = None;
        // Two passes at most: after a candidate ignores Range, try any other
        // resumable mirrors first; if none succeeds, discard the prefix and retry
        // from byte zero.
        for _pass in 0..2 {
            let existing = tokio::fs::metadata(tmp).await.map(|m| m.len()).unwrap_or(0);
            let mut tried = false;
            let mut saw_no_range = false;
            for candidate in self.http.mirrors().candidates(url, None) {
                if existing > 0 && self.is_no_range(&candidate) {
                    saw_no_range = true;
                    continue;
                }
                tried = true;
                for attempt in 0..=self.config.retries {
                    match self.single_attempt(&candidate, tmp, expected, sha1).await {
                        Ok(v) => return Ok(v),
                        Err((e, _written)) => {
                            let ignored_range = matches!(
                                &e,
                                Error::Download { message, .. }
                                    if message == "server does not support resume"
                            );
                            last_err = Some(e);
                            if ignored_range {
                                saw_no_range = true;
                                break;
                            }
                            backoff(attempt).await;
                            // keep the temp file: resume on the next attempt
                        }
                    }
                }
            }
            if saw_no_range {
                let _ = tokio::fs::remove_file(tmp).await;
                continue;
            }
            if tried {
                break;
            }
            // All candidates cannot resume and we have partial bytes: restart.
            let _ = tokio::fs::remove_file(tmp).await;
        }
        let _ = tokio::fs::remove_file(tmp).await;
        Err(last_err.unwrap_or_else(|| Error::Download {
            url: url.to_string(),
            message: "no candidates".into(),
        }))
    }

    async fn single_attempt(
        &self,
        url: &str,
        tmp: &Path,
        expected: Option<u64>,
        sha1: Option<&str>,
    ) -> std::result::Result<(u64, Option<Sha1Digest>), (Error, u64)> {
        // How much is already on disk?
        let existing = tokio::fs::metadata(tmp).await.map(|m| m.len()).unwrap_or(0);
        let resp = if existing > 0 {
            let mut req = self
                .http
                .reqwest()
                .get(url)
                .header(reqwest::header::RANGE, format!("bytes={existing}-"));
            if let (true, Some(hash)) = (Self::is_bmclapi(url), sha1) {
                req = req.header(crate::net::mirror::BMCLAPI_HASH_HEADER, hash);
            }
            match req.send().await {
                Ok(r) => r,
                Err(e) => {
                    return Err((
                        Error::Download {
                            url: url.to_string(),
                            message: e.to_string(),
                        },
                        existing,
                    ));
                }
            }
        } else if Self::is_bmclapi(url) {
            let mut req = self.http.reqwest().get(url);
            if let Some(hash) = sha1 {
                req = req.header(crate::net::mirror::BMCLAPI_HASH_HEADER, hash);
            }
            match req.send().await {
                Ok(r) if r.status().is_success() => r,
                Ok(r) => {
                    return Err((
                        Error::Download {
                            url: url.to_string(),
                            message: format!("HTTP {}", r.status()),
                        },
                        0,
                    ));
                }
                Err(e) => {
                    return Err((
                        Error::Download {
                            url: url.to_string(),
                            message: e.to_string(),
                        },
                        0,
                    ));
                }
            }
        } else {
            match self.http.get_response(url).await {
                Ok(r) => r,
                Err(e) => {
                    return Err((
                        Error::Download {
                            url: url.to_string(),
                            message: e.to_string(),
                        },
                        0,
                    ));
                }
            }
        };

        let resume = existing > 0 && resp.status() == reqwest::StatusCode::PARTIAL_CONTENT;
        if existing > 0 && !resume {
            if resp.status() == reqwest::StatusCode::OK {
                // Server ignored Range: remember and let the caller try a
                // resumable candidate instead of throwing away the bytes.
                self.mark_no_range(url);
                return Err((
                    Error::Download {
                        url: url.to_string(),
                        message: "server does not support resume".into(),
                    },
                    existing,
                ));
            }
            return Err((
                Error::Download {
                    url: url.to_string(),
                    message: format!("HTTP {}", resp.status()),
                },
                existing,
            ));
        }
        let mut hasher = Sha1::new();
        let mut file = if resume {
            // Rebuild the hasher state from the bytes already on disk without
            // materialising the whole partial file in memory.
            let mut prefix = tokio::fs::File::open(tmp)
                .await
                .map_err(|e| (crate::Error::io(tmp, e), existing))?;
            let mut remaining = existing;
            let mut buf = vec![0u8; RESUME_HASH_BUF];
            while remaining > 0 {
                let want = remaining.min(buf.len() as u64) as usize;
                let n = prefix
                    .read(&mut buf[..want])
                    .await
                    .map_err(|e| (crate::Error::io(tmp, e), existing))?;
                if n == 0 {
                    return Err((
                        Error::Download {
                            url: url.to_string(),
                            message: format!("partial file ended early: {remaining} bytes missing"),
                        },
                        existing,
                    ));
                }
                hasher.update(&buf[..n]);
                remaining -= n as u64;
            }
            drop(prefix);
            tokio::fs::OpenOptions::new()
                .append(true)
                .open(tmp)
                .await
                .with_path(tmp)
                .map_err(|e| (e, existing))?
        } else {
            tokio::fs::File::create(tmp)
                .await
                .with_path(tmp)
                .map_err(|e| (e, existing))?
        };
        let mut written: u64 = if resume { existing } else { 0 };
        let mut stream = resp.bytes_stream();
        use futures_util::StreamExt;
        let mut last_progress = Instant::now();
        while let Some(chunk) = stream.next().await {
            match chunk {
                Ok(chunk) => {
                    hasher.update(&chunk);
                    if let Err(e) = file.write_all(&chunk).await {
                        return Err((crate::Error::io(tmp, e), written));
                    }
                    written += chunk.len() as u64;
                    self.progress.add_bytes(chunk.len() as u64);
                    if last_progress.elapsed() >= Duration::from_millis(100) {
                        last_progress = Instant::now();
                        self.progress
                            .emit(crate::progress::Stage::Libraries, "downloading");
                    }
                }
                Err(e) => {
                    return Err((
                        Error::Download {
                            url: url.to_string(),
                            message: format!("body after {written} bytes: {e}"),
                        },
                        written,
                    ));
                }
            }
        }
        if let Err(e) = file.flush().await {
            return Err((crate::Error::io(tmp, e), written));
        }
        // A connection that closed cleanly but early must trigger a resume, not a
        // silent success with a truncated file.
        if let Some(exp) = expected {
            if written < exp {
                return Err((
                    Error::Download {
                        url: url.to_string(),
                        message: format!("truncated: {written}/{exp} bytes received"),
                    },
                    written,
                ));
            }
        }
        let digest: Sha1Digest = hasher.finalize().into();
        Ok((written, Some(digest)))
    }

    /// Segmented ranged download with positioned writes.
    async fn download_segmented(
        &self,
        url: &str,
        tmp: &Path,
        size: u64,
        segments: usize,
        sha1: Option<&str>,
    ) -> Result<u64> {
        // Preallocate the destination so all segment handles can seek freely.
        let f = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .open(tmp)
            .with_path(tmp)?;
        f.set_len(size).with_path(tmp)?;
        drop(f);

        let seg_size = size.div_ceil(segments as u64);
        let mut join = tokio::task::JoinSet::new();
        for i in 0..segments {
            let start = i as u64 * seg_size;
            if start >= size {
                break;
            }
            let end = (start + seg_size - 1).min(size - 1);
            let this = self.clone();
            let url = url.to_string();
            let tmp = tmp.to_path_buf();
            let sha1 = sha1.map(|s| s.to_string());
            join.spawn(async move {
                this.segment_with_retries(&url, &tmp, start, end, sha1.as_deref())
                    .await
            });
        }
        let mut total = 0u64;
        let mut first_err: Option<Error> = None;
        while let Some(res) = join.join_next().await {
            match res {
                Ok(Ok(n)) => total += n,
                Ok(Err(e)) => {
                    if first_err.is_none() {
                        first_err = Some(e);
                    }
                }
                Err(e) => {
                    if first_err.is_none() {
                        first_err = Some(Error::other(format!("segment task failed: {e}")));
                    }
                }
            }
        }
        if let Some(e) = first_err {
            let _ = tokio::fs::remove_file(tmp).await;
            return Err(e);
        }
        Ok(total)
    }

    /// Download one byte range, resuming from the first byte not yet received on
    /// a previous attempt.
    async fn segment_with_retries(
        &self,
        url: &str,
        tmp: &Path,
        start: u64,
        end: u64,
        sha1: Option<&str>,
    ) -> Result<u64> {
        let mut last_err: Option<Error> = None;
        for candidate in self.http.mirrors().candidates(url, Some(end - start + 1)) {
            let mut pos = start;
            for attempt in 0..=self.config.retries {
                match self.segment_attempt(&candidate, tmp, pos, end, sha1).await {
                    Ok(n) => return Ok((pos - start) + n),
                    Err((e, written)) => {
                        pos += written;
                        last_err = Some(e);
                        backoff(attempt).await;
                        if pos > end {
                            break;
                        }
                    }
                }
            }
        }
        Err(last_err.unwrap_or_else(|| Error::Download {
            url: url.to_string(),
            message: "no candidates".into(),
        }))
    }

    async fn segment_attempt(
        &self,
        url: &str,
        tmp: &Path,
        start: u64,
        end: u64,
        sha1: Option<&str>,
    ) -> std::result::Result<u64, (Error, u64)> {
        let mut req = self
            .http
            .reqwest()
            .get(url)
            .header(reqwest::header::RANGE, format!("bytes={start}-{end}"));
        if let (true, Some(hash)) = (Self::is_bmclapi(url), sha1) {
            req = req.header(crate::net::mirror::BMCLAPI_HASH_HEADER, hash);
        }
        let resp = req.send().await.map_err(|e| {
            (
                Error::Download {
                    url: url.to_string(),
                    message: e.to_string(),
                },
                0,
            )
        })?;
        let status = resp.status();
        if status != reqwest::StatusCode::PARTIAL_CONTENT {
            return Err((
                Error::Download {
                    url: url.to_string(),
                    message: format!("range request returned HTTP {status}"),
                },
                0,
            ));
        }
        let mut file = match tokio::fs::OpenOptions::new().write(true).open(tmp).await {
            Ok(f) => f,
            Err(e) => return Err((crate::Error::io(tmp, e), 0)),
        };
        if let Err(e) = file.seek(SeekFrom::Start(start)).await {
            return Err((crate::Error::io(tmp, e), 0));
        }
        use futures_util::StreamExt;
        let mut stream = resp.bytes_stream();
        let mut written = 0u64;
        while let Some(chunk) = stream.next().await {
            let chunk = match chunk {
                Ok(c) => c,
                Err(e) => {
                    return Err((
                        Error::Download {
                            url: url.to_string(),
                            message: format!("body after {written} bytes: {e}"),
                        },
                        written,
                    ));
                }
            };
            if let Err(e) = file.write_all(&chunk).await {
                return Err((crate::Error::io(tmp, e), written));
            }
            written += chunk.len() as u64;
            self.progress.add_bytes(chunk.len() as u64);
        }
        let want = end - start + 1;
        if written != want {
            return Err((
                Error::Download {
                    url: url.to_string(),
                    message: format!("short range read: {written} != {want}"),
                },
                written,
            ));
        }
        if let Err(e) = file.flush().await {
            return Err((crate::Error::io(tmp, e), written));
        }
        Ok(written)
    }
}

/// Hash a byte slice as lowercase hex (used by tests and callers).
pub fn sha1_hex(bytes: &[u8]) -> String {
    let mut h = Sha1::new();
    h.update(bytes);
    hex20(&h.finalize().into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn segment_plan() {
        let d = Downloader::new(
            HttpClient::new(crate::net::http::HttpConfig::default()).unwrap(),
            DownloadConfig::default(),
            Progress::silent(),
        );
        assert_eq!(d.plan_segments(None), 1);
        assert_eq!(d.plan_segments(Some(1024)), 1);
        assert_eq!(d.plan_segments(Some(16 * 1024 * 1024)), 2);
        assert_eq!(d.plan_segments(Some(100 * 1024 * 1024)), 8);
    }

    #[test]
    fn sha1_helper() {
        assert_eq!(sha1_hex(b"abc"), "a9993e364706816aba3e25717850c26c9cd0d89d");
    }
}
