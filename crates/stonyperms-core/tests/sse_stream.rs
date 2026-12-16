//! Live change-stream contract tests for [`SseSubscription`].
//!
//! A scripted transport hands the sink the exact chunks written here, so these
//! tests pin the behaviour Pumpkin relies on: events are delivered
//! incrementally at any chunk boundary, keepalive comments stay invisible, a
//! reconnect resumes through `Last-Event-ID`, the backoff doubles up to its cap
//! and resets after an event, and a handler that returns `false` stops the
//! subscriber cleanly.

use std::collections::VecDeque;
use std::future::Future;
use std::pin::pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, Waker};
use std::time::Duration;

use stonyperms_core::api::{BoxFuture, HttpRequest, HttpResponse, Transport};
use stonyperms_core::sse::{
    ChangeEvent, RECONNECT_INITIAL, RECONNECT_MAX, SseFrame, SseSubscription,
};
use stonyperms_core::{Config, Error, Result};

const READ_TOKEN: &str = "read-token-0123456789abcdef";
const BASE_URL: &str = "http://127.0.0.1:8737";

/// Minimal executor for the subscriber's non-`Send` future.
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

/// One scripted stream attempt: the chunks handed to the sink, then an optional failure.
#[derive(Clone)]
struct Attempt {
    chunks: Vec<Vec<u8>>,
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

    fn failing(message: &str) -> Self {
        Self {
            chunks: Vec::new(),
            error: Some(message.to_owned()),
        }
    }

    /// Makes the connection drop after the scripted chunks were delivered.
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
    delivered: Mutex<usize>,
}

impl FakeTransport {
    fn new(script: Vec<Attempt>) -> Arc<Self> {
        Arc::new(Self {
            script: Mutex::new(script.into()),
            requests: Mutex::new(Vec::new()),
            delivered: Mutex::new(0),
        })
    }

    fn requests(&self) -> Vec<HttpRequest> {
        self.requests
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
}

impl Transport for FakeTransport {
    fn send<'a>(&'a self, _request: HttpRequest) -> BoxFuture<'a, Result<HttpResponse>> {
        Box::pin(async { Err(Error::Unsupported("these tests only stream".to_owned())) })
    }

    fn stream<'a>(
        &'a self,
        request: HttpRequest,
        sink: &'a mut (dyn FnMut(&[u8]) -> bool + Send),
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            if let Ok(mut requests) = self.requests.lock() {
                requests.push(request);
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
                    return Ok(());
                }
            }
            match attempt.error {
                Some(error) => Err(Error::Transport(error)),
                None => Ok(()),
            }
        })
    }
}

/// Everything one [`SseSubscription::run`] call did.
#[derive(Default)]
struct Recorded {
    frames: Vec<SseFrame>,
    sleeps: Vec<Duration>,
    last_error: Option<String>,
}

