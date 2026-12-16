//! Contract tests for [`BoundedSseReader`], the one-request-per-tick change reader.
//!
//! A scripted transport hands the sink the exact chunks written here and then
//! either ends the body or fails, so these tests pin the behaviour the Pumpkin
//! adapter relies on: frames are delivered at any chunk boundary, the deadline
//! and the frame cap drop the body instead of keeping it open, `Last-Event-ID`
//! carries into the next request, and every read leaves no body behind.

use std::collections::VecDeque;
use std::future::Future;
use std::pin::pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, Waker};
use std::time::Duration;

use stonyperms_core::api::{BoxFuture, HttpRequest, HttpResponse, Transport};
use stonyperms_core::sse::{BoundedRead, BoundedSseReader, ChangeEvent, ReadStop};
use stonyperms_core::{Config, Error, Result};

const READ_TOKEN: &str = "read-token-0123456789abcdef";
const BASE_URL: &str = "http://127.0.0.1:8737";

/// Minimal executor for the reader's non-`Send` future.
fn block_on<F: Future>(future: F) -> F::Output {
    let waker = Waker::noop();
    let mut context = Context::from_waker(waker);
    let mut future = pin!(future);
    loop {
        match future.as_mut().poll(&mut context) {
            Poll::Ready(value) => return value,
            Poll::Pending => std::thread::yield_now(),
        }
    }
}

/// One scripted read attempt.
#[derive(Clone)]
struct Attempt {
    chunks: Vec<Vec<u8>>,
    /// Fails after the chunks instead of ending the body cleanly.
    error: Option<String>,
}

impl Attempt {
    fn text(chunks: &[&str]) -> Self {
        Self {
            chunks: chunks
                .iter()
                .map(|chunk| chunk.as_bytes().to_vec())
                .collect(),
            error: None,
        }
    }

    fn bytes(chunks: &[&[u8]]) -> Self {
        Self {
            chunks: chunks.iter().map(|chunk| chunk.to_vec()).collect(),
            error: None,
        }
    }

    /// Reports a transport failure, the way a silent body gives up.
    fn failing(message: &str) -> Self {
        Self {
            chunks: Vec::new(),
            error: Some(message.to_owned()),
        }
    }

    /// Fails after the scripted chunks were delivered.
    fn then_fails(mut self, message: &str) -> Self {
        self.error = Some(message.to_owned());
        self
    }
}

/// A transport that replays one scripted attempt per `stream` call.
#[derive(Default)]
struct FakeTransport {
    script: Mutex<VecDeque<Attempt>>,
    requests: Mutex<Vec<HttpRequest>>,
    deadlines: Mutex<Vec<Duration>>,
    delivered: Mutex<usize>,
    /// Bodies open right now, so a leaked body is visible after the read returns.
    open_bodies: AtomicUsize,
    /// Reads the sink stopped early, so the deadline and cap paths are provable.
    stopped_by_sink: AtomicUsize,
}

impl FakeTransport {
    fn new(script: Vec<Attempt>) -> Arc<Self> {
        Arc::new(Self {
            script: Mutex::new(script.into()),
            ..Self::default()
        })
    }

    fn requests(&self) -> Vec<HttpRequest> {
        self.requests
            .lock()
            .map(|guard| guard.clone())
            .unwrap_or_default()
    }

    fn deadlines(&self) -> Vec<Duration> {
        self.deadlines
            .lock()
            .map(|guard| guard.clone())
            .unwrap_or_default()
    }

    fn delivered_chunks(&self) -> usize {
        self.delivered
            .lock()
            .map(|guard| *guard)
            .unwrap_or_default()
    }

    fn open_bodies(&self) -> usize {
        self.open_bodies.load(Ordering::SeqCst)
    }

    fn stopped_by_sink(&self) -> usize {
        self.stopped_by_sink.load(Ordering::SeqCst)
    }
}

impl Transport for FakeTransport {
    fn send<'a>(&'a self, _request: HttpRequest) -> BoxFuture<'a, Result<HttpResponse>> {
        Box::pin(async { Err(Error::Unsupported("these tests only stream".to_owned())) })
    }

    fn stream<'a>(
        &'a self,
        request: HttpRequest,
        deadline: Duration,
        sink: &'a mut (dyn FnMut(&[u8]) -> bool + Send),
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            self.open_bodies.fetch_add(1, Ordering::SeqCst);
            let outcome = self.deliver(request, deadline, sink);
            self.open_bodies.fetch_sub(1, Ordering::SeqCst);
            outcome
        })
    }
}

