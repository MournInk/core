//! The validation cache: skip files that are provably unchanged.
//!
//! Re-hashing a 600 MiB `libraries/` tree on every launch would cost seconds of
//! pure I/O. Instead we keep a persistent map
//! `path -> {size, mtime_ns, sha1}` and trust it when both stat fields match.
//! The file system updates `mtime` on any write, so this is the same heuristic the
//! vanilla launcher and every other launcher uses; `force_verify` re-hashes
//! everything for the paranoid.
//!
//! The index is stored as a versioned JSON document under
//! `<game>/mcl/validation.json` and rewritten atomically. Older bare-map files
//! are accepted and migrated on the next flush. In-memory updates and flushes
//! share one lock so a concurrent mark cannot be lost after a snapshot.

use crate::error::Result;
use crate::net::download::DownloadTask;
use crate::util::fs::FileStamp;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{RwLock, RwLockReadGuard, RwLockWriteGuard};

const CACHE_VERSION: u8 = 1;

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

#[derive(Debug, Serialize, Deserialize)]
struct CacheFile {
    version: u8,
    entries: HashMap<String, Stamp>,
}

#[derive(Debug, Deserialize)]
struct LegacyStamp {
    size: u64,
    mtime_ns: u128,
    valid: bool,
}

#[derive(Debug)]
struct CacheState {
    entries: HashMap<String, Stamp>,
    dirty: bool,
}

fn decode_cache(bytes: &[u8]) -> Option<(HashMap<String, Stamp>, bool)> {
    let value = serde_json::from_slice::<serde_json::Value>(bytes).ok()?;
    let object = value.as_object()?;

    if let Some(version) = object.get("version").and_then(serde_json::Value::as_u64) {
        if version != u64::from(CACHE_VERSION) {
            return None;
        }
        let entries = object.get("entries")?.as_object()?;
        let mut decoded = HashMap::with_capacity(entries.len());
        for (path, value) in entries {
            if let Ok(stamp) = serde_json::from_value::<Stamp>(value.clone()) {
                decoded.insert(path.clone(), stamp);
            }
        }
        return Some((decoded, false));
    }

    let mut entries = HashMap::with_capacity(object.len());
    for (path, value) in object {
        let Ok(stamp) = serde_json::from_value::<LegacyStamp>(value.clone()) else {
            continue;
        };
        entries.insert(
            path.clone(),
            Stamp {
                size: stamp.size,
                mtime_ns: stamp.mtime_ns,
                valid: stamp.valid,
            },
        );
    }
    Some((entries, true))
}

/// A persistent `(size, mtime) -> validity` cache.
pub struct ValidationCache {
    path: PathBuf,
    /// Lazy loading keeps launcher construction cheap. Hot lookups share the
    /// read lock while updates, migrations, pruning and flushes take the write lock.
    state: RwLock<Option<CacheState>>,
}

impl ValidationCache {
    /// Open or create the cache at `path`.
    ///
    /// Missing or malformed files start as an empty cache. A later update can
    /// rebuild a malformed file through the normal atomic flush.
    pub fn open(path: impl Into<PathBuf>) -> Self {
        Self {
            path: path.into(),
            state: RwLock::new(None),
        }
    }

