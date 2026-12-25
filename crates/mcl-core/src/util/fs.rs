//! Filesystem helpers: atomic writes, safe joins, cheap validation.

use crate::error::{Error, IoContext, Result};
#[cfg(all(test, feature = "install"))]
use std::cell::Cell;
use std::fs::{self, File, OpenOptions};
use std::io;
#[cfg(not(feature = "storage"))]
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

#[cfg(all(test, feature = "install"))]
std::thread_local! {
    static FILE_STAMP_READS: Cell<u64> = const { Cell::new(0) };
}

#[cfg(all(test, feature = "install"))]
pub(crate) fn reset_file_stamp_read_count() {
    FILE_STAMP_READS.with(|reads| reads.set(0));
}

#[cfg(all(test, feature = "install"))]
pub(crate) fn file_stamp_read_count() -> u64 {
    FILE_STAMP_READS.with(Cell::get)
}

/// Create a directory and all parents, tolerating concurrent creation.
///
/// Uses `create_dir_all` which already ignores `AlreadyExists`, but we also
/// tolerate the (rare) race where a parent is created between the check and the
/// syscall on some platforms.
#[inline]
pub fn ensure_dir(path: impl AsRef<Path>) -> Result<()> {
    let path = path.as_ref();
    match fs::create_dir_all(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Ok(()),
        Err(e) => Err(Error::io(path, e)),
    }
}

/// Ensure the parent directory of `path` exists.
#[inline]
pub fn ensure_parent(path: impl AsRef<Path>) -> Result<()> {
    let path = path.as_ref();
    match path.parent() {
        Some(p) if !p.as_os_str().is_empty() => ensure_dir(p),
        _ => Ok(()),
    }
}

/// Unreserved candidate name next to `dest`, e.g. `foo.jar.mcl-1234-7.tmp`.
pub fn temp_path_for(dest: &Path) -> PathBuf {
    let n = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let mut name = dest
        .file_name()
        .map(|s| s.to_os_string())
        .unwrap_or_default();
    name.push(format!(".mcl-{pid}-{n}.tmp"));
    dest.with_file_name(name)
}

#[cfg(feature = "storage")]
pub use crate::storage::{atomic_write, atomic_write_exec, atomic_write_str};

#[cfg(not(feature = "storage"))]
/// Atomically write bytes for the minimal build, which excludes the optional
/// storage dependency.
pub fn atomic_write(path: impl AsRef<Path>, data: &[u8]) -> Result<()> {
    let path = path.as_ref();
    ensure_parent(path)?;
    let tmp = temp_path_for(path);
    {
        let mut file = File::create(&tmp).with_path(&tmp)?;
        file.write_all(data).with_path(&tmp)?;
        file.flush().with_path(&tmp)?;
    }
    fs::rename(&tmp, path).with_path(path)?;
    Ok(())
}

#[cfg(not(feature = "storage"))]
/// Atomically write executable bytes for the minimal build.
pub fn atomic_write_exec(path: impl AsRef<Path>, data: &[u8]) -> Result<()> {
    let path = path.as_ref();
    atomic_write(path, data)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut permissions = fs::metadata(path).with_path(path)?.permissions();
        permissions.set_mode(0o755);
        fs::set_permissions(path, permissions).with_path(path)?;
    }
    Ok(())
}

#[cfg(not(feature = "storage"))]
/// Atomically write UTF-8 text for the minimal build.
pub fn atomic_write_str(path: impl AsRef<Path>, data: &str) -> Result<()> {
    atomic_write(path, data.as_bytes())
}

/// Open a file for writing, creating parents.
pub fn create_file(path: impl AsRef<Path>) -> Result<File> {
    let path = path.as_ref();
    ensure_parent(path)?;
    OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .open(path)
        .with_path(path)
}

/// File metadata summary used for cheap validation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FileStamp {
    /// Size in bytes.
    pub size: u64,
    /// Modification time in nanoseconds since the Unix epoch (0 if unknown).
    pub mtime_ns: u128,
}

