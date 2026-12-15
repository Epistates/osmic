use thiserror::Error;

/// Replication errors.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum ReplError {
    /// Reading the input or writing the output failed.
    #[error("I/O error")]
    Io(#[from] std::io::Error),

    /// A change file is malformed, structurally invalid, or exceeds an
    /// [`OscLimits`](crate::OscLimits) count or length limit.
    #[error("invalid change file: {0}")]
    Osc(String),

    /// A download or decompressed change file exceeds its size limit.
    #[error("{what} exceeds the {limit}-byte limit")]
    TooLarge {
        /// What was too large, e.g. `"download"`.
        what: &'static str,
        /// The limit, in bytes.
        limit: u64,
    },

    /// A request failed: a non-retryable HTTP status, a missing
    /// `state.txt`, or a transient failure that persisted through every
    /// attempt.
    #[error("request to {url} failed: {message}")]
    Http {
        /// The URL requested.
        url: String,
        /// The status or transport error.
        message: String,
    },

    /// The replication state is missing, invalid or inconsistent: no URL or
    /// sequence to start from, a mismatched stream, a start sequence ahead
    /// of the server's, or a server state file for another sequence.
    #[error("replication state: {0}")]
    State(String),

    /// An option has a value that could only make the run do nothing, such
    /// as a limit of zero. The message names the option.
    #[error("invalid option: {0}")]
    InvalidOption(String),

    /// A replication URL is not `https://` and plain HTTP was not allowed
    /// (see [`ClientOptions::allow_http`](crate::ClientOptions::allow_http)).
    #[error("replication URL must use https:// (got {url}); pass allow_http to override")]
    InsecureUrl {
        /// The rejected URL.
        url: String,
    },

    /// A replication URL contains credentials (`https://user:pass@host/`).
    /// They would be written into the output PBF header, so they are
    /// refused; the message does not repeat the URL.
    #[error("replication URL must not contain credentials (user:password@)")]
    UrlCredentials,

    /// The input PBF cannot be updated as it is: it is not sorted, or it
    /// stores node locations on ways.
    #[error("{} cannot be updated: {reason}", path.display())]
    UnsupportedInput {
        /// The input file.
        path: std::path::PathBuf,
        /// Why, and how to prepare the file.
        reason: &'static str,
    },

    /// Reading or writing the PBF failed.
    #[error("OSM data")]
    Osm(#[from] osmic_osm::OsmError),
}
