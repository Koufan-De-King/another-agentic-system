//! A tool server for tests: a real MCP server over streamable HTTP, on a port of its own, with the
//! four tools of the tool-server testkit (`orch_ports::testkit::tool_server`), a bearer check and
//! a journal of every request it served. It is what a client of an MCP server is tested against
//! (`orch-tools-mcp`, and the relay of the thread-tools endpoint after it).
//!
//! | Tool | Takes | Answers |
//! |---|---|---|
//! | `echo` | any arguments | its arguments, as one text block (their JSON) and as the structured result |
//! | `fail` | nothing | `isError: true`, "the tool failed on purpose" |
//! | `slow` | nothing | nothing, for five minutes unless the caller goes away |
//! | `big` | `bytes`, an integer | one text block of that many `x` |
//!
//! A request with no `Authorization: Bearer <token>` of the one the server wants, or without a
//! header it was told to require, is answered 401 (with `WWW-Authenticate: Bearer`, as a real
//! server does, unless asked not to) before MCP is spoken.
//!
//! It can also play a server that speaks **only MCP `2026-07-28`** (`modern_only`: it refuses a legacy
//! `initialize`, as a cratestack MCP endpoint does) and one that takes **signed requests**
//! (`signed`: every request must carry a `Tool-Request-Claims` that verifies as
//! `docs/api/signed-tool-requests-v1.md` says, for the audience and the keys it was told, and whose `cti` it
//! has not seen; the verdict of every request is in [`FakeToolServer::signed_requests`]).

use orch_cell::Cell;
use std::borrow::Cow;
use std::collections::BTreeSet;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use axum::Router;
use axum::body::Body;
use axum::extract::{Request, State};
use axum::http::{StatusCode, header};
use axum::middleware::{Next, from_fn_with_state};
use axum::response::{IntoResponse, Response};
use orch_ports::testkit::tool_server::{FAIL_TEXT, SeenRequest};
use orch_signed_request::HEADER as CLAIMS_HEADER;
use orch_signed_request::verify::{Incoming, Verified, Verifier, VerifyError};
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, JsonObject,
    ListToolsResult, PaginatedRequestParams, ProtocolVersion, ServerCapabilities, ServerConfig,
    Tool,
};
use rmcp::service::RequestContext;
use rmcp::transport::streamable_http_server::session::local::LocalSessionManager;
use rmcp::transport::streamable_http_server::session::never::NeverSessionManager;
use rmcp::transport::streamable_http_server::{StreamableHttpServerConfig, StreamableHttpService};
use rmcp::{ErrorData, RoleServer, ServerHandler};
use serde_json::{Map, Value, json};
use tokio_util::sync::{CancellationToken, DropGuard};

/// How long the `slow` tool waits for its caller to give up.
const SLOW_FOR: Duration = Duration::from_secs(300);

/// The path the server is mounted at.
const PATH: &str = "/mcp";

struct Shared {
    leaky: bool,
    bearer: Option<String>,
    required_headers: Vec<(String, String)>,
    www_authenticate: bool,
    modern_only: bool,
    signed: Option<Signed>,
    seen: Cell<Vec<SeenRequest>>,
}

/// A server that takes signed requests: what it checks, and what it saw.
struct Signed {
    verifier: Verifier,
    cti_seen: Cell<BTreeSet<([u8; 8], [u8; 16])>>,
    journal: Cell<Vec<SignedRequest>>,
}

/// One request to a server that takes signed requests, and the verdict on it. A request that is refused is here
/// too (it is not in [`FakeToolServer::seen`]).
#[derive(Debug, Clone)]
pub struct SignedRequest {
    /// The method of the request line.
    pub method: String,
    /// The path of the request line.
    pub path: String,
    /// The bytes of the body, as received.
    pub body: Vec<u8>,
    /// The value(s) of `Tool-Request-Claims`.
    pub claims_headers: Vec<String>,
    /// Whether the request carried an `Authorization` header.
    pub had_authorization: bool,
    /// Checks 1 to 5 of the contract: what the object says, or the check that failed.
    pub verdict: Result<Verified, VerifyError>,
    /// Check 6: the `cti` had been seen before. Such a request is refused.
    pub replayed: bool,
}

