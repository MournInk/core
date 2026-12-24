//! Conditional-GET metadata cache (ETag / Last-Modified / TTL).
//!
//! Version manifests and asset indexes change rarely but are re-read on every
//! launch. Re-downloading a 280 KiB manifest over a slow link costs more than the
//! entire command-line construction. This cache stores the body plus ETag /
//! Last-Modified and revalidates with `If-None-Match` / `If-Modified-Since`;
//! a `304 Not Modified` costs one round trip and zero body bytes.

use crate::error::{Error, IoContext, Result};
use crate::net::http::HttpClient;
use crate::util::fs::{atomic_write, ensure_parent};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Index entry describing one cached document.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct MetaEntry {
    /// ETag from the server, when provided.
    #[serde(default)]
    etag: Option<String>,
    /// Last-Modified header, when provided.
    #[serde(default)]
    last_modified: Option<String>,
    /// Unix time when the cached body was stored.
    #[serde(default)]
    saved_at: u64,
    /// Size of the cached body.
    #[serde(default)]
    size: u64,
}

/// A persistent conditional-GET cache rooted at a directory.
pub struct MetaCache {
    dir: PathBuf,
    index_path: PathBuf,
    /// URL -> entry, loaded lazily.
    entries: Mutex<Option<HashMap<String, MetaEntry>>>,
    /// Skip revalidation when the cached body is younger than this.
    min_revalidate_age: Duration,
}

impl MetaCache {
    /// Create a cache rooted at `dir`.
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        let dir = dir.into();
        Self {
            index_path: dir.join("index.json"),
            dir,
            entries: Mutex::new(None),
            min_revalidate_age: Duration::from_secs(60),
        }
    }

    /// Set the minimum age before a cached document is revalidated.
    pub fn with_min_revalidate_age(mut self, age: Duration) -> Self {
        self.min_revalidate_age = age;
        self
    }

    fn load(&self) -> HashMap<String, MetaEntry> {
        let mut guard = match self.entries.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        if guard.is_none() {
            let map = match std::fs::read(&self.index_path) {
                Ok(data) => serde_json::from_slice(&data).unwrap_or_default(),
                Err(_) => HashMap::new(),
            };
            *guard = Some(map);
        }
        guard.clone().unwrap_or_default()
    }

    fn store_entry(&self, url: &str, entry: MetaEntry) {
        let mut guard = match self.entries.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        if guard.is_none() {
            *guard = Some(HashMap::new());
        }
        if let Some(map) = guard.as_mut() {
            map.insert(url.to_string(), entry);
            // Persist best-effort; a lost index just means one extra download.
            if let Ok(json) = serde_json::to_vec(map) {
                let _ = atomic_write(&self.index_path, &json);
            }
        }
    }

    fn body_path(&self, url: &str) -> PathBuf {
        // FNV-1a hash keeps the filename short; collisions are practically
        // impossible for the handful of documents cached here.
        let mut h: u64 = 0xcbf2_9ce4_8422_2325;
        for b in url.as_bytes() {
            h ^= *b as u64;
            h = h.wrapping_mul(0x0000_0100_0000_01b3);
        }
        self.dir.join(format!("{h:016x}.bin"))
    }

    /// Get a document (cached if possible), writing the body to `body_path` and
    /// returning the bytes.
    pub async fn get(&self, http: &HttpClient, url: &str) -> Result<Vec<u8>> {
        ensure_parent(&self.index_path)?;
        crate::util::fs::ensure_dir(&self.dir)?;
        let path = self.body_path(url);
        let entries = self.load();
        let cached = entries.get(url).cloned();
        if let (Some(entry), Ok(meta)) = (&cached, std::fs::metadata(&path)) {
            let age = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs()
                .saturating_sub(entry.saved_at);
            if age < self.min_revalidate_age.as_secs() && meta.len() == entry.size {
                let data = std::fs::read(&path).with_path(&path)?;
                return Ok(data);
            }
        }

        // Same mirror failover as the rest of the HTTP layer: metadata must be
        // reachable through BMCLAPI/custom reverse proxies too, not only file
        // downloads.
        let mut last_err: Option<Error> = None;
        for candidate in http.mirrors().candidates(url, None) {
            let mut req = http.request(reqwest::Method::GET, &candidate);
            if let Some(entry) = &cached {
                if let Some(etag) = &entry.etag {
                    req = req.header(reqwest::header::IF_NONE_MATCH, etag);
                }
                if let Some(lm) = &entry.last_modified {
                    req = req.header(reqwest::header::IF_MODIFIED_SINCE, lm);
                }
            }
            match req.send().await {
                Ok(resp) if resp.status() == reqwest::StatusCode::NOT_MODIFIED => {
                    let data = std::fs::read(&path).with_path(&path)?;
                    return Ok(data);
                }
                Ok(resp) if resp.status().is_success() => {
                    let etag = resp
                        .headers()
                        .get(reqwest::header::ETAG)
                        .and_then(|v| v.to_str().ok())
                        .map(|s| s.to_string());
                    let last_modified = resp
                        .headers()
                        .get(reqwest::header::LAST_MODIFIED)
                        .and_then(|v| v.to_str().ok())
                        .map(|s| s.to_string());
                    let bytes = resp
                        .bytes()
                        .await
                        .map_err(|e| Error::other(format!("body read failed: {e}")))?;
                    atomic_write(&path, &bytes)?;
                    let entry = MetaEntry {
                        etag,
                        last_modified,
                        saved_at: SystemTime::now()
                            .duration_since(UNIX_EPOCH)
                            .unwrap_or_default()
                            .as_secs(),
                        size: bytes.len() as u64,
                    };
                    self.store_entry(url, entry);
                    return Ok(bytes.to_vec());
                }
                Ok(resp) => {
                    last_err = Some(Error::Download {
                        url: candidate.clone(),
                        message: format!("HTTP {}", resp.status()),
                    });
                }
                Err(e) => last_err = Some(Error::Http(e)),
            }
        }

        // Offline: fall back to a stale cache rather than failing.
        if path.exists() {
            return std::fs::read(&path).with_path(&path);
        }
        Err(last_err.unwrap_or_else(|| Error::Download {
            url: url.to_string(),
            message: "no candidates".into(),
        }))
    }
}

/// Convenience: cache a document under an explicit filename inside `dir`.
pub fn cache_file(dir: &Path, name: &str) -> PathBuf {
    dir.join(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn body_path_is_stable() {
        let c = MetaCache::new("/tmp/x");
        assert_eq!(c.body_path("https://a/b"), c.body_path("https://a/b"));
        assert_ne!(c.body_path("https://a/b"), c.body_path("https://a/c"));
    }
}
