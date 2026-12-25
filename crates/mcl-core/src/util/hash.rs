//! Compatibility exports for SHA-1 and file-integrity helpers.

pub use crate::integrity::{
    FileDescriptor, Sha1Digest, from_hex, hex20, sha1_bytes, sha1_file, sha1_file_raw,
    sha1_files_parallel, sha1_hex, sha1_reader, verify_file,
};
