//! `wasi:http` transport for the StonyPerms API client.
//!
//! Pumpkin 0.3.x links WASI 0.3 (`wasmtime_wasi::p3`), so the plugin is built
//! for `wasm32-wasip3`. `wstd` selects its p3 implementation from the target
//! environment and gives us streaming bodies, which also makes SSE possible.

use std::time::Duration;

use stonyperms_core::api::{BoxFuture, HttpRequest, HttpResponse, Transport};
use stonyperms_core::{Error, Result};
#[cfg(target_os = "wasi")]
use wstd::future::FutureExt;
#[cfg(target_os = "wasi")]
use wstd::http::{Body, BodyExt, Client, Request};

/// Maximum response body size buffered by [`WasiTransport::send`] (16 MiB).
#[cfg(target_os = "wasi")]
pub const MAX_RESPONSE_BODY_BYTES: usize = 16 << 20;

/// Connect timeout for ephemeral `SP1E` paste relay requests.
#[cfg(target_os = "wasi")]
pub const PASTE_CONNECT_TIMEOUT: Duration = Duration::from_secs(4);

/// Request timeout for ephemeral `SP1E` paste relay requests.
pub const PASTE_REQUEST_TIMEOUT: Duration = Duration::from_secs(8);

/// Timeout for best-effort `DELETE /v1/pastes/{id}` cleanup after applying edits.
pub const PASTE_DELETE_TIMEOUT: Duration = Duration::from_secs(3);

/// Maximum JSON response body buffered from `POST /v1/pastes` (64 KiB).
pub const MAX_PASTE_UPLOAD_RESPONSE_BYTES: usize = 64 << 10;

/// Returns a timeout error if `elapsed >= timeout`, enforcing total wall-clock body budgets.
#[cfg_attr(not(any(target_os = "wasi", test)), allow(dead_code))]
fn check_wall_clock_deadline(elapsed: Duration, timeout: Duration) -> Result<()> {
    if elapsed >= timeout {
        return Err(Error::Transport(format!(
            "paste relay response timed out after {timeout:?}"
        )));
    }
    Ok(())
}

/// Checks an optional `Content-Length` header value against `max` to fail fast before reading.
#[cfg_attr(not(any(target_os = "wasi", test)), allow(dead_code))]
fn check_content_length_cap(content_length: Option<&str>, max: usize) -> Result<()> {
    if let Some(raw) = content_length
        && let Ok(len) = raw.trim().parse::<u64>()
        && len > max as u64
    {
        return Err(Error::Transport(format!(
            "response Content-Length {len} exceeded {max} bytes"
        )));
    }
    Ok(())
}

/// Appends `chunk` to `buf`, failing before allocation if the total would exceed `max`.
#[cfg_attr(not(any(target_os = "wasi", test)), allow(dead_code))]
fn append_bounded(buf: &mut Vec<u8>, chunk: &[u8], max: usize) -> Result<()> {
    if buf.len().saturating_add(chunk.len()) > max {
        return Err(Error::Transport(format!(
            "response body exceeded {max} bytes"
        )));
    }
    buf.extend_from_slice(chunk);
    Ok(())
}

/// WASI HTTP transport used inside the Pumpkin component.
#[derive(Clone, Debug)]
pub struct WasiTransport {
    connect_timeout: Duration,
    request_timeout: Duration,
}

impl WasiTransport {
    /// Creates a transport with the configured connect and first-byte timeouts.
    #[must_use]
    pub fn new(connect_timeout: Duration, request_timeout: Duration) -> Self {
        Self {
            connect_timeout,
            request_timeout,
        }
    }
}

/// Builds the client with the configured connect timeout and an explicit first-byte timeout.
///
/// Ordinary requests use `request_timeout`, while a streaming read uses its own (bounded)
/// deadline: an SSE poll must stop waiting for the response headers inside the event read
/// budget instead of holding dispatch for the full request timeout.
#[cfg(target_os = "wasi")]
fn build_client(transport: &WasiTransport, first_byte_timeout: Duration) -> Client {
    let mut client = Client::new();
    client.set_connect_timeout(transport.connect_timeout);
    client.set_first_byte_timeout(first_byte_timeout.max(Duration::from_millis(1)));
    client
}

/// Converts a client-level request into a `wstd` request.
#[cfg(target_os = "wasi")]
fn build_request(request: HttpRequest) -> Result<Request<Body>> {
    let mut builder = Request::builder().method(request.method).uri(request.url);
    for (name, value) in &request.headers {
        builder = builder.header(name, value);
    }
    let body = request.body.map(Body::from).unwrap_or_else(Body::empty);
    builder
        .body(body)
        .map_err(|error| Error::Transport(error.to_string()))
}

