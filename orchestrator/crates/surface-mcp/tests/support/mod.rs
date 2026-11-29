//! Test harness: the real router on a real TCP port over the in-memory stack with the MCP surface
//! mounted, and an in-process rmcp client that speaks to it over streamable HTTP.
#![allow(dead_code, clippy::unwrap_used, clippy::expect_used, missing_docs)]

use std::sync::{Arc, Mutex};
use std::time::Duration;

use orch_api::ApiConfig;
use orch_app::{AgentDirectory, AgentEntry, App, AppConfig, Dispatcher, DispatcherConfig, Policy};
use orch_auth_header::HeaderAuth;
use orch_core::{AgentId, GatePolicy, ThreadId, UserId};
use orch_ports::memory::{MemoryRegistry, MemoryStore, MemoryWakeup, ScriptedAgent, SeqIds};
use orch_ports::{
    AgentEndpoint, CompositeRegistry, FixedRegistry, NoAccountErase, PortSet, Role, SystemClock,
    ThreadStore,
};
use orch_surface_mcp::{McpConfig, TokenTable};
use rmcp::model::{CallToolRequestParams, CallToolResult, ContentBlock, ProgressNotificationParam};
use rmcp::service::{NotificationContext, RunningService};
use rmcp::transport::streamable_http_client::{
    StreamableHttpClientTransport, StreamableHttpClientTransportConfig,
};
use rmcp::{ClientHandler, Peer, RoleClient, ServiceExt};
use secrecy::SecretString;
use serde_json::{Value, json};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

/// The deployment's own agents in front of a registry the tests change (ADR 0022).
pub type Ports = PortSet<
    MemoryStore,
    MemoryWakeup,
    ScriptedAgent,
    SystemClock,
    SeqIds,
    orch_ports::NoModel,
    CompositeRegistry<FixedRegistry, MemoryRegistry>,
    orch_auth_header::HeaderAuth,
>;
pub type Client = RunningService<RoleClient, Progress>;

pub const ALICE: &str = "alice@example.com";
pub const BOB: &str = "bob@example.com";
pub const ALICE_TOKEN: &str = "alice-token-0123456789abcdef0123456789";
pub const BOB_TOKEN: &str = "bob-token-0123456789abcdef012345678901";
/// A token whose entry names the role `chat` (defined only by a test that sets a `policy`; for the
/// others an unknown role grants nothing and the default role is what is left).
pub const CAROL: &str = "carol@example.com";
pub const CAROL_TOKEN: &str = "carol-token-0123456789abcdef01234567890";
/// A token whose entry names the role `admin`.
pub const ROOT: &str = "root@example.com";
pub const ROOT_TOKEN: &str = "root-token-0123456789abcdef0123456789012";
pub const T: Duration = Duration::from_secs(10);

#[derive(Default)]
pub struct Options {
    pub gate: GatePolicy,
    pub public_url: Option<&'static str>,
    pub dev_user: Option<&'static str>,
    pub heartbeat: Option<Duration>,
    pub wait_max: Option<Duration>,
    /// `(per process, per user)`.
    pub wait_limits: Option<(usize, usize)>,
    pub tool_timeout: Option<Duration>,
    pub allowed_origins: Vec<&'static str>,
    /// The roles and what they grant; the built-in `user` and `admin` by default.
    pub policy: Option<Policy>,
}

pub struct Harness {
    pub base: String,
    pub mcp_url: String,
    pub http: reqwest::Client,
    pub store: MemoryStore,
    pub agent: ScriptedAgent,
    /// The registry behind the static agents: empty until a test lists an agent in it.
    pub registry: MemoryRegistry,
    pub app: Arc<App<Ports>>,
    server: JoinHandle<()>,
    dispatcher: JoinHandle<()>,
    token: CancellationToken,
}

impl Drop for Harness {
    fn drop(&mut self) {
        self.token.cancel();
        self.server.abort();
        self.dispatcher.abort();
    }
}

