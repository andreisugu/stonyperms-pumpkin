//! Incremental Server-Sent Events parser for `GET /v1/events`.
//!
//! Gate writes the change stream as `text/event-stream`: `event:`, `data:`,
//! `id:`, and `retry:` fields terminated by a blank line, plus bare `:`
//! comment lines used as keepalives. [`SseParser`] accepts arbitrary chunk
//! boundaries, keeps at most one incomplete frame buffered, and never assumes
//! that a network read ends on a line break. [`SseSubscription`] drives that
//! parser over a [`Transport`] and owns the reconnect policy.

use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::api::{StonyPermsClient, Transport, events_request};
use crate::{Config, Error, Result};

/// Event name Gate emits immediately after a subscriber connects.
pub const CONNECTED_EVENT: &str = "connected";

/// One decoded `ChangeEvent` from the live change stream.
///
/// Every field has a serde default and unknown members are ignored, so a Gate
/// release that adds payload fields cannot break an older Pumpkin adapter.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ChangeEvent {
    /// Manager revision that produced the change.
    #[serde(default)]
    pub revision: u64,
    /// Wire event type, e.g. `user_updated` or `expiry_cleanup`.
    #[serde(default, rename = "type")]
    pub event_type: String,
    /// Player UUID for user-related events.
    #[serde(default)]
    pub uuid: Option<String>,
    /// Username for user-related events.
    #[serde(default)]
    pub username: Option<String>,
    /// Group name for group-related events.
    #[serde(default)]
    pub group: Option<String>,
    /// Track name for track-related events.
    #[serde(default)]
    pub track: Option<String>,
    /// Actor recorded in Gate's audit log.
    #[serde(default)]
    pub actor: Option<String>,
    /// Unix timestamp in seconds.
    #[serde(default)]
    pub timestamp: i64,
}

impl ChangeEvent {
    /// Parses the `data:` payload of one stream frame.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Decode`] when the payload is not valid JSON.
    pub fn parse(payload: &str) -> Result<Self> {
        serde_json::from_str(payload).map_err(|error| Error::Decode(error.to_string()))
    }

    /// Returns true when the event removed the object it names.
    #[must_use]
    pub fn is_deletion(&self) -> bool {
        self.event_type.ends_with("_deleted")
    }
}

/// One dispatched SSE frame.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SseFrame {
    /// `event:` name, absent for an unnamed frame.
    pub event: Option<String>,
    /// Joined `data:` lines, without the trailing newline.
    pub data: String,
    /// Most recent `id:` value seen on the stream, if any.
    pub id: Option<String>,
}

impl SseFrame {
    /// Returns true when this frame is Gate's `connected` handshake.
    #[must_use]
    pub fn is_connected(&self) -> bool {
        self.event.as_deref() == Some(CONNECTED_EVENT)
    }
}

/// Incremental `text/event-stream` parser.
#[derive(Clone, Debug, Default)]
pub struct SseParser {
    buffer: Vec<u8>,
    event: Option<String>,
    data: String,
    id: Option<String>,
    retry: Option<u64>,
}

