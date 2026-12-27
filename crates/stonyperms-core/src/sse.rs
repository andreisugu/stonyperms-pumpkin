//! Incremental Server-Sent Events parser for `GET /v1/events`.
//!
//! Gate writes the change stream as `text/event-stream`: `event:`, `data:`,
//! `id:`, and `retry:` fields terminated by a blank line, plus bare `:`
//! comment lines used as keepalives. [`SseParser`] accepts arbitrary chunk
//! boundaries, keeps at most one incomplete frame buffered, and never assumes
//! that a network read ends on a line break. [`BoundedSseReader`] drives that
//! parser over a [`Transport`] with one request per call: it accumulates frames
//! until a deadline or frame cap and then drops the response body, because a
//! pending body read blocks the plugin's own dispatch for as long as it is open
//! (`docs/upstream/sse-stalls-tick-loop.md`).

use std::sync::Arc;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::api::{StonyPermsClient, Transport, events_request};
use crate::{Config, Error, Result};

/// Event name Gate emits immediately after a subscriber connects.
pub const CONNECTED_EVENT: &str = "connected";

/// Maximum bytes kept in [`SseParser`]'s line or frame buffer (1 MiB).
pub const MAX_SSE_BUFFER_BYTES: usize = 1 << 20;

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
    dropping_line: bool,
    dropping_frame: bool,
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
            dropping_line: false,
            dropping_frame: false,
        }
    }

    /// Feeds one chunk of the response body and returns every completed frame.
    ///
    /// An incomplete trailing line stays buffered until more bytes arrive, capped at
    /// [`MAX_SSE_BUFFER_BYTES`]. Oversized lines or frames are dropped and parsing recovers
    /// at the next frame boundary.
    pub fn push(&mut self, mut chunk: &[u8]) -> Vec<SseFrame> {
        let mut frames = Vec::new();
        while !chunk.is_empty() {
            if self.dropping_line {
                if let Some(pos) = chunk.iter().position(|&b| b == b'\n' || b == b'\r') {
                    self.dropping_line = false;
                    // Consume the terminator byte itself; if CRLF was split, the trailing LF
                    // arrives as an empty line and cleanly resets `dropping_frame`.
                    chunk = &chunk[pos + 1..];
                } else {
                    break;
                }
                continue;
            }
            let remaining = MAX_SSE_BUFFER_BYTES.saturating_sub(self.buffer.len());
            if remaining == 0 {
                self.overflow_line();
                continue;
            }
            let take = chunk.len().min(remaining);
            self.buffer.extend_from_slice(&chunk[..take]);
            chunk = &chunk[take..];
            while let Some(line) = self.take_line() {
                if let Some(frame) = self.process_line(&line) {
                    frames.push(frame);
                }
            }
            if self.buffer.len() >= MAX_SSE_BUFFER_BYTES {
                self.overflow_line();
            }
        }
        frames
    }

    fn overflow_line(&mut self) {
        self.buffer.clear();
        self.event = None;
        self.data.clear();
        self.dropping_line = true;
        self.dropping_frame = true;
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
            if self.dropping_frame {
                self.dropping_frame = false;
                self.event = None;
                self.data.clear();
                return None;
            }
            return self.dispatch();
        }
        if self.dropping_frame {
            return None;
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
                if self
                    .data
                    .len()
                    .saturating_add(value.len())
                    .saturating_add(1)
                    > MAX_SSE_BUFFER_BYTES
                {
                    self.data.clear();
                    self.event = None;
                    self.dropping_frame = true;
                    return None;
                }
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

/// Why a bounded read returned.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ReadStop {
    /// Gate closed the stream, so the body ended on its own.
    #[default]
    EndOfStream,
    /// The frame cap was reached; the rest of the body was dropped.
    FrameCap,
    /// The read deadline passed; the rest of the body was dropped.
    Deadline,
    /// The transport failed before the sink stopped the read.
    Transport,
}

impl ReadStop {
    /// Short label for logs and `/stonyperms status`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::EndOfStream => "end of stream",
            Self::FrameCap => "frame cap",
            Self::Deadline => "deadline",
            Self::Transport => "transport",
        }
    }
}

/// Outcome of one bounded `GET /v1/events` read.
///
/// Frames delivered before the read stopped are kept even when the transport
/// failed afterwards, so a dropped connection never discards events that did
/// arrive.
#[derive(Clone, Debug, Default)]
pub struct BoundedRead {
    /// Frames decoded before the read stopped.
    pub frames: Vec<SseFrame>,
    /// Most recent `id:` seen, carried to the next read as `Last-Event-ID`.
    pub last_event_id: Option<String>,
    /// Why the read returned.
    pub stop: ReadStop,
    /// Transport error, when [`ReadStop::Transport`] ended the read.
    pub error: Option<String>,
}

impl BoundedRead {
    /// Frames that carry a change, excluding Gate's `connected` handshake.
    pub fn change_frames(&self) -> impl Iterator<Item = &SseFrame> {
        self.frames.iter().filter(|frame| !frame.is_connected())
    }

    /// Highest revision carried by a decodable event, if any.
    ///
    /// A payload that is not a `ChangeEvent` is ignored: a keepalive or a Gate
    /// release with another payload shape must not be read as a revision.
    #[must_use]
    pub fn max_revision(&self) -> Option<u64> {
        self.frames
            .iter()
            .filter_map(|frame| ChangeEvent::parse(&frame.data).ok())
            .map(|event| event.revision)
            .max()
    }

