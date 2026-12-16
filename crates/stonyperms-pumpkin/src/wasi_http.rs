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

#[cfg(target_os = "wasi")]
impl Transport for WasiTransport {
    fn send<'a>(&'a self, request: HttpRequest) -> BoxFuture<'a, Result<HttpResponse>> {
        Box::pin(async move {
            let mut builder = Request::builder().method(request.method).uri(request.url);
            for (name, value) in &request.headers {
                builder = builder.header(name, value);
            }
            let body = request.body.map(Body::from).unwrap_or_else(Body::empty);
            let request = builder
                .body(body)
                .map_err(|error| Error::Transport(error.to_string()))?;

            let mut client = Client::new();
            client.set_connect_timeout(self.connect_timeout);
            client.set_first_byte_timeout(self.request_timeout);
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
            let body = response
                .into_body()
                .into_boxed_body()
                .collect()
                .await
                .map_err(|error| Error::Transport(error.to_string()))?
                .to_bytes()
                .to_vec();
            Ok(HttpResponse {
                status,
                headers,
                body,
            })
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
}
