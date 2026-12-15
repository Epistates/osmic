//! Request handlers.
//!
//! Caching policy (see also the crate docs):
//!
//! * Tiles (`200` and `204`): `public, max-age=<cache_max_age>`. The archive
//!   is immutable while the server runs, so an absent tile stays absent and
//!   `204` is cacheable as well.
//! * JSON / HTML / assets: `public, max-age=60`.
//! * Health probes and every `4xx`/`5xx`: `no-store`.

use std::sync::atomic::{AtomicBool, Ordering};

use axum::extract::{Path, Request, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use bytes::Bytes;
use pmtiles::{Compression, TileCoord};
use tokio::sync::Semaphore;
use twox_hash::XxHash3_64;

use osmic_tiles::reader::{DecompressError, MAX_DECOMPRESSED_TILE, decompress_tile};

use crate::archive::{Archive, accepted_extensions};
use crate::http::{
    NO_STORE, SHORT_CACHE, accepts_encoding, if_none_match_hits, is_valid_authority,
};

/// Inflations running at once, at most. Each can reach
/// [`MAX_DECOMPRESSED_TILE`] bytes of memory, so the blocking pool's own
/// limit (hundreds of threads) is far too generous.
pub(crate) fn max_concurrent_inflations() -> usize {
    std::thread::available_parallelism().map_or(4, |n| n.get().max(2))
}

pub(crate) struct AppState {
    pub archive: Archive,
    pub tile_cache_control: HeaderValue,
    /// Content-Security-Policy of the viewer page.
    pub viewer_csp: HeaderValue,
    pub public_url: Option<String>,
    /// Set once shutdown begins so `/readyz` fails and load balancers drain us.
    pub draining: AtomicBool,
    /// Bounds concurrent gzip inflations (see [`max_concurrent_inflations`]).
    pub inflations: Semaphore,
}

/// Failure of a single request. Always rendered with `Cache-Control: no-store`.
#[derive(Debug)]
pub(crate) enum ApiError {
    BadRequest(&'static str),
    NotFound(&'static str),
    /// The tile exists only in an encoding the client does not accept.
    NotAcceptable(&'static str),
    Internal,
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let (status, msg) = match self {
            Self::BadRequest(m) => (StatusCode::BAD_REQUEST, m),
            Self::NotFound(m) => (StatusCode::NOT_FOUND, m),
            Self::NotAcceptable(m) => (StatusCode::NOT_ACCEPTABLE, m),
            Self::Internal => (StatusCode::INTERNAL_SERVER_ERROR, "internal error"),
        };
        (
            status,
            [
                (header::CACHE_CONTROL, NO_STORE),
                (header::CONTENT_TYPE, "text/plain; charset=utf-8"),
            ],
            msg,
        )
            .into_response()
    }
}

fn header_value(s: &str) -> Result<HeaderValue, ApiError> {
    HeaderValue::from_str(s).map_err(|e| {
        tracing::error!(error = %e, value = s, "invalid header value");
        ApiError::Internal
    })
}

/// Parse `{z}`, `{x}` and `{y}`, where `{y}` may carry one of the
/// archive's tile extensions (see [`accepted_extensions`]). Numbers must be
/// plain ASCII digits, so each tile has a single URL (no `+1` or `007`).
fn parse_coord(z: &str, x: &str, y: &str, extensions: &[&str]) -> Result<TileCoord, ApiError> {
    const BAD: ApiError = ApiError::BadRequest("invalid tile coordinates");
    let y = match y.split_once('.') {
        Some((n, ext)) if extensions.contains(&ext) => n,
        Some(_) => return Err(BAD),
        None => y,
    };
    let num = |s: &str| -> Result<u32, ApiError> {
        let canonical = !s.is_empty()
            && s.bytes().all(|b| b.is_ascii_digit())
            && (s == "0" || !s.starts_with('0'));
        if canonical {
            s.parse().map_err(|_| BAD)
        } else {
            Err(BAD)
        }
    };
    let z = u8::try_from(num(z)?).map_err(|_| BAD)?;
    TileCoord::new(z, num(x)?, num(y)?).map_err(|_| BAD)
}

/// `GET /tiles/{z}/{x}/{y}[.{ext}]`
pub(crate) async fn get_tile(
    State(state): State<std::sync::Arc<AppState>>,
    Path((z, x, y)): Path<(String, String, String)>,
    request: Request,
) -> Result<Response, ApiError> {
    let headers = request.headers();
    let archive = &state.archive;
    let coord = parse_coord(&z, &x, &y, accepted_extensions(archive.tile_type))?;
    if coord.z() > archive.max_zoom {
        return Err(ApiError::NotFound("zoom level not available"));
    }

    let raw = archive.reader().get_tile(coord).await.map_err(|e| {
        tracing::error!(z = coord.z(), x = coord.x(), y = coord.y(), error = %e, "tile read failed");
        ApiError::Internal
    })?;
    let Some(raw) = raw else {
        return Ok((
            StatusCode::NO_CONTENT,
            [
                (header::CACHE_CONTROL, state.tile_cache_control.clone()),
                (header::VARY, HeaderValue::from_static("accept-encoding")),
            ],
        )
            .into_response());
    };

    let representation = choose_representation(archive.tile_compression, headers)?;
    // Strong validator over the stored bytes; the identity representation of a
    // compressed tile gets a distinct suffix because its bytes differ.
    let hash = XxHash3_64::oneshot(&raw);
    let etag = match representation {
        Representation::Decompress => format!("\"{hash:016x}-id\""),
        _ => format!("\"{hash:016x}\""),
    };
    let etag = header_value(&etag)?;

    let mut out = HeaderMap::with_capacity(6);
    out.insert(header::CACHE_CONTROL, state.tile_cache_control.clone());
    out.insert(header::VARY, HeaderValue::from_static("accept-encoding"));
    out.insert(header::ETAG, etag.clone());

    if let Ok(etag_str) = etag.to_str()
        && if_none_match_hits(headers, etag_str)
    {
        return Ok((StatusCode::NOT_MODIFIED, out).into_response());
    }

    out.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static(archive.tile_type.content_type()),
    );
    let body = match representation {
        Representation::Identity => raw,
        Representation::Passthrough(enc) => {
            out.insert(header::CONTENT_ENCODING, HeaderValue::from_static(enc));
            raw
        }
        Representation::Decompress => gunzip(raw, &state.inflations).await?,
    };
    Ok((StatusCode::OK, out, body).into_response())
}

enum Representation {
    /// Stored uncompressed; send as is.
    Identity,
    /// Stored compressed with an encoding the client accepts; send as is.
    Passthrough(&'static str),
    /// Stored gzip, client does not accept it; inflate.
    Decompress,
}

fn choose_representation(
    stored: Compression,
    headers: &HeaderMap,
) -> Result<Representation, ApiError> {
    match stored {
        Compression::None => Ok(Representation::Identity),
        Compression::Gzip | Compression::Brotli | Compression::Zstd => {
            let enc = stored.content_encoding().ok_or(ApiError::Internal)?;
            if accepts_encoding(headers, enc) {
                Ok(Representation::Passthrough(enc))
            } else if stored == Compression::Gzip {
                Ok(Representation::Decompress)
            } else {
                Err(ApiError::NotAcceptable(
                    "tiles are only available in an encoding this client does not accept",
                ))
            }
        }
        // Rejected when the archive is opened.
        Compression::Unknown => Err(ApiError::Internal),
    }
}

/// Inflate a gzip tile on the blocking pool, at most
/// [`max_concurrent_inflations`] at a time.
///
/// Always off the async workers: the compressed size says nothing about the
/// output, since a few hundred bytes can inflate to the
/// [`MAX_DECOMPRESSED_TILE`] cap. The hand-off costs microseconds, small
/// next to inflating even a few KiB, and this path only serves clients that
/// do not accept gzip.
async fn gunzip(raw: Bytes, permits: &Semaphore) -> Result<Bytes, ApiError> {
    run_inflate(permits, move || {
        decompress_tile(&raw, Compression::Gzip, MAX_DECOMPRESSED_TILE)
            .map(|tile| Bytes::from(tile.into_owned()))
    })
    .await
    .map_err(|e| {
        tracing::error!(error = %e, "failed to gunzip tile");
        ApiError::Internal
    })
}

/// Run `inflate` on the blocking pool once a permit is free.
async fn run_inflate<T, F>(permits: &Semaphore, inflate: F) -> Result<T, DecompressError>
where
    T: Send + 'static,
    F: FnOnce() -> Result<T, DecompressError> + Send + 'static,
{
    let _permit = permits.acquire().await.map_err(|e| {
        tracing::error!(error = %e, "inflation limiter closed");
        DecompressError::Corrupt(std::io::Error::other("server shutting down"))
    })?;
    tokio::task::spawn_blocking(inflate)
        .await
        .unwrap_or_else(|e| {
            tracing::error!(error = %e, "decompression task failed");
            Err(DecompressError::Corrupt(std::io::Error::other(
                "decompression task failed",
            )))
        })
}

/// Static JSON-ish response with the short cache policy.
fn document(content_type: &'static str, body: impl Into<axum::body::Body>) -> Response {
    (
        StatusCode::OK,
        [
            (header::CONTENT_TYPE, content_type),
            (header::CACHE_CONTROL, SHORT_CACHE),
        ],
        body.into(),
    )
        .into_response()
}

/// `GET /metadata` -- raw PMTiles metadata.
pub(crate) async fn get_metadata(State(state): State<std::sync::Arc<AppState>>) -> Response {
    document("application/json", state.archive.metadata.clone())
}

/// Determine the externally visible base URL (no trailing slash).
fn base_url(state: &AppState, headers: &HeaderMap, uri: &Uri) -> Result<String, ApiError> {
    if let Some(url) = &state.public_url {
        return Ok(url.clone());
    }
    let host = match headers.get(header::HOST) {
        Some(v) => v
            .to_str()
            .map_err(|_| ApiError::BadRequest("invalid Host header"))?,
        None => uri
            .authority()
            .map(|a| a.as_str())
            .ok_or(ApiError::BadRequest("missing Host header"))?,
    };
    if !is_valid_authority(host) {
        return Err(ApiError::BadRequest("invalid Host header"));
    }
    // The scheme cannot be learned safely from request headers; deployments
    // behind a TLS terminator should configure `public_url`.
    Ok(format!("http://{host}"))
}

fn with_vary_host(state: &AppState, mut res: Response) -> Response {
    if state.public_url.is_none() {
        res.headers_mut()
            .insert(header::VARY, HeaderValue::from_static("host"));
    }
    res
}

/// `GET /tiles.json` -- TileJSON 3.0.0.
pub(crate) async fn get_tilejson(
    State(state): State<std::sync::Arc<AppState>>,
    request: Request,
) -> Result<Response, ApiError> {
    let base = base_url(&state, request.headers(), request.uri())?;
    let res = document("application/json", state.archive.tilejson(&base));
    Ok(with_vary_host(&state, res))
}

/// `GET /style.json` -- MapLibre style referencing `/tiles.json`.
pub(crate) async fn get_style(
    State(state): State<std::sync::Arc<AppState>>,
    request: Request,
) -> Result<Response, ApiError> {
    let base = base_url(&state, request.headers(), request.uri())?;
    let res = document("application/json", state.archive.style(&base));
    Ok(with_vary_host(&state, res))
}

/// `GET /` -- embedded MapLibre viewer.
pub(crate) async fn get_viewer(State(state): State<std::sync::Arc<AppState>>) -> Response {
    let mut res = document(
        "text/html; charset=utf-8",
        state.archive.viewer_html.clone(),
    );
    res.headers_mut()
        .insert(header::CONTENT_SECURITY_POLICY, state.viewer_csp.clone());
    res
}

/// `GET /viewer.js`
pub(crate) async fn get_viewer_js() -> Response {
    document(
        "text/javascript; charset=utf-8",
        include_str!("../assets/viewer.js"),
    )
}

/// `GET /viewer.css`
pub(crate) async fn get_viewer_css() -> Response {
    document(
        "text/css; charset=utf-8",
        include_str!("../assets/viewer.css"),
    )
}

/// `GET /healthz` -- liveness.
pub(crate) async fn healthz() -> Response {
    ([(header::CACHE_CONTROL, NO_STORE)], "ok").into_response()
}

/// `GET /readyz` -- readiness. The archive header and metadata were read
/// successfully when the server was opened; readiness fails while draining.
pub(crate) async fn readyz(State(state): State<std::sync::Arc<AppState>>) -> Response {
    let (status, body) = if state.draining.load(Ordering::Acquire) {
        (StatusCode::SERVICE_UNAVAILABLE, "shutting down")
    } else {
        (StatusCode::OK, "ready")
    };
    (status, [(header::CACHE_CONTROL, NO_STORE)], body).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(flavor = "current_thread")]
    async fn small_gzip_tiles_are_not_inflated_on_the_async_worker() {
        let worker = std::thread::current().id();
        let permits = Semaphore::new(1);
        let ran_on = run_inflate(&permits, || Ok(std::thread::current().id()))
            .await
            .expect("ran");
        assert_ne!(ran_on, worker);
        assert_eq!(permits.available_permits(), 1, "permit released");
    }

    #[tokio::test]
    async fn gunzip_round_trips_and_rejects_garbage() {
        use std::io::Write;
        let permits = Semaphore::new(1);
        let gz = |data: &[u8]| {
            let mut e = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
            e.write_all(data).expect("write");
            Bytes::from(e.finish().expect("finish"))
        };
        assert_eq!(gunzip(gz(b"tile"), &permits).await.expect("ok"), "tile");
        assert!(
            gunzip(Bytes::from_static(b"not gzip"), &permits)
                .await
                .is_err()
        );
    }
}