impl FakeTransport {
    fn deliver(
        &self,
        request: HttpRequest,
        deadline: Duration,
        sink: &mut (dyn FnMut(&[u8]) -> bool + Send),
    ) -> Result<()> {
        if let Ok(mut requests) = self.requests.lock() {
            requests.push(request);
        }
        if let Ok(mut deadlines) = self.deadlines.lock() {
            deadlines.push(deadline);
        }
        let attempt = self
            .script
            .lock()
            .map(|mut script| script.pop_front())
            .unwrap_or_default();
        let Some(attempt) = attempt else {
            return Err(Error::Transport(
                "the script ran out of attempts".to_owned(),
            ));
        };
        for chunk in attempt.chunks {
            if let Ok(mut delivered) = self.delivered.lock() {
                *delivered += 1;
            }
            if !sink(&chunk) {
                self.stopped_by_sink.fetch_add(1, Ordering::SeqCst);
                return Ok(());
            }
        }
        match attempt.error {
            Some(error) => Err(Error::Transport(error)),
            None => Ok(()),
        }
    }
}

fn config() -> Config {
    let mut config = Config::default();
    config.api.base_url = BASE_URL.to_owned();
    config.api.token = READ_TOKEN.to_owned();
    config
}

fn assert_stream_request(request: &HttpRequest) {
    assert_eq!(request.method.as_str(), "GET");
    assert_eq!(request.url, format!("{BASE_URL}/v1/events"));
    assert_eq!(
        request.headers.get("authorization").map(String::as_str),
        Some("Bearer read-token-0123456789abcdef")
    );
    assert_eq!(
        request.headers.get("accept").map(String::as_str),
        Some("text/event-stream")
    );
    assert!(request.body.is_none());
}

fn read(reader: &mut BoundedSseReader, deadline: Duration, cap: usize) -> BoundedRead {
    block_on(reader.read_once(deadline, cap)).unwrap_or_else(|error| panic!("read failed: {error}"))
}

#[test]
fn delivers_frames_that_arrive_within_the_deadline() {
    let transport = FakeTransport::new(vec![Attempt::text(&[
        "event: connected\ndata: {\"revision\":42}\n\n",
    ])]);
    let mut reader = BoundedSseReader::new(transport.clone(), config());
    let read = read(&mut reader, Duration::from_secs(1), 16);

    assert_eq!(read.stop, ReadStop::EndOfStream);
    assert_eq!(read.error, None);
    assert_eq!(read.frames.len(), 1);
    assert!(read.frames[0].is_connected());
    assert_eq!(read.max_revision(), Some(42));
    assert_eq!(read.change_frames().count(), 0);
    assert_eq!(read.last_event_id, None);
    assert_eq!(transport.deadlines(), vec![Duration::from_secs(1)]);
    let requests = transport.requests();
    assert_eq!(requests.len(), 1);
    assert_stream_request(&requests[0]);
    assert!(!requests[0].headers.contains_key("last-event-id"));
    // The request completed and left nothing behind.
    assert_eq!(transport.open_bodies(), 0);
}

#[test]
fn one_chunk_can_carry_several_frames() {
    let transport = FakeTransport::new(vec![Attempt::text(&[
        "id: 43\nevent: user_updated\ndata: {\"revision\":43,\"type\":\"user_updated\"}\n\n\
         id: 44\nevent: group_updated\ndata: {\"revision\":44,\"type\":\"group_updated\"}\n\n",
    ])]);
    let mut reader = BoundedSseReader::new(transport.clone(), config());
    let read = read(&mut reader, Duration::from_secs(1), 16);

    assert_eq!(read.frames.len(), 2, "{:?}", read.frames);
    assert_eq!(read.change_frames().count(), 2);
    assert_eq!(read.max_revision(), Some(44));
    assert_eq!(read.last_event_id.as_deref(), Some("44"));
    assert_eq!(transport.delivered_chunks(), 1);
}

#[test]
fn reassembles_a_frame_split_across_chunks() {
    let transport = FakeTransport::new(vec![Attempt::text(&[
        "id: 51\nevent: user_upd",
        "ated\ndata: {\"revision\":51,\"type\":\"user_updated\",\"username\":\"Notch\"}\n",
        "\n",
    ])]);
    let mut reader = BoundedSseReader::new(transport.clone(), config());
    let read = read(&mut reader, Duration::from_secs(1), 16);

    assert_eq!(read.frames.len(), 1, "{:?}", read.frames);
    let frame = &read.frames[0];
    assert_eq!(frame.event.as_deref(), Some("user_updated"));
    assert_eq!(
        frame.data,
        "{\"revision\":51,\"type\":\"user_updated\",\"username\":\"Notch\"}"
    );
    let change = ChangeEvent::parse(&frame.data).unwrap_or_default();
    assert_eq!(change.revision, 51);
    assert_eq!(change.username.as_deref(), Some("Notch"));
    assert_eq!(read.last_event_id.as_deref(), Some("51"));
    assert_eq!(transport.delivered_chunks(), 3);
}

