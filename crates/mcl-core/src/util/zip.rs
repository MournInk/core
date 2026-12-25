//! ZIP archive access used by natives and mod-loader installers.
//!
//! This module keeps the launcher's archive API while delegating ZIP structure,
//! ZIP64 offsets, decompression and CRC verification to zip 6. Extraction paths
//! are checked before any destination is opened.

use crate::error::{Error, IoContext, Result};
use crate::util::fs::{ensure_parent, safe_join};
use std::fs::File;
use std::io::{self, Read, Write};
use std::path::Path;

/// One central-directory entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ZipEntry {
    /// Entry path as stored with forward slash separators.
    pub name: String,
    /// ZIP compression method identifier.
    pub method: u16,
    /// Compressed size in bytes.
    pub compressed_size: u64,
    /// Uncompressed size in bytes.
    pub uncompressed_size: u64,
    /// CRC-32 of the uncompressed data.
    pub crc32: u32,
    /// Offset of the local file header.
    pub local_header_offset: u64,
    /// Unix mode bits from the external attributes, or zero when unknown.
    pub unix_mode: u32,
}

impl ZipEntry {
    /// True when the entry represents a directory.
    pub fn is_dir(&self) -> bool {
        self.name.ends_with('/')
    }
}

/// A parsed ZIP archive backed by zip 6's file reader.
pub struct ZipArchive {
    archive: zip::ZipArchive<File>,
    entries: Vec<ZipEntry>,
}

impl ZipArchive {
    /// Open and index a ZIP file.
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        let file = File::open(path).with_path(path)?;
        let mut archive = zip::ZipArchive::new(file)
            .map_err(|error| Error::Zip(format!("{}: {error}", path.display())))?;
        let mut entries = Vec::with_capacity(archive.len());

        for index in 0..archive.len() {
            let entry = archive
                .by_index_raw(index)
                .map_err(|error| Error::Zip(format!("{}: {error}", path.display())))?;
            entries.push(ZipEntry {
                name: entry.name().replace('\\', "/"),
                method: compression_method_id(entry.compression()),
                compressed_size: entry.compressed_size(),
                uncompressed_size: entry.size(),
                crc32: entry.crc32(),
                local_header_offset: entry.header_start(),
                unix_mode: entry.unix_mode().unwrap_or(0),
            });
        }

        Ok(Self { archive, entries })
    }

    /// All entries, directories included.
    pub fn entries(&self) -> &[ZipEntry] {
        &self.entries
    }

    /// Find an entry by exact normalized name.
    pub fn entry(&self, name: &str) -> Option<&ZipEntry> {
        self.entries.iter().find(|entry| entry.name == name)
    }

    /// Read one entry fully into memory and verify its CRC at end of stream.
    pub fn read_entry(&mut self, name: &str) -> Result<Vec<u8>> {
        let index = self
            .entries
            .iter()
            .position(|entry| entry.name == name)
            .ok_or_else(|| Error::Zip(format!("entry '{name}' not found")))?;
        let mut entry = self
            .archive
            .by_index(index)
            .map_err(|error| Error::Zip(format!("entry '{name}': {error}")))?;
        let mut output = Vec::with_capacity(entry.size().min(16 * 1024 * 1024) as usize);
        entry
            .read_to_end(&mut output)
            .map_err(|error| entry_read_error(name, error))?;
        Ok(output)
    }

    /// Stream one entry into a writer and verify its CRC at end of stream.
    pub fn copy_entry(&mut self, entry: &ZipEntry, output: &mut dyn Write) -> Result<u64> {
        let index = self
            .entries
            .iter()
            .position(|candidate| candidate == entry)
            .ok_or_else(|| {
                Error::Zip(format!(
                    "entry '{}' does not belong to this archive",
                    entry.name
                ))
            })?;
        let mut source = self
            .archive
            .by_index(index)
            .map_err(|error| Error::Zip(format!("entry '{}': {error}", entry.name)))?;
        let copied =
            io::copy(&mut source, output).map_err(|error| entry_read_error(&entry.name, error))?;
        if copied != entry.uncompressed_size {
            return Err(Error::Zip(format!(
                "size mismatch for '{}': got {copied} bytes, expected {}",
                entry.name, entry.uncompressed_size
            )));
        }
        Ok(copied)
    }

    /// Extract file entries below dest, excluding matching name prefixes.
    /// Returns the number of files written.
    pub fn extract_all(&mut self, dest: &Path, exclude_prefixes: &[&str]) -> Result<usize> {
        let mut count = 0usize;
        let entries = self.entries.clone();
        for entry in &entries {
            if entry.is_dir()
                || exclude_prefixes
                    .iter()
                    .any(|prefix| entry.name.starts_with(prefix))
            {
                continue;
            }

            let output_path = safe_join(dest, &entry.name)?;
            ensure_parent(&output_path)?;
            let mut output = File::create(&output_path).with_path(&output_path)?;
            let result = self
                .copy_entry(entry, &mut output)
                .and_then(|_| output.flush().with_path(&output_path));
            if let Err(error) = result {
                drop(output);
                let _ = std::fs::remove_file(&output_path);
                return Err(error);
            }

            #[cfg(unix)]
            if entry.unix_mode & 0o111 != 0 {
                use std::os::unix::fs::PermissionsExt;
                if let Ok(metadata) = output.metadata() {
                    let mut permissions = metadata.permissions();
                    permissions.set_mode(permissions.mode() | 0o111);
                    let _ = std::fs::set_permissions(&output_path, permissions);
                }
            }
            count += 1;
        }
        Ok(count)
    }
}

