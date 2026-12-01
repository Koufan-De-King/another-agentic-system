//! The OpenAI-compatible adapter against an in-process stub of the endpoint, over real HTTP: the
//! `ChatModel` conformance suite, and what only this adapter has to say (the wire shape, the
//! bearer token, redirects, timeouts, size bounds).
#![allow(clippy::unwrap_used, clippy::expect_used, missing_docs)]

use orch_cell::Cell;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use axum::Router;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use orch_core::{Classify, ErrorClass};
use orch_model_openai::{BuildError, OpenAiChat, OpenAiConfig};
use orch_ports::testkit::chat_model::ModelFixture;
use orch_ports::{ChatModel, ChatRequest, ModelError};
use secrecy::SecretString;
use serde_json::{Value, json};

const SECRET: &str = "sk-test-0123456789-very-secret";

#[derive(Clone)]
enum Mode {
    Answer(String),
    /// 200 with this body, as it is.
    Body(String),
    Down,
    RateLimit(Option<&'static str>),
    Reject(String),
    RefuseKey,
    Nonsense,
    Hang,
    Redirect,
    /// 200 with a body over the adapter's bound.
    Huge,
}

struct Stub {
    mode: Cell<Mode>,
    body: Cell<Option<Value>>,
    authorization: Cell<Option<String>>,
    run_id: Cell<Option<String>>,
    paths: Cell<Vec<String>>,
    hits: AtomicUsize,
    /// What the stub accepts as the credential; `None` accepts any (or none).
    key: Option<&'static str>,
}

fn completion(text: &str) -> Value {
    json!({
        "id": "chatcmpl-1", "object": "chat.completion",
        "choices": [{"index": 0, "message": {"role": "assistant", "content": text}, "finish_reason": "stop"}]
    })
}

async fn chat(State(stub): State<Arc<Stub>>, headers: HeaderMap, body: String) -> Response {
    stub.hits.fetch_add(1, Ordering::SeqCst);
    stub.authorization.with(|state| {
        *state = headers
            .get(header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned)
    });
    stub.run_id.with(|state| {
        *state = headers
            .get("x-run-id")
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned)
    });
    stub.body
        .with(|state| *state = serde_json::from_str(&body).ok());
    if let Some(key) = stub.key {
        let want = format!("Bearer {key}");
        let got = stub.authorization.with(|state| state.clone());
        if got.as_deref() != Some(want.as_str()) {
            return (StatusCode::UNAUTHORIZED, "no key").into_response();
        }
    }
    let mode = stub.mode.with(|state| state.clone());
    match mode {
        Mode::Answer(text) => axum::Json(completion(&text)).into_response(),
        Mode::Body(text) => (
            StatusCode::OK,
            [(header::CONTENT_TYPE, "application/json")],
            text,
        )
            .into_response(),
        Mode::Down => (StatusCode::SERVICE_UNAVAILABLE, "overloaded").into_response(),
        Mode::RateLimit(after) => {
            let mut response = (StatusCode::TOO_MANY_REQUESTS, "slow down").into_response();
            if let Some(after) = after {
                response
                    .headers_mut()
                    .insert(header::RETRY_AFTER, after.parse().unwrap());
            }
            response
        }
        Mode::Reject(message) => (
            StatusCode::BAD_REQUEST,
            axum::Json(json!({"error": {"message": message, "type": "invalid_request_error"}})),
        )
            .into_response(),
        Mode::RefuseKey => (StatusCode::UNAUTHORIZED, "bad key").into_response(),
        Mode::Nonsense => (StatusCode::OK, "<html>not a completion</html>").into_response(),
        Mode::Hang => {
            tokio::time::sleep(Duration::from_secs(30)).await;
            StatusCode::OK.into_response()
        }
        Mode::Redirect => (
            StatusCode::FOUND,
            [(header::LOCATION, "http://127.0.0.1:1/elsewhere")],
        )
            .into_response(),
        Mode::Huge => (StatusCode::OK, "x".repeat(300 * 1024)).into_response(),
    }
}