fn run(
    subscription: SseSubscription,
    stop: impl Fn(&SseFrame) -> bool + Send,
) -> (Recorded, Result<()>) {
    let mut subscription = subscription;
    let frames = Arc::new(Mutex::new(Vec::new()));
    let sleeps = Arc::new(Mutex::new(Vec::new()));
    let recorded_frames = Arc::clone(&frames);
    let on_frame = move |frame: SseFrame| -> bool {
        let halt = stop(&frame);
        if let Ok(mut recorded) = recorded_frames.lock() {
            recorded.push(frame);
        }
        !halt
    };
    let recorded_sleeps = Arc::clone(&sleeps);
    let sleep = move |delay: Duration| {
        if let Ok(mut recorded) = recorded_sleeps.lock() {
            recorded.push(delay);
            // A subscriber that keeps reconnecting after the script ran out
            // would hang the test, so fail loudly instead.
            assert!(
                recorded.len() <= 32,
                "the subscriber never stopped reconnecting"
            );
        }
        std::future::ready(())
    };
    let outcome = block_on(subscription.run(on_frame, sleep));
    let recorded = Recorded {
        frames: frames.lock().map(|guard| guard.clone()).unwrap_or_default(),
        sleeps: sleeps.lock().map(|guard| guard.clone()).unwrap_or_default(),
        last_error: subscription.last_error().map(str::to_owned),
    };
    (recorded, outcome)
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

#[test]
fn delivers_events_at_every_chunk_boundary() {
    // The `user_updated` frame is cut mid-line, so it can only be delivered
    // once the second chunk completes its terminating blank line.
    let transport = FakeTransport::new(vec![Attempt::text(&[
        "event: connected\ndata: {\"revision\":42}\n\n",
        "event: user_updated\ndata: {\"revision\":43,\"type\":\"user_upd",
        "ated\",\"username\":\"Notch\"}\n\n",
        "event: never_reached\ndata: {\"revision\":44}\n\n",
    ])]);
    let (recorded, outcome) = run(SseSubscription::new(transport.clone(), config()), |frame| {
        frame.event.as_deref() == Some("user_updated")
    });

    assert!(outcome.is_ok(), "{outcome:?}");
    assert_eq!(recorded.frames.len(), 2, "{:?}", recorded.frames);
    assert!(recorded.frames[0].is_connected());
    assert_eq!(recorded.frames[1].event.as_deref(), Some("user_updated"));
    match ChangeEvent::parse(&recorded.frames[1].data) {
        Ok(event) => {
            assert_eq!(event.revision, 43);
            assert_eq!(event.username.as_deref(), Some("Notch"));
        }
        Err(error) => panic!("stream payload did not parse: {error}"),
    }

    // Delivery is incremental: the split frame only completes on the third
    // chunk, and the fourth was never pulled once the handler asked to stop.
    assert_eq!(transport.delivered_chunks(), 3);
    assert!(recorded.sleeps.is_empty(), "{:?}", recorded.sleeps);
    let requests = transport.requests();
    assert_eq!(requests.len(), 1);
    assert_stream_request(&requests[0]);
    assert!(!requests[0].headers.contains_key("last-event-id"));
}

#[test]
fn ignores_comment_and_heartbeat_lines() {
    let transport = FakeTransport::new(vec![Attempt::text(&[
        ": keepalive\n\n",
        ":\n",
        ": ping\n\n",
        "event: user_updated\ndata: {\"type\":\"user_updated\"}\n\n",
    ])]);
    let (recorded, outcome) = run(SseSubscription::new(transport.clone(), config()), |frame| {
        frame.event.as_deref() == Some("user_updated")
    });

    assert!(outcome.is_ok(), "{outcome:?}");
    assert_eq!(recorded.frames.len(), 1, "{:?}", recorded.frames);
    assert_eq!(recorded.frames[0].data, "{\"type\":\"user_updated\"}");
    assert_eq!(transport.requests().len(), 1);
}

#[test]
fn resumes_after_the_last_event_id() {
    let transport = FakeTransport::new(vec![
        Attempt::text(&[
            "id: 43\nevent: user_updated\ndata: {\"revision\":43,\"type\":\"user_updated\"}\n\n",
        ])
        .then_fails("connection reset"),
        Attempt::text(&[
            "id: 44\nevent: group_updated\ndata: {\"revision\":44,\"type\":\"group_updated\",\"group\":\"vip\"}\n\n",
        ]),
    ]);
    let (recorded, outcome) = run(SseSubscription::new(transport.clone(), config()), |frame| {
        frame.event.as_deref() == Some("group_updated")
    });

    assert!(outcome.is_ok(), "{outcome:?}");
    assert_eq!(recorded.frames.len(), 2, "{:?}", recorded.frames);
    // The error of the dropped connection is cleared by the resumed event.
    assert_eq!(recorded.last_error, None);

    let requests = transport.requests();
    assert_eq!(requests.len(), 2);
    assert_stream_request(&requests[0]);
    assert!(!requests[0].headers.contains_key("last-event-id"));
    assert_stream_request(&requests[1]);
    assert_eq!(
        requests[1].headers.get("last-event-id").map(String::as_str),
        Some("43")
    );
    // A delivered event resets the backoff, so the reconnect waits the minimum.
    assert_eq!(recorded.sleeps, vec![RECONNECT_INITIAL]);
}

#[test]
fn backs_off_to_the_cap_between_reconnects() {
    let mut script: Vec<Attempt> = (0..7)
        .map(|_| Attempt::failing("connection refused"))
        .collect();
    script.push(Attempt::text(&[
        "event: connected\ndata: {\"revision\":50}\n\n",
    ]));
    let transport = FakeTransport::new(script);
    let (recorded, outcome) = run(
        SseSubscription::new(transport.clone(), config()),
        SseFrame::is_connected,
    );

    assert!(outcome.is_ok(), "{outcome:?}");
    assert_eq!(
        recorded.sleeps,
        vec![
            Duration::from_secs(1),
            Duration::from_secs(2),
            Duration::from_secs(4),
            Duration::from_secs(8),
            Duration::from_secs(16),
            RECONNECT_MAX,
            RECONNECT_MAX,
        ]
    );
    let requests = transport.requests();
    assert_eq!(requests.len(), 8);
    for request in &requests {
        assert_stream_request(request);
        assert!(!request.headers.contains_key("last-event-id"));
    }
}

#[test]
fn resets_the_backoff_after_a_delivered_event() {
    let transport = FakeTransport::new(vec![
        Attempt::failing("connection refused"),
        Attempt::failing("connection refused"),
        Attempt::text(&[
            "id: 7\nevent: user_updated\ndata: {\"revision\":7,\"type\":\"user_updated\"}\n\n",
        ])
        .then_fails("connection reset"),
        Attempt::text(&["event: connected\ndata: {\"revision\":8}\n\n"]),
    ]);
    let (recorded, outcome) = run(
        SseSubscription::new(transport.clone(), config()),
        SseFrame::is_connected,
    );

    assert!(outcome.is_ok(), "{outcome:?}");
    assert_eq!(
        recorded.sleeps,
        vec![
            Duration::from_secs(1),
            Duration::from_secs(2),
            RECONNECT_INITIAL,
        ]
    );
}

#[test]
fn stops_cleanly_when_the_handler_returns_false() {
    let transport = FakeTransport::new(vec![Attempt::text(&[
        "data: {\"type\":\"stop\"}\n\n",
        "data: {\"type\":\"after_stop\"}\n\n",
        "data: {\"type\":\"never\"}\n\n",
    ])]);
    let (recorded, outcome) = run(SseSubscription::new(transport.clone(), config()), |frame| {
        frame.data.contains("\"stop\"")
    });

    assert!(outcome.is_ok(), "{outcome:?}");
    assert_eq!(recorded.frames.len(), 1, "{:?}", recorded.frames);
    assert_eq!(transport.delivered_chunks(), 1);
    assert_eq!(transport.requests().len(), 1);
    assert!(recorded.sleeps.is_empty(), "{:?}", recorded.sleeps);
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
    assert_eq!(bytes[cut - 1], 0xC3);
    assert_eq!(bytes[cut] & 0xC0, 0x80);

    let transport = FakeTransport::new(vec![Attempt::bytes(&[&bytes[..cut], &bytes[cut..]])]);
    let (recorded, outcome) = run(SseSubscription::new(transport.clone(), config()), |frame| {
        frame.event.is_some()
    });

    assert!(outcome.is_ok(), "{outcome:?}");
    assert_eq!(recorded.frames.len(), 1, "{:?}", recorded.frames);
    assert_eq!(
        recorded.frames[0].data,
        "{\"username\":\"Grüße\",\"type\":\"user_updated\"}"
    );
}

#[test]
fn refuses_to_subscribe_without_a_read_token() {
    let mut config = config();
    config.api.token.clear();
    let transport = FakeTransport::new(Vec::new());
    let (recorded, outcome) = run(SseSubscription::new(transport.clone(), config), |_| true);

    assert!(matches!(outcome, Err(Error::Config(_))), "{outcome:?}");
    assert!(transport.requests().is_empty());
    assert!(recorded.sleeps.is_empty());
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
    let outcome = block_on(Buffering.stream(request, &mut sink));

    assert!(matches!(outcome, Err(Error::Unsupported(_))), "{outcome:?}");
}