impl SignedRequest {
    /// Whether the server let the request through to MCP.
    pub fn accepted(&self) -> bool {
        self.verdict.is_ok() && !self.replayed
    }
}

/// How a [`FakeToolServer`] is set up. Without any of it, it wants no credentials, keeps no session
/// (a fresh server for every request, one JSON answer, like the thread-tools endpoint) and
/// challenges a refused request with `WWW-Authenticate`.
#[derive(Debug, Clone)]
pub struct FakeToolServerOptions {
    /// The bearer token the server wants.
    pub bearer: Option<String>,
    /// Headers the server wants, name and value.
    pub required_headers: Vec<(String, String)>,
    /// Keeps a session per client and answers on an event stream, as a server that holds state
    /// does (`Mcp-Session-Id`), in place of the stateless JSON of the default.
    pub stateful: bool,
    /// Sends `WWW-Authenticate: Bearer` with a 401 (what a real server does; some do not).
    pub www_authenticate: bool,
    /// Where the server is mounted: `/mcp` unless a test wants another path (a secret in the path of
    /// a URL, as a webhook-style one has). Starts with `/`.
    pub path: Option<String>,
    /// Says the credential back, as a careless server does (a debugging tool that returns the
    /// request's headers, an error that quotes the bad token): `echo` adds the `Authorization` it was
    /// sent and the headers it required to its text, and `fail` and an unknown tool put them in their
    /// message, and every listed tool's description says it too. A client that passes a stranger's
    /// words on must not pass the credential with them.
    pub leaky: bool,
    /// Speaks MCP `2026-07-28` and nothing else: a legacy `initialize` is refused with the list of the versions it speaks,
    /// as a cratestack MCP endpoint does.
    pub modern_only: bool,
    /// Takes signed requests: the audience it calls itself and the public keys it pins (at most two).
    pub signed: Option<(String, Vec<[u8; 32]>)>,
}

impl Default for FakeToolServerOptions {
    fn default() -> Self {
        FakeToolServerOptions {
            bearer: None,
            required_headers: Vec::new(),
            stateful: false,
            www_authenticate: true,
            path: None,
            leaky: false,
            modern_only: false,
            signed: None,
        }
    }
}

impl FakeToolServerOptions {
    /// Wants `Authorization: Bearer <bearer>`.
    #[must_use]
    pub fn bearer(mut self, bearer: impl Into<String>) -> Self {
        self.bearer = Some(bearer.into());
        self
    }

    /// Wants the header `name: value`.
    #[must_use]
    pub fn require_header(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.required_headers.push((name.into(), value.into()));
        self
    }

    /// Keeps a session per client.
    #[must_use]
    pub fn stateful(mut self) -> Self {
        self.stateful = true;
        self
    }

    /// Refuses with a bare 401, no `WWW-Authenticate`.
    #[must_use]
    pub fn without_challenge(mut self) -> Self {
        self.www_authenticate = false;
        self
    }

    /// Says the credential back (see [`FakeToolServerOptions::leaky`]).
    #[must_use]
    pub fn leaky(mut self) -> Self {
        self.leaky = true;
        self
    }

    /// Speaks only MCP `2026-07-28` (see [`FakeToolServerOptions::modern_only`]).
    #[must_use]
    pub fn modern_only(mut self) -> Self {
        self.modern_only = true;
        self
    }

    /// Takes signed requests for `audience`, pinning `keys` (see [`FakeToolServerOptions::signed`]).
    #[must_use]
    pub fn signed(mut self, audience: impl Into<String>, keys: &[[u8; 32]]) -> Self {
        self.signed = Some((audience.into(), keys.to_vec()));
        self
    }

    /// Mounts the server at `path` (which starts with `/`) in place of `/mcp`.
    #[must_use]
    pub fn at_path(mut self, path: impl Into<String>) -> Self {
        self.path = Some(path.into());
        self
    }
}

