//! HTTP access to an OSM replication server.
//!
//! - HTTPS is required unless explicitly allowed (a man-in-the-middle could
//!   otherwise feed arbitrary edits into the dataset).
//! - Connect and overall timeouts bound every request.
//! - Response bodies are size-limited.
//! - Transient failures (I/O errors, timeouts, refused or dropped
//!   connections, 5xx and 429 responses) are retried with exponential
//!   backoff. Permanent ones (TLS, DNS, redirect and protocol errors,
//!   other statuses) fail at once. A 404 for the next diff means "not
//!   published yet", not an error.

use std::thread::sleep;
use std::time::Duration;

use tracing::{debug, warn};

use crate::error::{MESSAGE_CHARS, ReplError, bounded, snippet};
use crate::state::{ReplicationState, sequence_path};

/// Client settings.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct ClientOptions {
    /// Accept `http://` base URLs and redirects; HTTPS only otherwise.
    pub allow_http: bool,
    /// Time limit for establishing a connection.
    pub connect_timeout: Duration,
    /// Overall time limit for one request, body included.
    pub request_timeout: Duration,
    /// Maximum size of one downloaded (compressed) diff.
    pub max_diff_bytes: u64,
    /// Attempts per request for transient failures.
    pub attempts: u32,
    /// Delay before the first retry; doubles each time.
    pub retry_delay: Duration,
    /// Accept a replication URL taken from the PBF header even if its host
    /// is `localhost` or a loopback, private or link-local address. Off by
    /// default: the header is untrusted, and such a URL could make the tool
    /// reach an internal service. A server named explicitly through
    /// [`UpdateOptions::server`](crate::UpdateOptions::server) is never
    /// restricted.
    pub allow_local_hosts: bool,
}

impl Default for ClientOptions {
    fn default() -> Self {
        Self {
            allow_http: false,
            connect_timeout: Duration::from_secs(15),
            request_timeout: Duration::from_secs(300),
            max_diff_bytes: 1 << 30,
            attempts: 4,
            retry_delay: Duration::from_secs(2),
            allow_local_hosts: false,
        }
    }
}

impl ClientOptions {
    /// Allow plain-HTTP servers (not recommended).
    #[must_use]
    pub fn allow_http(mut self, allow: bool) -> Self {
        self.allow_http = allow;
        self
    }

    /// Accept header-supplied URLs with local or private hosts.
    #[must_use]
    pub fn allow_local_hosts(mut self, allow: bool) -> Self {
        self.allow_local_hosts = allow;
        self
    }

    /// Overall time limit for one request.
    #[must_use]
    pub fn request_timeout(mut self, timeout: Duration) -> Self {
        self.request_timeout = timeout;
        self
    }

    /// Largest (compressed) diff accepted.
    #[must_use]
    pub fn max_diff_bytes(mut self, bytes: u64) -> Self {
        self.max_diff_bytes = bytes;
        self
    }

    /// Attempts per request for transient failures.
    #[must_use]
    pub fn attempts(mut self, attempts: u32) -> Self {
        self.attempts = attempts;
        self
    }
}

/// Whether retrying could help: the network or server misbehaved, as
/// opposed to a request that is wrong however often it is sent (TLS or DNS
/// failure, a refused redirect, a protocol violation).
fn is_transient(e: &ureq::Error) -> bool {
    use std::io::ErrorKind::{
        BrokenPipe, ConnectionAborted, ConnectionRefused, ConnectionReset, Interrupted,
        NotConnected, TimedOut, UnexpectedEof, WouldBlock,
    };
    match e {
        ureq::Error::Timeout(_) | ureq::Error::ConnectionFailed => true,
        ureq::Error::Io(io) => matches!(
            io.kind(),
            BrokenPipe
                | ConnectionAborted
                | ConnectionRefused
                | ConnectionReset
                | Interrupted
                | NotConnected
                | TimedOut
                | UnexpectedEof
                | WouldBlock
        ),
        _ => false,
    }
}

/// Refuse a URL whose host is `localhost`, or an IP address that is not
/// publicly routable: loopback, private, link-local, unique-local,
/// unspecified, shared (carrier-grade NAT), multicast, reserved and the like.
///
/// This is for URLs from untrusted input such as a PBF header. Numeric hosts
/// in every spelling the system resolver accepts (`2130706433`, `0x7f.1`,
/// `[::ffff:127.0.0.1]`) are decoded first. Names are not resolved, so a DNS
/// name that points at a private address is not caught.
///
/// # Errors
///
/// [`ReplError::RestrictedHost`] for a refused host.
pub fn check_public_host(url: &str) -> Result<(), ReplError> {
    let host = url_host(url);
    if host_is_restricted(&host) {
        return Err(ReplError::RestrictedHost {
            host: snippet(&host),
        });
    }
    Ok(())
}

