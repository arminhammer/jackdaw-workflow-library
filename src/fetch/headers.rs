//! Downloads that send request headers.
//!
//! `gosh-dl` repeats custom headers on every redirect and mirror, so a request that carries a key
//! is made here instead: one resumable stream that follows redirects itself and sends the headers
//! only to the origin (scheme, host and port) of the primary source.

use std::path::Path;
use std::time::Duration;

use reqwest::header::{self, HeaderMap, HeaderName, HeaderValue};
use reqwest::{Client, Response, StatusCode, Url, redirect};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use super::download::{
    EnvHeader, Failure, FetchError, FetchSpec, part_path, remove_if_there, timeout_of,
};

const MAX_REDIRECTS: usize = 10;

/// The headers of a fetch and the only origin that may be sent them.
struct Keys<'a> {
    headers: &'a HeaderMap,
    origin: url::Origin,
}

/// Reads the value of every header in `headers` from the environment.
///
/// Errors name the header or the variable, never a value.
pub(super) fn resolve(headers: &[EnvHeader]) -> Result<HeaderMap, FetchError> {
    let mut map = HeaderMap::new();
    for EnvHeader { name, env } in headers {
        // The parse error says nothing the message does not.
        let name = HeaderName::from_bytes(name.as_bytes())
            .ok()
            .ok_or_else(|| FetchError::invalid(format!("invalid header name: {name:?}")))?;
        let value = std::env::var(env)
            .ok()
            .filter(|v| !v.is_empty())
            .ok_or_else(|| {
                FetchError::fatal(format!(
                    "environment variable {env} is not set, is empty or is not UTF-8"
                ))
            })?;
        // The parse error may quote the value, which is a secret.
        let mut value = HeaderValue::from_str(&value).ok().ok_or_else(|| {
            FetchError::fatal(format!(
                "environment variable {env} does not hold a valid header value"
            ))
        })?;
        value.set_sensitive(true);
        map.append(name, value);
    }
    Ok(map)
}

/// Writes `part` from the first source that delivers it, keeping the bytes received so far beside
/// it for a later call.
pub(super) async fn transfer(
    spec: &FetchSpec,
    headers: &HeaderMap,
    primary: &str,
    mirrors: &[String],
    part: &Path,
) -> Result<(), Failure> {
    let timeout = timeout_of(spec).map_err(Failure::Other)?;
    tokio::time::timeout(timeout, try_sources(spec, headers, primary, mirrors, part))
        .await
        .unwrap_or_else(|elapsed| {
            let what = format!("download timed out after {:.1}s: {primary}", spec.timeout_s);
            Err(Failure::Other(FetchError::retryable_because(what, elapsed)))
        })
}

async fn try_sources(
    spec: &FetchSpec,
    headers: &HeaderMap,
    primary: &str,
    mirrors: &[String],
    part: &Path,
) -> Result<(), Failure> {
    let client = Client::builder()
        // redirects are followed by `get`, which decides who is sent the headers
        .redirect(redirect::Policy::none())
        .referer(false)
        .connect_timeout(Duration::from_secs(30))
        .read_timeout(Duration::from_secs(60))
        // the bytes on disk must be the bytes served, for ranges and checksums
        .no_gzip()
        .no_brotli()
        .no_deflate()
        .no_zstd()
        .user_agent(
            spec.user_agent
                .clone()
                .unwrap_or_else(|| gosh_dl::EngineConfig::default().user_agent),
        )
        .build()
        .map_err(|e| Failure::Other(FetchError::fatal(format!("building HTTP client: {e}"))))?;
    let trusted = Url::parse(primary)
        .map_err(|e| Failure::Other(FetchError::invalid(format!("{primary}: {e}"))))?;
    let keys = Keys {
        headers,
        origin: trusted.origin(),
    };

    let partial = part_path(part);
    let mut failures = Vec::new();
    let mut bad_partial = false;
    for source in std::iter::once(primary).chain(mirrors.iter().map(String::as_str)) {
        let outcome = attempt(spec, &client, &keys, source, &partial).await;
        match outcome {
            Ok(()) => {
                return tokio::fs::rename(&partial, part).await.map_err(|e| {
                    Failure::Other(FetchError::retryable(format!(
                        "moving {} into place: {e}",
                        partial.display()
                    )))
                });
            }
            Err(Failure::BadPartial(err)) => {
                remove_if_there(&partial).await.map_err(Failure::Other)?;
                bad_partial = true;
                failures.push(err);
            }
            Err(Failure::Other(err)) => failures.push(err),
        }
    }

    let retryable = failures.iter().any(FetchError::is_retryable);
    let message = failures
        .iter()
        .map(FetchError::what)
        .collect::<Vec<_>>()
        .join("; ");
    let err = if retryable {
        FetchError::retryable(message)
    } else {
        FetchError::fatal(message)
    };
    Err(if bad_partial {
        Failure::BadPartial(err)
    } else {
        Failure::Other(err)
    })
}