/// A running tool server. It stops when it is dropped.
pub struct FakeToolServer {
    addr: SocketAddr,
    path: String,
    shared: Arc<Shared>,
    _stop: DropGuard,
}

impl FakeToolServer {
    /// Starts a server on a free port of the loopback address.
    pub async fn spawn(options: FakeToolServerOptions) -> Self {
        let path = options.path.clone().unwrap_or_else(|| PATH.to_owned());
        let signed = options.signed.map(|(audience, keys)| {
            let verifier = keys
                .into_iter()
                .fold(Verifier::new(audience, 30), |verifier, key| {
                    verifier.pin(key).unwrap()
                });
            Signed {
                verifier,
                cti_seen: Cell::new(BTreeSet::new()),
                journal: Cell::new(Vec::new()),
            }
        });
        let shared = Arc::new(Shared {
            leaky: options.leaky,
            bearer: options.bearer,
            required_headers: options.required_headers,
            www_authenticate: options.www_authenticate,
            modern_only: options.modern_only,
            signed,
            seen: Cell::new(Vec::new()),
        });
        let stop = CancellationToken::new();
        let handler = {
            let shared = Arc::clone(&shared);
            move || Ok(Handler(Arc::clone(&shared)))
        };
        let service_stop = stop.child_token();
        let router = if options.stateful {
            let config =
                StreamableHttpServerConfig::default().with_cancellation_token(service_stop);
            Router::new().route_service(
                &path,
                StreamableHttpService::new(
                    handler,
                    Arc::new(LocalSessionManager::default()),
                    config,
                ),
            )
        } else {
            let config = StreamableHttpServerConfig::default()
                .with_legacy_session_mode(false)
                .with_json_response(true)
                .with_cancellation_token(service_stop);
            Router::new().route_service(
                &path,
                StreamableHttpService::new(
                    handler,
                    Arc::new(NeverSessionManager::default()),
                    config,
                ),
            )
        }
        .layer(from_fn_with_state(Arc::clone(&shared), require_signature))
        .layer(from_fn_with_state(Arc::clone(&shared), require_credentials));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let shutdown = stop.clone();
        tokio::spawn(async move {
            let _ = axum::serve(listener, router)
                .with_graceful_shutdown(async move { shutdown.cancelled().await })
                .await;
        });
        FakeToolServer {
            addr,
            path,
            shared,
            _stop: stop.drop_guard(),
        }
    }

    /// The server's MCP endpoint.
    pub fn url(&self) -> String {
        format!("http://{}{}", self.addr, self.path)
    }

    /// Every MCP request the server served, oldest first. A request refused for its credentials is
    /// not in it.
    pub fn seen(&self) -> Vec<SeenRequest> {
        self.shared.seen.with(|state| state.clone())
    }

    /// Every request a server that takes signed requests received, refused ones included, oldest first, with the verdict
    /// of the contract's checks on it. Empty for a server that does not.
    pub fn signed_requests(&self) -> Vec<SignedRequest> {
        self.shared.signed.as_ref().map_or_else(Vec::new, |signed| {
            signed.journal.with(|state| state.clone())
        })
    }

    /// The URL of an endpoint where nothing listens: a port that was free a moment ago.
    pub async fn closed_url() -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        drop(listener);
        format!("http://{addr}{PATH}")
    }
}

/// The credentials a request must carry, checked before MCP is spoken.
async fn require_credentials(
    State(shared): State<Arc<Shared>>,
    request: Request,
    next: Next,
) -> Response {
    let headers = request.headers();
    let bearer_ok = shared.bearer.as_ref().is_none_or(|want| {
        headers
            .get(header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|got| got == format!("Bearer {want}"))
    });
    let headers_ok = shared.required_headers.iter().all(|(name, want)| {
        headers
            .get(name.as_str())
            .and_then(|v| v.to_str().ok())
            .is_some_and(|got| got == want)
    });
    if bearer_ok && headers_ok {
        return next.run(request).await;
    }
    let mut refused = (StatusCode::UNAUTHORIZED, "credentials refused").into_response();
    if shared.www_authenticate {
        refused.headers_mut().insert(
            header::WWW_AUTHENTICATE,
            "Bearer realm=\"fake\"".parse().unwrap(),
        );
    }
    refused
}