/// The host of `url`, lower-case, without port, userinfo or IPv6 brackets.
fn url_host(url: &str) -> String {
    let rest = url.split_once("://").map_or(url, |(_, rest)| rest);
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    let authority = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
    let host = if let Some(v6) = authority.strip_prefix('[') {
        v6.split(']').next().unwrap_or_default()
    } else {
        authority.split(':').next().unwrap_or_default()
    };
    host.to_ascii_lowercase()
}

fn host_is_restricted(host: &str) -> bool {
    let name = host.trim_end_matches('.');
    if name.is_empty() || name == "localhost" || name.ends_with(".localhost") {
        return true;
    }
    if let Ok(ip) = name.parse::<std::net::IpAddr>() {
        return ip_is_restricted(ip);
    }
    // The resolver also accepts IPv4 as 1-4 numbers in decimal, octal or hex.
    // Anything that starts like one of those but does not parse is refused.
    if name
        .split('.')
        .all(|p| p.starts_with(|c: char| c.is_ascii_digit()))
    {
        return parse_inet_aton(name).is_none_or(|v4| ip_is_restricted(v4.into()));
    }
    false
}

/// Parse `a`, `a.b`, `a.b.c` or `a.b.c.d` the way `inet_aton` does: each part
/// decimal, octal (leading `0`) or hex (`0x`), the last filling the remaining
/// bytes.
fn parse_inet_aton(s: &str) -> Option<std::net::Ipv4Addr> {
    let parts: Vec<&str> = s.split('.').collect();
    if parts.len() > 4 {
        return None;
    }
    let mut nums = Vec::with_capacity(parts.len());
    for p in &parts {
        let n = if let Some(hex) = p.strip_prefix("0x") {
            u64::from_str_radix(hex, 16).ok()?
        } else if p.len() > 1 && p.starts_with('0') {
            u64::from_str_radix(&p[1..], 8).ok()?
        } else {
            p.parse::<u64>().ok()?
        };
        nums.push(n);
    }
    let (last, init) = nums.split_last()?;
    let mut addr: u64 = 0;
    for (i, n) in init.iter().enumerate() {
        if *n > 0xff {
            return None;
        }
        addr |= n << (8 * (3 - i));
    }
    let room = 8 * (4 - init.len());
    if room < 32 && *last >= 1u64 << room {
        return None;
    }
    if *last > u64::from(u32::MAX) {
        return None;
    }
    u32::try_from(addr | last)
        .ok()
        .map(std::net::Ipv4Addr::from)
}

fn ip_is_restricted(ip: std::net::IpAddr) -> bool {
    use std::net::IpAddr;
    match ip {
        IpAddr::V4(v4) => ipv4_is_restricted(v4),
        IpAddr::V6(v6) => {
            let s = v6.segments();
            // Addresses that embed an IPv4 one: ::ffff:a.b.c.d (mapped),
            // ::a.b.c.d (compatible) and 64:ff9b::a.b.c.d (NAT64).
            let embedded = match s {
                [0, 0, 0, 0, 0, 0xffff, ..]
                | [0, 0, 0, 0, 0, 0, ..]
                | [0x64, 0xff9b, 0, 0, 0, 0, ..] => {
                    let o = v6.octets();
                    Some(std::net::Ipv4Addr::new(o[12], o[13], o[14], o[15]))
                }
                _ => None,
            };
            if let Some(v4) = embedded {
                return ipv4_is_restricted(v4);
            }
            v6.is_loopback()
                || v6.is_unspecified()
                || v6.is_multicast()
                || (s[0] & 0xfe00) == 0xfc00 // unique local fc00::/7
                || (s[0] & 0xffc0) == 0xfe80 // link local fe80::/10
                || (s[0] & 0xffc0) == 0xfec0 // site local fec0::/10 (deprecated)
                || (s[0] == 0x2001 && s[1] == 0x0db8) // documentation
        }
    }
}

