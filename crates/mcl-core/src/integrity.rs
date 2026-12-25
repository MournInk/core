//! File integrity helpers independent of download and installation tasks.

use sha1::{Digest, Sha1};
use std::fs::File;
use std::io::{self, BufReader, Read, Seek, SeekFrom};
use std::path::Path;

/// A raw SHA-1 digest.
pub type Sha1Digest = [u8; 20];

/// Expected size and checksum for a file.
///
/// The descriptor can be built from metadata without constructing a transfer
/// task. Missing values are not checked.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FileDescriptor {
    /// Expected number of bytes.
    pub size: Option<u64>,
    /// Optional expected SHA-1 in hexadecimal form.
    pub sha1: Option<String>,
}

/// Lowercase hex encoding of a 20-byte digest.
pub fn hex20(digest: &Sha1Digest) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut output = String::with_capacity(40);
    for byte in digest {
        output.push(HEX[(byte >> 4) as usize] as char);
        output.push(HEX[(byte & 0x0f) as usize] as char);
    }
    output
}

/// Decode a 40-character hexadecimal SHA-1 digest.
pub fn from_hex(value: &str) -> Option<Sha1Digest> {
    if value.len() != 40 {
        return None;
    }
    let bytes = value.as_bytes();
    let mut digest = [0u8; 20];
    for (index, byte) in digest.iter_mut().enumerate() {
        let high = hex_value(bytes[index * 2])?;
        let low = hex_value(bytes[index * 2 + 1])?;
        *byte = (high << 4) | low;
    }
    Some(digest)
}

fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

/// SHA-1 of an in-memory buffer, hex encoded.
pub fn sha1_hex(data: &[u8]) -> String {
    hex20(&sha1_bytes(data))
}

/// SHA-1 of an in-memory buffer.
pub fn sha1_bytes(data: &[u8]) -> Sha1Digest {
    let mut hasher = Sha1::new();
    hasher.update(data);
    hasher.finalize().into()
}

/// Size of the streaming buffer.
const BUF_SIZE: usize = 256 * 1024;

/// SHA-1 of any readable stream.
///
/// Reads until EOF with one reusable 256 KiB buffer.
pub fn sha1_reader(mut reader: impl Read) -> io::Result<Sha1Digest> {
    let mut hasher = Sha1::new();
    let mut buffer = vec![0u8; BUF_SIZE];
    loop {
        let bytes_read = reader.read(&mut buffer)?;
        if bytes_read == 0 {
            break;
        }
        hasher.update(&buffer[..bytes_read]);
    }
    Ok(hasher.finalize().into())
}

/// SHA-1 of a file, hex encoded.
pub fn sha1_file(path: impl AsRef<Path>) -> io::Result<String> {
    let file = File::open(path)?;
    let size = file.metadata()?.len();
    if size <= BUF_SIZE as u64 {
        let mut buffer = Vec::with_capacity(size as usize);
        BufReader::new(file).read_to_end(&mut buffer)?;
        return Ok(sha1_hex(&buffer));
    }
    Ok(hex20(&sha1_reader(file)?))
}

/// SHA-1 of a file, raw digest.
pub fn sha1_file_raw(path: impl AsRef<Path>) -> io::Result<Sha1Digest> {
    sha1_reader(File::open(path)?)
}

/// Verify an open file against its independent size and checksum descriptor.
///
/// Metadata and contents are read through the same open file handle. When a
/// checksum is present, this function seeks to the beginning and leaves the
/// handle at EOF after hashing. A malformed expected checksum returns
/// `InvalidInput`.
pub fn verify_file(file: &mut File, descriptor: &FileDescriptor) -> io::Result<bool> {
    let expected_sha1 = match descriptor.sha1.as_deref() {
        Some(value) => Some(from_hex(value).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "expected SHA-1 must be 40 hexadecimal characters",
            )
        })?),
        None => None,
    };

    let actual_size = file.metadata()?.len();
    if descriptor
        .size
        .is_some_and(|expected| expected != actual_size)
    {
        return Ok(false);
    }
    let Some(expected_sha1) = expected_sha1 else {
        return Ok(true);
    };

    file.seek(SeekFrom::Start(0))?;
    let actual_sha1 = sha1_reader(file)?;
    Ok(actual_sha1 == expected_sha1)
}