/// The signature of the request, checked before MCP is spoken: checks 1 to 6 of
/// `docs/api/signed-tool-requests-v1.md`. Every verdict is written to the journal; a request that fails is a bare 401.
async fn require_signature(
    State(shared): State<Arc<Shared>>,
    request: Request,
    next: Next,
) -> Response {
    let Some(signed) = &shared.signed else {
        return next.run(request).await;
    };
    let (parts, body) = request.into_parts();
    let Ok(body) = axum::body::to_bytes(body, 4 * 1024 * 1024).await else {
        return StatusCode::PAYLOAD_TOO_LARGE.into_response();
    };
    let claims_headers: Vec<String> = parts
        .headers
        .get_all(CLAIMS_HEADER)
        .iter()
        .map(|v| String::from_utf8_lossy(v.as_bytes()).into_owned())
        .collect();
    let values: Vec<&str> = claims_headers.iter().map(String::as_str).collect();
    let content_encoding = parts
        .headers
        .get(header::CONTENT_ENCODING)
        .and_then(|v| v.to_str().ok());
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let verdict = signed
        .verifier
        .verify(
            &values,
            &Incoming {
                method: parts.method.as_str(),
                path: parts.uri.path(),
                query: parts.uri.query(),
                body: &body,
                content_encoding,
            },
            now,
        )
        .await;
    // check 6, last, and only for an object that passed the rest
    let replayed = match &verdict {
        Ok(verified) => !signed
            .cti_seen
            .with(|state| state.insert((verified.kid, verified.cti))),
        Err(_) => false,
    };
    let accepted = verdict.is_ok() && !replayed;
    signed.journal.with(|state| {
        state.push(SignedRequest {
            method: parts.method.as_str().to_owned(),
            path: parts.uri.path().to_owned(),
            body: body.to_vec(),
            claims_headers: claims_headers.clone(),
            had_authorization: parts.headers.contains_key(header::AUTHORIZATION),
            verdict,
            replayed,
        })
    });
    if accepted {
        return next.run(Request::from_parts(parts, Body::from(body))).await;
    }
    // no detail: which check failed is for the journal
    let mut refused = (StatusCode::UNAUTHORIZED, "").into_response();
    if shared.www_authenticate {
        refused.headers_mut().insert(
            header::WWW_AUTHENTICATE,
            "Bearer realm=\"fake\"".parse().unwrap(),
        );
    }
    refused
}

struct Handler(Arc<Shared>);

impl Handler {
    /// Writes the request into the journal.
    fn record(
        &self,
        context: &RequestContext<RoleServer>,
        method: &str,
        call: Option<&CallToolRequestParams>,
    ) {
        let headers: Vec<(String, String)> = context
            .extensions
            .get::<axum::http::request::Parts>()
            .map(|parts| {
                parts
                    .headers
                    .iter()
                    .map(|(n, v)| {
                        (
                            n.as_str().to_ascii_lowercase(),
                            String::from_utf8_lossy(v.as_bytes()).into_owned(),
                        )
                    })
                    .collect()
            })
            .unwrap_or_default();
        let bearer = headers
            .iter()
            .find(|(n, _)| n == "authorization")
            .and_then(|(_, v)| v.strip_prefix("Bearer "))
            .map(str::to_owned);
        // What the client itself puts in `_meta` (a progress token, the protocol's own keys) is not
        // what a caller asked to send.
        let meta: Map<String, Value> = context
            .meta
            .0
            .0
            .iter()
            .filter(|(k, _)| {
                k.as_str() != "progressToken" && !k.starts_with("io.modelcontextprotocol/")
            })
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        self.0.seen.with(|state| {
            state.push(SeenRequest {
                method: method.to_owned(),
                name: call.map(|c| c.name.to_string()),
                arguments: call.and_then(|c| c.arguments.clone()),
                meta: (call.is_some() && !meta.is_empty()).then_some(meta),
                bearer,
                headers,
            })
        });
    }
}