#[allow(deprecated)]
fn compression_method_id(method: zip::CompressionMethod) -> u16 {
    method.to_u16()
}

fn entry_read_error(name: &str, error: io::Error) -> Error {
    if error.kind() == io::ErrorKind::InvalidData {
        Error::Zip(format!("invalid entry '{name}': {error}"))
    } else {
        Error::io("<zip>", error)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn reads_and_extracts_stored_entries() {
        let directory = tempfile::tempdir().unwrap();
        let archive_path = directory.path().join("stored.zip");
        write_archive(
            &archive_path,
            &[("a.txt", b"hello", zip::CompressionMethod::Stored)],
        );
        let mut archive = ZipArchive::open(&archive_path).unwrap();
        assert_eq!(archive.entries().len(), 1);
        assert_eq!(archive.read_entry("a.txt").unwrap(), b"hello");
        let output = directory.path().join("out");
        assert_eq!(archive.extract_all(&output, &[]).unwrap(), 1);
        assert_eq!(std::fs::read(output.join("a.txt")).unwrap(), b"hello");
    }

    #[test]
    fn reads_deflated_entries_and_checks_crc() {
        let directory = tempfile::tempdir().unwrap();
        let archive_path = directory.path().join("deflated.zip");
        write_archive(
            &archive_path,
            &[(
                "message.txt",
                b"zip 6 deflate payload",
                zip::CompressionMethod::Deflated,
            )],
        );
        let mut archive = ZipArchive::open(&archive_path).unwrap();
        assert_eq!(
            archive.read_entry("message.txt").unwrap(),
            b"zip 6 deflate payload"
        );
    }

    #[test]
    fn rejects_crc_mismatch_and_removes_partial_output() {
        let directory = tempfile::tempdir().unwrap();
        let archive_path = directory.path().join("bad-crc.zip");
        write_archive(
            &archive_path,
            &[("bad.bin", b"corrupt me", zip::CompressionMethod::Stored)],
        );
        corrupt_entry_crc(&archive_path);

        let mut archive = ZipArchive::open(&archive_path).unwrap();
        assert!(archive.read_entry("bad.bin").is_err());
        let output = directory.path().join("out");
        assert!(archive.extract_all(&output, &[]).is_err());
        assert!(!output.join("bad.bin").exists());
    }

    #[test]
    fn rejects_malformed_archive_headers() {
        let directory = tempfile::tempdir().unwrap();
        let archive_path = directory.path().join("not-a-zip.bin");
        fs::write(&archive_path, b"not a ZIP archive").unwrap();
        assert!(ZipArchive::open(archive_path).is_err());
    }

    #[test]
    fn opens_archives_with_unavailable_compression_methods() {
        let directory = tempfile::tempdir().unwrap();
        let archive_path = directory.path().join("unsupported-method.zip");
        write_archive(
            &archive_path,
            &[(
                "unsupported.bin",
                b"contents",
                zip::CompressionMethod::Stored,
            )],
        );
        set_compression_method(&archive_path, 200);

        let mut archive = ZipArchive::open(&archive_path).unwrap();
        assert_eq!(archive.entries()[0].method, 200);
        assert!(archive.read_entry("unsupported.bin").is_err());
        let output = directory.path().join("out");
        assert!(archive.extract_all(&output, &[]).is_err());
        assert!(!output.join("unsupported.bin").exists());
    }

    fn write_archive(path: &Path, entries: &[(&str, &[u8], zip::CompressionMethod)]) {
        let file = File::create(path).unwrap();
        let mut writer = zip::ZipWriter::new(file);
        for (name, contents, method) in entries {
            let options = zip::write::SimpleFileOptions::default().compression_method(*method);
            writer.start_file(*name, options).unwrap();
            writer.write_all(contents).unwrap();
        }
        writer.finish().unwrap();
    }

    fn corrupt_entry_crc(path: &Path) {
        use std::io::{Seek, SeekFrom};

        let mut file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(path)
            .unwrap();
        let mut archive = zip::ZipArchive::new(File::open(path).unwrap()).unwrap();
        let entry = archive.by_index(0).unwrap();
        let header_start = entry.header_start();
        let data_start = entry.data_start();
        let compressed_size = entry.compressed_size();
        drop(entry);
        drop(archive);

        // Both local and central CRC fields are four bytes after their signatures.
        file.seek(SeekFrom::Start(header_start + 14)).unwrap();
        file.write_all(&0u32.to_le_bytes()).unwrap();
        let data_end = data_start + compressed_size;
        file.seek(SeekFrom::Start(data_end)).unwrap();
        let mut tail = Vec::new();
        file.read_to_end(&mut tail).unwrap();
        let central = tail
            .windows(4)
            .position(|window| window == [0x50, 0x4b, 0x01, 0x02])
            .unwrap();
        file.seek(SeekFrom::Start(data_end + central as u64 + 16))
            .unwrap();
        file.write_all(&0u32.to_le_bytes()).unwrap();
    }

    fn set_compression_method(path: &Path, method: u16) {
        let mut contents = fs::read(path).unwrap();
        let local_header = contents
            .windows(4)
            .position(|window| window == [0x50, 0x4b, 0x03, 0x04])
            .unwrap();
        let central_header = contents
            .windows(4)
            .position(|window| window == [0x50, 0x4b, 0x01, 0x02])
            .unwrap();
        contents[local_header + 8..local_header + 10].copy_from_slice(&method.to_le_bytes());
        contents[central_header + 10..central_header + 12].copy_from_slice(&method.to_le_bytes());
        fs::write(path, contents).unwrap();
    }
}
