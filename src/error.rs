//! Crate-wide error type.
//!
//! Built with `thiserror` for ergonomic `Display`/`From` impls. The library
//! never panics; callers convert to `anyhow::Error` at the boundary.

use std::path::PathBuf;
use thiserror::Error;

/// All errors that can arise in the webify library.
#[derive(Debug, Error)]
pub enum WebifyError {
    /// The upstream returned a non-success HTTP status.
    #[error("HTTP {status} for {url}")]
    HttpStatus {
        /// HTTP status code.
        status: u16,
        /// URL that returned the error.
        url: String,
    },

    /// Network/transport failure during fetch.
    #[error("fetch failed for {url}: {source}")]
    Fetch {
        /// The URL being fetched when the error occurred.
        url: String,
        /// Underlying transport error.
        #[source]
        source: reqwest::Error,
    },

    /// All fetch strategies (primary + fallbacks) failed.
    #[error("all fetch strategies failed for {url}")]
    FetchExhausted {
        /// The URL that could not be retrieved.
        url: String,
    },

    /// Cache file could not be read or parsed.
    #[error("cache read failed for {path}: {source}")]
    CacheRead {
        /// Path that failed to load.
        path: PathBuf,
        /// Underlying I/O or parse error.
        #[source]
        source: std::io::Error,
    },

    /// Cache file could not be written.
    #[error("cache write failed for {path}: {source}")]
    CacheWrite {
        /// Path that failed to write.
        path: PathBuf,
        /// Underlying I/O error.
        #[source]
        source: std::io::Error,
    },

    /// JSON serialization or deserialization failed.
    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),

    /// ML state had an unexpected shape (corrupt or version-skewed).
    #[error("ML state invalid: {reason}")]
    InvalidMlState {
        /// What was wrong with the state.
        reason: String,
    },

    /// All fallback search engines returned no results.
    #[error("no search results for query: {query}")]
    NoSearchResults {
        /// The query that returned nothing.
        query: String,
    },

    /// A user-supplied input failed validation.
    #[error("invalid input: {0}")]
    InvalidInput(String),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn http_status_display() {
        let e = WebifyError::HttpStatus {
            status: 404,
            url: "https://example.com/missing".into(),
        };
        assert_eq!(e.to_string(), "HTTP 404 for https://example.com/missing");
    }

    #[test]
    fn invalid_ml_state_display() {
        let e = WebifyError::InvalidMlState {
            reason: "arm count mismatch".into(),
        };
        assert_eq!(e.to_string(), "ML state invalid: arm count mismatch");
    }

    #[test]
    fn from_serde_json() {
        let bad = serde_json::from_str::<serde_json::Value>("not json");
        let e: WebifyError = bad.unwrap_err().into();
        assert!(matches!(e, WebifyError::Json(_)));
    }
}