//! The validation cache: skip files that are provably unchanged.
//!
//! Re-hashing a 600 MiB `libraries/` tree on every launch would cost seconds of
//! pure I/O. Instead we keep a persistent map
//! `path -> {size, mtime_ns, sha1}` and trust it when both stat fields match.
//! The file system updates `mtime` on any write, so this is the same heuristic the
//! vanilla launcher and every other launcher uses; `force_verify` re-hashes
//! everything for the paranoid.
//!
//! The index is stored as a compact JSON document under `<game>/mcl/validation.json`
//! and rewritten atomically (temp + rename) — an interrupted write can never
//! corrupt it. In-memory it is a `HashMap` behind a `RwLock`, so concurrent
//! installer tasks can validate in parallel without contention on the hot path.

use crate::error::Result;
use crate::net::download::DownloadTask;
use crate::util::fs::FileStamp;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::RwLock;

/// One cached validation record.
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
struct Stamp {
    /// Size in bytes.
    size: u64,
    /// Modification time in nanoseconds.
    mtime_ns: u128,
    /// Whether the file passed verification when recorded.
    valid: bool,
}

/// A persistent `(size, mtime) -> validity` cache.
pub struct ValidationCache {
    path: PathBuf,
    /// `None` until the on-disk index is first needed. Lazy loading keeps
    /// `Launcher::new` cheap for commands that never validate a file.
    entries: RwLock<Option<HashMap<String, Stamp>>>,
    dirty: RwLock<bool>,
}

impl ValidationCache {
    /// Open or create the cache at `path`.
    ///
    /// The JSON index is loaded lazily on first access.
    pub fn open(path: impl Into<PathBuf>) -> Self {
        Self {
            path: path.into(),
            entries: RwLock::new(None),
            dirty: RwLock::new(false),
        }
    }

    /// Load the on-disk map once, if it has not been loaded yet.
    fn ensure_loaded(&self) {
        if self.entries.read().map(|m| m.is_some()).unwrap_or(false) {
            return;
        }
        let mut guard = match self.entries.write() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        if guard.is_none() {
            let map = match std::fs::read(&self.path) {
                Ok(bytes) => {
                    serde_json::from_slice::<HashMap<String, Stamp>>(&bytes).unwrap_or_default()
                }
                Err(_) => HashMap::new(),
            };
            *guard = Some(map);
        }
    }

    /// Number of cached entries.
    pub fn len(&self) -> usize {
        self.ensure_loaded();
        self.entries
            .read()
            .ok()
            .and_then(|m| m.as_ref().map(HashMap::len))
            .unwrap_or(0)
    }

    /// True when the cache is empty.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Look up a stamp.
    fn get(&self, path: &str) -> Option<Stamp> {
        self.ensure_loaded();
        self.entries.read().ok()?.as_ref()?.get(path).copied()
    }

    fn insert(&self, path: String, stamp: Stamp) {
        self.ensure_loaded();
        if let Ok(mut map) = self.entries.write() {
            if let Some(map) = map.as_mut() {
                map.insert(path, stamp);
            }
        }
        if let Ok(mut d) = self.dirty.write() {
            *d = true;
        }
    }

    /// Return `true` when the cached record matches `actual` and the file was
    /// previously verified.
    ///
    /// This variant lets a caller that has already stat'ed the file reuse that
    /// stamp instead of paying for a second filesystem metadata lookup.
    pub fn is_fresh_with_stamp(&self, path: &Path, actual: FileStamp) -> bool {
        let key = path.to_string_lossy();
        let Some(stamp) = self.get(&key) else {
            return false;
        };
        stamp.valid && actual.size == stamp.size && actual.mtime_ns == stamp.mtime_ns
    }

    /// Return `true` when the cached record matches the current stat and the file
    /// was previously verified.
    pub fn is_fresh(&self, path: &Path) -> bool {
        match FileStamp::read(path) {
            Ok(Some(actual)) => self.is_fresh_with_stamp(path, actual),
            _ => false,
        }
    }

    /// Record a file as verified.
    pub fn mark_valid(&self, path: &Path) {
        if let Ok(Some(st)) = FileStamp::read(path) {
            self.insert(
                path.to_string_lossy().into_owned(),
                Stamp {
                    size: st.size,
                    mtime_ns: st.mtime_ns,
                    valid: true,
                },
            );
        }
    }

    /// Record a file as verified with an explicit validation flag.
    pub fn mark(&self, path: &Path, valid: bool) {
        if let Ok(Some(st)) = FileStamp::read(path) {
            self.insert(
                path.to_string_lossy().into_owned(),
                Stamp {
                    size: st.size,
                    mtime_ns: st.mtime_ns,
                    valid,
                },
            );
        }
    }

    /// Remove stale entries (files that no longer exist). Returns removed count.
    pub fn prune(&self) -> usize {
        self.ensure_loaded();
        let Ok(mut map) = self.entries.write() else {
            return 0;
        };
        let Some(map) = map.as_mut() else {
            return 0;
        };
        let before = map.len();
        map.retain(|k, _| Path::new(k).exists());
        let removed = before - map.len();
        if removed > 0 {
            if let Ok(mut d) = self.dirty.write() {
                *d = true;
            }
        }
        removed
    }

    /// Persist if anything changed. Atomic (temp + rename).
    pub fn persist(&self) -> Result<()> {
        let dirty = self.dirty.read().map(|d| *d).unwrap_or(false);
        if !dirty {
            return Ok(());
        }
        self.ensure_loaded();
        let guard = self
            .entries
            .read()
            .map_err(|_| crate::Error::other("validation cache lock poisoned"))?;
        let map = guard
            .as_ref()
            .ok_or_else(|| crate::Error::other("validation cache was not loaded"))?;
        let bytes = serde_json::to_vec(map)?;
        drop(guard);
        crate::util::fs::atomic_write(&self.path, &bytes)?;
        if let Ok(mut d) = self.dirty.write() {
            *d = false;
        }
        Ok(())
    }
}

