//! Same-directory staging and atomic file publication.

use crate::error::{Error, IoContext, Result};
use crate::util::fs::ensure_parent;
use std::io::Write;
use std::path::Path;
use tempfile::{Builder, NamedTempFile, TempPath};

/// Exclusive creation prevents old files and concurrent writers from supplying
/// a prefix. Dropping the file or its TempPath cleans up an unfinished write.
fn stage_with_mode(destination: &Path, mode: u32) -> Result<NamedTempFile> {
    ensure_parent(destination)?;
    let parent = destination
        .parent()
        .filter(|dir| !dir.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let file = Builder::new()
        .prefix(".mcl-stage-")
        .suffix(".tmp")
        .rand_bytes(16)
        .tempfile_in(parent)
        .with_path(destination)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        file.as_file()
            .set_permissions(std::fs::Permissions::from_mode(mode))
            .with_path(destination)?;
    }
    #[cfg(not(unix))]
    let _ = mode;
    Ok(file)
}

/// Create a unique owner-only staging file for launcher payloads.
pub(crate) fn stage(destination: &Path) -> Result<NamedTempFile> {
    stage_with_mode(destination, 0o600)
}

/// Create a unique owner-only staging file for credentials.
#[cfg(feature = "auth")]
pub(crate) fn stage_private(destination: &Path) -> Result<NamedTempFile> {
    stage_with_mode(destination, 0o600)
}

pub(crate) fn publish(staged: TempPath, destination: &Path) -> Result<()> {
    persist(staged, destination).map_err(|error| Error::io(destination, error))
}

fn persist(staged: TempPath, destination: &Path) -> std::io::Result<()> {
    #[cfg(windows)]
    {
        // MoveFileEx can reject replacement while a reader holds the target open.
        const REPLACE_ATTEMPTS: usize = 20;
        const RETRY_DELAY: std::time::Duration = std::time::Duration::from_millis(5);
        const ERROR_ACCESS_DENIED: i32 = 5;
        const ERROR_SHARING_VIOLATION: i32 = 32;
        const ERROR_LOCK_VIOLATION: i32 = 33;
        const TRANSIENT_REPLACE_ERRORS: [i32; 3] = [
            ERROR_ACCESS_DENIED,
            ERROR_SHARING_VIOLATION,
            ERROR_LOCK_VIOLATION,
        ];

        let mut staged = staged;
        for attempt in 0..REPLACE_ATTEMPTS {
            match staged.persist(destination) {
                Ok(()) => return Ok(()),
                Err(failure) => {
                    let retry = failure
                        .error
                        .raw_os_error()
                        .is_some_and(|code| TRANSIENT_REPLACE_ERRORS.contains(&code))
                        && attempt + 1 < REPLACE_ATTEMPTS;
                    let error = failure.error;
                    staged = failure.path;
                    if !retry {
                        return Err(error);
                    }
                    std::thread::sleep(RETRY_DELAY);
                }
            }
        }
        unreachable!("the final persist attempt returns before the loop ends");
    }
    #[cfg(not(windows))]
    {
        staged.persist(destination).map_err(|failure| failure.error)
    }
}

fn set_published_mode(path: &Path, executable: bool) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = if executable { 0o755 } else { 0o644 };
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).with_path(path)?;
    }
    #[cfg(not(unix))]
    let _ = (path, executable);
    Ok(())
}

/// Set a completed download's permissions before it becomes visible at its destination.
#[cfg(feature = "download")]
pub(crate) fn prepare_download(path: &Path, executable: bool) -> Result<()> {
    set_published_mode(path, executable)
}

fn write_file(path: &Path, data: &[u8], executable: bool) -> Result<()> {
    let mut file = stage(path)?;
    file.write_all(data).with_path(path)?;
    file.flush().with_path(path)?;
    set_published_mode(file.path(), executable)?;
    publish(file.into_temp_path(), path)
}

/// Replace a file atomically after a complete write. Publication is atomic
/// for concurrent readers. This operation does not request a disk sync.
pub fn atomic_write(path: impl AsRef<Path>, data: &[u8]) -> Result<()> {
    write_file(path.as_ref(), data, false)
}