/// Downloads `source` into `partial`, asking only for the bytes after those already there.
async fn attempt(
    spec: &FetchSpec,
    client: &Client,
    keys: &Keys<'_>,
    source: &str,
    partial: &Path,
) -> Result<(), Failure> {
    let offset = tokio::fs::metadata(partial).await.map_or(0, |m| m.len());
    let mut response = get(client, keys, source, offset).await?;
    let status = response.status();
    // the length the file must have once a resumed download is whole
    let mut total = None;
    let append = match status {
        StatusCode::OK => false,
        StatusCode::PARTIAL_CONTENT if offset > 0 => {
            let range = response
                .headers()
                .get(header::CONTENT_RANGE)
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.strip_prefix(&format!("bytes {offset}-")))
                .ok_or_else(|| {
                    Failure::BadPartial(FetchError::retryable(format!(
                        "{source}: the server answered with another range than the one asked for"
                    )))
                })?;
            total = range.rsplit('/').next().and_then(|t| t.parse::<u64>().ok());
            true
        }
        StatusCode::RANGE_NOT_SATISFIABLE if offset > 0 => {
            return Err(Failure::BadPartial(status_error(source, status)));
        }
        _ => return Err(Failure::Other(status_error(source, status))),
    };

    let write_error = |e: std::io::Error| {
        Failure::Other(FetchError::retryable(format!(
            "writing {}: {e}",
            partial.display()
        )))
    };
    let mut file = tokio::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .append(append)
        .truncate(!append)
        .open(partial)
        .await
        .map_err(write_error)?;
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|e| Failure::Other(transport_error(source, e)))?
    {
        file.write_all(&chunk).await.map_err(write_error)?;
        // so that a call cut off by its timeout leaves what it received
        file.flush().await.map_err(write_error)?;
    }
    drop(file);

    if let Some(total) = total {
        let got = tokio::fs::metadata(partial)
            .await
            .map_err(write_error)?
            .len();
        if got != total {
            return Err(Failure::Other(FetchError::retryable(format!(
                "{source}: received {got} of {total} bytes"
            ))));
        }
    }
    if let Some(expected) = &spec.sha256 {
        let actual = sha256_of(partial).await.map_err(write_error)?;
        if !actual.eq_ignore_ascii_case(expected) {
            return Err(Failure::BadPartial(FetchError::fatal(format!(
                "{source}: Checksum verification failed: expected {expected}, got {actual}"
            ))));
        }
    }
    Ok(())
}

/// Sends a `GET` for `source`, following redirects.
///
/// Once a request leaves the trusted origin, no later one in the chain carries the headers.
/// Redirect targets are left out of errors: a server chooses them and can put a key in one.
async fn get(
    client: &Client,
    keys: &Keys<'_>,
    source: &str,
    offset: u64,
) -> Result<Response, Failure> {
    let fail = |what: &str| Failure::Other(FetchError::fatal(format!("{source}: {what}")));
    let mut url = Url::parse(source).map_err(|e| fail(&e.to_string()))?;
    let mut trusted = true;
    for _ in 0..=MAX_REDIRECTS {
        if !matches!(url.scheme(), "http" | "https") {
            return Err(fail("only http and https can be fetched"));
        }
        trusted = trusted && url.origin() == keys.origin;
        let mut headers = if trusted {
            keys.headers.clone()
        } else {
            HeaderMap::new()
        };
        headers.insert(
            header::ACCEPT_ENCODING,
            HeaderValue::from_static("identity"),
        );
        if offset > 0
            && let Ok(range) = HeaderValue::from_str(&format!("bytes={offset}-"))
        {
            headers.insert(header::RANGE, range);
        }
        let response = client
            .get(url.clone())
            .headers(headers)
            .send()
            .await
            .map_err(|e| Failure::Other(transport_error(source, e)))?;
        if !matches!(response.status().as_u16(), 301 | 302 | 303 | 307 | 308) {
            return Ok(response);
        }
        url = response
            .headers()
            .get(header::LOCATION)
            .and_then(|v| v.to_str().ok())
            .and_then(|to| url.join(to).ok())
            .ok_or_else(|| fail("redirect without a usable location"))?;
    }
    Err(fail("too many redirects"))
}

fn status_error(source: &str, status: StatusCode) -> FetchError {
    let message = format!("{source}: HTTP {status}");
    if status.is_server_error()
        || status == StatusCode::REQUEST_TIMEOUT
        || status == StatusCode::TOO_MANY_REQUESTS
    {
        FetchError::retryable(message)
    } else {
        FetchError::fatal(message)
    }
}

/// A network failure, described without the URL it happened on (which may be a redirect target).
fn transport_error(source: &str, error: reqwest::Error) -> FetchError {
    let error = error.without_url();
    let mut message = format!("{source}: {error}");
    let mut cause = std::error::Error::source(&error);
    while let Some(inner) = cause {
        message = format!("{message}: {inner}");
        cause = inner.source();
    }
    FetchError::retryable(message)
}

async fn sha256_of(path: &Path) -> std::io::Result<String> {
    let mut file = tokio::fs::File::open(path).await?;
    let mut hash = Sha256::new();
    let mut buf = vec![0; 64 * 1024];
    loop {
        let n = file.read(&mut buf).await?;
        let Some(read) = buf.get(..n).filter(|r| !r.is_empty()) else {
            return Ok(format!("{:x}", hash.finalize()));
        };
        hash.update(read);
    }
}