    /// Process generation string carried by Gate's `connected` handshake frame, if present.
    #[must_use]
    pub fn connected_generation(&self) -> Option<String> {
        #[derive(Deserialize)]
        struct ConnectedPayload {
            #[serde(default)]
            generation: String,
        }
        self.frames
            .iter()
            .rev()
            .filter(|frame| frame.is_connected())
            .find_map(|frame| {
                serde_json::from_str::<ConnectedPayload>(&frame.data)
                    .ok()
                    .filter(|p| !p.generation.is_empty())
                    .map(|p| p.generation)
            })
    }
}

/// One bounded `GET /v1/events` request per call, with no connection kept alive.
///
/// A live subscription would hold the `wasi:http` response body across host
/// ticks, and a body read that is still pending blocks the plugin's own command
/// and permission dispatch for exactly that long
/// (`docs/upstream/sse-stalls-tick-loop.md`). This reader instead performs a
/// single request, accumulates whatever frames arrive until the deadline or the
/// frame cap, and always drops the body before returning. The reader remembers
/// the last event id, so the next read resumes with `Last-Event-ID` and picks up
/// whatever Gate recorded while no request was open.
#[derive(Clone)]
pub struct BoundedSseReader {
    transport: Arc<dyn Transport>,
    config: Config,
    last_event_id: Option<String>,
}

impl std::fmt::Debug for BoundedSseReader {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("BoundedSseReader")
            .field("base_url", &self.config.api.base_url)
            .field("last_event_id", &self.last_event_id)
            .finish_non_exhaustive()
    }
}

impl BoundedSseReader {
    /// Creates a reader for a transport and configuration.
    #[must_use]
    pub fn new(transport: Arc<dyn Transport>, config: Config) -> Self {
        Self {
            transport,
            config,
            last_event_id: None,
        }
    }

    /// Creates a reader that reuses a client's transport and configuration.
    #[must_use]
    pub fn from_client(client: &StonyPermsClient) -> Self {
        Self::new(client.shared_transport(), client.config().clone())
    }

    /// `Last-Event-ID` the next read resumes from.
    #[must_use]
    pub fn last_event_id(&self) -> Option<&str> {
        self.last_event_id.as_deref()
    }

    /// Performs one bounded read.
    ///
    /// The read stops after `frame_cap` frames, once `deadline` has passed, or
    /// when Gate closes the stream, whichever comes first. `deadline` is also
    /// handed to the transport, which stops waiting for a silent body at the
    /// same point, so the request cannot outlive the budget even when Gate sends
    /// nothing at all.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Config`] when no read token is configured. A transport
    /// failure after the request was built is reported inside the returned
    /// [`BoundedRead`], because the frames already received stay valid.
    pub async fn read_once(&mut self, deadline: Duration, frame_cap: usize) -> Result<BoundedRead> {
        let request = events_request(&self.config, self.last_event_id.as_deref())?;
        let started = Instant::now();
        let cap = frame_cap.max(1);
        let mut parser = SseParser::new();
        let mut read = BoundedRead {
            last_event_id: self.last_event_id.clone(),
            ..BoundedRead::default()
        };
        let mut sink_stop: Option<ReadStop> = None;
        let outcome = {
            let mut sink = |chunk: &[u8]| -> bool {
                for frame in parser.push(chunk) {
                    if frame.id.is_some() {
                        read.last_event_id = frame.id.clone();
                    }
                    read.frames.push(frame);
                    if read.frames.len() >= cap {
                        sink_stop = Some(ReadStop::FrameCap);
                        return false;
                    }
                }
                if started.elapsed() >= deadline {
                    sink_stop = Some(ReadStop::Deadline);
                    return false;
                }
                true
            };
            self.transport.stream(request, deadline, &mut sink).await
        };
        read.stop = match (sink_stop, outcome) {
            (Some(stop), _) => stop,
            (None, Ok(())) => ReadStop::EndOfStream,
            (None, Err(error)) => {
                read.error = Some(error.to_string());
                ReadStop::Transport
            }
        };
        self.last_event_id.clone_from(&read.last_event_id);
        Ok(read)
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

    #[test]
    fn oversized_line_and_frame_are_dropped_and_parser_recovers() {
        let mut parser = SseParser::new();
        let huge_line = vec![b'x'; MAX_SSE_BUFFER_BYTES + 128];
        assert!(parser.push(&huge_line).is_empty());
        assert!(parser.buffer.len() <= MAX_SSE_BUFFER_BYTES);
        let frames = parser.push(b"\n\nevent: reload\ndata: {\"revision\":5}\n\n");
        let frame = only(&frames);
        assert_eq!(frame.event.as_deref(), Some("reload"));
        assert_eq!(frame.data, "{\"revision\":5}");

        let mut parser = SseParser::new();
        let chunk = format!("data: {}\n", "a".repeat(300_000));
        for _ in 0..5 {
            assert!(parser.push(chunk.as_bytes()).is_empty());
        }
        assert!(parser.push(b"\n").is_empty());
        let recovered = parser.push(b"data: ok\n\n");
        assert_eq!(only(&recovered).data, "ok");
    }
}