/// Replace a private file atomically while preserving its owner-only mode.
#[cfg(feature = "auth")]
pub(crate) fn atomic_write_private(path: impl AsRef<Path>, data: &[u8]) -> Result<()> {
    let path = path.as_ref();
    let mut file = stage_private(path)?;
    file.write_all(data).with_path(path)?;
    file.flush().with_path(path)?;
    publish(file.into_temp_path(), path)
}

/// Publish executable bytes with their Unix mode set before replacement.
pub fn atomic_write_exec(path: impl AsRef<Path>, data: &[u8]) -> Result<()> {
    write_file(path.as_ref(), data, true)
}

/// Write UTF-8 text with the same publication guarantees as atomic_write.
pub fn atomic_write_str(path: impl AsRef<Path>, data: &str) -> Result<()> {
    atomic_write(path, data.as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn interruption_and_failed_commit_clean_only_the_owned_file() {
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("target");
        fs::write(&dest, b"good").unwrap();
        let abandoned = crate::util::fs::temp_path_for(&dest);
        fs::write(&abandoned, b"unrelated").unwrap();
        let mut pending = stage(&dest).unwrap();
        let other = stage(&dest).unwrap();
        assert_ne!(pending.path(), other.path());
        assert_eq!(pending.as_file().metadata().unwrap().len(), 0);
        pending.write_all(b"partial").unwrap();
        let staged = pending.path().to_owned();
        drop(pending);
        assert!(!staged.exists());
        assert!(other.path().exists());
        let other = other.into_temp_path();
        let second = other.to_path_buf();
        assert!(publish(other, dir.path()).is_err());
        assert!(!second.exists());
        assert_eq!(fs::read(&dest).unwrap(), b"good");
        assert_eq!(fs::read(&abandoned).unwrap(), b"unrelated");
        assert!(stage(&dest.join("child")).is_err());
    }

    #[test]
    fn concurrent_replacements_publish_whole_files() {
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("file");
        let barrier = std::sync::Barrier::new(8);
        std::thread::scope(|scope| {
            for byte in 1..=8 {
                let dest = &dest;
                let barrier = &barrier;
                scope.spawn(move || {
                    barrier.wait();
                    atomic_write(dest, &[byte; 8192]).unwrap();
                    let data = fs::read(dest).unwrap();
                    assert_eq!(data.len(), 8192);
                    assert!(data.iter().all(|value| *value == data[0]));
                });
            }
        });
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[cfg(windows)]
    #[test]
    fn replacement_retries_while_a_reader_holds_the_destination() {
        use std::os::windows::fs::OpenOptionsExt;
        use std::time::Duration;
        const FILE_SHARE_READ: u32 = 0x0000_0001;

        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("file");
        fs::write(&dest, b"before").unwrap();
        let held_reader = fs::OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ)
            .open(&dest)
            .unwrap();
        let release = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(30));
            drop(held_reader);
        });

        atomic_write(&dest, b"after").unwrap();
        release.join().unwrap();
        assert_eq!(fs::read(dest).unwrap(), b"after");
    }

    #[cfg(unix)]
    #[test]
    fn staged_payloads_stay_private_until_publish_mode_is_set() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("runtime");
        let mut payload = stage(&dest).unwrap();
        assert_eq!(
            payload.as_file().metadata().unwrap().permissions().mode() & 0o777,
            0o600
        );
        payload.write_all(b"payload").unwrap();
        payload.flush().unwrap();
        set_published_mode(payload.path(), false).unwrap();
        publish(payload.into_temp_path(), &dest).unwrap();
        assert_eq!(
            fs::metadata(&dest).unwrap().permissions().mode() & 0o777,
            0o644
        );

        let mut private = stage_with_mode(&dest, 0o600).unwrap();
        private.write_all(b"private").unwrap();
        private.flush().unwrap();
        publish(private.into_temp_path(), &dest).unwrap();
        assert_eq!(
            fs::metadata(&dest).unwrap().permissions().mode() & 0o777,
            0o600
        );
        let mut executable = stage(&dest).unwrap();
        executable.write_all(b"binary").unwrap();
        executable.flush().unwrap();
        set_published_mode(executable.path(), true).unwrap();
        publish(executable.into_temp_path(), &dest).unwrap();
        assert_eq!(
            fs::metadata(&dest).unwrap().permissions().mode() & 0o777,
            0o755
        );
    }
}