fn ipv4_is_restricted(v4: std::net::Ipv4Addr) -> bool {
    let o = v4.octets();
    v4.is_loopback()
        || v4.is_private()
        || v4.is_link_local()
        || v4.is_unspecified()
        || v4.is_broadcast()
        || v4.is_multicast()
        || v4.is_documentation()
        || o[0] == 0 // 0.0.0.0/8 "this network"
        || (o[0] == 100 && (o[1] & 0xc0) == 64) // 100.64.0.0/10 shared
        || (o[0] == 192 && o[1] == 0 && o[2] == 0) // 192.0.0.0/24 IETF protocol
        || (o[0] == 198 && (o[1] & 0xfe) == 18) // 198.18.0.0/15 benchmarking
        || o[0] >= 240 // 240.0.0.0/4 reserved
}

/// A replication server.
pub struct ReplicationClient {
    base_url: String,
    agent: ureq::Agent,
    options: ClientOptions,
}

enum Fetch {
    Found(Vec<u8>),
    NotFound,
}

impl ReplicationClient {
    /// A client for the replication directory at `base_url` (the directory
    /// holding `state.txt`; a trailing `/` is ignored). No request is made.
    ///
    /// # Errors
    ///
    /// [`ReplError::InsecureUrl`] if `base_url` is not `https://` (or `http://`
    /// with [`ClientOptions::allow_http`]); [`ReplError::UrlCredentials`] if
    /// it contains `user:password@`, which would end up in the header of
    /// every PBF written from this server's state.
    pub fn new(base_url: &str, options: ClientOptions) -> Result<Self, ReplError> {
        let lower = base_url.to_ascii_lowercase();
        let authority = lower
            .split_once("://")
            .map_or("", |(_, rest)| rest)
            .split(['/', '?', '#'])
            .next()
            .unwrap_or_default();
        if authority.contains('@') {
            return Err(ReplError::UrlCredentials);
        }
        if !(lower.starts_with("https://") || (options.allow_http && lower.starts_with("http://")))
        {
            return Err(ReplError::InsecureUrl {
                url: snippet(base_url),
            });
        }
        let agent = ureq::Agent::config_builder()
            .https_only(!options.allow_http)
            .timeout_connect(Some(options.connect_timeout))
            .timeout_global(Some(options.request_timeout))
            .max_redirects(5)
            .http_status_as_error(false)
            .user_agent(concat!("osmic/", env!("CARGO_PKG_VERSION")))
            .build()
            .new_agent();
        Ok(Self {
            base_url: base_url.trim_end_matches('/').to_string(),
            agent,
            options,
        })
    }

    /// The replication directory URL, without a trailing `/`.
    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    fn fetch(&self, url: &str, limit: u64) -> Result<Fetch, ReplError> {
        let mut delay = self.options.retry_delay;
        let attempts = self.options.attempts.max(1);
        for attempt in 1..=attempts {
            debug!(url, attempt, "GET");
            // Diffs are already gzip files; ask servers not to wrap them in a
            // transfer encoding as well (both forms are accepted anyway).
            let request = self.agent.get(url).header("Accept-Encoding", "identity");
            // `Err((message, transient))`: only transient failures retry.
            let outcome: Result<(), (String, bool)> = match request.call() {
                Ok(mut resp) => {
                    let status = resp.status().as_u16();
                    match status {
                        200 => match resp.body_mut().with_config().limit(limit).read_to_vec() {
                            Ok(bytes) => return Ok(Fetch::Found(bytes)),
                            Err(ureq::Error::BodyExceedsLimit(_)) => {
                                return Err(ReplError::TooLarge {
                                    what: "download",
                                    limit,
                                });
                            }
                            Err(e) => {
                                Err((bounded(&e.to_string(), MESSAGE_CHARS), is_transient(&e)))
                            }
                        },
                        404 => return Ok(Fetch::NotFound),
                        500..=599 | 429 => Err((format!("HTTP {status}"), true)),
                        _ => {
                            return Err(ReplError::Http {
                                url: url.to_string(),
                                message: format!("HTTP {status}"),
                            });
                        }
                    }
                }
                Err(e) => Err((bounded(&e.to_string(), MESSAGE_CHARS), is_transient(&e))),
            };
            if let Err((message, transient)) = outcome {
                if !transient || attempt == attempts {
                    return Err(ReplError::Http {
                        url: url.to_string(),
                        message,
                    });
                }
                warn!(url, attempt, error = %message, retry_in = ?delay, "replication request failed; retrying");
                sleep(delay);
                delay = delay.saturating_mul(2);
            }
        }
        unreachable!("loop returns on the last attempt")
    }

