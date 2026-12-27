//! `wasi:http` transport for the StonyPerms API client.
//!
//! Pumpkin 0.3.x links WASI 0.3 (`wasmtime_wasi::p3`), so the plugin is built
//! for `wasm32-wasip3`. `wstd` selects its p3 implementation from the target
//! environment and gives us streaming bodies, which also makes SSE possible.

use std::time::Duration;

use stonyperms_core::api::{BoxFuture, HttpRequest, HttpResponse, Transport};
use stonyperms_core::{Error, Result};
#[cfg(target_os = "wasi")]
use wstd::http::{Body, BodyExt, Client, Request};

/// Maximum response body size buffered by [`WasiTransport::send`] (16 MiB).
#[cfg(target_os = "wasi")]
pub const MAX_RESPONSE_BODY_BYTES: usize = 16 << 20;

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
}
