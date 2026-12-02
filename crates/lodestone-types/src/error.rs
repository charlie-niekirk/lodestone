//! The shared error type. Crates may define richer internal errors but
//! convert to [`Error`] at their public boundary.

use std::path::PathBuf;

pub type Result<T, E = Error> = std::result::Result<T, E>;

/// Coarse classification the UI uses to pick a message, icon and retry policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum ErrorKind {
    Io,
    Network,
    HashMismatch,
    Parse,
    NotFound,
    Auth,
    Cancelled,
    Unsupported,
    Conflict,
    Process,
    Other,
}

#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    #[error("I/O error at {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },

    #[error("network error for {url}: {message}")]
    Network {
        url: String,
        /// HTTP status, when the server answered.
        status: Option<u16>,
        message: String,
    },

    #[error("hash mismatch for {what}: expected {expected}, got {actual}")]
    HashMismatch {
        what: String,
        expected: String,
        actual: String,
    },

    #[error("could not parse {what}: {message}")]
    Parse { what: String, message: String },

    #[error("not found: {0}")]
    NotFound(String),

    #[error("authentication failed: {0}")]
    Auth(String),

    #[error("cancelled")]
    Cancelled,

    #[error("unsupported: {0}")]
    Unsupported(String),

    #[error("conflict: {0}")]
    Conflict(String),

    #[error("process error: {0}")]
    Process(String),

    #[error("{0}")]
    Other(String),
}

impl Error {
    pub fn kind(&self) -> ErrorKind {
        match self {
            Error::Io { .. } => ErrorKind::Io,
            Error::Network { .. } => ErrorKind::Network,
            Error::HashMismatch { .. } => ErrorKind::HashMismatch,
            Error::Parse { .. } => ErrorKind::Parse,
            Error::NotFound(_) => ErrorKind::NotFound,
            Error::Auth(_) => ErrorKind::Auth,
            Error::Cancelled => ErrorKind::Cancelled,
            Error::Unsupported(_) => ErrorKind::Unsupported,
            Error::Conflict(_) => ErrorKind::Conflict,
            Error::Process(_) => ErrorKind::Process,
            Error::Other(_) => ErrorKind::Other,
        }
    }

    /// Whether retrying the same operation could plausibly succeed.
    pub fn is_transient(&self) -> bool {
        match self {
            Error::Network { status, .. } => {
                status.is_none_or(|s| s == 408 || s == 429 || (500..600).contains(&s))
            }
            Error::HashMismatch { .. } => true,
            _ => false,
        }
    }

    pub fn io(path: impl Into<PathBuf>, source: std::io::Error) -> Self {
        Error::Io {
            path: path.into(),
            source,
        }
    }

    pub fn parse(what: impl Into<String>, message: impl ToString) -> Self {
        Error::Parse {
            what: what.into(),
            message: message.to_string(),
        }
    }

    pub fn other(message: impl Into<String>) -> Self {
        Error::Other(message.into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transient_classification() {
        let e = Error::Network {
            url: "u".into(),
            status: Some(503),
            message: "x".into(),
        };
        assert!(e.is_transient());
        let e = Error::Network {
            url: "u".into(),
            status: Some(404),
            message: "x".into(),
        };
        assert!(!e.is_transient());
        assert_eq!(Error::Cancelled.kind(), ErrorKind::Cancelled);
    }
}
