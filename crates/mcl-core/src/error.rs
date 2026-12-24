//! Error types used across the launcher core.

use std::fmt;
use std::path::{Path, PathBuf};

/// Convenient result alias.
pub type Result<T> = std::result::Result<T, Error>;

/// Every failure mode of the launcher core.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// A filesystem operation failed.
    #[error("I/O error on {}: {source}", path.display())]
    Io {
        /// Path involved.
        path: PathBuf,
        /// Underlying error.
        #[source]
        source: std::io::Error,
    },

    /// HTTP request failed.
    #[error("HTTP error: {0}")]
    Http(#[source] HttpFailure),

    /// JSON (de)serialization failed.
    #[error("JSON error: {0}")]
    Json(#[source] Box<dyn std::error::Error + Send + Sync>),

    /// A downloaded file did not match its expected checksum.
    #[error("checksum mismatch for {}: expected {expected}, got {actual}", path.display())]
    Checksum {
        /// File that failed verification.
        path: PathBuf,
        /// Expected SHA-1 (hex).
        expected: String,
        /// Actual SHA-1 (hex).
        actual: String,
    },

    /// A requested version does not exist in the version manifest.
    #[error("version '{0}' was not found in the version manifest")]
    VersionNotFound(String),

    /// A version JSON was structurally invalid / unusable.
    #[error("invalid version metadata: {0}")]
    InvalidVersion(String),

    /// The requested feature is not supported for this input.
    #[error("unsupported: {0}")]
    Unsupported(String),

    /// All mirrors for a URL failed.
    #[error("download failed for {url}: {message}")]
    Download {
        /// Original URL.
        url: String,
        /// Human readable failure summary.
        message: String,
    },

    /// No URL is available for this artifact.
    #[error("no download URL for '{0}'")]
    NoUrl(String),

    /// No suitable Java runtime was found.
    #[error("no suitable Java runtime found: {0}")]
    JavaNotFound(String),

    /// Authentication failed.
    #[error("authentication error: {0}")]
    Auth(String),

    /// The game process could not be spawned or supervised.
    #[error("process error: {0}")]
    Process(String),

    /// Zip archive was invalid.
    #[error("zip error: {0}")]
    Zip(String),

    /// Anything else.
    #[error("{0}")]
    Other(String),
}

/// HTTP failure with transport-independent status and retry information.
#[derive(Debug, thiserror::Error)]
#[error("{source}")]
pub struct HttpFailure {
    status: Option<u16>,
    transient: bool,
    #[source]
    source: Box<dyn std::error::Error + Send + Sync>,
}

impl HttpFailure {
    /// HTTP status, if the server returned one.
    pub fn status(&self) -> Option<u16> {
        self.status
    }

    /// Whether a bounded retry can succeed without changing the request.
    pub fn is_transient(&self) -> bool {
        self.transient
    }
}

#[cfg(feature = "http")]
pub(crate) fn retryable_status(status: u16) -> bool {
    matches!(status, 408 | 429 | 500 | 502..=504)
}

#[cfg(feature = "http")]
impl From<reqwest::Error> for Error {
    fn from(error: reqwest::Error) -> Self {
        let status = error.status().map(|status| status.as_u16());
        let transient = match status {
            Some(code) => retryable_status(code),
            None => error.is_timeout() || error.is_connect() || error.is_body(),
        };
        Self::Http(HttpFailure {
            status,
            transient,
            source: Box::new(error.without_url()),
        })
    }
}

impl From<serde_json::Error> for Error {
    fn from(error: serde_json::Error) -> Self {
        Self::Json(Box::new(error))
    }
}

impl Error {
    /// Attach a path to an [`std::io::Error`].
    pub fn io(path: impl AsRef<Path>, source: std::io::Error) -> Self {
        Self::Io {
            path: path.as_ref().to_path_buf(),
            source,
        }
    }

    /// Convenience constructor for [`Error::Other`].
    pub fn other(msg: impl fmt::Display) -> Self {
        Self::Other(msg.to_string())
    }

    /// True when the error is transient (network / timeout) and worth retrying.
    pub fn is_transient(&self) -> bool {
        match self {
            Error::Http(e) => e.is_transient(),
            Error::Download { .. } => true,
            _ => false,
        }
    }
}

/// Extension trait to add path context to IO results.
pub trait IoContext<T> {
    /// Wrap an [`std::io::Error`] with the path it happened on.
    fn with_path(self, path: impl AsRef<Path>) -> Result<T>;
}

impl<T> IoContext<T> for std::result::Result<T, std::io::Error> {
    #[inline]
    fn with_path(self, path: impl AsRef<Path>) -> Result<T> {
        self.map_err(|e| Error::io(path, e))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::error::Error as _;

    #[test]
    fn invalid_documents_keep_the_parse_cause() {
        let err = crate::version::parse_version(b"{").unwrap_err();
        assert!(matches!(err, Error::Json(_)));
        assert!(err.source().is_some());
        assert!(!err.is_transient());
    }

    #[cfg(feature = "http")]
    #[test]
    fn classify_response_before_retrying() {
        for status in [400, 401, 403, 404, 416, 501, 505] {
            assert!(!retryable_status(status));
        }
        for status in [408, 429, 500, 502, 503, 504] {
            assert!(retryable_status(status));
        }
    }

    #[cfg(feature = "http")]
    #[test]
    fn builder_errors_are_permanent_and_retain_a_source() {
        let err = reqwest::Client::new()
            .get("invalid url")
            .build()
            .unwrap_err();
        let err = Error::from(err);
        assert!(!err.is_transient());
        assert!(err.source().unwrap().source().is_some());
    }
}