#[test]
fn reassembles_multibyte_utf8_split_across_chunks() {
    let payload =
        "event: user_updated\ndata: {\"username\":\"Grüße\",\"type\":\"user_updated\"}\n\n";
    let bytes = payload.as_bytes();
    let cut = bytes
        .iter()
        .position(|byte| *byte == 0xC3)
        .map_or(0, |index| index + 1);
    // The split must land between the two bytes of a multi-byte character.
    assert!(
        cut > 0 && cut < bytes.len(),
        "no multi-byte character found"
    );
    let transport = FakeTransport::new(vec![Attempt::bytes(&[&bytes[..cut], &bytes[cut..]])]);
    let mut reader = BoundedSseReader::new(transport.clone(), config());
    let read = read(&mut reader, Duration::from_secs(1), 16);

    assert_eq!(read.frames.len(), 1, "{:?}", read.frames);
    assert_eq!(
        read.frames[0].data,
        "{\"username\":\"Grüße\",\"type\":\"user_updated\"}"
    );
    assert_eq!(transport.delivered_chunks(), 2);
}

#[test]
fn the_frame_cap_drops_the_body() {
    let transport = FakeTransport::new(vec![Attempt::text(&[
        "id: 1\ndata: {\"revision\":1}\n\nid: 2\ndata: {\"revision\":2}\n\n\
         id: 3\ndata: {\"revision\":3}\n\nid: 4\ndata: {\"revision\":4}\n\n",
    ])]);
    let mut reader = BoundedSseReader::new(transport.clone(), config());
    let read = read(&mut reader, Duration::from_secs(1), 2);

    assert_eq!(read.stop, ReadStop::FrameCap);
    assert_eq!(read.frames.len(), 2);
    assert_eq!(read.last_event_id.as_deref(), Some("2"));
    // The sink stopped the body instead of waiting for the stream to end.
    assert_eq!(transport.stopped_by_sink(), 1);
    assert_eq!(transport.open_bodies(), 0);
}

#[test]
fn an_elapsed_deadline_stops_a_chatty_read() {
    // A zero deadline is already expired, so the first chunk is the last one the
    // reader waits for: the body must be dropped, not drained.
    let transport = FakeTransport::new(vec![Attempt::text(&[
        ": ping\n\n",
        ": ping\n\n",
        ": ping\n\n",
    ])]);
    let mut reader = BoundedSseReader::new(transport.clone(), config());
    let read = read(&mut reader, Duration::ZERO, 16);

    assert_eq!(read.stop, ReadStop::Deadline);
    assert!(read.frames.is_empty());
    assert_eq!(transport.delivered_chunks(), 1);
    assert_eq!(transport.stopped_by_sink(), 1);
    assert_eq!(transport.open_bodies(), 0);
}

#[test]
fn a_silent_body_ends_without_frames_or_a_leak() {
    // The transport owns the deadline for a body that never produces bytes, and
    // reports it the way `wasi:http` does: as a request error.
    let transport = FakeTransport::new(vec![Attempt::failing("between bytes timeout")]);
    let mut reader = BoundedSseReader::new(transport.clone(), config());
    let read = read(&mut reader, Duration::from_millis(500), 16);

    assert_eq!(read.stop, ReadStop::Transport);
    assert!(read.frames.is_empty());
    let error = read.error.as_deref().unwrap_or_default();
    assert!(error.contains("between bytes timeout"), "{error}");
    assert_eq!(read.last_event_id, None);
    assert_eq!(transport.deadlines(), vec![Duration::from_millis(500)]);
    assert_eq!(transport.open_bodies(), 0);
    // Nothing arrived, so the next read starts from the same place.
    assert!(reader.last_event_id().is_none());
}

#[test]
fn keeps_frames_delivered_before_a_transport_failure() {
    let transport = FakeTransport::new(vec![
        Attempt::text(&["id: 60\nevent: user_updated\ndata: {\"revision\":60}\n\n"])
            .then_fails("connection reset"),
    ]);
    let mut reader = BoundedSseReader::new(transport.clone(), config());
    let read = read(&mut reader, Duration::from_secs(1), 16);

    assert_eq!(read.stop, ReadStop::Transport);
    assert_eq!(read.frames.len(), 1);
    let error = read.error.as_deref().unwrap_or_default();
    assert!(error.contains("connection reset"), "{error}");
    assert_eq!(read.last_event_id.as_deref(), Some("60"));
    assert_eq!(reader.last_event_id(), Some("60"));
    assert_eq!(transport.open_bodies(), 0);
}