/// SHA-1 of many files in parallel, returning results in input order.
pub fn sha1_files_parallel<P: AsRef<Path> + Sync>(
    paths: &[P],
    threads: usize,
) -> Vec<io::Result<Sha1Digest>> {
    let threads = threads.max(1).min(paths.len().max(1));
    if threads == 1 || paths.len() <= 1 {
        return paths.iter().map(sha1_file_raw).collect();
    }

    let files_per_thread = paths.len().div_ceil(threads);
    let mut results = Vec::with_capacity(paths.len());
    std::thread::scope(|scope| {
        let mut handles = Vec::with_capacity(threads);
        for chunk in paths.chunks(files_per_thread) {
            handles.push(scope.spawn(move || chunk.iter().map(sha1_file_raw).collect::<Vec<_>>()));
        }
        for handle in handles {
            match handle.join() {
                Ok(chunk_results) => results.extend(chunk_results),
                Err(_) => results.extend(
                    paths
                        .iter()
                        .map(|_| Err(io::Error::other("hash worker panicked"))),
                ),
            }
        }
    });
    results.truncate(paths.len());
    results
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn known_vectors_and_hex_decoding() {
        assert_eq!(sha1_hex(b""), "da39a3ee5e6b4b0d3255bfef95601890afd80709");
        assert_eq!(sha1_hex(b"abc"), "a9993e364706816aba3e25717850c26c9cd0d89d");
        assert_eq!(
            sha1_hex(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"),
            "84983e441c3bd26ebaae4aa1f95129e5e54670f1"
        );
        assert_eq!(
            from_hex("A9993E364706816ABA3E25717850C26C9CD0D89D"),
            Some(sha1_bytes(b"abc"))
        );
        assert_eq!(from_hex("not-a-checksum"), None);
    }

    #[test]
    fn verifies_open_file_descriptors_without_transfer_types() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("artifact.bin");
        File::create(&path).unwrap().write_all(b"abc").unwrap();
        let mut file = File::open(&path).unwrap();
        file.seek(SeekFrom::End(0)).unwrap();

        let descriptor = FileDescriptor {
            size: Some(3),
            sha1: Some(sha1_hex(b"abc")),
        };
        assert!(verify_file(&mut file, &descriptor).unwrap());
        assert_eq!(file.stream_position().unwrap(), 3);

        let wrong_size = FileDescriptor {
            size: Some(4),
            sha1: descriptor.sha1.clone(),
        };
        assert!(!verify_file(&mut file, &wrong_size).unwrap());

        let wrong_sha1 = FileDescriptor {
            size: Some(3),
            sha1: Some(sha1_hex(b"different")),
        };
        assert!(!verify_file(&mut file, &wrong_sha1).unwrap());

        let size_only = FileDescriptor {
            size: Some(3),
            sha1: None,
        };
        assert!(verify_file(&mut file, &size_only).unwrap());
    }

    #[test]
    fn rejects_malformed_expected_checksum() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("artifact.bin");
        File::create(&path).unwrap();
        let mut file = File::open(path).unwrap();
        let descriptor = FileDescriptor {
            size: None,
            sha1: Some("invalid".into()),
        };
        assert_eq!(
            verify_file(&mut file, &descriptor).unwrap_err().kind(),
            io::ErrorKind::InvalidInput
        );
    }

    #[test]
    fn parallel_hashes_match_serial_hashes() {
        let directory = tempfile::tempdir().unwrap();
        let mut paths = Vec::new();
        for index in 0..10 {
            let path = directory.path().join(format!("f{index}"));
            File::create(&path)
                .unwrap()
                .write_all(format!("payload-{index}").as_bytes())
                .unwrap();
            paths.push(path);
        }

        let serial: Vec<_> = paths
            .iter()
            .map(|path| sha1_file_raw(path).unwrap())
            .collect();
        for threads in [1usize, 2, 3, 8] {
            let parallel = sha1_files_parallel(&paths, threads);
            assert_eq!(parallel.len(), paths.len());
            for (expected, actual) in serial.iter().zip(parallel) {
                assert_eq!(*expected, actual.unwrap());
            }
        }
    }
}