    fn read_state(&self) -> RwLockReadGuard<'_, Option<CacheState>> {
        match self.state.read() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        }
    }

    fn write_state(&self) -> RwLockWriteGuard<'_, Option<CacheState>> {
        match self.state.write() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        }
    }

    fn ensure_loaded<'a>(&self, state: &'a mut Option<CacheState>) -> &'a mut CacheState {
        state.get_or_insert_with(|| {
            let (entries, dirty) = match std::fs::read(&self.path) {
                Ok(bytes) => decode_cache(&bytes).unwrap_or_default(),
                Err(_) => (HashMap::new(), false),
            };
            CacheState { entries, dirty }
        })
    }

    fn get(&self, path: &str) -> Option<Stamp> {
        {
            let state = self.read_state();
            if let Some(state) = state.as_ref() {
                return state.entries.get(path).copied();
            }
        }

        let mut state = self.write_state();
        self.ensure_loaded(&mut state).entries.get(path).copied()
    }

    fn insert(&self, path: String, stamp: Stamp) {
        let mut state = self.write_state();
        let state = self.ensure_loaded(&mut state);
        state.entries.insert(path, stamp);
        state.dirty = true;
    }

    fn mark_stamp(&self, path: &Path, stamp: FileStamp, valid: bool) {
        self.insert(
            path.to_string_lossy().into_owned(),
            Stamp {
                size: stamp.size,
                mtime_ns: stamp.mtime_ns,
                valid,
            },
        );
    }

    /// Number of cached entries.
    pub fn len(&self) -> usize {
        {
            let state = self.read_state();
            if let Some(state) = state.as_ref() {
                return state.entries.len();
            }
        }

        let mut state = self.write_state();
        self.ensure_loaded(&mut state).entries.len()
    }

    /// True when the cache is empty.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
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
        if let Ok(Some(stamp)) = FileStamp::read(path) {
            self.mark_stamp(path, stamp, true);
        }
    }

    /// Record a file as verified with an explicit validation flag.
    pub fn mark(&self, path: &Path, valid: bool) {
        if let Ok(Some(stamp)) = FileStamp::read(path) {
            self.mark_stamp(path, stamp, valid);
        }
    }

    /// Remove stale entries (files that no longer exist). Returns removed count.
    pub fn prune(&self) -> usize {
        let mut state = self.write_state();
        let state = self.ensure_loaded(&mut state);
        let before = state.entries.len();
        state.entries.retain(|path, _| Path::new(path).exists());
        let removed = before - state.entries.len();
        state.dirty |= removed > 0;
        removed
    }

    /// Persist if anything changed. Atomic (temp + rename).
    pub fn persist(&self) -> Result<()> {
        let mut guard = self.write_state();
        let state = self.ensure_loaded(&mut guard);
        if !state.dirty {
            return Ok(());
        }

        let file = CacheFile {
            version: CACHE_VERSION,
            entries: state.entries.clone(),
        };
        let bytes = serde_json::to_vec(&file)?;
        crate::util::fs::atomic_write(&self.path, &bytes)?;
        state.dirty = false;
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
                self.cache.mark_stamp(&task.dest, stamp, ok);
                Ok(ok)
            }
            None => {
                // No checksum available: size match is the best we can do.
                self.cache.mark_stamp(&task.dest, stamp, true);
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
    use std::sync::Arc;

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
        crate::util::fs::reset_file_stamp_read_count();
        assert!(validator.force_check(&task).unwrap());
        assert_eq!(crate::util::fs::file_stamp_read_count(), 1);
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
    fn cold_and_hot_cache_checks_read_one_file_stamp_each() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("artifact.bin");
        std::fs::write(&path, b"known bytes").unwrap();
        let cache = ValidationCache::open(directory.path().join("validation.json"));
        let validator = Validator::new(cache);
        let task = DownloadTask {
            url: "unused".into(),
            dest: path.clone(),
            size: Some(b"known bytes".len() as u64),
            sha1: Some(crate::integrity::sha1_hex(b"known bytes")),
            executable: false,
        };

        crate::util::fs::reset_file_stamp_read_count();
        assert!(!validator.check(&task).unwrap());
        assert_eq!(crate::util::fs::file_stamp_read_count(), 1);

        assert!(validator.force_check(&task).unwrap());

        let size_only = DownloadTask {
            sha1: None,
            ..task.clone()
        };
        assert!(validator.force_check(&size_only).unwrap());

        for _ in 0..3 {
            crate::util::fs::reset_file_stamp_read_count();
            assert!(validator.check(&task).unwrap());
            assert_eq!(crate::util::fs::file_stamp_read_count(), 1);
        }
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

    #[test]
    fn reads_legacy_stamps_and_migrates_them_on_flush() {
        let directory = tempfile::tempdir().unwrap();
        let valid_path = directory.path().join("legacy-valid.bin");
        let invalid_path = directory.path().join("legacy-invalid.bin");
        let incomplete_path = directory.path().join("legacy-incomplete.bin");
        std::fs::write(&valid_path, b"abc").unwrap();
        std::fs::write(&invalid_path, b"abc").unwrap();
        std::fs::write(&incomplete_path, b"abc").unwrap();
        let valid_stamp = FileStamp::read(&valid_path).unwrap().unwrap();
        let invalid_stamp = FileStamp::read(&invalid_path).unwrap().unwrap();
        let valid_key = valid_path.to_string_lossy();
        let invalid_key = invalid_path.to_string_lossy();
        let incomplete_key = incomplete_path.to_string_lossy();
        let legacy = serde_json::json!({
            valid_key.as_ref(): {
                "size": valid_stamp.size,
                "mtime_ns": valid_stamp.mtime_ns,
                "valid": true
            },
            invalid_key.as_ref(): {
                "size": invalid_stamp.size,
                "mtime_ns": invalid_stamp.mtime_ns,
                "valid": false
            },
            incomplete_key.as_ref(): {
                "size": 3,
                "valid": true
            }
        });
        let cache_path = directory.path().join("validation.json");
        std::fs::write(&cache_path, serde_json::to_vec(&legacy).unwrap()).unwrap();

        let cache = ValidationCache::open(&cache_path);
        assert_eq!(cache.len(), 2, "incomplete entries are skipped");
        assert!(cache.is_fresh_with_stamp(&valid_path, valid_stamp));
        assert!(!cache.is_fresh_with_stamp(&invalid_path, invalid_stamp));
        cache.persist().unwrap();

        let migrated: CacheFile =
            serde_json::from_slice(&std::fs::read(&cache_path).unwrap()).unwrap();
        assert_eq!(migrated.version, CACHE_VERSION);
        assert_eq!(migrated.entries.len(), 2);
        assert_eq!(ValidationCache::open(cache_path).len(), 2);
    }

    #[test]
    fn corrupt_cache_is_preserved_until_an_update_can_replace_it() {
        let directory = tempfile::tempdir().unwrap();
        let cache_path = directory.path().join("validation.json");
        let original = b"{ malformed cache";
        std::fs::write(&cache_path, original).unwrap();

        let cache = ValidationCache::open(&cache_path);
        assert!(cache.is_empty());
        cache.persist().unwrap();
        assert_eq!(std::fs::read(&cache_path).unwrap(), original);

        let artifact = directory.path().join("artifact.bin");
        std::fs::write(&artifact, b"replacement").unwrap();
        cache.mark_valid(&artifact);
        cache.persist().unwrap();
        let rebuilt: CacheFile =
            serde_json::from_slice(&std::fs::read(cache_path).unwrap()).unwrap();
        assert_eq!(rebuilt.version, CACHE_VERSION);
        assert_eq!(rebuilt.entries.len(), 1);
    }

    #[test]
    fn concurrent_marks_and_flushes_retain_every_successful_entry() {
        let directory = tempfile::tempdir().unwrap();
        let cache_path = directory.path().join("validation.json");
        let cache = Arc::new(ValidationCache::open(&cache_path));
        let paths: Vec<_> = (0..24)
            .map(|index| {
                let path = directory.path().join(format!("file-{index}.bin"));
                std::fs::write(&path, format!("content-{index}")).unwrap();
                path
            })
            .collect();

        std::thread::scope(|scope| {
            for path in &paths {
                let cache = Arc::clone(&cache);
                scope.spawn(move || {
                    cache.mark_valid(path);
                    cache.persist().unwrap();
                });
            }
        });
        cache.persist().unwrap();

        let reopened = ValidationCache::open(cache_path);
        assert_eq!(reopened.len(), paths.len());
        for path in &paths {
            assert!(reopened.is_fresh(path), "lost cache entry for {path:?}");
        }
    }

    #[test]
    fn prune_removes_missing_files_and_persists_remaining_entries() {
        let directory = tempfile::tempdir().unwrap();
        let cache_path = directory.path().join("validation.json");
        let retained = directory.path().join("retained.bin");
        let removed = directory.path().join("removed.bin");
        std::fs::write(&retained, b"keep").unwrap();
        std::fs::write(&removed, b"drop").unwrap();
        let cache = ValidationCache::open(&cache_path);
        cache.mark_valid(&retained);
        cache.mark_valid(&removed);
        cache.persist().unwrap();

        std::fs::remove_file(&removed).unwrap();
        assert_eq!(cache.prune(), 1);
        assert_eq!(cache.prune(), 0);
        cache.persist().unwrap();

        let reopened = ValidationCache::open(cache_path);
        assert_eq!(reopened.len(), 1);
        assert!(reopened.is_fresh(&retained));
    }
}