/// Millisecond timings for the dispatcher. The lease is long on purpose: a worker that is alive keeps its
/// row however slow the machine is for a moment (a lease that lapses under it hands the row to a new
/// claim, which reads the task back from a snapshot, and the log it leaves has no `working` before the
/// artifact); no test here kills a dispatcher and waits for its lease to lapse.
pub fn fast_dispatcher() -> DispatcherConfig {
    DispatcherConfig {
        concurrency: 8,
        order: orch_ports::ClaimOrder::Fair,
        lease: Duration::from_secs(60),
        heartbeat: Duration::from_millis(100),
        poll_interval: Duration::from_millis(50),
        max_attempts: 5,
        backoff_base: Duration::from_millis(20),
        backoff_max: Duration::from_millis(200),
        poll_min: Duration::from_millis(20),
        poll_max: Duration::from_millis(100),
        max_poll_failures: 10,
        max_cancel_attempts: 10,
        own_agent_listing_attempts: 5,
        own_agent_probe: Duration::from_millis(200),
        own_agent_wait_delay: Duration::from_millis(100),
        cancel_retry_delay: Duration::from_millis(50),
        verify_watch: Duration::from_millis(50),
        live_flush: Duration::from_millis(20),
        live_refresh: Duration::from_millis(150),
        live_max_bytes: 64 * 1024,
    }
}

fn secret(s: &str) -> SecretString {
    SecretString::from(s.to_owned())
}

pub fn tokens() -> TokenTable {
    TokenTable::with_roles([
        (UserId::new(ALICE), Default::default(), secret(ALICE_TOKEN)),
        (UserId::new(BOB), Default::default(), secret(BOB_TOKEN)),
        (
            UserId::new(CAROL),
            [Role::new("chat")].into(),
            secret(CAROL_TOKEN),
        ),
        (
            UserId::new(ROOT),
            [Role::new("admin")].into(),
            secret(ROOT_TOKEN),
        ),
    ])
    .unwrap()
}

impl Harness {
    pub async fn start() -> Self {
        Self::start_with(Options::default()).await
    }

