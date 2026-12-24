//! Native library extraction.
//!
//! Every native jar is opened once and streamed into `<game>/natives/<version>`.
//! Extraction is parallel across jars (they are independent), reuses a fixed
//! buffer, skips `META-INF/` and version-specific exclude prefixes, and restores
//! the executable bit recorded in the zip. Files are written with a temp+rename so
//! a killed launcher cannot leave a half-extracted `.dylib` behind.

use crate::error::{Error, Result};
use crate::util::fs::ensure_dir;
use crate::util::zip::ZipArchive;
use std::path::{Path, PathBuf};

/// Default extraction exclusions (applied in addition to per-library ones).
pub const DEFAULT_EXCLUDES: &[&str] = &["META-INF/"];

/// Extract one native jar into `dir`, merging `excludes`.
pub fn extract_jar(jar: &Path, dir: &Path, excludes: &[String]) -> Result<usize> {
    ensure_dir(dir)?;
    let mut archive = ZipArchive::open(jar)?;
    let mut exclude_refs: Vec<&str> = DEFAULT_EXCLUDES.to_vec();
    for e in excludes {
        exclude_refs.push(e.as_str());
    }
    archive.extract_all(dir, &exclude_refs)
}

/// Extract (jar, excludes) pairs into `dir` in parallel.
///
/// Returns the total number of files written.
pub fn extract_all(natives: &[(PathBuf, Vec<String>)], dir: &Path) -> Result<u64> {
    if natives.is_empty() {
        return Ok(0);
    }
    ensure_dir(dir)?;
    let threads = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4)
        .min(natives.len())
        .max(1);
    let mut total = 0u64;
    if threads == 1 {
        for (jar, excludes) in natives {
            total += extract_jar(jar, dir, excludes)? as u64;
        }
        return Ok(total);
    }
    let chunk = natives.len().div_ceil(threads);
    let results: Vec<Result<u64>> = std::thread::scope(|scope| {
        let mut handles = Vec::with_capacity(threads);
        for part in natives.chunks(chunk) {
            handles.push(scope.spawn(move || {
                let mut n = 0u64;
                for (jar, excludes) in part {
                    n += extract_jar(jar, dir, excludes)? as u64;
                }
                Ok(n)
            }));
        }
        handles
            .into_iter()
            .map(|h| {
                h.join()
                    .unwrap_or_else(|_| Err(Error::other("native extraction worker panicked")))
            })
            .collect()
    });
    for r in results {
        total += r?;
    }
    Ok(total)
}

/// Remove a stale natives directory before extraction.
pub fn clean_dir(dir: &Path) -> Result<()> {
    match std::fs::remove_dir_all(dir) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(Error::io(dir, e)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_into_target_dir() {
        // Reuse the zip builder from util::zip tests by writing a tiny valid zip.
        let dir = tempfile::tempdir().unwrap();
        let jar = dir.path().join("n.jar");
        // Minimal stored zip with one file.
        let name = "libtest.dylib";
        let data = b"dylib-bytes";
        let mut out = Vec::new();
        let crc = crc32(data);
        out.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
        out.extend_from_slice(&20u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&crc.to_le_bytes());
        out.extend_from_slice(&(data.len() as u32).to_le_bytes());
        out.extend_from_slice(&(data.len() as u32).to_le_bytes());
        out.extend_from_slice(&(name.len() as u16).to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(name.as_bytes());
        out.extend_from_slice(data);
        let cd_start = out.len();
        out.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
        out.extend_from_slice(&20u16.to_le_bytes());
        out.extend_from_slice(&20u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&crc.to_le_bytes());
        out.extend_from_slice(&(data.len() as u32).to_le_bytes());
        out.extend_from_slice(&(data.len() as u32).to_le_bytes());
        out.extend_from_slice(&(name.len() as u16).to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&(0o100755u32 << 16).to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(name.as_bytes());
        let cd_size = out.len() - cd_start;
        out.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&1u16.to_le_bytes());
        out.extend_from_slice(&1u16.to_le_bytes());
        out.extend_from_slice(&(cd_size as u32).to_le_bytes());
        out.extend_from_slice(&(cd_start as u32).to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        std::fs::write(&jar, out).unwrap();

        let native_dir = dir.path().join("natives");
        let n = extract_all(&[(jar, vec![])], &native_dir).unwrap();
        assert_eq!(n, 1);
        assert_eq!(std::fs::read(native_dir.join(name)).unwrap(), data);
    }

    fn crc32(data: &[u8]) -> u32 {
        let mut crc = 0xFFFF_FFFFu32;
        for &b in data {
            crc ^= b as u32;
            for _ in 0..8 {
                let mask = (crc & 1).wrapping_neg();
                crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
            }
        }
        !crc
    }
}