    /// The server's newest state.
    ///
    /// # Errors
    ///
    /// [`ReplError::Http`] if the request fails after retries, is rejected,
    /// or finds no `state.txt`; [`ReplError::TooLarge`] for a response over
    /// 64 KiB; [`ReplError::State`] if the file has no valid sequence number.
    pub fn latest_state(&self) -> Result<ReplicationState, ReplError> {
        let url = format!("{}/state.txt", self.base_url);
        match self.fetch(&url, 64 << 10)? {
            Fetch::Found(bytes) => {
                ReplicationState::parse_state_txt(&String::from_utf8_lossy(&bytes), &self.base_url)
            }
            Fetch::NotFound => Err(ReplError::Http {
                url,
                message: "no state.txt (is this a replication directory?)".into(),
            }),
        }
    }

    /// The state for a given sequence, if published.
    ///
    /// # Errors
    ///
    /// As for [`ReplicationClient::latest_state`], except that a missing
    /// file is `Ok(None)`; also [`ReplError::State`] for a sequence above
    /// 999 999 999.
    pub fn state(&self, sequence: u64) -> Result<Option<ReplicationState>, ReplError> {
        let url = format!("{}/{}.state.txt", self.base_url, sequence_path(sequence)?);
        match self.fetch(&url, 64 << 10)? {
            Fetch::Found(bytes) => Ok(Some(ReplicationState::parse_state_txt(
                &String::from_utf8_lossy(&bytes),
                &self.base_url,
            )?)),
            Fetch::NotFound => Ok(None),
        }
    }

    /// The gzipped diff for `sequence`, or `None` if not yet published.
    ///
    /// The body is not validated. It is usually gzip, but plain XML when the
    /// server added a gzip content encoding on top;
    /// [`parse_osc_auto_with`](crate::osc::parse_osc_auto_with) accepts
    /// either.
    ///
    /// # Errors
    ///
    /// [`ReplError::State`] for a sequence above 999 999 999;
    /// [`ReplError::Http`] if the request fails after retries or is
    /// rejected; [`ReplError::TooLarge`] for a body over
    /// [`ClientOptions::max_diff_bytes`].
    pub fn diff(&self, sequence: u64) -> Result<Option<Vec<u8>>, ReplError> {
        let url = format!("{}/{}.osc.gz", self.base_url, sequence_path(sequence)?);
        Ok(match self.fetch(&url, self.options.max_diff_bytes)? {
            Fetch::Found(bytes) => Some(bytes),
            Fetch::NotFound => None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_and_private_hosts_are_restricted() {
        for url in [
            "https://localhost/x",
            "https://LOCALHOST./x",
            "https://api.localhost:8443/x",
            "https://127.0.0.1/x",
            "https://127.1/x",
            "https://2130706433/x",
            "https://0x7f.0.0.1/x",
            "https://0177.0.0.1/x",
            "https://10.0.0.1:8080/x",
            "https://172.16.5.4/x",
            "https://192.168.1.1/x",
            "https://169.254.169.254/latest/meta-data",
            "https://0.0.0.0/x",
            "https://100.64.0.1/x",
            "https://224.0.0.1/x",
            "https://255.255.255.255/x",
            "https://[::1]/x",
            "https://[::]:80/x",
            "https://[::ffff:127.0.0.1]/x",
            "https://[::ffff:10.0.0.1]/x",
            "https://[64:ff9b::a00:1]/x",
            "https://[fd00::1]/x",
            "https://[fe80::1]/x",
            "https://user@127.0.0.1/x",
            "https://1.2.3.4.5/x",
            "https://08.0.0.1/x",
        ] {
            assert!(
                matches!(
                    check_public_host(url),
                    Err(ReplError::RestrictedHost { .. })
                ),
                "{url} should be refused"
            );
        }
    }

    #[test]
    fn public_hosts_are_accepted() {
        for url in [
            "https://planet.openstreetmap.org/replication/minute/",
            "https://download.geofabrik.de/europe/monaco-updates",
            "https://8.8.8.8/x",
            "https://[2606:4700::1111]/x",
            "https://example.com:8443/x",
            "https://1password.example.com/x",
            "https://notlocalhost/x",
        ] {
            assert!(check_public_host(url).is_ok(), "{url} should be accepted");
        }
    }
}