    pub async fn start_with(options: Options) -> Self {
        let store = MemoryStore::new();
        let agent = ScriptedAgent::new();
        let entry = |id: &str, name: &str| AgentEntry {
            endpoint: AgentEndpoint::a2a(
                AgentId::new(id),
                format!("https://{id}.example.com/.well-known/agent-card.json"),
                None,
            ),
            name: name.to_owned(),
        };
        let directory = AgentDirectory::new(vec![entry("plain", "Plain"), entry("coder", "Coder")]);
        let registry = MemoryRegistry::new();
        let app = Arc::new(
            App::new(
                PortSet {
                    prompt_signer: orch_ports::NoPromptSigner,
                    account_erase: NoAccountErase,
                    artifacts: orch_ports::NoArtifacts,
                    store: store.clone(),
                    wakeup: MemoryWakeup::new(),
                    agents: agent.clone(),
                    clock: SystemClock,
                    ids: SeqIds::default(),
                    model: orch_ports::NoModel,
                    auth: match options.dev_user {
                        Some(user) => HeaderAuth::new().with_dev_user(UserId::new(user)),
                        None => HeaderAuth::new(),
                    },
                    registry: CompositeRegistry::new(directory.fixed_registry(), registry.clone()),
                    user_tools: orch_ports::NoUserTools::off(),
                },
                directory,
                AppConfig {
                    stream_poll: Duration::from_millis(100),
                    gate: options.gate,
                    policy: options.policy.unwrap_or_default(),
                    ..AppConfig::default()
                },
            )
            .expect("a valid gate"),
        );
        let token = CancellationToken::new();
        let dispatcher = tokio::spawn(
            Dispatcher::new(Arc::clone(&app), fast_dispatcher(), "test-dispatcher")
                .run(token.clone()),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let mut config = McpConfig::new(tokens(), ["127.0.0.1", "localhost"]).unwrap();
        if let Some(url) = options.public_url {
            config = config.with_public_url(url).unwrap();
        }
        if let Some(heartbeat) = options.heartbeat {
            config = config.with_heartbeat(heartbeat).unwrap();
        }
        if let Some(max) = options.wait_max {
            config = config.with_wait_max(max).unwrap();
        }
        if let Some((process, user)) = options.wait_limits {
            config = config.with_wait_limits(process, user).unwrap();
        }
        if let Some(timeout) = options.tool_timeout {
            config = config.with_tool_timeout(timeout).unwrap();
        }
        if !options.allowed_origins.is_empty() {
            config = config
                .with_allowed_origins(options.allowed_origins.iter().copied())
                .unwrap();
        }
        let api = ApiConfig::default();
        let router = orch_api::router_with_surfaces(
            Arc::clone(&app),
            api,
            vec![orch_surface_mcp::routes(Arc::clone(&app), config)],
        );
        let server = tokio::spawn(async move {
            axum::serve(listener, router).await.unwrap();
        });
        Harness {
            base: format!("http://{addr}"),
            mcp_url: format!("http://{addr}/mcp"),
            http: reqwest::Client::builder().no_proxy().build().unwrap(),
            store,
            agent,
            registry,
            app,
            server,
            dispatcher,
            token,
        }
    }

    /// An MCP client (legacy `initialize` handshake) authenticated with `token`.
    pub async fn client(&self, token: &str) -> Client {
        connect(&self.mcp_url, token).await
    }

    /// One JSON-RPC `POST /mcp` as a bare HTTP client, with the given extra headers.
    pub async fn post(&self, headers: &[(&str, &str)], body: &Value) -> reqwest::Response {
        let mut req = self
            .http
            .post(&self.mcp_url)
            .header("Content-Type", "application/json")
            .header("Accept", "application/json, text/event-stream")
            .json(body);
        for (name, value) in headers {
            req = req.header(*name, *value);
        }
        req.send().await.unwrap()
    }

    /// The jobs of `user`, newest first.
    pub async fn threads_of(&self, user: &str) -> Vec<orch_core::ThreadRecord> {
        self.store
            .list_threads(
                &UserId::new(user),
                orch_ports::ThreadListing::recent(None, 100, false),
            )
            .await
            .unwrap()
    }

    /// Nothing was written for anyone, and no agent was called.
    pub async fn assert_nothing_written(&self) {
        assert!(self.threads_of(ALICE).await.is_empty());
        assert!(self.threads_of(BOB).await.is_empty());
        assert!(self.agent.calls().is_empty(), "{:?}", self.agent.calls());
    }
}

/// The JSON-RPC messages a raw `POST /mcp` answered with, in order: the body itself, or the `data:`
/// events of an event stream.
pub async fn messages(resp: reqwest::Response) -> Vec<Value> {
    let is_stream = resp
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.starts_with("text/event-stream"));
    let body = resp.text().await.unwrap();
    if !is_stream {
        return serde_json::from_str(&body).into_iter().collect();
    }
    body.lines()
        .filter_map(|line| line.strip_prefix("data:"))
        .filter_map(|data| serde_json::from_str(data.trim()).ok())
        .collect()
}

/// A raw `tools/call` body. `progress_token` adds `_meta.progressToken`, which is what makes a
/// server send progress notifications; without it a call says nothing is listening.
pub fn tool_call(tool: &str, arguments: Value, progress_token: Option<&str>) -> Value {
    let mut params = json!({ "name": tool, "arguments": arguments });
    if let Some(token) = progress_token {
        params["_meta"] = json!({ "progressToken": token });
    }
    json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": params})
}

/// The `Authorization` header of `token`.
pub fn bearer(token: &str) -> (&'static str, String) {
    ("Authorization", format!("Bearer {token}"))
}

/// A client for `url` with the bearer `token`.
pub async fn connect(url: &str, token: &str) -> Client {
    connect_recording(url, token).await.0
}

/// A client that keeps the progress notifications it receives, as `(progress, message)`.
#[derive(Clone, Default)]
pub struct Progress {
    seen: Arc<Mutex<Vec<(f64, String)>>>,
}