impl SseParser {
    /// Creates an empty parser.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            buffer: Vec::new(),
            event: None,
            data: String::new(),
            id: None,
            retry: None,
        }
    }

    /// Feeds one chunk of the response body and returns every completed frame.
    ///
    /// An incomplete trailing line stays buffered until more bytes arrive.
    pub fn push(&mut self, chunk: &[u8]) -> Vec<SseFrame> {
        self.buffer.extend_from_slice(chunk);
        let mut frames = Vec::new();
        while let Some(line) = self.take_line() {
            if let Some(frame) = self.process_line(&line) {
                frames.push(frame);
            }
        }
        frames
    }

    /// Flushes the stream at end of input.
    ///
    /// A trailing line without a newline is processed, a trailing carriage
    /// return becomes a line break, and a frame that was not terminated by a
    /// blank line is still dispatched so the final event of a closed stream is
    /// not lost.
    pub fn finish(&mut self) -> Vec<SseFrame> {
        let mut frames = Vec::new();
        // A trailing CR can no longer be the first half of CRLF once the stream
        // has ended, so complete it and consume it as a normal line break.
        if self.buffer.ends_with(b"\r") {
            self.buffer.push(b'\n');
        }
        while let Some(line) = self.take_line() {
            if let Some(frame) = self.process_line(&line) {
                frames.push(frame);
            }
        }
        if !self.buffer.is_empty() {
            let line = std::mem::take(&mut self.buffer);
            if let Some(frame) = self.process_line(&line) {
                frames.push(frame);
            }
        }
        if let Some(frame) = self.dispatch() {
            frames.push(frame);
        }
        frames
    }

    /// Returns the `retry:` reconnection delay in milliseconds, if one was sent.
    #[must_use]
    pub const fn retry_millis(&self) -> Option<u64> {
        self.retry
    }

    /// Returns the most recent `id:` value, if one was sent.
    #[must_use]
    pub fn last_event_id(&self) -> Option<&str> {
        self.id.as_deref()
    }

    fn take_line(&mut self) -> Option<Vec<u8>> {
        let mut boundary = None;
        for index in 0..self.buffer.len() {
            match self.buffer[index] {
                b'\n' => {
                    boundary = Some((index, index + 1));
                    break;
                }
                b'\r' => {
                    if self.buffer.len() > index + 1 {
                        let skip = if self.buffer[index + 1] == b'\n' {
                            index + 2
                        } else {
                            index + 1
                        };
                        boundary = Some((index, skip));
                    }
                    break;
                }
                _ => {}
            }
        }
        let (end, skip) = boundary?;
        let line = self.buffer[..end].to_vec();
        self.buffer.drain(..skip);
        Some(line)
    }

    fn process_line(&mut self, line: &[u8]) -> Option<SseFrame> {
        if line.is_empty() {
            return self.dispatch();
        }
        let text = String::from_utf8_lossy(line);
        if text.starts_with(':') {
            return None;
        }
        let (name, value) = match text.find(':') {
            Some(index) => {
                let value = &text[index + 1..];
                (&text[..index], value.strip_prefix(' ').unwrap_or(value))
            }
            None => (text.as_ref(), ""),
        };
        match name {
            "event" => self.event = Some(value.to_owned()),
            "data" => {
                self.data.push_str(value);
                self.data.push('\n');
            }
            "id" => {
                if !value.contains('\0') {
                    self.id = Some(value.to_owned());
                }
            }
            "retry" => {
                if !value.is_empty()
                    && value.bytes().all(|byte| byte.is_ascii_digit())
                    && let Ok(millis) = value.parse::<u64>()
                {
                    self.retry = Some(millis);
                }
            }
            _ => {}
        }
        None
    }

    fn dispatch(&mut self) -> Option<SseFrame> {
        if self.data.is_empty() {
            // A blank line with no `data:` field dispatches nothing, but still
            // ends the frame and clears the pending event name.
            self.event = None;
            return None;
        }
        let mut data = std::mem::take(&mut self.data);
        data.pop();
        Some(SseFrame {
            event: self.event.take(),
            data,
            id: self.id.clone(),
        })
    }
}

/// Delay before the first reconnect attempt.
pub const RECONNECT_INITIAL: Duration = Duration::from_secs(1);

/// Longest delay between reconnect attempts.
pub const RECONNECT_MAX: Duration = Duration::from_secs(30);

/// Reconnecting subscription to Gate's `GET /v1/events` change stream.
///
/// The subscriber owns the reconnect policy: it opens the stream with the
/// read-tier bearer token, resumes with `Last-Event-ID` after a dropped
/// connection, and backs off from [`RECONNECT_INITIAL`] to [`RECONNECT_MAX`]
/// between attempts. Chunks are parsed as they arrive, so an event is delivered
/// when its terminating blank line lands instead of when the stream closes.
pub struct SseSubscription {
    transport: Arc<dyn Transport>,
    config: Config,
    last_error: Option<String>,
}

impl std::fmt::Debug for SseSubscription {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("SseSubscription")
            .field("base_url", &self.config.api.base_url)
            .field("last_error", &self.last_error)
            .finish_non_exhaustive()
    }
}

impl SseSubscription {
    /// Creates a subscriber for a transport and configuration.
    #[must_use]
    pub fn new(transport: Arc<dyn Transport>, config: Config) -> Self {
        Self {
            transport,
            config,
            last_error: None,
        }
    }

    /// Creates a subscriber that reuses a client's transport and configuration.
    #[must_use]
    pub fn from_client(client: &StonyPermsClient) -> Self {
        Self::new(client.shared_transport(), client.config().clone())
    }

    /// Returns the most recent stream error, cleared as soon as an event arrives.
    #[must_use]
    pub fn last_error(&self) -> Option<&str> {
        self.last_error.as_deref()
    }

