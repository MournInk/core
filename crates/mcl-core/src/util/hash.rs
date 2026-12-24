//! SHA-1 helpers.
//!
//! Mojang, Forge and Fabric all publish SHA-1 checksums. We verify them while
//! streaming downloads to disk (single pass) and, for warm validation, use a
//! persistent `(size, mtime) -> sha1` cache to avoid re-reading unchanged files.

use sha1::{Digest, Sha1};
use std::fs::File;
use std::io::{self, BufReader, Read};
use std::path::Path;

/// A raw SHA-1 digest.
pub type Sha1Digest = [u8; 20];

/// Lowercase hex encoding of a 20-byte digest.
///
/// Implemented manually: it is measurably faster than the `hex` crate for the
/// 20-byte case and avoids a dependency.
pub fn hex20(d: &Sha1Digest) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(40);
    // SAFETY-free version: push ASCII chars.
    for b in d {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0xf) as usize] as char);
    }
    out
}

/// Decode a 40-character hex SHA-1 into raw bytes.
pub fn from_hex(s: &str) -> Option<Sha1Digest> {
    if s.len() != 40 {
        return None;
    }
    let bytes = s.as_bytes();
    let mut out = [0u8; 20];
    for i in 0..20 {
        let hi = hex_val(bytes[i * 2])?;
        let lo = hex_val(bytes[i * 2 + 1])?;
        out[i] = (hi << 4) | lo;
    }
    Some(out)
}

#[inline]
fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// SHA-1 of an in-memory buffer, hex encoded.
pub fn sha1_hex(data: &[u8]) -> String {
    let mut h = Sha1::new();
    h.update(data);
    let digest: Sha1Digest = h.finalize().into();
    hex20(&digest)
}

/// SHA-1 of an in-memory buffer.
pub fn sha1_bytes(data: &[u8]) -> Sha1Digest {
    let mut h = Sha1::new();
    h.update(data);
    h.finalize().into()
}

/// Size of the streaming buffer. 256 KiB balances syscall count against L2
/// cache pressure; SHA-1 processes 64-byte blocks so any multiple works.
const BUF_SIZE: usize = 256 * 1024;

/// SHA-1 of a file, hex encoded.
///
/// Uses a reused 256 KiB buffer and no intermediate allocations.
pub fn sha1_file(path: impl AsRef<Path>) -> io::Result<String> {
    let f = File::open(path)?;
    // Files smaller than the buffer benefit from a single exact read.
    let meta_len = f.metadata()?.len() as usize;
    if meta_len <= BUF_SIZE {
        let mut buf = Vec::with_capacity(meta_len);
        let mut r = BufReader::new(f);
        r.read_to_end(&mut buf)?;
        return Ok(sha1_hex(&buf));
    }
    let mut r = BufReader::with_capacity(BUF_SIZE, f);
    let mut h = Sha1::new();
    let mut buf = vec![0u8; BUF_SIZE];
    loop {
        let n = r.read(&mut buf)?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    let digest: Sha1Digest = h.finalize().into();
    Ok(hex20(&digest))
}

/// SHA-1 of a file, raw digest.
pub fn sha1_file_raw(path: impl AsRef<Path>) -> io::Result<Sha1Digest> {
    let f = File::open(path)?;
    let mut r = BufReader::with_capacity(BUF_SIZE, f);
    let mut h = Sha1::new();
    let mut buf = vec![0u8; BUF_SIZE];
    loop {
        let n = r.read(&mut buf)?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(h.finalize().into())
}

/// Hash many files in parallel with `threads` OS threads.
///
/// Returns one entry per input, in input order. This is used by the installer to
/// re-verify a batch of existing files after the fast `(size, mtime)` cache
/// misses — the only situation where hashing I/O is unavoidable.
pub fn sha1_files_parallel<P: AsRef<Path> + Sync>(
    paths: &[P],
    threads: usize,
) -> Vec<io::Result<Sha1Digest>> {
    let threads = threads.max(1).min(paths.len().max(1));
    if threads == 1 || paths.len() <= 1 {
        return paths.iter().map(sha1_file_raw).collect();
    }
    let per = paths.len().div_ceil(threads);
    let mut out: Vec<io::Result<Sha1Digest>> = Vec::with_capacity(paths.len());
    std::thread::scope(|scope| {
        let mut handles = Vec::with_capacity(threads);
        for chunk in paths.chunks(per) {
            handles.push(scope.spawn(move || chunk.iter().map(sha1_file_raw).collect::<Vec<_>>()));
        }
        for h in handles {
            match h.join() {
                Ok(v) => out.extend(v),
                Err(_) => out.extend(
                    paths
                        .iter()
                        .map(|_| Err(io::Error::other("hash worker panicked"))),
                ),
            }
        }
    });
    // `out` may be longer than paths if a worker panicked; truncate defensively.
    out.truncate(paths.len());
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn known_vectors() {
        assert_eq!(sha1_hex(b""), "da39a3ee5e6b4b0d3255bfef95601890afd80709");
        assert_eq!(sha1_hex(b"abc"), "a9993e364706816aba3e25717850c26c9cd0d89d");
        assert_eq!(
            sha1_hex(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"),
            "84983e441c3bd26ebaae4aa1f95129e5e54670f1"
        );
    }

    #[test]
    fn hex_roundtrip() {
        let d = sha1_bytes(b"hello world");
        let h = hex20(&d);
        assert_eq!(from_hex(&h), Some(d));
        assert_eq!(from_hex("xx"), None);
    }

    #[test]
    fn file_hash_matches_bytes() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("a.bin");
        let data: Vec<u8> = (0..=255u8).cycle().take(1_000_003).collect();
        std::fs::File::create(&p).unwrap().write_all(&data).unwrap();
        assert_eq!(sha1_file(&p).unwrap(), sha1_hex(&data));
    }

    #[test]
    fn parallel_hash_matches_serial() {
        let dir = tempfile::tempdir().unwrap();
        let mut paths = Vec::new();
        for i in 0..10 {
            let p = dir.path().join(format!("f{i}"));
            let mut f = std::fs::File::create(&p).unwrap();
            f.write_all(format!("payload-{i}").as_bytes()).unwrap();
            paths.push(p);
        }
        let par = sha1_files_parallel(&paths, 4);
        for (p, got) in paths.iter().zip(par) {
            assert_eq!(got.unwrap(), sha1_file_raw(p).unwrap());
        }
    }
}