impl FileStamp {
    /// Read the stamp of `path`, or `None` if it does not exist.
    #[inline]
    pub fn read(path: &Path) -> io::Result<Option<FileStamp>> {
        #[cfg(all(test, feature = "install"))]
        FILE_STAMP_READS.with(|reads| reads.set(reads.get() + 1));

        match fs::metadata(path) {
            Ok(m) => Ok(Some(FileStamp {
                size: m.len(),
                mtime_ns: crate::util::time::mtime_ns(&m),
            })),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }
}

pub use crate::domain::{validate_path_component, validate_relative_path};

/// Join a relative path onto a base path, rejecting traversal and absolute paths.
///
/// Used for attacker-controllable archive entries and runtime manifest paths.
pub fn safe_join(base: &Path, rel: &str) -> Result<PathBuf> {
    validate_relative_path(rel).map_err(|_| Error::Zip(format!("unsafe relative path '{rel}'")))?;
    // Normalize separators: zip spec mandates '/', runtime manifests use '/'.
    let mut out = base.to_path_buf();
    for part in rel.split(['/', '\\']) {
        out.push(part);
    }
    Ok(out)
}

/// True if `path` is a relative path without traversal components.
pub fn is_safe_relative(path: &Path) -> bool {
    path.to_str()
        .is_some_and(|name| validate_relative_path(name).is_ok())
}

/// Remove a file if it exists, ignoring `NotFound`.
pub fn remove_file_if_exists(path: impl AsRef<Path>) -> Result<()> {
    let path = path.as_ref();
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(Error::io(path, e)),
    }
}

/// Copy a file, creating parents and preserving nothing but the bytes.
pub fn copy_file(src: impl AsRef<Path>, dst: impl AsRef<Path>) -> Result<u64> {
    let src = src.as_ref();
    let dst = dst.as_ref();
    ensure_parent(dst)?;
    fs::copy(src, dst).map_err(|e| Error::io(dst, e))
}

/// Hard-link `src` to `dst` when possible, falling back to a byte copy.
///
/// Used for virtual asset trees: thousands of files that are byte-identical to
/// their object counterparts. A hard link costs one inode operation instead of a
/// full copy.
pub fn link_or_copy(src: impl AsRef<Path>, dst: impl AsRef<Path>) -> Result<()> {
    let src = src.as_ref();
    let dst = dst.as_ref();
    ensure_parent(dst)?;
    match fs::hard_link(src, dst) {
        Ok(()) => Ok(()),
        Err(_) => {
            copy_file(src, dst)?;
            Ok(())
        }
    }
}

/// Set the executable bit on Unix; no-op elsewhere.
pub fn make_executable(path: impl AsRef<Path>) -> Result<()> {
    let path = path.as_ref();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perm = fs::metadata(path).with_path(path)?.permissions();
        perm.set_mode(perm.mode() | 0o111);
        fs::set_permissions(path, perm).with_path(path)?;
    }
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

/// Recursively list regular files under `dir` (iterative, no symlink following).
pub fn list_files(dir: &Path) -> Result<Vec<PathBuf>> {
    let mut out = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        let rd = match fs::read_dir(&d) {
            Ok(rd) => rd,
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => return Err(Error::io(&d, e)),
        };
        for entry in rd {
            let entry = entry.with_path(&d)?;
            let ft = entry.file_type().with_path(entry.path())?;
            if ft.is_dir() {
                stack.push(entry.path());
            } else if ft.is_file() {
                out.push(entry.path());
            }
        }
    }
    out.sort();
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn atomic_write_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("nested/dir/file.txt");
        atomic_write(&p, b"hello").unwrap();
        assert_eq!(fs::read_to_string(&p).unwrap(), "hello");
        assert_eq!(
            fs::read_dir(dir.path().join("nested/dir")).unwrap().count(),
            1
        );
    }

    #[test]
    fn safe_join_rejects_traversal_and_absolute_paths() {
        let base = Path::new("/tmp/base");
        assert!(safe_join(base, "a/b/c.txt").is_ok());
        assert!(safe_join(base, "../evil").is_err());
        assert!(safe_join(base, "a/../../evil").is_err());
        assert!(safe_join(base, "C:/evil").is_err());
        assert!(safe_join(base, "/tmp/evil").is_err());
        assert!(safe_join(base, "\\\\server\\share\\evil").is_err());
        assert!(safe_join(base, "\\evil").is_err());
    }

    #[test]
    fn path_validation_rejects_unsafe_values() {
        assert!(validate_path_component("1.21.4", "version").is_ok());
        for value in ["", ".", "..", "../outside", "C:\\\\outside", "a\0b"] {
            assert!(
                validate_path_component(value, "version").is_err(),
                "{value:?}"
            );
        }
        for value in ["", "../outside", "/tmp/outside", "C:/outside", "a/../b"] {
            assert!(validate_relative_path(value).is_err(), "{value:?}");
        }
    }

    #[test]
    fn stamps() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("f");
        fs::write(&p, b"12345").unwrap();
        let st = FileStamp::read(&p).unwrap().unwrap();
        assert_eq!(st.size, 5);
        assert!(
            FileStamp::read(&dir.path().join("missing"))
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn link_or_copy_fallback() {
        let dir = tempfile::tempdir().unwrap();
        let a = dir.path().join("a");
        fs::write(&a, b"data").unwrap();
        let b = dir.path().join("b");
        link_or_copy(&a, &b).unwrap();
        assert_eq!(fs::read_to_string(&b).unwrap(), "data");
    }
}