#[test]
fn carries_the_last_event_id_into_the_next_request() {
    let transport = FakeTransport::new(vec![
        Attempt::text(&["id: 70\nevent: user_updated\ndata: {\"revision\":70}\n\n"]),
        Attempt::text(&[": ping\n\n"]),
    ]);
    let mut reader = BoundedSseReader::new(transport.clone(), config());

    let first = read(&mut reader, Duration::from_secs(1), 16);
    assert_eq!(first.last_event_id.as_deref(), Some("70"));
    assert_eq!(reader.last_event_id(), Some("70"));

    let second = read(&mut reader, Duration::from_secs(1), 16);
    assert!(second.frames.is_empty());
    assert_eq!(second.last_event_id.as_deref(), Some("70"));
    assert_eq!(second.stop, ReadStop::EndOfStream);

    let requests = transport.requests();
    assert_eq!(requests.len(), 2);
    assert!(!requests[0].headers.contains_key("last-event-id"));
    assert_stream_request(&requests[1]);
    assert_eq!(
        requests[1].headers.get("last-event-id").map(String::as_str),
        Some("70")
    );
    assert_eq!(transport.open_bodies(), 0);
}

#[test]
fn every_read_closes_its_body() {
    let transport = FakeTransport::new(vec![
        Attempt::text(&["id: 80\ndata: {\"revision\":80}\n\n"]),
        Attempt::text(&[": ping\n\n", ": ping\n\n"]),
        Attempt::failing("between bytes timeout"),
        Attempt::text(&["data: {\"revision\":81}\n\n", "data: {\"revision\":82}\n\n"]),
    ]);
    let mut reader = BoundedSseReader::new(transport.clone(), config());

    // end of stream, elapsed deadline, transport failure, frame cap
    let stops = [
        read(&mut reader, Duration::from_secs(1), 16).stop,
        read(&mut reader, Duration::ZERO, 16).stop,
        read(&mut reader, Duration::from_millis(250), 16).stop,
        read(&mut reader, Duration::from_secs(1), 1).stop,
    ];
    assert_eq!(
        stops,
        [
            ReadStop::EndOfStream,
            ReadStop::Deadline,
            ReadStop::Transport,
            ReadStop::FrameCap,
        ]
    );
    assert_eq!(transport.open_bodies(), 0);
    assert_eq!(transport.requests().len(), 4);
}

#[test]
fn a_payload_that_is_not_a_change_event_is_not_a_revision() {
    let transport = FakeTransport::new(vec![Attempt::text(&[
        "event: connected\ndata: {\"revision\":9,\"generation\":\"1700000000-1\"}\n\n\
         event: maintainer_note\ndata: not json\n\n",
    ])]);
    let mut reader = BoundedSseReader::new(transport.clone(), config());
    let read = read(&mut reader, Duration::from_secs(1), 16);

    assert_eq!(read.frames.len(), 2);
    assert_eq!(read.max_revision(), Some(9));
    assert_eq!(read.change_frames().count(), 1);
}

#[test]
fn refuses_to_read_without_a_read_token() {
    let mut config = config();
    config.api.token.clear();
    let transport = FakeTransport::new(Vec::new());
    let mut reader = BoundedSseReader::new(transport.clone(), config);
    let outcome = block_on(reader.read_once(Duration::from_secs(1), 16));

    assert!(matches!(outcome, Err(Error::Config(_))), "{outcome:?}");
    assert!(transport.requests().is_empty());
}

#[test]
fn a_buffering_transport_reports_streaming_as_unsupported() {
    struct Buffering;

    impl Transport for Buffering {
        fn send<'a>(&'a self, _request: HttpRequest) -> BoxFuture<'a, Result<HttpResponse>> {
            Box::pin(async { Err(Error::Unsupported("buffered only".to_owned())) })
        }
    }

    let request = HttpRequest {
        method: http::Method::GET,
        url: format!("{BASE_URL}/v1/events"),
        headers: Default::default(),
        body: None,
    };
    let mut sink = |_: &[u8]| true;
    let outcome = block_on(Buffering.stream(request, Duration::from_secs(1), &mut sink));

    assert!(matches!(outcome, Err(Error::Unsupported(_))), "{outcome:?}");
}