async fn serve(prefix: &str, key: Option<&'static str>) -> (Arc<Stub>, String) {
    let stub = Arc::new(Stub {
        mode: Cell::new(Mode::Answer("A title".to_owned())),
        body: Cell::new(None),
        authorization: Cell::new(None),
        run_id: Cell::new(None),
        paths: Cell::new(Vec::new()),
        hits: AtomicUsize::new(0),
        key,
    });
    let path = format!("{prefix}/chat/completions");
    let app = Router::new()
        .route(&path, post(chat))
        .with_state(Arc::clone(&stub));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    stub.paths.with(|state| state.push(path));
    (stub, format!("http://{addr}{prefix}"))
}

fn model(base: &str, key: Option<&str>, timeout: Duration) -> OpenAiChat {
    let mut cfg = OpenAiConfig::new(base).with_timeout(timeout);
    if let Some(key) = key {
        cfg = cfg.with_api_key(SecretString::from(key.to_owned()));
    }
    OpenAiChat::new([(ENDPOINT.to_owned(), cfg)]).unwrap()
}

/// The name the one endpoint of most tests has.
const ENDPOINT: &str = "default";

fn question() -> ChatRequest {
    ChatRequest {
        endpoint: ENDPOINT.into(),
        model: "mock-title".into(),
        system: "Reply with a short title.".into(),
        user: "Title this: how do I fix the build?".into(),
        max_tokens: 24,
        run: None,
    }
}