#[cfg(target_os = "wasi")]
impl Transport for WasiTransport {
    fn send<'a>(&'a self, request: HttpRequest) -> BoxFuture<'a, Result<HttpResponse>> {
        Box::pin(async move {
            let request = build_request(request)?;
            let mut client = build_client(self, self.request_timeout);
            client.set_between_bytes_timeout(self.request_timeout);
            let response = client
                .send(request)
                .await
                .map_err(|error| Error::Transport(error.to_string()))?;

            let status = response.status().as_u16();
            let mut headers = std::collections::BTreeMap::new();
            for (name, value) in response.headers().iter() {
                headers.insert(
                    name.as_str().to_ascii_lowercase(),
                    String::from_utf8_lossy(value.as_bytes()).into_owned(),
                );
            }
            let mut body_stream = response.into_body();
            let mut body = Vec::new();
            while let Some(frame) = body_stream.frame().await {
                let frame = frame.map_err(|error| Error::Transport(error.to_string()))?;
                if let Some(data) = frame.data_ref() {
                    append_bounded(&mut body, data, MAX_RESPONSE_BODY_BYTES)?;
                }
            }
            Ok(HttpResponse {
                status,
                headers,
                body,
            })
        })
    }

    fn stream<'a>(
        &'a self,
        request: HttpRequest,
        deadline: Duration,
        sink: &'a mut (dyn FnMut(&[u8]) -> bool + Send),
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            let request = build_request(request)?;
            // The caller bounds the read, so the transport bounds it too: a body
            // that stops producing bytes must not keep this request alive, or the
            // plugin would hold a response across host ticks. One millisecond is
            // the smallest value the option accepts as a real timeout.
            let mut client = build_client(self, deadline);
            client.set_between_bytes_timeout(deadline);
            let response = client
                .send(request)
                .await
                .map_err(|error| Error::Transport(error.to_string()))?;
            let status = response.status().as_u16();
            if !(200..300).contains(&status) {
                return Err(Error::api(
                    status,
                    "stream_rejected",
                    "Gate refused the event stream",
                ));
            }
            let mut body = response.into_body();
            while let Some(frame) = body.frame().await {
                let frame = frame.map_err(|error| Error::Transport(error.to_string()))?;
                if let Some(data) = frame.data_ref()
                    && !sink(data)
                {
                    return Ok(());
                }
            }
            Ok(())
        })
    }
}

#[cfg(not(target_os = "wasi"))]
impl Transport for WasiTransport {
    fn send<'a>(&'a self, _request: HttpRequest) -> BoxFuture<'a, Result<HttpResponse>> {
        let _ = (self.connect_timeout, self.request_timeout);
        Box::pin(async move {
            Err(Error::Transport(
                "WASI HTTP is only available in the wasm32-wasip3 component".to_owned(),
            ))
        })
    }

    fn stream<'a>(
        &'a self,
        _request: HttpRequest,
        deadline: Duration,
        _sink: &'a mut (dyn FnMut(&[u8]) -> bool + Send),
    ) -> BoxFuture<'a, Result<()>> {
        let _ = (self.connect_timeout, self.request_timeout, deadline);
        Box::pin(async move {
            Err(Error::Transport(
                "WASI HTTP is only available in the wasm32-wasip3 component".to_owned(),
            ))
        })
    }
}

/// Sends a raw binary HTTP request without following redirects and caps the buffered response body.
#[cfg(target_os = "wasi")]
async fn send_binary_capped(
    method: &str,
    url: &str,
    body: Option<Vec<u8>>,
    content_type: Option<&str>,
    accept: &str,
    timeout: Duration,
    max_response_bytes: usize,
) -> Result<(u16, Vec<u8>)> {
    let mut builder = Request::builder()
        .method(method)
        .uri(url)
        .header("Accept", accept)
        .header("Cache-Control", "no-store");
    if let Some(ct) = content_type {
        builder = builder.header("Content-Type", ct);
    }
    let request = builder
        .body(body.map(Body::from).unwrap_or_else(Body::empty))
        .map_err(|error| Error::Transport(error.to_string()))?;

    let effective_timeout = timeout.max(Duration::from_millis(1));
    let started = wstd::time::Instant::now();
    let deadline = started + wstd::time::Duration::from(effective_timeout);

    let mut client = Client::new();
    client.set_connect_timeout(PASTE_CONNECT_TIMEOUT.min(effective_timeout));
    client.set_first_byte_timeout(effective_timeout);
    client.set_between_bytes_timeout(effective_timeout);
    let response = client
        .send(request)
        .timeout(deadline)
        .await
        .map_err(|_| {
            Error::Transport(format!(
                "paste relay request timed out after {effective_timeout:?}"
            ))
        })?
        .map_err(|error| Error::Transport(error.to_string()))?;

    let status = response.status().as_u16();
    // Never buffer or follow upstream 3xx redirect bodies; let callers map status cleanly.
    if (300..400).contains(&status) {
        return Ok((status, Vec::new()));
    }
    let content_length = response
        .headers()
        .get("content-length")
        .and_then(|value| value.to_str().ok());
    check_content_length_cap(content_length, max_response_bytes)?;

    let mut body_stream = response.into_body();
    let mut out = Vec::new();
    loop {
        check_wall_clock_deadline(started.elapsed().into(), effective_timeout)?;
        let next = body_stream.frame().timeout(deadline).await.map_err(|_| {
            Error::Transport(format!(
                "paste relay response body timed out after {effective_timeout:?}"
            ))
        })?;
        let Some(frame) = next else {
            break;
        };
        let frame = frame.map_err(|error| Error::Transport(error.to_string()))?;
        if let Some(data) = frame.data_ref() {
            append_bounded(&mut out, data, max_response_bytes)?;
        }
    }
    Ok((status, out))
}

