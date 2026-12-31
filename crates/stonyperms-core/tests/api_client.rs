//! HTTP client contract tests driven by an in-memory [`Transport`].
//!
//! These tests pin the client to `docs/http-api.md` in `stonyperms-gate`: the
//! request line, headers, encoding, error envelope mapping, and the write-tier
//! fail-closed rules.

use std::collections::BTreeMap;
use std::future::Future;
use std::pin::pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, Waker};

use stonyperms_core::api::{
    BoxFuture, HttpRequest, HttpResponse, ParentMode, SnapshotFetch, Transport,
};
use stonyperms_core::{Config, Error, StonyPermsClient};

const READ_TOKEN: &str = "read-token-0123456789abcdef";
const WRITE_TOKEN: &str = "write-token-0123456789abcdef";
const BASE_URL: &str = "http://127.0.0.1:8737";
const UUID: &str = "069a79f4-44e9-4726-a5be-fca90e38aaf5";
const UUID_2: &str = "f51d0bc4-8018-4c5c-8852-98aed2807587";

/// Minimal executor for the client's non-`Send` boxed futures.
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

/// A [`Transport`] that records requests and replays queued responses.
#[derive(Default)]
struct MockTransport {
    requests: Mutex<Vec<HttpRequest>>,
    responses: Mutex<Vec<HttpResponse>>,
}

impl MockTransport {
    fn new(responses: Vec<HttpResponse>) -> Arc<Self> {
        Arc::new(Self {
            requests: Mutex::new(Vec::new()),
            responses: Mutex::new(responses),
        })
    }

    fn requests(&self) -> Vec<HttpRequest> {
        self.requests
            .lock()
            .map(|guard| guard.clone())
            .unwrap_or_default()
    }

    fn only_request(&self) -> HttpRequest {
        let requests = self.requests();
        assert_eq!(
            requests.len(),
            1,
            "expected exactly one request: {requests:?}"
        );
        requests[0].clone()
    }

    fn assert_no_requests(&self) {
        let requests = self.requests();
        assert!(
            requests.is_empty(),
            "transport must not be called: {requests:?}"
        );
    }
}

impl Transport for MockTransport {
    fn send<'a>(
        &'a self,
        request: HttpRequest,
    ) -> BoxFuture<'a, stonyperms_core::Result<HttpResponse>> {
        Box::pin(async move {
            if let Ok(mut requests) = self.requests.lock() {
                requests.push(request);
            }
            let response = self
                .responses
                .lock()
                .map(|mut responses| {
                    if responses.is_empty() {
                        None
                    } else {
                        Some(responses.remove(0))
                    }
                })
                .unwrap_or_default();
            response
                .ok_or_else(|| Error::Transport("mock transport ran out of responses".to_owned()))
        })
    }
}

fn client(responses: Vec<HttpResponse>) -> (Arc<MockTransport>, StonyPermsClient) {
    let transport = MockTransport::new(responses);
    let client = StonyPermsClient::new(transport.clone(), config());
    (transport, client)
}

fn config() -> Config {
    let mut config = Config::with_defaults();
    config.mode = stonyperms_core::config::Mode::Bridge;
    config.api.base_url = BASE_URL.to_owned();
    config.api.token = READ_TOKEN.to_owned();
    config.bridge.default_actor = "pumpkin".to_owned();
    config
}

fn write_config() -> Config {
    let mut config = config();
    config.api.write_enabled = true;
    config.api.write_token = WRITE_TOKEN.to_owned();
    config
}

fn response(status: u16, body: &str) -> HttpResponse {
    HttpResponse {
        status,
        headers: BTreeMap::new(),
        body: body.as_bytes().to_vec(),
    }
}

fn response_with(status: u16, body: &str, headers: &[(&str, &str)]) -> HttpResponse {
    let mut response = response(status, body);
    for (name, value) in headers {
        response
            .headers
            .insert(name.to_ascii_lowercase(), (*value).to_owned());
    }
    response
}

fn body_json(request: &HttpRequest) -> serde_json::Value {
    let body = request.body.as_ref().expect("request must carry a body");
    serde_json::from_slice(body).expect("request body must be JSON")
}

fn contexts(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    pairs
        .iter()
        .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
        .collect()
}