#[tokio::test]
async fn a_lease_is_sent_as_x_run_id_and_a_key_file_is_read_again_at_each_call() {
    let (stub, base) = serve("/v1", None).await;
    let dir = std::env::temp_dir().join(format!("orch-model-key-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let key = dir.join("token");
    std::fs::write(&key, "first-token\n").unwrap();
    let chat = OpenAiChat::new([(
        ENDPOINT.to_owned(),
        OpenAiConfig::new(&base).with_api_key_file(&key),
    )])
    .unwrap();
    let mut ask = question();
    ask.run = Some(orch_ports::RunId::new("thread:t-1:title"));

    chat.complete(&ask).await.unwrap();
    assert_eq!(
        stub.run_id.get().as_deref(),
        Some("thread:t-1:title"),
        "the lease selector travels as X-Run-Id"
    );
    assert_eq!(
        stub.authorization.get().as_deref(),
        Some("Bearer first-token"),
        "the key file is the credential"
    );

    // A rotated token: the next call presents the file's new text, not the startup copy.
    std::fs::write(&key, "second-token").unwrap();
    chat.complete(&ask).await.unwrap();
    assert_eq!(
        stub.authorization.get().as_deref(),
        Some("Bearer second-token")
    );
    let _ = std::fs::remove_dir_all(&dir);
}

// ---- the conformance suite -----------------------------------------------------------------

struct Fixture {
    model: OpenAiChat,
    stub: Arc<Stub>,
}

impl Fixture {
    fn set(&self, mode: Mode) {
        self.stub.mode.with(|state| *state = mode);
    }
}

impl ModelFixture for Fixture {
    type Model = OpenAiChat;

    fn model(&self) -> &OpenAiChat {
        &self.model
    }

    fn secret(&self) -> &str {
        SECRET
    }

    fn endpoint(&self) -> &str {
        ENDPOINT
    }

    fn will_answer(&self, text: &str) {
        self.set(Mode::Answer(text.to_owned()));
    }

    fn will_be_unreachable(&self) {
        self.set(Mode::Down);
    }

    fn will_rate_limit(&self) {
        self.set(Mode::RateLimit(Some("2")));
    }

    fn will_reject(&self) {
        self.set(Mode::Reject("no such model: mock-title".to_owned()));
    }

    fn will_refuse_the_credential(&self) {
        self.set(Mode::RefuseKey);
    }

    fn will_answer_nonsense(&self) {
        self.set(Mode::Nonsense);
    }

    fn last_request(&self) -> Option<ChatRequest> {
        let body = self.stub.body.with(|state| state.clone())?;
        let messages = body["messages"].as_array()?;
        let content = |role: &str| {
            messages
                .iter()
                .find(|m| m["role"] == role)
                .and_then(|m| m["content"].as_str())
                .map(str::to_owned)
        };
        Some(ChatRequest {
            endpoint: ENDPOINT.to_owned(),
            model: body["model"].as_str()?.to_owned(),
            system: content("system")?,
            user: content("user")?,
            max_tokens: u32::try_from(body["max_tokens"].as_u64()?).ok()?,
            run: None,
        })
    }
}

async fn make() -> Option<Fixture> {
    let (stub, base) = serve("/v1", Some(SECRET)).await;
    Some(Fixture {
        model: model(&base, Some(SECRET), Duration::from_secs(5)),
        stub,
    })
}

orch_ports::chat_model_conformance!(make);

// ---- what only this adapter says -----------------------------------------------------------

#[tokio::test]
async fn the_request_is_a_non_streaming_chat_completion_with_the_bearer_token() {
    let (stub, base) = serve("/v1", Some(SECRET)).await;
    let m = model(&base, Some(SECRET), Duration::from_secs(5));
    assert_eq!(m.complete(&question()).await.unwrap(), "A title");
    assert_eq!(
        stub.body.with(|state| state.clone().unwrap()),
        json!({
            "model": "mock-title",
            "messages": [
                {"role": "system", "content": "Reply with a short title."},
                {"role": "user", "content": "Title this: how do I fix the build?"}
            ],
            "max_tokens": 24,
            "stream": false
        })
    );
    assert_eq!(
        stub.authorization.get().as_deref(),
        Some(format!("Bearer {SECRET}").as_str())
    );
}

#[tokio::test]
async fn an_endpoint_that_wants_no_key_is_sent_none() {
    let (stub, base) = serve("/v1", None).await;
    let m = model(&base, None, Duration::from_secs(5));
    m.complete(&question()).await.unwrap();
    assert_eq!(stub.authorization.get(), None);
    // an empty key is no key
    let m = model(&base, Some(""), Duration::from_secs(5));
    m.complete(&question()).await.unwrap();
    assert_eq!(stub.authorization.get(), None);
}

#[tokio::test]
async fn the_base_url_may_end_in_a_slash_and_have_a_path() {
    let (_, base) = serve("/openai/v1", None).await;
    for url in [base.clone(), format!("{base}/"), format!("  {base}  ")] {
        let m = model(&url, None, Duration::from_secs(5));
        assert_eq!(m.complete(&question()).await.unwrap(), "A title", "{url}");
    }
}

#[tokio::test]
async fn an_answer_without_text_is_a_protocol_error_that_can_be_retried() {
    let (stub, base) = serve("/v1", None).await;
    let m = model(&base, None, Duration::from_secs(5));
    for body in [
        r#"{"choices": []}"#,
        r#"{}"#,
        r#"{"choices": [{"message": {"role": "assistant", "content": null}}]}"#,
        r#"{"choices": [{"index": 0}]}"#,
        "[]",
        "",
    ] {
        stub.mode.with(|state| *state = Mode::Body(body.to_owned()));
        let err = m.complete(&question()).await.unwrap_err();
        assert!(
            matches!(err, ModelError::Protocol { .. }),
            "{body:?}: {err:?}"
        );
        assert_eq!(err.class(), ErrorClass::Transient);
    }
}

#[tokio::test]
async fn the_wait_an_endpoint_asks_for_is_passed_on_and_bounded() {
    let (stub, base) = serve("/v1", None).await;
    let m = model(&base, None, Duration::from_secs(5));
    for (header, want) in [
        (Some("7"), Some(Duration::from_secs(7))),
        (Some("999999"), Some(Duration::from_secs(3600))),
        (Some("Wed, 21 Oct 2026 07:28:00 GMT"), None),
        (None, None),
    ] {
        stub.mode.with(|state| *state = Mode::RateLimit(header));
        let err = m.complete(&question()).await.unwrap_err();
        assert_eq!(err.class(), ErrorClass::RateLimited);
        assert_eq!(err.retry_after(), want, "{header:?}");
    }
}

#[tokio::test]
async fn a_refusal_carries_the_endpoints_own_words_cut_and_never_the_request() {
    let (stub, base) = serve("/v1", None).await;
    let m = model(&base, Some(SECRET), Duration::from_secs(5));
    stub.mode
        .with(|state| *state = Mode::Reject(format!("  no such   model\n{}", "x".repeat(1_000))));
    let err = m.complete(&question()).await.unwrap_err();
    let ModelError::Rejected(text) = &err else {
        panic!("{err:?}")
    };
    assert!(
        text.starts_with("400 Bad Request: no such model xxx"),
        "{text}"
    );
    assert!(text.chars().count() < 340, "cut: {}", text.chars().count());
    assert!(!text.contains("fix the build"), "{text}");
    assert!(!text.contains(SECRET));
}

#[tokio::test]
async fn a_redirect_is_never_followed_and_is_a_permanent_misconfiguration() {
    let (stub, base) = serve("/v1", None).await;
    stub.mode.with(|state| *state = Mode::Redirect);
    let m = model(&base, Some(SECRET), Duration::from_secs(5));
    let err = m.complete(&question()).await.unwrap_err();
    assert!(matches!(err, ModelError::Rejected(_)), "{err:?}");
    assert!(err.to_string().contains("redirected"), "{err}");
    assert_eq!(stub.hits.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn an_endpoint_that_does_not_answer_in_time_is_unreachable_and_says_so_without_the_url() {
    let (stub, base) = serve("/v1", Some(SECRET)).await;
    stub.mode.with(|state| *state = Mode::Hang);
    let m = model(&base, Some(SECRET), Duration::from_millis(200));
    let err = m.complete(&question()).await.unwrap_err();
    assert!(matches!(err, ModelError::Unreachable { .. }), "{err:?}");
    assert_eq!(err.class(), ErrorClass::Transient);
    let logged = format!("{err} {}", orch_core::report(&err));
    assert!(!logged.contains("127.0.0.1"), "{logged}");
    assert!(!format!("{err:?}").contains(SECRET));
}

#[tokio::test]
async fn an_endpoint_nobody_listens_on_is_unreachable() {
    // a port that was free a moment ago
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    drop(listener);
    let m = model(
        &format!("http://127.0.0.1:{port}/v1"),
        Some(SECRET),
        Duration::from_secs(2),
    );
    let err = m.complete(&question()).await.unwrap_err();
    assert!(matches!(err, ModelError::Unreachable { .. }), "{err:?}");
    // what is logged (the message and the flattened chain) names no address and no key; the
    // transport error behind it, in `Debug`, may name the address and still never the key
    let logged = format!("{err} {}", orch_core::report(&err));
    assert!(!logged.contains("127.0.0.1"), "{logged}");
    assert!(!format!("{err:?}").contains(SECRET));
}

#[tokio::test]
async fn an_answer_over_the_bound_is_not_read() {
    let (stub, base) = serve("/v1", None).await;
    stub.mode.with(|state| *state = Mode::Huge);
    let m = model(&base, None, Duration::from_secs(5));
    let err = m.complete(&question()).await.unwrap_err();
    assert!(matches!(err, ModelError::Protocol { .. }), "{err:?}");
}

#[test]
fn a_base_url_that_is_not_http_is_refused_when_the_adapter_is_built() {
    for bad in [
        "",
        "   ",
        "ftp://example.com/v1",
        "localhost:8080/v1",
        "http://",
        "example.com",
    ] {
        let err = OpenAiChat::new([("small".to_owned(), OpenAiConfig::new(bad))]).unwrap_err();
        assert!(
            matches!(&err, BuildError::BadBaseUrl { endpoint } if endpoint == "small"),
            "{bad:?}: {err:?}"
        );
        assert!(err.to_string().contains("`small`"), "{err}");
    }
    let err = OpenAiChat::new([(
        "small".to_owned(),
        OpenAiConfig::new("http://example.com/v1")
            .with_api_key(SecretString::from("bad\nkey".to_owned())),
    )])
    .unwrap_err();
    assert!(
        matches!(&err, BuildError::BadApiKey { endpoint } if endpoint == "small"),
        "{err:?}"
    );
    assert!(!err.to_string().contains("bad"), "{err}");
}

#[test]
fn nothing_the_adapter_prints_has_the_key_or_the_address_in_it() {
    let cfg = OpenAiConfig::new("https://api.example.com/v1")
        .with_api_key(SecretString::from(SECRET.to_owned()));
    let shown = format!("{cfg:?}");
    assert!(!shown.contains(SECRET), "{shown}");
    assert!(shown.contains("<redacted>"), "{shown}");
    // nor the address: a deployment may keep it in a secret store (`baseUrl: { file }`)
    assert!(!shown.contains("api.example.com"), "{shown}");
    let m = OpenAiChat::new([("default".to_owned(), cfg)]).unwrap();
    let shown = format!("{m:?}");
    assert!(!shown.contains(SECRET), "{shown}");
    assert!(!shown.contains("api.example.com"), "{shown}");
    assert!(shown.contains("default"), "the endpoint is named: {shown}");
}

// ---- several endpoints ------------------------------------------------------------------------

#[tokio::test]
async fn each_request_goes_to_the_endpoint_it_names_with_that_endpoints_key_and_timeout() {
    let (default_stub, default_base) = serve("/v1", Some("key-default")).await;
    let (small_stub, small_base) = serve("/small/v1", Some("key-small")).await;
    small_stub
        .mode
        .with(|state| *state = Mode::Answer("From the small endpoint".to_owned()));
    let chat = OpenAiChat::new([
        (
            "default".to_owned(),
            OpenAiConfig::new(&default_base)
                .with_api_key(SecretString::from("key-default".to_owned())),
        ),
        (
            "small".to_owned(),
            OpenAiConfig::new(&small_base)
                .with_api_key(SecretString::from("key-small".to_owned()))
                .with_timeout(Duration::from_millis(300)),
        ),
    ])
    .unwrap();
    assert_eq!(
        chat.endpoint_names().collect::<Vec<_>>(),
        ["default", "small"]
    );

    let ask = |endpoint: &str, model: &str| ChatRequest {
        endpoint: endpoint.to_owned(),
        model: model.to_owned(),
        ..question()
    };
    assert_eq!(
        chat.complete(&ask("small", "small-model")).await.unwrap(),
        "From the small endpoint"
    );
    assert_eq!(small_stub.hits.load(Ordering::SeqCst), 1);
    assert_eq!(
        default_stub.hits.load(Ordering::SeqCst),
        0,
        "only the one named is asked"
    );
    assert_eq!(
        small_stub.body.get().as_ref().unwrap()["model"],
        "small-model"
    );
    assert_eq!(
        small_stub.authorization.get().as_deref(),
        Some("Bearer key-small")
    );
    assert_eq!(
        chat.complete(&ask("default", "big-model")).await.unwrap(),
        "A title"
    );
    assert_eq!(default_stub.hits.load(Ordering::SeqCst), 1);
    assert_eq!(
        default_stub.authorization.get().as_deref(),
        Some("Bearer key-default"),
        "the key of one endpoint never goes to another"
    );

    // each endpoint has its own timeout
    small_stub.mode.with(|state| *state = Mode::Hang);
    let err = chat.complete(&ask("small", "m")).await.unwrap_err();
    assert!(matches!(err, ModelError::Unreachable { .. }), "{err:?}");
}

#[tokio::test]
async fn a_name_the_model_does_not_hold_is_not_configured_and_nothing_is_sent() {
    let (stub, base) = serve("/v1", None).await;
    let chat = OpenAiChat::new([("default".to_owned(), OpenAiConfig::new(&base))]).unwrap();
    for name in ["small", "", "Default", "default "] {
        let err = chat
            .complete(&ChatRequest {
                endpoint: name.to_owned(),
                ..question()
            })
            .await
            .unwrap_err();
        assert!(
            matches!(err, ModelError::NotConfigured),
            "{name:?}: {err:?}"
        );
    }
    assert_eq!(stub.hits.load(Ordering::SeqCst), 0);
    // a model that holds none is not configured for any name
    let none = OpenAiChat::new(std::iter::empty()).unwrap();
    let err = none.complete(&question()).await.unwrap_err();
    assert!(matches!(err, ModelError::NotConfigured), "{err:?}");
}
