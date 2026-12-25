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

const MAX_IN_MEMORY_ENTRY_SIZE: u64 = 16 * 1024 * 1024;
const MAX_EXTRACTED_ENTRY_SIZE: u64 = 256 * 1024 * 1024;
const MAX_ARCHIVE_EXTRACTED_SIZE: u64 = 512 * 1024 * 1024;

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

    /// True when Unix metadata marks this entry as a symbolic link.
    pub fn is_symlink(&self) -> bool {
        self.unix_mode & 0o170000 == 0o120000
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
    /// Entries larger than 16 MiB are rejected.
    pub fn read_entry(&mut self, name: &str) -> Result<Vec<u8>> {
        let index = self
            .entries
            .iter()
            .position(|entry| entry.name == name)
            .ok_or_else(|| Error::Zip(format!("entry '{name}' not found")))?;
        let size = self.entries[index].uncompressed_size;
        if size > MAX_IN_MEMORY_ENTRY_SIZE {
            return Err(Error::Zip(format!(
                "entry '{name}' exceeds the {MAX_IN_MEMORY_ENTRY_SIZE}-byte in-memory limit"
            )));
        }
        let mut entry = self
            .archive
            .by_index(index)
            .map_err(|error| Error::Zip(format!("entry '{name}': {error}")))?;
        let mut output = Vec::with_capacity(size as usize);
        {
            let mut limited_entry = entry.by_ref().take(MAX_IN_MEMORY_ENTRY_SIZE);
            limited_entry
                .read_to_end(&mut output)
                .map_err(|error| entry_read_error(name, error))?;
        }
        if output.len() as u64 == MAX_IN_MEMORY_ENTRY_SIZE {
            let mut extra = [0u8; 1];
            if entry
                .read(&mut extra)
                .map_err(|error| entry_read_error(name, error))?
                != 0
            {
                return Err(Error::Zip(format!(
                    "entry '{name}' exceeds the {MAX_IN_MEMORY_ENTRY_SIZE}-byte in-memory limit"
                )));
            }
        }
        if output.len() as u64 != size {
            return Err(Error::Zip(format!(
                "size mismatch for '{name}': got {} bytes, expected {size}",
                output.len()
            )));
        }
        Ok(output)
    }

    /// Stream one entry into a writer and verify its CRC at end of stream.
    /// Entries larger than 256 MiB are rejected.
    pub fn copy_entry(&mut self, entry: &ZipEntry, output: &mut dyn Write) -> Result<u64> {
        self.copy_entry_with_limit(entry, output, MAX_EXTRACTED_ENTRY_SIZE)
    }

    fn copy_entry_with_limit(
        &mut self,
        entry: &ZipEntry,
        output: &mut dyn Write,
        max_output_size: u64,
    ) -> Result<u64> {
        if entry.uncompressed_size > max_output_size {
            return Err(Error::Zip(format!(
                "entry '{}' exceeds the {max_output_size}-byte extraction limit",
                entry.name
            )));
        }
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
        let copied = {
            let mut limited_source = source.by_ref().take(max_output_size);
            io::copy(&mut limited_source, output)
                .map_err(|error| entry_read_error(&entry.name, error))?
        };
        if copied == max_output_size {
            let mut extra = [0u8; 1];
            if source
                .read(&mut extra)
                .map_err(|error| entry_read_error(&entry.name, error))?
                != 0
            {
                return Err(Error::Zip(format!(
                    "entry '{}' exceeds the {max_output_size}-byte extraction limit",
                    entry.name
                )));
            }
        }
        if copied != entry.uncompressed_size {
            return Err(Error::Zip(format!(
                "size mismatch for '{}': got {copied} bytes, expected {}",
                entry.name, entry.uncompressed_size
            )));
        }
        Ok(copied)
    }

    /// Extract safe file entries below dest, excluding matching name prefixes.
    /// Returns the number of files written. Symbolic links are rejected, files
    /// are limited to 256 MiB each, and total output is limited to 512 MiB.
    pub fn extract_all(&mut self, dest: &Path, exclude_prefixes: &[&str]) -> Result<usize> {
        self.extract_all_with_limits(
            dest,
            exclude_prefixes,
            MAX_EXTRACTED_ENTRY_SIZE,
            MAX_ARCHIVE_EXTRACTED_SIZE,
        )
    }

    fn extract_all_with_limits(
        &mut self,
        dest: &Path,
        exclude_prefixes: &[&str],
        max_entry_size: u64,
        max_archive_size: u64,
    ) -> Result<usize> {
        let mut count = 0usize;
        let entries = self.entries.clone();

        let mut declared_size = 0u64;
        for entry in &entries {
            if entry.is_dir() {
                continue;
            }
            if exclude_prefixes
                .iter()
                .any(|prefix| entry.name.starts_with(prefix))
            {
                continue;
            }
            if entry.is_symlink() {
                return Err(Error::Zip(format!(
                    "symbolic link entry '{}' is not allowed",
                    entry.name
                )));
            }
            let output_path = safe_join(dest, &entry.name)?;
            reject_existing_symlink_components(dest, Path::new(&entry.name))?;
            if let Ok(metadata) = std::fs::symlink_metadata(&output_path) {
                if metadata.is_dir() {
                    return Err(Error::Zip(format!(
                        "extraction output '{}' is an existing directory",
                        output_path.display()
                    )));
                }
            }
            if entry.uncompressed_size > max_entry_size {
                return Err(Error::Zip(format!(
                    "entry '{}' exceeds the {max_entry_size}-byte extraction limit",
                    entry.name
                )));
            }
            declared_size = declared_size
                .checked_add(entry.uncompressed_size)
                .ok_or_else(|| Error::Zip("archive extraction size overflow".to_string()))?;
            if declared_size > max_archive_size {
                return Err(Error::Zip(format!(
                    "archive exceeds the {max_archive_size}-byte extraction limit"
                )));
            }
        }

        let mut total_written = 0u64;
        for entry in &entries {
            if entry.is_dir()
                || exclude_prefixes
                    .iter()
                    .any(|prefix| entry.name.starts_with(prefix))
            {
                continue;
            }

            let output_path = safe_join(dest, &entry.name)?;
            reject_existing_symlink_components(dest, Path::new(&entry.name))?;
            ensure_parent(&output_path)?;
            let mut output = File::create(&output_path).with_path(&output_path)?;
            let result = self
                .copy_entry_with_limit(
                    entry,
                    &mut output,
                    max_entry_size.min(max_archive_size - total_written),
                )
                .and_then(|copied| {
                    output.flush().with_path(&output_path)?;
                    Ok(copied)
                });
            let copied = match result {
                Ok(copied) => copied,
                Err(error) => {
                    drop(output);
                    let _ = std::fs::remove_file(&output_path);
                    return Err(error);
                }
            };
            total_written += copied;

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

fn reject_existing_symlink_components(root: &Path, relative: &Path) -> Result<()> {
    match std::fs::symlink_metadata(root) {
        Ok(metadata) if metadata.file_type().is_symlink() => {
            return Err(Error::Zip(format!(
                "extraction root '{}' is a symbolic link",
                root.display()
            )));
        }
        Ok(_) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(Error::io(root, error)),
    }

    let mut current = root.to_path_buf();
    for component in relative.components() {
        current.push(component);
        match std::fs::symlink_metadata(&current) {
            Ok(metadata) if metadata.file_type().is_symlink() => {
                return Err(Error::Zip(format!(
                    "extraction path traverses existing symbolic link '{}'",
                    current.display()
                )));
            }
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(Error::io(&current, error)),
        }
    }
    Ok(())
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

    #[test]
    fn rejects_symlink_entries_before_creating_files() {
        let directory = tempfile::tempdir().unwrap();
        let archive_path = directory.path().join("symlink.zip");
        write_archive(
            &archive_path,
            &[("link", b"../../outside", zip::CompressionMethod::Stored)],
        );
        mark_first_entry_as_symlink(&archive_path);

        let mut archive = ZipArchive::open(&archive_path).unwrap();
        assert!(archive.entries()[0].is_symlink());
        let output = directory.path().join("out");
        assert!(archive.extract_all(&output, &[]).is_err());
        assert!(!output.exists());
        assert!(!directory.path().join("outside").exists());
    }

    #[test]
    fn rejects_declared_entry_and_archive_limits_before_writing() {
        let directory = tempfile::tempdir().unwrap();
        let archive_path = directory.path().join("large-entries.zip");
        write_archive(
            &archive_path,
            &[
                ("first.bin", b"four", zip::CompressionMethod::Stored),
                ("second.bin", b"four", zip::CompressionMethod::Stored),
            ],
        );
        let mut archive = ZipArchive::open(&archive_path).unwrap();

        let entry_limited_output = directory.path().join("entry-limited");
        assert!(
            archive
                .extract_all_with_limits(&entry_limited_output, &[], 3, 16)
                .is_err()
        );
        assert!(!entry_limited_output.exists());

        let archive_limited_output = directory.path().join("archive-limited");
        assert!(
            archive
                .extract_all_with_limits(&archive_limited_output, &[], 4, 7)
                .is_err()
        );
        assert!(!archive_limited_output.exists());

        let exact_limit_output = directory.path().join("exact-limit");
        assert_eq!(
            archive
                .extract_all_with_limits(&exact_limit_output, &[], 4, 8)
                .unwrap(),
            2
        );
    }

    #[test]
    fn rejects_output_larger_than_declared_archive_size() {
        let directory = tempfile::tempdir().unwrap();
        let archive_path = directory.path().join("underreported-size.zip");
        write_archive(
            &archive_path,
            &[("data.bin", b"four", zip::CompressionMethod::Stored)],
        );
        set_declared_uncompressed_size(&archive_path, 0, 3);

        let mut archive = ZipArchive::open(&archive_path).unwrap();
        assert!(archive.read_entry("data.bin").is_err());

        let output = directory.path().join("out");
        assert!(archive.extract_all_with_limits(&output, &[], 8, 3).is_err());
        assert!(!output.join("data.bin").exists());
    }

    #[test]
    fn removes_entry_when_actual_size_exceeds_declared_size() {
        let directory = tempfile::tempdir().unwrap();
        let archive_path = directory.path().join("actual-output-overrun.zip");
        write_archive(
            &archive_path,
            &[
                ("first.bin", b"four", zip::CompressionMethod::Stored),
                ("second.bin", b"four", zip::CompressionMethod::Stored),
            ],
        );
        set_declared_uncompressed_size(&archive_path, 1, 3);
        let mut archive = ZipArchive::open(&archive_path).unwrap();
        let output = directory.path().join("out");
        assert!(archive.extract_all(&output, &[]).is_err());
        assert_eq!(fs::read(output.join("first.bin")).unwrap(), b"four");
        assert!(!output.join("second.bin").exists());
    }

    #[test]
    fn actual_archive_output_limit_keeps_prior_completed_files() {
        let directory = tempfile::tempdir().unwrap();
        let archive_path = directory.path().join("archive-output-limit.zip");
        write_archive(
            &archive_path,
            &[
                ("first.bin", b"four", zip::CompressionMethod::Stored),
                ("second.bin", b"four", zip::CompressionMethod::Stored),
            ],
        );
        set_declared_uncompressed_size(&archive_path, 1, 3);
        let mut archive = ZipArchive::open(&archive_path).unwrap();
        let output = directory.path().join("out");
        assert!(archive.extract_all_with_limits(&output, &[], 4, 7).is_err());
        assert_eq!(fs::read(output.join("first.bin")).unwrap(), b"four");
        assert!(!output.join("second.bin").exists());
    }

    #[cfg(unix)]
    #[test]
    fn rejects_existing_destination_symlink_before_writing() {
        use std::os::unix::fs::symlink;

        let directory = tempfile::tempdir().unwrap();
        let archive_path = directory.path().join("destination-link.zip");
        write_archive(
            &archive_path,
            &[("nested/file.bin", b"owned", zip::CompressionMethod::Stored)],
        );
        let outside = directory.path().join("outside");
        fs::create_dir(&outside).unwrap();
        let output = directory.path().join("out");
        fs::create_dir(&output).unwrap();
        symlink(&outside, output.join("nested")).unwrap();

        let mut archive = ZipArchive::open(&archive_path).unwrap();
        assert!(archive.extract_all(&output, &[]).is_err());
        assert!(!outside.join("file.bin").exists());
    }

    #[cfg(unix)]
    #[test]
    fn rejects_destination_root_symlink_before_writing() {
        use std::os::unix::fs::symlink;

        let directory = tempfile::tempdir().unwrap();
        let archive_path = directory.path().join("destination-root-link.zip");
        write_archive(
            &archive_path,
            &[("file.bin", b"owned", zip::CompressionMethod::Stored)],
        );
        let outside = directory.path().join("outside");
        fs::create_dir(&outside).unwrap();
        let output = directory.path().join("out");
        symlink(&outside, &output).unwrap();

        let mut archive = ZipArchive::open(&archive_path).unwrap();
        assert!(archive.extract_all(&output, &[]).is_err());
        assert!(!outside.join("file.bin").exists());
    }

    #[test]
    fn rejects_oversized_metadata_entry_before_reading() {
        let directory = tempfile::tempdir().unwrap();
        let archive_path = directory.path().join("oversized-metadata.zip");
        write_archive(
            &archive_path,
            &[("profile.json", b"{}", zip::CompressionMethod::Stored)],
        );
        set_declared_uncompressed_size(&archive_path, 0, MAX_IN_MEMORY_ENTRY_SIZE + 1);

        let mut archive = ZipArchive::open(&archive_path).unwrap();
        assert!(archive.read_entry("profile.json").is_err());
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

    fn mark_first_entry_as_symlink(path: &Path) {
        let mut contents = fs::read(path).unwrap();
        let central_header = contents
            .windows(4)
            .position(|window| window == [0x50, 0x4b, 0x01, 0x02])
            .unwrap();
        contents[central_header + 4..central_header + 6].copy_from_slice(&0x0314u16.to_le_bytes());
        contents[central_header + 38..central_header + 42]
            .copy_from_slice(&(0o120777u32 << 16).to_le_bytes());
        fs::write(path, contents).unwrap();
    }

    fn set_declared_uncompressed_size(path: &Path, index: usize, size: u64) {
        let mut archive = zip::ZipArchive::new(File::open(path).unwrap()).unwrap();
        let entry = archive.by_index_raw(index).unwrap();
        let local_header = entry.header_start() as usize;
        let central_header = entry.central_header_start() as usize;
        drop(entry);
        drop(archive);

        let mut contents = fs::read(path).unwrap();
        contents[local_header + 22..local_header + 26]
            .copy_from_slice(&(size as u32).to_le_bytes());
        contents[central_header + 24..central_header + 28]
            .copy_from_slice(&(size as u32).to_le_bytes());
        fs::write(path, contents).unwrap();
    }
}