    /// Delivers frames to `on_frame` until it returns false, reconnecting between streams.
    ///
    /// `sleep` waits out a reconnect delay. It is injected so the adapter can
    /// yield to its own executor instead of blocking it, and so tests can
    /// observe the backoff schedule without real timers.
    ///
    /// A transport failure is recorded in [`Self::last_error`] and retried after
    /// a backoff step, so the call returns only when the callback asks to stop.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Config`] when no read token is configured.
    pub async fn run<F, S, W>(&mut self, mut on_frame: F, mut sleep: S) -> Result<()>
    where
        F: FnMut(SseFrame) -> bool + Send,
        S: FnMut(Duration) -> W,
        W: Future<Output = ()>,
    {
        let mut last_event_id: Option<String> = None;
        let mut backoff = RECONNECT_INITIAL;
        loop {
            let request = events_request(&self.config, last_event_id.as_deref())?;
            let transport = Arc::clone(&self.transport);
            let mut saw_event = false;
            let mut stopped = false;
            let outcome = {
                // A reconnect starts a new response body, so the parser starts
                // empty: an unterminated frame from the dropped connection must
                // not be glued onto the next stream.
                let mut parser = SseParser::new();
                let mut sink = |chunk: &[u8]| -> bool {
                    for frame in parser.push(chunk) {
                        saw_event = true;
                        backoff = RECONNECT_INITIAL;
                        if let Some(id) = &frame.id {
                            last_event_id = Some(id.clone());
                        }
                        if !on_frame(frame) {
                            stopped = true;
                            return false;
                        }
                    }
                    true
                };
                transport.stream(request, &mut sink).await
            };
            if saw_event {
                self.last_error = None;
            }
            if stopped {
                return Ok(());
            }
            if let Err(error) = outcome {
                self.last_error = Some(error.to_string());
            }
            sleep(backoff).await;
            backoff = (backoff * 2).min(RECONNECT_MAX);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn only(frames: &[SseFrame]) -> &SseFrame {
        assert_eq!(frames.len(), 1, "expected exactly one frame: {frames:?}");
        &frames[0]
    }

    fn feed(parser: &mut SseParser, chunks: &[&[u8]]) -> Vec<SseFrame> {
        let mut frames = Vec::new();
        for chunk in chunks {
            frames.extend(parser.push(chunk));
        }
        frames
    }

    #[test]
    fn parses_named_frame_with_lf() {
        let mut parser = SseParser::new();
        let frames = parser.push(b"event: connected\ndata: {\"revision\":42}\n\n");
        let frame = only(&frames);
        assert!(frame.is_connected());
        assert_eq!(frame.event.as_deref(), Some("connected"));
        assert_eq!(frame.data, "{\"revision\":42}");
    }

    #[test]
    fn parses_crlf_and_lone_cr() {
        let mut parser = SseParser::new();
        let frames = parser.push(b"event: reload\r\ndata: {}\r\n\r\n");
        assert_eq!(only(&frames).event.as_deref(), Some("reload"));

        // A lone CR separates lines, but a trailing CR may still be the first
        // half of CRLF, so the frame completes at end of stream.
        let mut parser = SseParser::new();
        assert!(parser.push(b"data: one\rdata: two\r\r").is_empty());
        assert_eq!(only(&parser.finish()).data, "one\ntwo");

        let mut parser = SseParser::new();
        assert!(parser.push(b"data: three\r").is_empty());
        assert_eq!(only(&parser.finish()).data, "three");
    }

    #[test]
    fn ignores_keepalive_comments() {
        let mut parser = SseParser::new();
        let frames = parser.push(b": keepalive\n\n: keepalive\n\n");
        assert!(frames.is_empty());
        assert!(parser.push(b":\n\n").is_empty());
    }

    #[test]
    fn joins_multi_line_data_with_newline() {
        let mut parser = SseParser::new();
        let frames = parser.push(b"data: first\ndata: second\ndata: third\n\n");
        assert_eq!(only(&frames).data, "first\nsecond\nthird");
    }

    #[test]
    fn empty_data_field_still_dispatches() {
        let mut parser = SseParser::new();
        let frames = parser.push(b"event: user_updated\ndata:\n\n");
        let frame = only(&frames);
        assert_eq!(frame.event.as_deref(), Some("user_updated"));
        assert_eq!(frame.data, "");

        // No `data:` field at all: the blank line dispatches nothing.
        let mut parser = SseParser::new();
        assert!(parser.push(b"event: user_updated\n\n").is_empty());
        // The pending event name was cleared, so the next frame is unnamed.
        let frames = parser.push(b"data: x\n\n");
        assert_eq!(only(&frames).event, None);
    }

    #[test]
    fn handles_partial_chunks_at_any_boundary() {
        let payload = b"event: user_updated\ndata: {\"revision\":7,\"type\":\"user_updated\"}\n\n";
        for split in 0..payload.len() {
            let mut parser = SseParser::new();
            let frames = feed(&mut parser, &[&payload[..split], &payload[split..]]);
            assert_eq!(frames.len(), 1, "split at {split}");
            assert_eq!(frames[0].data, "{\"revision\":7,\"type\":\"user_updated\"}");
            assert!(parser.finish().is_empty());
        }
    }

    #[test]
    fn handles_split_inside_crlf() {
        let mut parser = SseParser::new();
        let mut frames = parser.push(b"data: a\r");
        assert!(frames.is_empty());
        frames.extend(parser.push(b"\ndata: b\r\n\r\n"));
        assert_eq!(only(&frames).data, "a\nb");
    }

    #[test]
    fn handles_byte_at_a_time_stream() {
        let payload = "event: group_updated\ndata: {\"revision\":9}\n\n".repeat(3);
        let mut parser = SseParser::new();
        let mut frames = Vec::new();
        for byte in payload.as_bytes() {
            frames.extend(parser.push(&[*byte]));
        }
        assert_eq!(frames.len(), 3);
        for frame in &frames {
            assert_eq!(frame.event.as_deref(), Some("group_updated"));
            assert_eq!(frame.data, "{\"revision\":9}");
        }
    }

    #[test]
    fn parses_id_and_retry_fields() {
        let mut parser = SseParser::new();
        let frames = parser.push(b"id: 42\nretry: 2500\ndata: x\n\n");
        assert_eq!(only(&frames).id.as_deref(), Some("42"));
        assert_eq!(parser.retry_millis(), Some(2500));
        assert_eq!(parser.last_event_id(), Some("42"));

        // Non-numeric retry values are ignored, and the id persists.
        let frames = parser.push(b"retry: soon\n\n");
        assert!(frames.is_empty());
        assert_eq!(parser.retry_millis(), Some(2500));
    }

    #[test]
    fn unknown_fields_and_bare_names_are_tolerated() {
        let mut parser = SseParser::new();
        let frames = parser.push(b"tune: 1\ndata: ok\n\n");
        assert_eq!(only(&frames).data, "ok");
        assert_eq!(only(&frames).event, None);

        let frames = parser.push(b"data\n\n");
        assert_eq!(only(&frames).data, "");
    }

    #[test]
    fn finish_flushes_unterminated_frame() {
        let mut parser = SseParser::new();
        assert!(
            parser
                .push(b"event: expiry_cleanup\ndata: {\"revision\":1}")
                .is_empty()
        );
        let frames = parser.finish();
        let frame = only(&frames);
        assert_eq!(frame.event.as_deref(), Some("expiry_cleanup"));
        assert_eq!(frame.data, "{\"revision\":1}");
        // A second flush has nothing left to emit.
        assert!(parser.finish().is_empty());
    }

    #[test]
    fn change_event_tolerates_missing_and_unknown_fields() {
        let full = ChangeEvent::parse(
            r#"{"revision":43,"type":"user_updated","uuid":"069a79f4-44e9-4726-a5be-fca90e38aaf5","username":"Notch","group":"vip","track":"","actor":"chaonius-store","timestamp":1763726400,"future":true}"#,
        )
        .unwrap_or_default();
        assert_eq!(full.revision, 43);
        assert_eq!(full.event_type, "user_updated");
        assert_eq!(full.username.as_deref(), Some("Notch"));
        assert_eq!(full.group.as_deref(), Some("vip"));
        assert_eq!(full.actor.as_deref(), Some("chaonius-store"));
        assert_eq!(full.timestamp, 1_763_726_400);
        assert!(!full.is_deletion());

        let minimal = ChangeEvent::parse(r#"{"type":"group_deleted"}"#).unwrap_or_default();
        assert_eq!(minimal.revision, 0);
        assert_eq!(minimal.uuid, None);
        assert!(minimal.is_deletion());

        let connected =
            ChangeEvent::parse(r#"{"revision":42,"generation":"1763640000000000000-1"}"#)
                .unwrap_or_default();
        assert_eq!(connected.revision, 42);
        assert_eq!(connected.event_type, "");

        assert!(ChangeEvent::parse("not json").is_err());
    }
}