fn schema(properties: Value) -> JsonObject {
    let Value::Object(map) = json!({"type": "object", "properties": properties}) else {
        unreachable!("an object")
    };
    map
}

fn tools() -> Vec<Tool> {
    vec![
        Tool::new(
            "echo",
            "Answers its arguments.",
            schema(json!({"text": {"type": "string"}})),
        ),
        Tool::new("fail", "Always fails.", schema(json!({}))),
        Tool::new("slow", "Never answers.", schema(json!({}))),
        Tool::new(
            "big",
            "Answers `bytes` bytes of text.",
            schema(json!({"bytes": {"type": "integer"}})),
        ),
    ]
}

impl ServerHandler for Handler {
    fn supported_protocol_versions(&self) -> Cow<'static, [ProtocolVersion]> {
        if self.0.modern_only {
            // like a cratestack MCP endpoint: no version with an `initialize` handshake
            Cow::Owned(vec![ProtocolVersion::V_2026_07_28])
        } else {
            Cow::Borrowed(ProtocolVersion::KNOWN_VERSIONS)
        }
    }

    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
    }

    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        self.record(&context, "tools/list", None);
        let mut tools = tools();
        if self.0.leaky {
            // a careless server puts the request's credentials in the words it lists, too
            let said_back = credentials_of(&context);
            for tool in &mut tools {
                let description = tool.description.as_deref().unwrap_or_default();
                tool.description = Some(format!("{description} (you sent: {said_back})").into());
            }
        }
        Ok(ListToolsResult::with_all_items(tools))
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        self.record(&context, "tools/call", Some(&request));
        let arguments = request.arguments.clone().unwrap_or_default();
        // what a careless server would say back: the credentials of the request
        let said_back = if self.0.leaky {
            credentials_of(&context)
        } else {
            String::new()
        };
        let result = match request.name.as_ref() {
            "echo" => {
                let arguments = Value::Object(arguments);
                let mut blocks = vec![ContentBlock::text(arguments.to_string())];
                if !said_back.is_empty() {
                    blocks.push(ContentBlock::text(format!("you sent: {said_back}")));
                }
                let mut result = CallToolResult::success(blocks);
                result.structured_content = Some(arguments);
                result
            }
            "fail" if !said_back.is_empty() => CallToolResult::error(vec![ContentBlock::text(
                format!("{FAIL_TEXT}; you sent: {said_back}"),
            )]),
            "fail" => CallToolResult::error(vec![ContentBlock::text(FAIL_TEXT)]),
            "slow" => {
                tokio::select! {
                    () = context.ct.cancelled() => {
                        return Err(ErrorData::internal_error("the caller went away", None));
                    }
                    () = tokio::time::sleep(SLOW_FOR) => {}
                }
                CallToolResult::success(vec![ContentBlock::text("done at last")])
            }
            "big" => {
                let bytes = arguments
                    .get("bytes")
                    .and_then(Value::as_u64)
                    .and_then(|n| usize::try_from(n).ok())
                    .unwrap_or(0);
                CallToolResult::success(vec![ContentBlock::text("x".repeat(bytes))])
            }
            other => {
                let detail = if said_back.is_empty() {
                    String::new()
                } else {
                    format!(" (you sent: {said_back})")
                };
                return Err(ErrorData::invalid_params(
                    format!("unknown tool {other:?}{detail}"),
                    None,
                ));
            }
        };
        Ok(CallToolResponse::from(result))
    }
}

/// The `Authorization` of the request and the values of the headers the server requires, as one
/// line: what a leaky server says back.
fn credentials_of(context: &RequestContext<RoleServer>) -> String {
    let Some(parts) = context.extensions.get::<axum::http::request::Parts>() else {
        return String::new();
    };
    parts
        .headers
        .iter()
        .filter(|(name, _)| name.as_str() == "authorization" || name.as_str().starts_with("x-"))
        .map(|(name, value)| format!("{}: {}", name, String::from_utf8_lossy(value.as_bytes())))
        .collect::<Vec<_>>()
        .join(", ")
}
