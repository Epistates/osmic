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

    /// A replication URL taken from the input PBF's header names this
    /// machine or a private network. The header is untrusted: a crafted file
    /// could otherwise make the tool request an internal service. Name the
    /// server explicitly to use such a host (or set
    /// [`ClientOptions::allow_local_hosts`](crate::ClientOptions::allow_local_hosts)).
    #[error(
        "the replication URL in the PBF header points at {host}, a local or private address; \
         the header is untrusted, so pass the server explicitly (--server) to use it"
    )]
    RestrictedHost {
        /// The host, shortened if it is long.
        host: String,
    },

    /// The input PBF cannot be updated as it is: it is not sorted, or it
    /// stores node locations on ways.
    #[error("{} cannot be updated: {reason}", path.display())]
    UnsupportedInput {
        /// The input file.
        path: std::path::PathBuf,
        /// Why, and how to prepare the file.
        reason: std::borrow::Cow<'static, str>,
    },

    /// Reading or writing the PBF failed.
    #[error("OSM data")]
    Osm(#[from] osmic_osm::OsmError),
}

/// Longest piece of remote-controlled text quoted in an error message.
const SNIPPET_CHARS: usize = 64;

/// Longest transport error text kept (library messages can be longer than a
/// quoted value but are still bounded).
pub(crate) const MESSAGE_CHARS: usize = 200;

/// `text` made safe to quote in an error message: control characters removed
/// and the length bounded, with `…` marking a cut.
pub(crate) fn snippet(text: &str) -> String {
    bounded(text, SNIPPET_CHARS)
}

/// [`snippet`] with an explicit limit of `max` characters.
pub(crate) fn bounded(text: &str, max: usize) -> String {
    let mut out: String = text
        .chars()
        .filter(|c| !c.is_control())
        .take(max + 1)
        .collect();
    if out.chars().count() > max {
        out = out.chars().take(max).collect();
        out.push('…');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::snippet;

    #[test]
    fn snippets_are_short_and_printable() {
        assert_eq!(snippet("abc"), "abc");
        assert_eq!(snippet("a\u{1b}[2Jb\r\n"), "a[2Jb");
        let long = "x".repeat(10_000);
        let s = snippet(&long);
        assert_eq!(s.chars().count(), 65);
        assert!(s.ends_with('…'));
        assert_eq!(snippet(&"y".repeat(64)), "y".repeat(64));
    }
}