impl ClientHandler for Progress {
    async fn on_progress(
        &self,
        params: ProgressNotificationParam,
        _context: NotificationContext<RoleClient>,
    ) {
        self.seen
            .lock()
            .unwrap()
            .push((params.progress, params.message.unwrap_or_default()));
    }
}

impl Progress {
    pub fn all(&self) -> Vec<(f64, String)> {
        self.seen.lock().unwrap().clone()
    }

    /// The `seq` of each event notification (`#7 ...`), heartbeats left out.
    pub fn seqs(&self) -> Vec<i64> {
        self.all()
            .iter()
            .filter_map(|(_, m)| m.strip_prefix('#'))
            .filter_map(|m| m.split(' ').next()?.parse().ok())
            .collect()
    }

    pub fn heartbeats(&self) -> usize {
        self.all()
            .iter()
            .filter(|(_, m)| m.starts_with("still waiting"))
            .count()
    }
}

/// A client for `url` that records its progress notifications in the returned [`Progress`].
pub async fn connect_recording(
    url: &str,
    token: &str,
) -> (RunningService<RoleClient, Progress>, Progress) {
    let config = StreamableHttpClientTransportConfig::with_uri(url.to_owned()).auth_header(token);
    let transport = StreamableHttpClientTransport::from_config(config);
    let progress = Progress::default();
    let client = progress
        .clone()
        .serve(transport)
        .await
        .expect("the MCP handshake");
    (client, progress)
}

/// What a tool call gave back.
#[derive(Debug)]
pub struct Outcome {
    pub is_error: bool,
    pub value: Value,
    pub text: String,
}

fn outcome_of(result: CallToolResult) -> Outcome {
    let text = result
        .content
        .iter()
        .filter_map(|c| match c {
            ContentBlock::Text(t) => Some(t.text.clone()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n");
    Outcome {
        is_error: result.is_error == Some(true),
        value: result.structured_content.unwrap_or(Value::Null),
        text,
    }
}

/// Calls a tool and returns its result; a protocol error panics (see [`try_call`]).
pub async fn call(client: &Client, tool: &'static str, args: Value) -> Outcome {
    try_call(client, tool, args)
        .await
        .unwrap_or_else(|e| panic!("{tool} failed at the protocol level: {e}"))
}

pub async fn try_call(
    client: &Client,
    tool: &'static str,
    args: Value,
) -> Result<Outcome, rmcp::ServiceError> {
    let Value::Object(map) = args else {
        panic!("arguments must be an object");
    };
    let result = client
        .call_tool(CallToolRequestParams::new(tool).with_arguments(map))
        .await?;
    Ok(outcome_of(result))
}

/// Calls a tool through a peer, which a spawned task can own (a client cannot be cloned).
pub async fn call_peer(peer: &Peer<RoleClient>, tool: &'static str, args: Value) -> Outcome {
    let Value::Object(map) = args else {
        panic!("arguments must be an object");
    };
    let result = peer
        .call_tool(CallToolRequestParams::new(tool).with_arguments(map))
        .await
        .unwrap_or_else(|e| panic!("{tool} failed at the protocol level: {e}"));
    outcome_of(result)
}

/// A `start_job` that must be accepted; its `job_id`.
pub async fn start(client: &Client, text: &str) -> String {
    let out = call(client, "start_job", json!({ "text": text })).await;
    assert!(!out.is_error, "{out:?}");
    out.value["job_id"].as_str().unwrap().to_owned()
}

pub fn thread(id: &str) -> ThreadId {
    id.parse().unwrap()
}

/// Polls `get_job` until the job is in `state`.
pub async fn wait_state(client: &Client, job: &str, state: &str) -> Value {
    orch_testsupport::eventually(&format!("job {job} is {state}"), || async {
        let out = call(client, "get_job", json!({ "job_id": job })).await;
        (out.value["state"] == state).then_some(out.value)
    })
    .await
}