/// Decides whether a task's destination file is already usable.
pub struct Validator {
    cache: std::sync::Arc<ValidationCache>,
}

impl Validator {
    /// Create a validator backed by `cache`.
    pub fn new(cache: ValidationCache) -> Self {
        Self::new_shared(std::sync::Arc::new(cache))
    }

    /// Create a validator sharing an existing cache with other owners.
    pub fn new_shared(cache: std::sync::Arc<ValidationCache>) -> Self {
        Self { cache }
    }

    /// The underlying cache.
    pub fn cache(&self) -> &ValidationCache {
        &self.cache
    }

    /// Fast path: accept a file when the validation cache says it is unchanged
    /// **and** its size matches what the task expects.
    ///
    /// A size mismatch always forces a re-check, so an externally truncated file
    /// is never trusted.
    pub fn check(&self, task: &DownloadTask) -> Result<bool> {
        let Ok(Some(stamp)) = FileStamp::read(&task.dest) else {
            return Ok(false);
        };
        if let Some(expected) = task.size {
            if stamp.size != expected {
                return Ok(false);
            }
        }
        Ok(self.cache.is_fresh_with_stamp(&task.dest, stamp))
    }

    /// Slow path: hash the file and compare to the expected SHA-1.
    pub fn force_check(&self, task: &DownloadTask) -> Result<bool> {
        let Ok(Some(stamp)) = FileStamp::read(&task.dest) else {
            return Ok(false);
        };
        if let Some(expected) = task.size {
            if stamp.size != expected {
                return Ok(false);
            }
        }
        match &task.sha1 {
            Some(expected) => {
                let actual = crate::util::hash::sha1_file(&task.dest)
                    .map_err(|e| crate::Error::io(&task.dest, e))?;
                let ok = actual.eq_ignore_ascii_case(expected);
                self.cache.mark(&task.dest, ok);
                Ok(ok)
            }
            None => {
                // No checksum available: size match is the best we can do.
                self.cache.mark_valid(&task.dest);
                Ok(true)
            }
        }
    }

    /// Mark a downloaded file as valid.
    pub fn mark_downloaded(&self, path: &Path) {
        self.cache.mark_valid(path);
    }

    /// Persist the cache.
    pub fn persist(&self) -> Result<()> {
        self.cache.persist()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn freshness_tracks_mtime() {
        use std::io::Write;
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("f.bin");
        let mut f = std::fs::File::create(&p).unwrap();
        f.write_all(b"12345").unwrap();
        drop(f);
        let cache = ValidationCache::open(dir.path().join("v.json"));
        let validator = Validator::new(cache);
        let task = DownloadTask {
            url: "u".into(),
            dest: p.clone(),
            size: Some(5),
            sha1: Some(crate::util::hash::sha1_hex(b"12345")),
            executable: false,
        };
        assert!(!validator.check(&task).unwrap());
        assert!(validator.force_check(&task).unwrap());
        assert!(validator.check(&task).unwrap());
        // Size mismatch invalidates.
        let bad = DownloadTask {
            size: Some(6),
            ..task.clone()
        };
        assert!(!validator.check(&bad).unwrap());
        // Persist + reopen keeps the entry.
        validator.persist().unwrap();
        let reopened = ValidationCache::open(dir.path().join("v.json"));
        assert_eq!(reopened.len(), 1);
    }

    #[test]
    fn check_reuses_supplied_stamp_and_preserves_freshness_semantics() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("f.bin");
        std::fs::write(&p, b"12345").unwrap();
        let cache = ValidationCache::open(dir.path().join("v.json"));
        let validator = Validator::new(cache);
        let task = DownloadTask {
            url: "u".into(),
            dest: p.clone(),
            size: Some(5),
            sha1: Some(crate::util::hash::sha1_hex(b"12345")),
            executable: false,
        };

        assert!(!validator.check(&task).unwrap());
        assert!(validator.force_check(&task).unwrap());
        let actual = FileStamp::read(&p).unwrap().unwrap();
        assert!(validator.cache().is_fresh(&p));
        assert!(validator.cache().is_fresh_with_stamp(&p, actual));

        let mut changed_size = actual;
        changed_size.size += 1;
        assert!(!validator.cache().is_fresh_with_stamp(&p, changed_size));

        let mut changed_mtime = actual;
        changed_mtime.mtime_ns = changed_mtime.mtime_ns.wrapping_add(1);
        assert!(!validator.cache().is_fresh_with_stamp(&p, changed_mtime));

        validator.cache().mark(&p, false);
        assert!(!validator.check(&task).unwrap());

        let missing = DownloadTask {
            dest: dir.path().join("missing.bin"),
            ..task
        };
        assert!(!validator.check(&missing).unwrap());
    }

    #[test]
    fn checksum_mismatch_marks_invalid() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("f.bin");
        std::fs::write(&p, b"abc").unwrap();
        let cache = ValidationCache::open(dir.path().join("v.json"));
        let validator = Validator::new(cache);
        let task = DownloadTask {
            url: "u".into(),
            dest: p.clone(),
            size: Some(3),
            sha1: Some(crate::util::hash::sha1_hex(b"different")),
            executable: false,
        };
        assert!(!validator.force_check(&task).unwrap());
        assert!(!validator.check(&task).unwrap());
    }
}