fn snapshot_body(revision: u64) -> String {
    format!(
        r#"{{"schemaVersion":1,"revision":{revision},"generatedAt":"2026-11-21T12:00:00Z","ttlSeconds":30,"user":{{"username":"Notch","primaryGroup":"default","synthetic":false}},"groups":[],"nodes":[]}}"#
    )
}

fn write_client(settings: Config, transport: Arc<MockTransport>) -> StonyPermsClient {
    StonyPermsClient::new(transport, settings)
}

fn rotation_client(responses: Vec<HttpResponse>) -> (Arc<MockTransport>, StonyPermsClient) {
    let transport = MockTransport::new(responses);
    let mut settings = config();
    settings.api.read_tokens = vec![
        READ_TOKEN.to_owned(),
        "second-token-0123456789abcdef".to_owned(),
    ];
    (
        transport.clone(),
        StonyPermsClient::new(transport, settings),
    )
}

#[test]
fn rotation_retries_next_token_on_401() {
    let (transport, client) = rotation_client(vec![
        response(401, r#"{"error":"unauthorized"}"#),
        response(200, &snapshot_body(9)),
    ]);

    let fetch = block_on(client.snapshot(UUID.parse().expect("uuid"), &BTreeMap::new(), None))
        .expect("snapshot should succeed on the rotated token");
    assert!(matches!(fetch, SnapshotFetch::Modified { .. }));

    let requests = transport.requests();
    assert_eq!(requests.len(), 2, "expected one retry: {requests:?}");
    assert_eq!(
        requests[0].headers.get("authorization"),
        Some(&format!("Bearer {READ_TOKEN}"))
    );
    assert_eq!(
        requests[1].headers.get("authorization"),
        Some(&"Bearer second-token-0123456789abcdef".to_owned())
    );
}

#[test]
fn rotation_exhausts_tokens_before_failing() {
    let (transport, client) = rotation_client(vec![
        response(401, r#"{"error":"unauthorized"}"#),
        response(401, r#"{"error":"unauthorized"}"#),
    ]);

    let result = block_on(client.snapshot(UUID.parse().expect("uuid"), &BTreeMap::new(), None));
    assert!(result.is_err(), "expected failure after exhausting tokens");
    assert_eq!(transport.requests().len(), 2);
}

#[test]
fn snapshot_sends_read_token_and_accept_header() {
    let (transport, client) = client(vec![response_with(
        200,
        &snapshot_body(42),
        &[("ETag", "\"sp-1-42-abc\""), ("X-StonyPerms-Revision", "42")],
    )]);

    let fetch = block_on(client.snapshot(UUID.parse().expect("uuid"), &BTreeMap::new(), None))
        .expect("snapshot should succeed");
    let SnapshotFetch::Modified { snapshot, etag } = fetch else {
        unreachable!("expected a modified snapshot");
    };

    assert_eq!(snapshot.revision, 42);
    assert_eq!(snapshot.schema_version, 1);
    assert_eq!(snapshot.user.username, "Notch");
    assert_eq!(
        snapshot.user.uuid.map(|uuid| uuid.to_string()),
        Some(UUID.to_owned())
    );
    assert_eq!(etag.as_deref(), Some("\"sp-1-42-abc\""));

    let request = transport.only_request();
    assert_eq!(request.method.as_str(), "GET");
    assert_eq!(request.url, format!("{BASE_URL}/v1/players/{UUID}"));
    assert_eq!(
        request.headers.get("authorization"),
        Some(&format!("Bearer {READ_TOKEN}"))
    );
    assert_eq!(
        request.headers.get("accept").map(String::as_str),
        Some("application/json")
    );
    assert!(!request.headers.contains_key("content-type"));
    assert!(!request.headers.contains_key("if-none-match"));
    assert!(request.body.is_none());
}

#[test]
fn snapshot_encodes_contexts_as_sorted_query_pairs() {
    let (transport, client) = client(vec![response(200, &snapshot_body(7))]);
    let contexts = contexts(&[
        ("world", "hub one"),
        ("server", "lobby"),
        ("region", "eu&us"),
    ]);

    let fetch = block_on(client.snapshot(UUID.parse().expect("uuid"), &contexts, None))
        .expect("snapshot should succeed");
    assert!(matches!(fetch, SnapshotFetch::Modified { .. }));

    let request = transport.only_request();
    assert_eq!(
        request.url,
        format!("{BASE_URL}/v1/players/{UUID}?region=eu%26us&server=lobby&world=hub%20one")
    );
}

#[test]
fn invalid_contexts_fail_before_transport() {
    let (transport, client) = client(vec![response(200, &snapshot_body(1))]);
    let bad_key = contexts(&[("Server", "lobby")]);
    let error = block_on(client.snapshot(UUID.parse().expect("uuid"), &bad_key, None))
        .err()
        .map(|error| error.to_string());
    assert!(
        error
            .as_ref()
            .is_some_and(|message| message.contains("context key")),
        "{error:?}"
    );

    let long_value = "x".repeat(129);
    let too_long = contexts(&[("server", long_value.as_str())]);
    let error = block_on(client.check(UUID.parse().expect("uuid"), "a.b", &too_long)).err();
    assert!(matches!(error, Some(Error::Config(_))), "{error:?}");

    transport.assert_no_requests();
}

#[test]
fn snapshot_handles_304_not_modified() {
    let (transport, client) = client(vec![
        response_with(304, "", &[("ETag", "\"sp-1-42-abc\"")]),
        response(304, ""),
    ]);
    let uuid = UUID.parse().expect("uuid");

    let fetch = block_on(client.snapshot(uuid, &BTreeMap::new(), Some("\"sp-1-42-abc\"")))
        .expect("304 should succeed");
    match fetch {
        SnapshotFetch::NotModified { etag } => {
            assert_eq!(etag.as_deref(), Some("\"sp-1-42-abc\""));
        }
        SnapshotFetch::Modified { .. } => unreachable!("expected not modified"),
    }

    let request = transport.only_request();
    assert_eq!(
        request.headers.get("if-none-match").map(String::as_str),
        Some("\"sp-1-42-abc\"")
    );

    let fetch =
        block_on(client.snapshot(uuid, &BTreeMap::new(), None)).expect("304 should succeed");
    match fetch {
        SnapshotFetch::NotModified { etag } => assert!(etag.is_none()),
        SnapshotFetch::Modified { .. } => unreachable!("expected not modified"),
    }
    assert!(
        !transport.requests()[1]
            .headers
            .contains_key("if-none-match")
    );
}

#[test]
fn batch_snapshots_enforces_uuid_limits() {
    let (transport, client) = client(vec![response(200, "{}")]);

    let error = block_on(client.batch_snapshots(&[], &BTreeMap::new())).err();
    assert!(matches!(error, Some(Error::Config(_))), "{error:?}");

    let too_many = (0..101).map(uuid_from).collect::<Vec<_>>();
    let error = block_on(client.batch_snapshots(&too_many, &BTreeMap::new())).err();
    assert!(matches!(error, Some(Error::Config(_))), "{error:?}");

    transport.assert_no_requests();
}

#[test]
fn batch_snapshots_sends_body_and_reads_revision_header() {
    let (transport, client) = client(vec![response_with(
        200,
        r#"{"schemaVersion":1,"revision":1,"players":{}}"#,
        &[("X-StonyPerms-Revision", "42")],
    )]);
    let uuids = [UUID.parse().expect("uuid"), UUID_2.parse().expect("uuid")];
    let contexts = contexts(&[("server", "survival")]);

    let batch = block_on(client.batch_snapshots(&uuids, &contexts)).expect("batch should succeed");
    assert_eq!(batch.revision, 42);
    assert!(batch.players.is_empty());

    let request = transport.only_request();
    assert_eq!(request.method.as_str(), "POST");
    assert_eq!(request.url, format!("{BASE_URL}/v1/players/batch"));
    assert_eq!(
        request.headers.get("authorization"),
        Some(&format!("Bearer {READ_TOKEN}"))
    );
    assert_eq!(
        request.headers.get("content-type").map(String::as_str),
        Some("application/json")
    );
    let body = body_json(&request);
    assert_eq!(body["uuids"], serde_json::json!([UUID, UUID_2]));
    assert_eq!(body["contexts"], serde_json::json!({"server": "survival"}));
}

#[test]
fn batch_snapshots_keeps_body_revision_without_a_usable_header() {
    let (transport, client) = client(vec![
        response(200, r#"{"schemaVersion":1,"revision":9,"players":{}}"#),
        response_with(
            200,
            r#"{"schemaVersion":1,"revision":9,"players":{}}"#,
            &[("X-StonyPerms-Revision", "not-a-number")],
        ),
    ]);
    let uuids = [UUID.parse().expect("uuid")];

    let batch = block_on(client.batch_snapshots(&uuids, &BTreeMap::new())).expect("batch");
    assert_eq!(batch.revision, 9);

    let batch = block_on(client.batch_snapshots(&uuids, &BTreeMap::new())).expect("batch");
    assert_eq!(
        batch.revision, 9,
        "malformed header must not reset the revision"
    );
    assert_eq!(transport.requests().len(), 2);
}

#[test]
fn batch_snapshots_tolerates_non_object_body() {
    let (transport, client) = client(vec![response_with(
        200,
        r#"[{"revision":1}]"#,
        &[("X-StonyPerms-Revision", "42")],
    )]);
    let uuids = [UUID.parse().expect("uuid")];
    let error = block_on(client.batch_snapshots(&uuids, &BTreeMap::new())).err();
    assert!(matches!(error, Some(Error::Decode(_))), "{error:?}");
    assert_eq!(transport.requests().len(), 1);
}

#[test]
fn check_sends_body_and_parses_tri_state_value() {
    let (transport, client) = client(vec![response(
        200,
        r#"{"value":"true","source":"group:admin:wildcard(*)","revision":42}"#,
    )]);

    let result = block_on(client.check(
        UUID.parse().expect("uuid"),
        "example.node",
        &contexts(&[("server", "lobby")]),
    ))
    .expect("check should succeed");
    assert_eq!(result.value, "true");
    assert_eq!(result.source, "group:admin:wildcard(*)");
    assert_eq!(result.revision, 42);

    let request = transport.only_request();
    assert_eq!(request.method.as_str(), "POST");
    assert_eq!(request.url, format!("{BASE_URL}/v1/check"));
    let body = body_json(&request);
    assert_eq!(body["uuid"], serde_json::json!(UUID));
    assert_eq!(body["permission"], serde_json::json!("example.node"));
    assert_eq!(body["contexts"], serde_json::json!({"server": "lobby"}));
}

#[test]
fn maps_structured_error_envelopes() {
    let (transport, client) = client(vec![
        response(
            403,
            r#"{"error":"insufficient_scope","message":"write token required"}"#,
        ),
        response(
            404,
            r#"{"error":"user_not_found","message":"no such user"}"#,
        ),
        response(500, "internal error, see logs"),
    ]);
    let uuid = UUID.parse().expect("uuid");

    let error = block_on(client.snapshot(uuid, &BTreeMap::new(), None)).err();
    match error {
        Some(Error::Api {
            status,
            code,
            message,
        }) => {
            assert_eq!(status, 403);
            assert_eq!(code, "insufficient_scope");
            assert_eq!(message, "write token required");
        }
        other => unreachable!("expected an api error, got {other:?}"),
    }

    let error = block_on(client.user("Notch")).err();
    assert!(error.as_ref().is_some_and(Error::is_not_found), "{error:?}");

    let error = block_on(client.snapshot(uuid, &BTreeMap::new(), None)).err();
    match error {
        Some(Error::Api {
            status,
            code,
            message,
        }) => {
            assert_eq!(status, 500);
            assert_eq!(code, "api_error");
            assert!(message.contains("internal error"), "{message}");
        }
        other => unreachable!("expected an api error, got {other:?}"),
    }
    assert_eq!(transport.requests().len(), 3);
}

#[test]
fn writes_fail_closed_before_the_transport() {
    let (transport, client) = client(vec![response(200, "{}")]);

    let error = block_on(client.ensure_user(None, "Notch", false, None)).err();
    assert!(matches!(error, Some(Error::WriteDisabled)), "{error:?}");

    let error = block_on(client.reload(None)).err();
    assert!(matches!(error, Some(Error::WriteDisabled)), "{error:?}");

    let error = block_on(client.logs("limit=10")).err();
    assert!(matches!(error, Some(Error::WriteDisabled)), "{error:?}");

    // A write token shorter than the 16 character minimum also fails closed.
    let mut short = write_config();
    short.api.write_token = "tooshort".to_owned();
    let short_client = StonyPermsClient::new(transport.clone(), short.clone());
    let error = block_on(short_client.set_primary_group("Notch", "vip", None)).err();
    assert!(matches!(error, Some(Error::WriteDisabled)), "{error:?}");

    // A read token never stands in for a missing write token.
    let mut read_only = short;
    read_only.api.write_token = String::new();
    let read_client = StonyPermsClient::new(transport.clone(), read_only);
    let error = block_on(read_client.ensure_user(None, "Notch", false, None)).err();
    assert!(matches!(error, Some(Error::WriteDisabled)), "{error:?}");

    transport.assert_no_requests();
}

#[test]
fn writes_send_actor_and_idempotency_headers() {
    let transport = MockTransport::new(vec![response_with(
        200,
        r#"{"revision":51}"#,
        &[("X-StonyPerms-Revision", "51")],
    )]);
    let client = write_client(write_config(), transport.clone());

    let result = block_on(client.add_parent(
        "Notch",
        "vip",
        ParentMode::Accumulate,
        2_592_000,
        &contexts(&[("server", "lobby")]),
        true,
        Some("chaonius-store"),
        Some("req-42"),
    ))
    .expect("write should succeed");
    assert_eq!(result.revision, 51);
    assert!(!result.replayed);
    assert_eq!(result.body["revision"], serde_json::json!(51));

    let request = transport.only_request();
    assert_eq!(request.method.as_str(), "POST");
    assert_eq!(request.url, format!("{BASE_URL}/v1/users/Notch/parents"));
    assert_eq!(
        request.headers.get("authorization"),
        Some(&format!("Bearer {WRITE_TOKEN}"))
    );
    assert_eq!(
        request
            .headers
            .get("x-stonyperms-actor")
            .map(String::as_str),
        Some("chaonius-store")
    );
    assert_eq!(
        request.headers.get("idempotency-key").map(String::as_str),
        Some("req-42")
    );
    let body = body_json(&request);
    assert_eq!(body["group"], serde_json::json!("vip"));
    assert_eq!(body["mode"], serde_json::json!("accumulate"));
    assert_eq!(body["durationSeconds"], serde_json::json!(2_592_000));
    assert_eq!(body["setPrimary"], serde_json::json!(true));
    assert_eq!(body["contexts"], serde_json::json!({"server": "lobby"}));
}

#[test]
fn writes_default_the_actor_from_configuration() {
    let transport = MockTransport::new(vec![response(200, r#"{"revision":7}"#)]);
    let client = write_client(write_config(), transport.clone());

    block_on(client.ensure_user(None, "Notch", false, None)).expect("write should succeed");

    let request = transport.only_request();
    assert_eq!(
        request
            .headers
            .get("x-stonyperms-actor")
            .map(String::as_str),
        Some("pumpkin")
    );
    assert!(!request.headers.contains_key("idempotency-key"));
    let body = body_json(&request);
    assert_eq!(body["username"], serde_json::json!("Notch"));
    assert_eq!(body["createOffline"], serde_json::json!(false));
    assert!(body.get("uuid").is_none());
}

#[test]
fn writes_parse_replay_header_and_fall_back_to_header_revision() {
    let transport = MockTransport::new(vec![response_with(
        200,
        r#"{"applied":1}"#,
        &[
            ("X-Idempotency-Replayed", "TRUE"),
            ("X-StonyPerms-Revision", "55"),
        ],
    )]);
    let client = write_client(write_config(), transport.clone());

    let result = block_on(client.reload(Some("ops"))).expect("write should succeed");
    assert!(result.replayed);
    assert_eq!(result.revision, 55);
    assert_eq!(result.body["applied"], serde_json::json!(1));

    let request = transport.only_request();
    assert_eq!(request.method.as_str(), "POST");
    assert_eq!(request.url, format!("{BASE_URL}/v1/reload"));
    assert!(request.body.is_none());
    assert!(!request.headers.contains_key("content-type"));
}

#[test]
fn logs_use_the_write_token_and_query() {
    let transport = MockTransport::new(vec![response(200, r#"{"revision":3,"logs":[]}"#)]);
    let client = write_client(write_config(), transport.clone());

    let logs = block_on(client.logs("?limit=10")).expect("logs should succeed");
    assert_eq!(logs["revision"], serde_json::json!(3));

    let request = transport.only_request();
    assert_eq!(request.method.as_str(), "GET");
    assert_eq!(request.url, format!("{BASE_URL}/v1/logs?limit=10"));
    assert_eq!(
        request.headers.get("authorization"),
        Some(&format!("Bearer {WRITE_TOKEN}"))
    );
}

#[test]
fn missing_read_token_fails_before_the_transport() {
    let transport = MockTransport::new(vec![response(200, "{}")]);
    let mut config = config();
    config.api.token = String::new();
    let client = StonyPermsClient::new(transport.clone(), config);

    let error = block_on(client.health()).err();
    match error {
        Some(Error::Config(message)) => assert!(message.contains("read token"), "{message}"),
        other => unreachable!("expected a config error, got {other:?}"),
    }
    transport.assert_no_requests();
}

#[test]
fn write_enabled_requires_flag_and_token() {
    let transport = MockTransport::new(vec![]);
    let client = StonyPermsClient::new(transport, config());
    assert!(!client.write_enabled());

    let transport = MockTransport::new(vec![]);
    let client = StonyPermsClient::new(transport, write_config());
    assert!(client.write_enabled());
    assert_eq!(client.base_url(), BASE_URL);
}

fn uuid_from(index: usize) -> uuid::Uuid {
    uuid::Uuid::from_u128(index as u128)
}

#[test]
fn search_encodes_the_query_and_uses_the_read_token() {
    let (transport, client) = client(vec![response(
        200,
        r#"{"revision":9,"query":"vip.fly","groupHits":[{"targetType":"group","target":"vip","nodeKey":"vip.fly","value":true}],"userHits":[]}"#,
    )]);

    let result = block_on(client.search(" vip fly ")).expect("search must decode");

    assert_eq!(result.revision, 9);
    assert_eq!(result.query, "vip.fly");
    assert_eq!(result.group_hits.len(), 1);
    assert_eq!(result.group_hits[0].target, "vip");
    assert!(result.user_hits.is_empty());

    let request = transport.only_request();
    assert_eq!(request.method.as_str(), "GET");
    assert_eq!(request.url, format!("{BASE_URL}/v1/search?q=vip%20fly"));
    assert_eq!(
        request.headers.get("authorization"),
        Some(&format!("Bearer {READ_TOKEN}"))
    );
}

#[test]
fn editor_session_needs_the_write_tier_before_the_transport() {
    let transport = MockTransport::new(vec![]);
    let client = StonyPermsClient::new(transport.clone(), config());

    let error =
        block_on(client.create_editor_session(serde_json::json!({"actor": "x"}), Some("x"))).err();

    assert!(matches!(error, Some(Error::WriteDisabled)), "{error:?}");
    transport.assert_no_requests();
}

#[test]
fn editor_session_returns_the_browser_url() {
    let transport = MockTransport::new(vec![response_with(
        201,
        r#"{"token":"tok","url":"http://127.0.0.1:8737/editor","expiresAt":1730000000,"liveSave":true}"#,
        &[("x-stonyperms-revision", "12")],
    )]);
    let client = StonyPermsClient::new(transport.clone(), write_config());

    let session = block_on(client.create_editor_session(
        serde_json::json!({"actor": "Console", "commandAlias": "stonyperms"}),
        Some("Console"),
    ))
    .expect("session must decode");

    assert_eq!(session.url, "http://127.0.0.1:8737/editor");
    assert!(session.live_save);
    assert_eq!(session.token, "tok");

    let request = transport.only_request();
    assert_eq!(request.method.as_str(), "POST");
    assert_eq!(request.url, format!("{BASE_URL}/v1/editor/sessions"));
    assert_eq!(
        request.headers.get("authorization"),
        Some(&format!("Bearer {WRITE_TOKEN}"))
    );
    assert_eq!(body_json(&request)["commandAlias"], "stonyperms");
}

#[test]
fn tree_session_reports_the_node_count() {
    let transport = MockTransport::new(vec![response_with(
        201,
        r#"{"token":"tree","url":"http://127.0.0.1:8737/tree","expiresAt":1730000000,"count":42}"#,
        &[],
    )]);
    let client = StonyPermsClient::new(transport.clone(), write_config());

    let session = block_on(client.create_tree_session(
        serde_json::json!({"actor": "Console", "root": "."}),
        Some("Console"),
    ))
    .expect("tree session must decode");

    assert_eq!(session.count, 42);
    assert!(!session.live_save);
    assert_eq!(
        transport.only_request().url,
        format!("{BASE_URL}/v1/tree/sessions")
    );
}

#[test]
fn apply_edits_posts_the_portable_code() {
    let transport = MockTransport::new(vec![response_with(
        200,
        r#"{"revision":21,"groupsUpdated":2,"groupsDeleted":1,"tracksUpdated":0,"tracksDeleted":0,"usersUpdated":3,"usersDeleted":0}"#,
        &[("x-stonyperms-revision", "21")],
    )]);
    let client = StonyPermsClient::new(transport.clone(), write_config());

    let response =
        block_on(client.apply_edits("sp1_abc", Some("Console"))).expect("applyedits must decode");

    assert_eq!(response.revision, 21);
    assert_eq!(response.body["usersUpdated"], 3);

    let request = transport.only_request();
    assert_eq!(request.method.as_str(), "POST");
    assert_eq!(request.url, format!("{BASE_URL}/v1/editor/applyedits"));
    assert_eq!(body_json(&request)["code"], "sp1_abc");
}

#[test]
fn catalog_uses_the_read_tier_and_posts_the_vocabulary() {
    let (transport, client) = client(vec![response(
        200,
        r#"{"ok":true,"server":"pumpkin-test","permissions":2,"contexts":{"server":["pumpkin-test"]}}"#,
    )]);
    let mut contexts = BTreeMap::new();
    contexts.insert("server".to_owned(), vec!["pumpkin-test".to_owned()]);

    let result = block_on(client.report_catalog(
        "pumpkin-test",
        &["stonyperms-pumpkin:admin".to_owned()],
        &contexts,
    ))
    .expect("catalog must decode");

    assert_eq!(result["permissions"], 2);

    let request = transport.only_request();
    assert_eq!(request.method.as_str(), "POST");
    assert_eq!(request.url, format!("{BASE_URL}/v1/backends/catalog"));
    assert_eq!(
        request.headers.get("authorization"),
        Some(&format!("Bearer {READ_TOKEN}")),
        "the catalog push is read tier, so no write token is needed"
    );
    let body = body_json(&request);
    assert_eq!(body["server"], "pumpkin-test");
    assert_eq!(body["permissions"][0], "stonyperms-pumpkin:admin");
    assert_eq!(body["contexts"]["server"][0], "pumpkin-test");
}

#[test]
fn track_assignment_posts_and_clears_both_subjects() {
    let transport = MockTransport::new(vec![
        response_with(200, r#"{"revision":9}"#, &[("x-stonyperms-revision", "9")]),
        response_with(
            200,
            r#"{"revision":10,"removed":true}"#,
            &[("x-stonyperms-revision", "10")],
        ),
        response_with(
            200,
            r#"{"revision":11}"#,
            &[("x-stonyperms-revision", "11")],
        ),
    ]);
    let client = StonyPermsClient::new(transport.clone(), write_config());

    block_on(client.set_user_track(
        UUID,
        "staff",
        "mod",
        &contexts(&[("server", "lobby")]),
        Some("Console"),
    ))
    .expect("set track must decode");
    block_on(client.clear_user_track(UUID, "staff", Some("Console")))
        .expect("clear track must decode");
    block_on(client.set_group_track("vip", "staff", "mod", &contexts(&[]), Some("Console")))
        .expect("group track must decode");

    let requests = transport.requests();
    assert_eq!(requests.len(), 3);

    assert_eq!(requests[0].method.as_str(), "POST");
    assert_eq!(
        requests[0].url,
        format!("{BASE_URL}/v1/users/{UUID}/tracks/staff")
    );
    assert_eq!(body_json(&requests[0])["group"], "mod");
    assert_eq!(body_json(&requests[0])["contexts"]["server"], "lobby");

    assert_eq!(requests[1].method.as_str(), "DELETE");
    assert_eq!(
        requests[1].url,
        format!("{BASE_URL}/v1/users/{UUID}/tracks/staff")
    );

    assert_eq!(
        requests[2].url,
        format!("{BASE_URL}/v1/groups/vip/tracks/staff")
    );
}

#[test]
fn temporary_permission_writes_send_the_duration_and_temp_flag() {
    let transport = MockTransport::new(vec![
        response_with(200, r#"{"revision":9}"#, &[("x-stonyperms-revision", "9")]),
        response_with(
            200,
            r#"{"revision":10}"#,
            &[("x-stonyperms-revision", "10")],
        ),
    ]);
    let client = StonyPermsClient::new(transport.clone(), write_config());

    block_on(client.set_permission(
        UUID,
        "vip.fly",
        true,
        2_592_000,
        &contexts(&[]),
        Some("Console"),
    ))
    .expect("temporary set must decode");
    block_on(client.unset_permission(UUID, "vip.fly", true, &contexts(&[]), Some("Console")))
        .expect("temp-only unset must decode");

    let requests = transport.requests();
    assert_eq!(requests[0].method.as_str(), "POST");
    assert_eq!(body_json(&requests[0])["durationSeconds"], 2_592_000);
    assert_eq!(body_json(&requests[0])["value"], true);

    assert_eq!(requests[1].method.as_str(), "DELETE");
    assert_eq!(body_json(&requests[1])["tempOnly"], true);
}

#[test]
fn temporary_meta_and_affix_writes_send_the_duration() {
    let transport = MockTransport::new(vec![
        response_with(200, r#"{"revision":9}"#, &[("x-stonyperms-revision", "9")]),
        response_with(
            200,
            r#"{"revision":10}"#,
            &[("x-stonyperms-revision", "10")],
        ),
    ]);
    let client = StonyPermsClient::new(transport.clone(), write_config());

    block_on(client.set_meta(
        UUID,
        "rank",
        "gold",
        Some(7),
        3_600,
        &contexts(&[]),
        Some("Console"),
    ))
    .expect("temporary meta must decode");
    block_on(client.add_prefix(
        UUID,
        "&6[GOLD] ",
        10,
        3_600,
        &contexts(&[]),
        Some("Console"),
    ))
    .expect("temporary prefix must decode");

    let requests = transport.requests();
    assert_eq!(body_json(&requests[0])["durationSeconds"], 3_600);
    assert_eq!(body_json(&requests[0])["priority"], 7);
    assert_eq!(body_json(&requests[1])["durationSeconds"], 3_600);
    assert_eq!(body_json(&requests[1])["value"], "&6[GOLD] ");
}

#[test]
fn temp_only_meta_delete_sends_the_flag() {
    let transport = MockTransport::new(vec![response_with(
        200,
        r#"{"revision":9}"#,
        &[("x-stonyperms-revision", "9")],
    )]);
    let client = StonyPermsClient::new(transport.clone(), write_config());

    block_on(client.unset_meta(UUID, "rank", true, &contexts(&[]), Some("Console")))
        .expect("temp-only meta delete must decode");

    let request = transport.only_request();
    assert_eq!(request.method.as_str(), "DELETE");
    assert_eq!(request.url, format!("{BASE_URL}/v1/users/{UUID}/meta/rank"));
    assert_eq!(body_json(&request)["tempOnly"], true);
}

#[test]
fn bulk_update_posts_the_request_and_dry_run_flag() {
    let transport = MockTransport::new(vec![response_with(
        200,
        r#"{"dryRun":true,"groupsChanged":2,"usersChanged":3,"nodesAffected":5,"revision":9}"#,
        &[("x-stonyperms-revision", "9")],
    )]);
    let client = StonyPermsClient::new(transport.clone(), write_config());
    let request = stonyperms_core::model::BulkUpdateRequest {
        scope: "users".to_owned(),
        action: "update".to_owned(),
        field: "server".to_owned(),
        value: "lobby".to_owned(),
        constraints: vec![stonyperms_core::model::BulkConstraint {
            field: "permission".to_owned(),
            operator: "==".to_owned(),
            pattern: "vip.fly".to_owned(),
        }],
        dry_run: true,
    };

    let response =
        block_on(client.bulk_update(&request, Some("Console"))).expect("bulk must decode");

    assert_eq!(response.body["nodesAffected"], 5);
    let sent = transport.only_request();
    assert_eq!(sent.method.as_str(), "POST");
    assert_eq!(sent.url, format!("{BASE_URL}/v1/bulkupdate"));
    let body = body_json(&sent);
    assert_eq!(body["scope"], "users");
    assert_eq!(body["action"], "update");
    assert_eq!(body["field"], "server");
    assert_eq!(body["value"], "lobby");
    assert_eq!(body["dryRun"], true);
    assert_eq!(body["constraints"][0]["field"], "permission");
    assert_eq!(body["constraints"][0]["operator"], "==");
    assert_eq!(body["constraints"][0]["pattern"], "vip.fly");
}