/// Issues a `POST` with raw binary bytes without following redirects.
#[cfg(target_os = "wasi")]
pub async fn post_binary(
    url: &str,
    body: Vec<u8>,
    content_type: &str,
    timeout: Duration,
    max_response_bytes: usize,
) -> Result<(u16, Vec<u8>)> {
    send_binary_capped(
        "POST",
        url,
        Some(body),
        Some(content_type),
        "application/json",
        timeout,
        max_response_bytes,
    )
    .await
}

/// Issues a `GET` for raw binary bytes without following redirects, capping buffered body at `max_bytes`.
#[cfg(target_os = "wasi")]
pub async fn get_binary_capped(
    url: &str,
    timeout: Duration,
    max_bytes: usize,
) -> Result<(u16, Vec<u8>)> {
    send_binary_capped(
        "GET",
        url,
        None,
        None,
        "application/octet-stream",
        timeout,
        max_bytes,
    )
    .await
}

/// Issues a best-effort `DELETE` without following redirects and returns the HTTP status.
#[cfg(target_os = "wasi")]
pub async fn delete_best_effort(url: &str, timeout: Duration) -> Result<u16> {
    let (status, _) = send_binary_capped("DELETE", url, None, None, "*/*", timeout, 4096).await?;
    Ok(status)
}

/// Host stub for `POST` binary requests (WASI HTTP is only available in the component build).
#[cfg(not(target_os = "wasi"))]
pub async fn post_binary(
    _url: &str,
    _body: Vec<u8>,
    _content_type: &str,
    _timeout: Duration,
    _max_response_bytes: usize,
) -> Result<(u16, Vec<u8>)> {
    Err(Error::Transport(
        "WASI HTTP is only available in the wasm32-wasip3 component".to_owned(),
    ))
}

/// Host stub for capped `GET` binary requests (WASI HTTP is only available in the component build).
#[cfg(not(target_os = "wasi"))]
pub async fn get_binary_capped(
    _url: &str,
    _timeout: Duration,
    _max_bytes: usize,
) -> Result<(u16, Vec<u8>)> {
    Err(Error::Transport(
        "WASI HTTP is only available in the wasm32-wasip3 component".to_owned(),
    ))
}

/// Host stub for best-effort `DELETE` requests (WASI HTTP is only available in the component build).
#[cfg(not(target_os = "wasi"))]
pub async fn delete_best_effort(_url: &str, _timeout: Duration) -> Result<u16> {
    Err(Error::Transport(
        "WASI HTTP is only available in the wasm32-wasip3 component".to_owned(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn response_body_append_enforces_cap() {
        let mut buf = Vec::new();
        assert!(append_bounded(&mut buf, b"hello", 10).is_ok());
        assert!(append_bounded(&mut buf, b"world!", 10).is_err());
        assert_eq!(buf, b"hello");
        assert!(append_bounded(&mut buf, b"world", 10).is_ok());
        assert_eq!(buf, b"helloworld");
    }

    #[test]
    fn content_length_cap_rejects_oversized_responses() {
        assert!(check_content_length_cap(None, 1024).is_ok());
        assert!(check_content_length_cap(Some("1024"), 1024).is_ok());
        assert!(check_content_length_cap(Some("1025"), 1024).is_err());
        assert!(check_content_length_cap(Some("invalid"), 1024).is_ok());
    }

    #[test]
    fn wall_clock_deadline_fails_at_or_past_budget() {
        assert!(check_wall_clock_deadline(Duration::from_secs(0), Duration::from_secs(8)).is_ok());
        assert!(check_wall_clock_deadline(Duration::from_secs(7), Duration::from_secs(8)).is_ok());
        assert!(check_wall_clock_deadline(Duration::from_secs(8), Duration::from_secs(8)).is_err());
        assert!(check_wall_clock_deadline(Duration::from_secs(9), Duration::from_secs(8)).is_err());
    }
}
