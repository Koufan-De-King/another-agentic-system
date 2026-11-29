//! Shared harness: the real resource API and AG-UI routes, dispatcher, a store (in memory, or Postgres when
//! `ORCH_TEST_DATABASE_URL` is set) and the A2A adapter, talking to in-process fake A2A agents
//! over real HTTP.
//!
//! Every scenario runs as two tests, `<name>::memory` and `<name>::postgres` (see [`backends!`]);
//! the Postgres one is a no-op unless the environment variable is set. Each Postgres test gets
//! its own schema, so they run in parallel against one database.
#![allow(dead_code, clippy::unwrap_used, clippy::expect_used, missing_docs)]

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use orch_agent_a2a::{A2aAgentClient, A2aConfig};
use orch_api::ApiConfig;
use orch_app::{
    AgentDirectory, AgentEntry, App, AppConfig, ApplyOutcome, GateLayer, GateRules, InboxConfig,
    InboxWorker, NewThread, Received, TaskSettings,
};
use orch_core::{
    AgentId, AgentTarget, CiConclusion, CiPolicy, CiProvider, CiReport, Event, GatePolicy, Input,
    TaskKind, ThreadId, ThreadRecord, UserId,
};
use orch_ports::memory::{MemoryStore, MemoryWakeup, ScriptedModel};
use orch_ports::{
    AgentEndpoint, InboxItem, InboxLease, InboxPayload, NoAccountErase, PortSet, Ports,
    SystemClock, ThreadStore, UuidV7Ids, Wakeup,
};
use orch_store_postgres::sql::query_as;
use orch_store_postgres::{PgStore, PgWakeup};
use orch_testsupport::{
    Chat, FakeAgent, FakeAgentOptions, FakeReleases, Frame, TestInstance, VerifierScript,
    crashing_dispatcher, fast_dispatcher,
};
use serde_json::{Value, json};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

#[allow(unused_imports)]
pub use orch_testsupport::{eventually, shape};

/// Sends what the orchestrator logs at `warn` and above (or what `RUST_LOG` asks for) to the test's
/// own output, which the harness prints when the test fails: a worker that lost its lease, a
/// delegation that was retried or a row that failed says so there, instead of leaving only a log
/// whose shape differs.
fn trace_warnings() {
    use tracing_subscriber::EnvFilter;
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("warn"));
    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_test_writer()
        .try_init();
}

/// The per-test schema helper of the Postgres store's own tests, shared instead of copied.
#[path = "../../../store-postgres/tests/support/mod.rs"]
mod pgdb;

/// A small S3 server in process, the one the S3 adapter's own tests run over (kept in one place).
#[path = "../../../artifacts-s3/tests/support/mod.rs"]
pub mod s3stub;

/// The artifact store of every world is a directory store in a temporary directory (ADR 0032), so a
/// scenario that hands a file over keeps it for real and the API serves it back; a world that
/// offers uploads (ADR 0058) keeps them in a bucket instead, the S3 adapter over [`s3stub`], the
/// only store that presigns.
pub type Stack<S, W> = PortSet<
    S,
    W,
    A2aAgentClient,
    SystemClock,
    UuidV7Ids,
    ScriptedModel,
    orch_ports::FixedRegistry,
    orch_auth_header::HeaderAuth,
    WorldArtifacts,
>;

/// The directory store, or the bucket of the worlds that offer uploads: one store type for the
/// `PortSet`, the way the binary composes its own.
#[derive(Clone)]
pub enum WorldArtifacts {
    Fs(orch_artifacts_fs::FsArtifacts),
    S3(orch_artifacts_s3::S3Artifacts),
}

impl orch_ports::ArtifactStore for WorldArtifacts {
    async fn put(
        &self,
        key: &orch_ports::ArtifactKey,
        bytes: bytes::Bytes,
        meta: &orch_ports::ArtifactMeta,
    ) -> Result<(), orch_ports::ArtifactError> {
        match self {
            WorldArtifacts::Fs(s) => s.put(key, bytes, meta).await,
            WorldArtifacts::S3(s) => s.put(key, bytes, meta).await,
        }
    }

    async fn get(
        &self,
        key: &orch_ports::ArtifactKey,
    ) -> Result<Option<(orch_ports::ArtifactMeta, orch_ports::ByteStream)>, orch_ports::ArtifactError>
    {
        match self {
            WorldArtifacts::Fs(s) => s.get(key).await,
            WorldArtifacts::S3(s) => s.get(key).await,
        }
    }

    async fn delete(&self, key: &orch_ports::ArtifactKey) -> Result<(), orch_ports::ArtifactError> {
        match self {
            WorldArtifacts::Fs(s) => s.delete(key).await,
            WorldArtifacts::S3(s) => s.delete(key).await,
        }
    }

    async fn copy(
        &self,
        from: &orch_ports::ArtifactKey,
        to: &orch_ports::ArtifactKey,
    ) -> Result<(), orch_ports::ArtifactError> {
        match self {
            WorldArtifacts::Fs(s) => s.copy(from, to).await,
            WorldArtifacts::S3(s) => s.copy(from, to).await,
        }
    }

    async fn delete_prefix(&self, thread: ThreadId) -> Result<u64, orch_ports::ArtifactError> {
        match self {
            WorldArtifacts::Fs(s) => s.delete_prefix(thread).await,
            WorldArtifacts::S3(s) => s.delete_prefix(thread).await,
        }
    }

    fn can_presign(&self) -> bool {
        match self {
            WorldArtifacts::Fs(s) => s.can_presign(),
            WorldArtifacts::S3(s) => s.can_presign(),
        }
    }

    async fn presign_get(
        &self,
        key: &orch_ports::ArtifactKey,
        overrides: &orch_ports::ResponseOverrides,
        ttl: Duration,
    ) -> Result<orch_ports::PresignedGet, orch_ports::ArtifactError> {
        match self {
            WorldArtifacts::Fs(s) => s.presign_get(key, overrides, ttl).await,
            WorldArtifacts::S3(s) => s.presign_get(key, overrides, ttl).await,
        }
    }

    async fn presign_put(
        &self,
        key: &orch_ports::ArtifactKey,
        meta: &orch_ports::ArtifactMeta,
        ttl: Duration,
    ) -> Result<orch_ports::PresignedPut, orch_ports::ArtifactError> {
        match self {
            WorldArtifacts::Fs(s) => s.presign_put(key, meta, ttl).await,
            WorldArtifacts::S3(s) => s.presign_put(key, meta, ttl).await,
        }
    }

    async fn head(
        &self,
        key: &orch_ports::ArtifactKey,
    ) -> Result<Option<orch_ports::ArtifactHead>, orch_ports::ArtifactError> {
        match self {
            WorldArtifacts::Fs(s) => s.head(key).await,
            WorldArtifacts::S3(s) => s.head(key).await,
        }
    }

    async fn read_prefix(
        &self,
        key: &orch_ports::ArtifactKey,
        len: usize,
    ) -> Result<Option<bytes::Bytes>, orch_ports::ArtifactError> {
        match self {
            WorldArtifacts::Fs(s) => s.read_prefix(key, len).await,
            WorldArtifacts::S3(s) => s.read_prefix(key, len).await,
        }
    }
}

/// Which store a scenario runs on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Backend {
    Memory,
    Postgres,
}

/// Whether the Postgres variants can run here (`ORCH_TEST_DATABASE_URL` is set).
pub fn postgres_available() -> bool {
    let available = pgdb::database_url().is_some();
    if !available {
        eprintln!("skipping the Postgres variant: ORCH_TEST_DATABASE_URL is not set");
    }
    available
}

/// Defines, for each scenario `fn name(backend: Backend)`, the tests `name::memory` and
/// `name::postgres`. A scenario nobody lists is dead code, which the lints refuse.
#[allow(unused_macros)] // a test binary may use only one of the two
macro_rules! backends {
    ($($name:ident),+ $(,)?) => {
        $(
            mod $name {
                #[tokio::test]
                async fn memory() {
                    super::$name(crate::common::Backend::Memory).await;
                }

                #[tokio::test]
                async fn postgres() {
                    if crate::common::postgres_available() {
                        super::$name(crate::common::Backend::Postgres).await;
                    }
                }
            }
        )+
    };
}

/// Defines, for each scenario `fn name(backend: Backend)` that needs a real database (separate
/// connections, `LISTEN`/`NOTIFY` across them), the single test `name`, a no-op unless
/// `ORCH_TEST_DATABASE_URL` is set.
#[allow(unused_macros)]
macro_rules! postgres_only {
    ($($name:ident),+ $(,)?) => {
        $(
            mod $name {
                #[tokio::test]
                async fn postgres() {
                    if crate::common::postgres_available() {
                        super::$name(crate::common::Backend::Postgres).await;
                    }
                }
            }
        )+
    };
}

pub const ALICE: &str = "alice@example.com";
pub const BOB: &str = "bob@example.com";

/// The five events of a plain successful run.
pub const FIVE: [&str; 5] = [
    "user_message",
    "agent_status:working",
    "artifact",
    "agent_status:completed",
    "thread_state:done",
];

/// How to set up the agents (`coder` offers release channels, `plain` does not; `reviewer`, the
/// verifier of ADR 0018, exists only when a script is given).
pub struct Setup {
    pub coder: FakeAgentOptions,
    pub plain: FakeAgentOptions,
    /// The script of the `reviewer` agent, which plays the verifier; `None`: no such agent.
    pub reviewer: Option<VerifierScript>,
    /// Bearer tokens the orchestrator is configured with.
    pub coder_token: Option<String>,
    pub plain_token: Option<String>,
    /// Whether the A2A adapter mints thread-tools grants ([`THREAD_TOOLS_KEY`]) and the grant's
    /// URL is the first instance made with [`World::instance_with_thread_tools`] (its address is
    /// bound beforehand, so the adapter can be told it). An agent still has to list the extension.
    pub thread_tools: bool,
    /// The gate new threads start under (the deployment's; empty: no gate).
    pub gate: GatePolicy,
    /// The `gate` key of an agent's `AGENTS_FILE` entry, by agent id.
    pub target_gates: BTreeMap<AgentId, GateLayer>,
    /// Which sources the instances honour (the build's rules by default; a test of a machinery
    /// underneath a source this build still refuses, such as the verifier, widens it).
    pub gate_rules: GateRules,
    /// The roles and what they grant (`auth.roles`); the built-in `user` and `admin` by default.
    pub policy: Option<orch_app::Policy>,
    /// Whether the instances have a title model (the scripted one, `World::model`, asked as
    /// `mock-title`): without it a thread keeps the first words of its first message.
    pub titles: bool,
    /// Whether the instances have a description task (the scripted model, asked as
    /// `mock-description` after two new messages): without it no thread has a description.
    pub descriptions: bool,
    /// The limits of the files agents hand over (ADR 0032; the defaults of the configuration).
    pub files: orch_app::FileLimits,
    /// The hosts a `url` part of an artifact is fetched from (`artifacts.fetchHosts`); a host is
    /// `plain`'s own address when the test says so ([`World::plain_host`]).
    pub fetch_plain: bool,
    /// The MCP servers a person may attach (ADR 0024): the public part of each; none by default.
    pub tool_servers: Vec<orch_app::ToolServerInfo>,
    /// Where those servers are and the credentials to call them (ADR 0024, one endpoint per server
    /// of `tool_servers`, by id): with any, the thread-tools endpoint of an instance relays them
    /// through the real MCP client. None by default.
    pub tool_endpoints: Vec<orch_ports::ToolServerEndpoint>,
    /// What an ask is checked against (`asks` of the configuration); the owner's defaults without.
    pub asks: Option<orch_core::AskLimits>,
    /// More agents, by id (each a fake agent a person may mention and an agent may ask): none by
    /// default.
    pub extra: Vec<(&'static str, FakeAgentOptions)>,
    /// Whether the instances offer uploads (`artifacts.upload`, ADR 0058): `(maxBytes, ttl)`. The
    /// world's files are then kept in a bucket ([`World::s3`]), and the thread-tools endpoint offers
    /// `request_upload` (a world with [`Setup::thread_tools`]). None by default.
    pub uploads: Option<(u64, Duration)>,
    /// Whether the instances redirect a download to a presigned `GET` (`artifacts.s3.downloads:
    /// redirect`, ADR 0058 A1), and for how long the URL works. The world's files are then kept in a
    /// bucket: the S3 stub of [`World::s3`], or the S3-compatible server `ORCH_TEST_S3_URL` names
    /// (where [`World::s3`] has nothing to show). None by default.
    pub downloads: Option<Duration>,
    /// Whether the instances' leases lapse within a second ([`crashing_dispatcher`]): for a test that
    /// kills an instance and has another take its work over, or that races a lease. Off by default,
    /// when a lease is too long for a healthy worker to lose: the log a scenario leaves is then the
    /// one of an undisturbed run, whatever the machine does (a worker that loses its row has the task
    /// read back from a snapshot, which has no `working` before its artifact).
    pub lapsing_leases: bool,
}

/// A world whose `plain` agent lists `steps/v1` in its card (ADR 0025), so the orchestrator asks it
/// for nested steps.
/// A world whose `plain` agent lists `steer/v1` (ADR 0036): a message sent while it works is read by
/// its running task.
pub async fn world_with_steer() -> World {
    world_with_steer_on(Backend::Memory).await
}

/// [`world_with_steer`] on `backend`.
pub async fn world_with_steer_on(backend: Backend) -> World {
    World::with(
        backend,
        Setup {
            plain: FakeAgentOptions {
                extensions: vec![orch_core::STEER_EXTENSION.to_owned()],
                ..FakeAgentOptions::default()
            },
            ..Setup::default()
        },
    )
    .await
}

pub async fn world_with_steps() -> World {
    World::with(
        Backend::Memory,
        Setup {
            plain: FakeAgentOptions {
                extensions: vec![orch_core::STEPS_EXTENSION.to_owned()],
                ..FakeAgentOptions::default()
            },
            ..Setup::default()
        },
    )
    .await
}

impl Default for Setup {
    fn default() -> Self {
        Setup {
            coder: FakeAgentOptions {
                releases: Some(FakeReleases::sample()),
                ..FakeAgentOptions::default()
            },
            plain: FakeAgentOptions::default(),
            reviewer: None,
            coder_token: None,
            plain_token: None,
            thread_tools: false,
            // No source is required, but `ci/build` is the check a request that adds `ci` waits
            // for: a gate that requires CI must name its checks (`GateError::CiWithoutChecks`).
            gate: GatePolicy {
                ci: CiPolicy {
                    required: [GOLDEN_CI_CHECK.to_owned()].into(),
                    ..CiPolicy::default()
                },
                ..GatePolicy::default()
            },
            target_gates: BTreeMap::new(),
            gate_rules: GateRules::default(),
            policy: None,
            titles: false,
            descriptions: false,
            files: orch_app::FileLimits::default(),
            fetch_plain: false,
            tool_servers: Vec::new(),
            tool_endpoints: Vec::new(),
            asks: None,
            extra: Vec::new(),
            uploads: None,
            downloads: None,
            lapsing_leases: false,
        }
    }
}

/// The servers of the tool-server scenarios: a web search for every agent and a repositories server
/// only the coder may have.
pub fn sample_tool_servers() -> Vec<orch_app::ToolServerInfo> {
    vec![
        orch_app::ToolServerInfo {
            description: Some("Search the web.".to_owned()),
            ..orch_app::ToolServerInfo::new("websearch", "Web search")
        },
        orch_app::ToolServerInfo::new("docs", "Documentation"),
        orch_app::ToolServerInfo {
            agents: Some(vec![AgentId::new("coder")]),
            ..orch_app::ToolServerInfo::new("repos", "Repositories")
        },
    ]
}

/// `plain` requires the verifier `reviewer` (its `AGENTS_FILE` entry says so), which answers as
/// `script` says: the world of the verifier goldens.
pub fn verified_by_reviewer(script: VerifierScript) -> Setup {
    let gate = GateLayer::from_json(&json!({"require": ["verifier"], "verifier": "reviewer"}))
        .unwrap()
        .unwrap();
    Setup {
        reviewer: Some(script),
        target_gates: BTreeMap::from([(AgentId::new("plain"), gate)]),
        ..Setup::default()
    }
}

/// The "database" every orchestrator instance of a [`World`] shares.
enum Db {
    Memory {
        store: MemoryStore,
        wakeup: MemoryWakeup,
    },
    /// One schema of the test database; every instance opens its own pool and listener on it,
    /// like separate processes would.
    Postgres(pgdb::TestDb),
}

/// One database and the agents, shared by every orchestrator instance.
pub struct World {
    db: Db,
    pub agents: A2aAgentClient,
    pub coder: FakeAgent,
    pub plain: FakeAgent,
    /// The verifier, when the setup has one (agent id `reviewer`).
    pub reviewer: Option<FakeAgent>,
    coder_token: Option<String>,
    plain_token: Option<String>,
    gate: GatePolicy,
    target_gates: BTreeMap<AgentId, GateLayer>,
    gate_rules: GateRules,
    policy: Option<orch_app::Policy>,
    /// The model that titles threads; asked only when the setup has [`Setup::titles`].
    pub model: ScriptedModel,
    titles: bool,
    descriptions: bool,
    files: orch_app::FileLimits,
    tool_servers: Vec<orch_app::ToolServerInfo>,
    tool_endpoints: Vec<orch_ports::ToolServerEndpoint>,
    asks: Option<orch_core::AskLimits>,
    /// The agents of [`Setup::extra`], by id.
    extra: BTreeMap<&'static str, FakeAgent>,
    /// Where the files are kept: a directory store in a temporary directory that lives as long as
    /// the world, shared by every instance as a shared volume would be.
    pub artifacts: WorldArtifacts,
    artifacts_dir: tempfile::TempDir,
    /// The bucket the files are kept in, and the limits of the uploads, when the setup offers them.
    s3: Option<s3stub::Stub>,
    uploads: Option<(u64, Duration)>,
    downloads: Option<Duration>,
    lapsing_leases: bool,
    /// The address the grants name, bound before any instance exists (see [`Setup::thread_tools`]);
    /// the first instance with the thread-tools surface serves on it.
    thread_tools_listener: std::sync::Mutex<Option<std::net::TcpListener>>,
}

impl World {
    pub async fn start(backend: Backend) -> Self {
        Self::with(backend, Setup::default()).await
    }

    pub async fn with(backend: Backend, setup: Setup) -> Self {
        trace_warnings();
        let db = match backend {
            Backend::Memory => Db::Memory {
                store: MemoryStore::new(),
                wakeup: MemoryWakeup::new(),
            },
            Backend::Postgres => {
                let db = pgdb::TestDb::new()
                    .await
                    .expect("the Postgres variant needs ORCH_TEST_DATABASE_URL");
                db.store().await; // migrate once; instances only connect
                Db::Postgres(db)
            }
        };
        // The address the thread-tools grants name, and what mints them.
        let thread_tools_listener = setup.thread_tools.then(|| {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            listener.set_nonblocking(true).unwrap();
            listener
        });
        let thread_tools = thread_tools_listener.as_ref().map(|listener| {
            let base = format!("http://{}", listener.local_addr().unwrap());
            Arc::new(
                orch_thread_token::ThreadToolsIssuer::new(
                    thread_tools_keys(),
                    &base,
                    Duration::from_secs(7200),
                )
                .unwrap(),
            )
        });
        // Every agent of the world refuses a context it did not create, as kagent does (ADR 0055):
        // each test of this crate proves the orchestrator never names one it was not given.
        let strict = |options: FakeAgentOptions| FakeAgentOptions {
            strict_contexts: true,
            ..options
        };
        let coder = FakeAgent::spawn(strict(setup.coder)).await;
        let plain = FakeAgent::spawn(strict(setup.plain)).await;
        let mut extra = BTreeMap::new();
        for (id, options) in setup.extra {
            extra.insert(id, FakeAgent::spawn(strict(options)).await);
        }
        // `plain`'s own address is on the list of hosts a `url` part may be fetched from
        let fetch_files = setup.fetch_plain.then(|| {
            orch_agent_a2a::FileFetch::new(
                vec![plain.base_url().trim_start_matches("http://").to_owned()],
                setup.files.max_file_bytes,
            )
        });
        let artifacts_dir = tempfile::tempdir().unwrap();
        // the files of a world that offers uploads or redirects downloads go to a bucket that is
        // reachable from outside (the agent's `PUT` and the browser's `GET` go to its public
        // endpoint), else to a directory. The bucket is the S3 stub in process, or the S3-compatible
        // server `ORCH_TEST_S3_URL` names for a world that redirects downloads.
        let real_bucket = setup
            .downloads
            .and(std::env::var("ORCH_TEST_S3_URL").ok())
            .filter(|_| setup.uploads.is_none());
        let s3 = match (setup.uploads, setup.downloads, &real_bucket) {
            (None, None, _) | (None, Some(_), Some(_)) => None,
            _ => Some(s3stub::Stub::start().await),
        };
        let artifacts = match (&s3, &real_bucket) {
            (Some(stub), _) => WorldArtifacts::S3(
                orch_artifacts_s3::S3Artifacts::new(
                    orch_artifacts_s3::S3Config::new(s3stub::BUCKET)
                        .with_endpoint(stub.endpoint())
                        .with_public_endpoint(stub.endpoint())
                        .with_credentials(
                            secrecy::SecretString::from(s3stub::ACCESS_KEY_ID),
                            secrecy::SecretString::from(s3stub::SECRET_ACCESS_KEY),
                        )
                        .with_timeout(Duration::from_secs(20)),
                )
                .unwrap(),
            ),
            (None, Some(url)) => {
                let var = |name: &str, default: &str| {
                    std::env::var(name).unwrap_or_else(|_| default.to_owned())
                };
                WorldArtifacts::S3(
                    orch_artifacts_s3::S3Artifacts::new(
                        orch_artifacts_s3::S3Config::new(var("ORCH_TEST_S3_BUCKET", "orch-test"))
                            .with_region(var("ORCH_TEST_S3_REGION", "us-east-1"))
                            .with_endpoint(url.clone())
                            .with_public_endpoint(url.clone())
                            .with_prefix(format!("orch-test/e2e-{}", uuid::Uuid::now_v7()))
                            .with_credentials(
                                secrecy::SecretString::from(var(
                                    "ORCH_TEST_S3_ACCESS_KEY",
                                    "minioadmin",
                                )),
                                secrecy::SecretString::from(var(
                                    "ORCH_TEST_S3_SECRET_KEY",
                                    "minioadmin",
                                )),
                            )
                            .with_timeout(Duration::from_secs(20)),
                    )
                    .unwrap(),
                )
            }
            (None, None) => WorldArtifacts::Fs(
                orch_artifacts_fs::FsArtifacts::open(artifacts_dir.path().join("files"))
                    .await
                    .unwrap(),
            ),
        };
        World {
            db,
            agents: A2aAgentClient::new(A2aConfig {
                use_system_proxy: false,
                // the endpoint the grants open offers `ask_agent` (see `extra_routes`)
                asks: thread_tools.is_some(),
                thread_tools,
                fetch_files,
                ..A2aConfig::default()
            })
            .unwrap(),
            coder,
            plain,
            reviewer: match setup.reviewer {
                Some(script) => Some(
                    FakeAgent::spawn(FakeAgentOptions {
                        verifier: Some(script),
                        strict_contexts: true,
                        ..FakeAgentOptions::default()
                    })
                    .await,
                ),
                None => None,
            },
            coder_token: setup.coder_token,
            plain_token: setup.plain_token,
            gate: setup.gate,
            target_gates: setup.target_gates,
            gate_rules: setup.gate_rules,
            policy: setup.policy,
            model: ScriptedModel::default().with_endpoints(["default"]),
            titles: setup.titles,
            descriptions: setup.descriptions,
            files: setup.files,
            tool_servers: setup.tool_servers,
            tool_endpoints: setup.tool_endpoints,
            asks: setup.asks,
            extra,
            artifacts,
            artifacts_dir,
            s3,
            uploads: setup.uploads,
            downloads: setup.downloads,
            lapsing_leases: setup.lapsing_leases,
            thread_tools_listener: std::sync::Mutex::new(thread_tools_listener),
        }
    }

    fn directory(&self) -> AgentDirectory {
        let entry = |name: &str, endpoint: AgentEndpoint| AgentEntry {
            endpoint,
            name: name.to_owned(),
        };
        let mut entries = vec![
            entry(
                "Coder",
                self.coder.endpoint("coder", self.coder_token.as_deref()),
            ),
            entry(
                "Plain",
                self.plain.endpoint("plain", self.plain_token.as_deref()),
            ),
        ];
        if let Some(reviewer) = &self.reviewer {
            entries.push(entry("Reviewer", reviewer.endpoint("reviewer", None)));
        }
        for (id, agent) in &self.extra {
            entries.push(entry(id, agent.endpoint(id, None)));
        }
        AgentDirectory::new(entries)
    }

    /// The utility tasks the instances run: the title and the description, each only when the
    /// setup asked for it, at the endpoint `default` the scripted model holds.
    fn tasks(&self) -> BTreeMap<TaskKind, TaskSettings> {
        let mut tasks = BTreeMap::new();
        if self.titles {
            tasks.insert(
                TaskKind::Title,
                TaskSettings::new(TaskKind::Title, "default", "mock-title"),
            );
        }
        if self.descriptions {
            tasks.insert(
                TaskKind::Description,
                TaskSettings {
                    min_new_messages: 2,
                    ..TaskSettings::new(TaskKind::Description, "default", "mock-description")
                },
            );
        }
        tasks
    }

    /// A new orchestrator process (app state is per process; the database is shared).
    fn app<S: ThreadStore, W: Wakeup>(&self, store: S, wakeup: W) -> Arc<App<Stack<S, W>>> {
        Arc::new(
            App::new(
                PortSet {
                    prompt_signer: orch_ports::NoPromptSigner,
                    account_erase: NoAccountErase,
                    artifacts: self.artifacts.clone(),
                    store,
                    wakeup,
                    agents: self.agents.clone(),
                    clock: SystemClock,
                    ids: UuidV7Ids,
                    model: self.model.clone(),
                    auth: orch_auth_header::HeaderAuth::new(),
                    registry: self.directory().fixed_registry(),
                    user_tools: orch_ports::NoUserTools::off(),
                },
                self.directory(),
                AppConfig {
                    stream_poll: Duration::from_millis(100),
                    tasks: self.tasks(),
                    gate: self.gate.clone(),
                    target_gates: self.target_gates.clone(),
                    gate_rules: self.gate_rules.clone(),
                    policy: self.policy.clone().unwrap_or_default(),
                    files: self.files,
                    tool_servers: self.tool_servers.clone(),
                    asks: self.asks.unwrap_or_default(),
                    uploads: self.uploads.map(|(max_bytes, ttl)| {
                        orch_app::UploadSettings::new(max_bytes, ttl, thread_tools_keys())
                            .expect("valid upload limits")
                    }),
                    downloads: self
                        .downloads
                        .map_or(orch_app::DownloadMode::Stream, |ttl| {
                            orch_app::DownloadMode::redirect(ttl).expect("a valid lifetime")
                        }),
                    ..AppConfig::default()
                },
            )
            .expect("a valid gate"),
        )
    }

    /// The servers the relay calls: each server of the setup with its endpoint.
    fn relay(&self) -> Vec<(orch_app::ToolServerInfo, orch_ports::ToolServerEndpoint)> {
        self.tool_servers
            .iter()
            .filter_map(|info| {
                let endpoint = self.tool_endpoints.iter().find(|e| e.id == info.id)?;
                Some((info.clone(), endpoint.clone()))
            })
            .collect()
    }

    /// The bucket of a world that offers uploads ([`Setup::uploads`]): what it holds and was asked.
    pub fn s3(&self) -> &s3stub::Stub {
        self.s3.as_ref().expect("a world that offers uploads")
    }

    /// The S3 stub of a world that keeps its files in a bucket, or `None` for a directory, and for
    /// a world whose bucket is the real server of `ORCH_TEST_S3_URL`.
    pub fn s3_stub(&self) -> Option<&s3stub::Stub> {
        self.s3.as_ref()
    }

    /// The directory the files of this world are kept in.
    pub fn artifacts_root(&self) -> std::path::PathBuf {
        self.artifacts_dir.path().join("files")
    }

    /// An application instance with no HTTP server and no dispatcher, on the shared database:
    /// what a worker process that only runs the inbox worker looks like, and the handle a test
    /// uses to play the surfaces that do not exist yet (a webhook) and the agent.
    pub async fn node(&self, owner: &str) -> Node {
        match &self.db {
            Db::Memory { store, wakeup } => Node::Memory(self.app(store.clone(), wakeup.clone())),
            Db::Postgres(db) => {
                let pool = db.pool(owner, 8).await;
                let wakeup = db.wakeup_over(pool.clone(), owner);
                assert!(
                    wakeup.wait_listening(Duration::from_secs(10)).await,
                    "the wakeup listener did not attach"
                );
                Node::Postgres(self.app(PgStore::from_pool(pool), wakeup))
            }
        }
    }

    /// Starts an orchestrator instance (API + dispatcher) named `owner`.
    pub async fn instance(&self, owner: &str) -> TestInstance {
        self.instance_with(owner, true).await
    }

    /// Starts an instance named `owner`; `dispatch: false` serves the API only.
    pub async fn instance_with(&self, owner: &str, dispatch: bool) -> TestInstance {
        self.instance_full(owner, dispatch, Surfaces::NONE).await
    }

    /// Like [`World::instance_with`], and the MCP server is mounted at `/mcp` with the tokens
    /// [`ALICE_TOKEN`] and [`BOB_TOKEN`].
    pub async fn instance_with_mcp(&self, owner: &str, dispatch: bool) -> TestInstance {
        self.instance_full(owner, dispatch, Surfaces::MCP).await
    }

    /// Like [`World::instance_with`], and the thread-tools endpoint is mounted at
    /// `/thread-tools/{threadId}/mcp`, verifying the tokens of [`THREAD_TOOLS_KEY`] (and of
    /// [`THREAD_TOOLS_OLD_KEY`], the previous one of a rotation).
    pub async fn instance_with_thread_tools(&self, owner: &str, dispatch: bool) -> TestInstance {
        self.instance_full(owner, dispatch, Surfaces::THREAD_TOOLS)
            .await
    }

    /// The listener the grants name, for the first instance that serves the thread tools; a later
    /// one binds a port of its own (a replica the grants do not name).
    async fn listener_for(&self, surfaces: Surfaces) -> tokio::net::TcpListener {
        let reserved = surfaces
            .thread_tools
            .then(|| self.thread_tools_listener.lock().unwrap().take())
            .flatten();
        match reserved {
            Some(listener) => tokio::net::TcpListener::from_std(listener).unwrap(),
            None => tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap(),
        }
    }

    async fn instance_full(&self, owner: &str, dispatch: bool, surfaces: Surfaces) -> TestInstance {
        let dispatcher = dispatch.then(|| {
            if self.lapsing_leases {
                crashing_dispatcher()
            } else {
                fast_dispatcher()
            }
        });
        let api = ApiConfig {
            sse_keepalive: Duration::from_millis(150),
            ..ApiConfig::default()
        };
        match &self.db {
            Db::Memory { store, wakeup } => {
                let app = self.app(store.clone(), wakeup.clone());
                let extra = extra_routes(&app, surfaces, self.relay());
                let listener = self.listener_for(surfaces).await;
                TestInstance::spawn_on(listener, app, api, dispatcher, owner, extra).await
            }
            Db::Postgres(db) => {
                let pool = db.pool(owner, 8).await;
                let wakeup = db.wakeup_over(pool.clone(), owner);
                assert!(
                    wakeup.wait_listening(Duration::from_secs(10)).await,
                    "the wakeup listener did not attach"
                );
                let app = self.app(PgStore::from_pool(pool), wakeup);
                let extra = extra_routes(&app, surfaces, self.relay());
                let listener = self.listener_for(surfaces).await;
                TestInstance::spawn_on(listener, app, api, dispatcher, owner, extra).await
            }
        }
    }

    /// The fake agent of [`Setup::extra`] with this id.
    ///
    /// # Panics
    ///
    /// When the setup has no such agent.
    pub fn agent(&self, id: &str) -> &FakeAgent {
        self.extra
            .get(id)
            .unwrap_or_else(|| panic!("the setup has no agent {id}"))
    }

    /// The grants the thread tools' agent was given, in the order of its messages: the
    /// `{url, token, expiresAt}` of each message of `plain` that carried one.
    pub fn grants_of_plain(&self) -> Vec<Value> {
        self.plain
            .executions()
            .into_iter()
            .filter_map(|call| call.thread_tools)
            .collect()
    }

    /// The tables of the test database whose rows mention `needle` anywhere (each row read as
    /// JSON text): empty on the memory store, where there is no database to read. A secret that
    /// was never stored is in none.
    pub async fn tables_mentioning(&self, needle: &str) -> Vec<String> {
        let Db::Postgres(db) = &self.db else {
            return Vec::new();
        };
        let pool = db.pool("scan", 2).await;
        let tables: Vec<(String,)> = query_as(
            "SELECT table_name FROM information_schema.tables \
             WHERE table_schema = current_schema() AND table_type = 'BASE TABLE'",
        )
        .fetch_all(&pool)
        .await
        .unwrap();
        assert!(
            tables.len() >= 5,
            "the schema has the orchestrator's tables: {tables:?}"
        );
        let mut found = Vec::new();
        for (table,) in tables {
            let query = format!(
                "SELECT count(*) FROM \"{table}\" t WHERE row_to_json(t)::text LIKE '%' || $1 || '%'"
            );
            let (hits,): (i64,) = query_as(query).bind(needle).fetch_one(&pool).await.unwrap();
            if hits > 0 {
                found.push(table);
            }
        }
        found
    }

    /// A client for `instance` acting as [`ALICE`], which can also read the event log.
    pub fn chat(&self, instance: &TestInstance) -> Chat {
        instance.chat(ALICE)
    }
}

pub const ALICE_TOKEN: &str = "alice-token-0123456789abcdef0123456789";
pub const BOB_TOKEN: &str = "bob-token-0123456789abcdef012345678901";

/// The thread-tools key of these tests (what `THREAD_TOOLS_SECRET` would be), and the previous one
/// of a rotation: made-up values, not credentials.
pub const THREAD_TOOLS_KEY: &str =
    "not-a-real-secret-e2e-thread-tools-0123456789abcdef0123456789abcdef";
pub const THREAD_TOOLS_OLD_KEY: &str =
    "not-a-real-secret-e2e-thread-tools-old-fedcba9876543210fedcba9876543210";

/// The extra surfaces an instance mounts beside AG-UI.
#[derive(Debug, Clone, Copy)]
struct Surfaces {
    mcp: bool,
    thread_tools: bool,
}

impl Surfaces {
    const NONE: Surfaces = Surfaces {
        mcp: false,
        thread_tools: false,
    };
    const MCP: Surfaces = Surfaces {
        mcp: true,
        ..Surfaces::NONE
    };
    const THREAD_TOOLS: Surfaces = Surfaces {
        thread_tools: true,
        ..Surfaces::NONE
    };
}

/// The thread-tools keys: the current one, and the previous one a rotation still verifies.
pub fn thread_tools_keys() -> orch_thread_token::ThreadToolsKeys {
    let secret = |s: &str| secrecy::SecretString::from(s.to_owned());
    orch_thread_token::ThreadToolsKeys::new(
        secret(THREAD_TOOLS_KEY),
        Some(secret(THREAD_TOOLS_OLD_KEY)),
    )
    .unwrap()
}

/// The extra surfaces over `app`, when asked for.
fn extra_routes<P: orch_ports::Ports>(
    app: &Arc<App<P>>,
    surfaces: Surfaces,
    relay: Vec<(orch_app::ToolServerInfo, orch_ports::ToolServerEndpoint)>,
) -> Vec<orch_api::SurfaceRoutes> {
    let mut routes = Vec::new();
    if surfaces.mcp {
        let secret = |s: &str| secrecy::SecretString::from(s.to_owned());
        let tokens = orch_surface_mcp::TokenTable::new([
            (orch_core::UserId::new(ALICE), secret(ALICE_TOKEN)),
            (orch_core::UserId::new(BOB), secret(BOB_TOKEN)),
        ])
        .unwrap();
        let config = orch_surface_mcp::McpConfig::new(tokens, ["127.0.0.1"]).unwrap();
        routes.push(orch_surface_mcp::routes(Arc::clone(app), config));
    }
    if surfaces.thread_tools {
        let mut config =
            orch_surface_thread_tools::ThreadToolsConfig::new(thread_tools_keys(), ["127.0.0.1"])
                .unwrap();
        // The relay of the attached servers, over the real MCP client (ADR 0024).
        if !relay.is_empty() {
            let client = orch_tools_mcp::McpToolClient::new().unwrap();
            config = config.with_provider(
                orch_surface_thread_tools::RelayTools::new(Arc::clone(app), client, relay).unwrap(),
            );
        }
        // `ask_agent`, as the binary mounts it
        config = config.with_provider(orch_surface_thread_tools::AskTools::new(Arc::clone(app)));
        // `request_upload` (ADR 0058), when the deployment offers uploads
        if app.upload_settings().is_some() {
            config =
                config.with_provider(orch_surface_thread_tools::UploadTools::new(Arc::clone(app)));
        }
        routes.push(orch_surface_thread_tools::routes(Arc::clone(app), config));
    }
    routes
}

/// Asserts `seq` is exactly 1..=n.
pub fn assert_contiguous(events: &[Value]) {
    let seqs: Vec<i64> = events.iter().map(|e| e["seq"].as_i64().unwrap()).collect();
    let want: Vec<i64> = (1..=i64::try_from(events.len()).unwrap()).collect();
    assert_eq!(seqs, want, "seq must be contiguous from 1");
}

/// Every agent-produced event of `kind`, its `data` field.
pub fn data_of<'a>(events: &'a [Value], kind: &str) -> Vec<&'a Value> {
    events
        .iter()
        .filter(|e| e["kind"] == kind)
        .map(|e| &e["data"])
        .collect()
}

// ---- AG-UI goldens ----------------------------------------------------------------------

/// `docs/api/examples/agui`.
pub fn examples_dir() -> std::path::PathBuf {
    std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../docs/api/examples/agui")
}

/// `{"id"?, "event"}` per frame, the thread id as a placeholder, like the projection's goldens.
/// An activity's `at` (the time of its event, a real clock here) is `<timestamp>`, as in the
/// events goldens, and so are the `vymalo.at` of a message's or an invocation's start and a step's `startedAt`; a step's task id (random) is `T`.
pub fn render(responses: &[Vec<Frame>], thread: &str) -> String {
    fn placeholder(v: &mut Value, thread: &str) {
        match v {
            Value::String(s) if s == thread => *s = "<thread-id>".to_owned(),
            Value::Array(items) => items.iter_mut().for_each(|i| placeholder(i, thread)),
            Value::Object(map) => map.values_mut().for_each(|i| placeholder(i, thread)),
            Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_) => {}
        }
    }
    let mut value = Value::Array(
        responses
            .iter()
            .flatten()
            .map(|f| {
                let mut frame = serde_json::Map::new();
                if let Some(id) = f.id {
                    frame.insert("id".to_owned(), json!(id));
                }
                let mut event = f.event.clone();
                // the time a message or an invocation began, in the log (`vymalo.at`, a real clock here)
                if let Some(at) = event
                    .get_mut("metadata")
                    .and_then(|metadata| metadata.get_mut("vymalo.at"))
                {
                    *at = json!("<timestamp>");
                }
                if event["type"] == "ACTIVITY_SNAPSHOT"
                    && let Some(at) = event["content"].get_mut("at")
                {
                    *at = json!("<timestamp>");
                    // a step says when it started too
                    if let Some(started) = event["content"].get_mut("startedAt") {
                        *started = json!("<timestamp>");
                    }
                    // and its id is `<task id>/<the agent's id>`, the task id being random
                    if event["activityType"] == "vymalo.step" {
                        let content = &mut event["content"];
                        let bare = |id: &Value| {
                            let id = id.as_str().unwrap_or_default();
                            json!(format!(
                                "T/{}",
                                id.split_once('/').map_or(id, |(_, rest)| rest)
                            ))
                        };
                        content["id"] = bare(&content["id"]);
                        if let Some(path) = content["path"].as_array_mut() {
                            for id in path {
                                *id = bare(id);
                            }
                        }
                    }
                }
                frame.insert("event".to_owned(), event);
                Value::Object(frame)
            })
            .collect(),
    );
    placeholder(&mut value, thread);
    pretty(&value)
}

/// The id of the fork a scenario makes of the thread `parent` (a UUIDv7 like it, made with the
/// parent's number so the goldens are the same on every run).
pub fn fork_of(parent: &str) -> String {
    parent.replacen("-8000-", "-8001-", 1)
}

/// [`render`] for the frames of the fork of `parent` (see [`fork_of`]): the fork is
/// `<thread-id>` and the thread it was cut from `<parent-thread-id>`.
pub fn render_fork(responses: &[Vec<Frame>], parent: &str) -> String {
    render(responses, &fork_of(parent)).replace(parent, "<parent-thread-id>")
}

/// Pretty JSON with a trailing newline, the way the goldens are stored.
pub fn pretty(value: &Value) -> String {
    let mut text = serde_json::to_string_pretty(value).unwrap();
    text.push('\n');
    text
}

/// Compares `text` with the golden `path`, or rewrites it when `UPDATE_GOLDEN=1`. Returns what
/// is stale, if anything.
pub fn check_golden(path: &std::path::Path, text: &str) -> Option<String> {
    if std::env::var("UPDATE_GOLDEN").is_ok_and(|v| v == "1") {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
        return None;
    }
    match std::fs::read_to_string(path) {
        Ok(want) if want == text => None,
        Ok(want) => Some(format!(
            "{}: differs\n--- want\n{want}--- got\n{text}",
            path.display()
        )),
        Err(e) => Some(format!("{}: {e}", path.display())),
    }
}

// ---- an application instance without HTTP --------------------------------------------------

type MemoryApp = App<Stack<MemoryStore, MemoryWakeup>>;
type PgApp = App<Stack<PgStore, PgWakeup>>;

/// The application of one orchestrator process, whichever store it runs on.
pub enum Node {
    Memory(Arc<MemoryApp>),
    Postgres(Arc<PgApp>),
}

macro_rules! on_node {
    ($node:expr, $app:ident => $body:expr) => {
        match $node {
            Node::Memory($app) => $body,
            Node::Postgres($app) => $body,
        }
    };
}

/// A running inbox worker.
pub struct InboxRun {
    handle: Option<JoinHandle<()>>,
    token: CancellationToken,
}

impl InboxRun {
    /// The process dies: the future is dropped, nothing is released.
    pub fn kill(&self) {
        if let Some(handle) = &self.handle {
            handle.abort();
        }
    }

    /// The process is told to stop and does, releasing its claims.
    pub async fn shutdown(mut self) {
        self.token.cancel();
        if let Some(handle) = self.handle.take() {
            handle.await.unwrap();
        }
    }
}

impl Drop for InboxRun {
    fn drop(&mut self) {
        self.kill();
    }
}

/// Inbox timings that make leases, polls and retries happen in milliseconds.
pub fn fast_inbox() -> InboxConfig {
    InboxConfig {
        lease: Duration::from_millis(800),
        poll_interval: Duration::from_millis(50),
        backoff_base: Duration::from_millis(30),
        backoff_max: Duration::from_millis(200),
        ..InboxConfig::default()
    }
}

impl Node {
    pub fn alice() -> UserId {
        UserId::new(ALICE)
    }

    /// Starts an inbox worker named `owner` on this instance's application.
    pub fn spawn_inbox(&self, cfg: InboxConfig, owner: &str) -> InboxRun {
        on_node!(self, app => {
            let token = CancellationToken::new();
            let worker = InboxWorker::new(Arc::clone(app), cfg, owner);
            InboxRun { handle: Some(tokio::spawn(worker.run(token.clone()))), token }
        })
    }

    /// Creates a thread for Alice on `agent`; no dispatcher of this node delegates it.
    pub async fn create_thread(&self, agent: &str, text: &str) -> ThreadRecord {
        let req = NewThread {
            title: None,
            target: AgentTarget {
                agent_id: AgentId::new(agent),
                release: None,
            },
            text: text.to_owned(),
        };
        on_node!(self, app => app.create_thread(&Self::alice(), req).await.unwrap())
    }

    /// Plays the agent: applies what it would report.
    pub async fn apply(&self, thread: ThreadId, input: Input) {
        let outcome =
            on_node!(self, app => app.apply(thread, input, None, None, None).await.unwrap());
        assert!(
            matches!(outcome, ApplyOutcome::Applied { .. }),
            "{outcome:?}"
        );
    }

    /// Plays a webhook surface: stores a CI report as `source` under the sender's delivery id.
    pub async fn receive(&self, source: &str, delivery: &str, report: CiReport) -> Received {
        on_node!(self, app => app
            .receive(source, delivery, InboxPayload::CiReport(report))
            .await
            .unwrap())
    }

    pub async fn thread(&self, id: ThreadId) -> ThreadRecord {
        on_node!(self, app => app.get_thread(&Self::alice(), id).await.unwrap())
    }

    pub async fn events(&self, id: ThreadId) -> Vec<Event> {
        on_node!(self, app => app.list_events(&Self::alice(), id, 0, 500).await.unwrap())
    }

    /// A worker that claims one due row and then dies: the claim, for a late write to be tried
    /// against.
    pub async fn claim_and_die(&self, owner: &str, lease: Duration) -> InboxLease {
        let claimed = on_node!(self, app => {
            let now = orch_ports::Clock::now(app.ports().clock());
            app.ports().store().claim_inbox(owner, now, lease, 1).await.unwrap()
        });
        assert_eq!(claimed.len(), 1, "a row was due");
        claimed[0].lease().unwrap()
    }

    /// A worker that woke up after its claim was taken over and applies what it read.
    pub async fn apply_from_inbox_late(
        &self,
        thread: ThreadId,
        input: Input,
        lease: &InboxLease,
    ) -> ApplyOutcome {
        on_node!(self, app => app.apply_from_inbox(thread, input, lease).await.unwrap())
    }

    pub async fn inbox_row(&self, source: &str, key: &str) -> Option<InboxItem> {
        on_node!(self, app => app.ports().store().find_inbox(source, key).await.unwrap())
    }

    /// The thread's `pending` and `inflight` outbox rows, oldest first.
    pub async fn open_outbox(&self, thread: ThreadId) -> Vec<orch_ports::OutboxItem> {
        on_node!(self, app => app.ports().store().list_open_outbox(thread).await.unwrap())
    }

    pub async fn watch(&self, key: &str) -> Option<ThreadId> {
        on_node!(self, app => app.ports().store().get_watch(key).await.unwrap())
    }
}

// ---- the `ci` golden ---------------------------------------------------------------------

/// The one check the `ci` golden waits for.
pub const GOLDEN_CI_CHECK: &str = "ci/build";

/// The report of the `ci` golden: check `ci/build` of the commit the fake agent's `verify-ci`
/// script pushes in `attempt`, in the repository it reports.
pub fn golden_ci_report(attempt: u32, conclusion: CiConclusion, summary: &str) -> CiReport {
    CiReport {
        provider: CiProvider::Generic,
        repository: "github.com/acme/demo".to_owned(),
        sha: orch_testsupport::fake::verify_commit(attempt),
        branch: Some("agent/fix".to_owned()),
        name: GOLDEN_CI_CHECK.to_owned(),
        conclusion,
        url: Some(format!("https://ci.example.com/runs/{attempt}")),
        summary: Some(summary.to_owned()),
    }
}

/// Plays a CI system for a thread of the `ci` golden, which runs `verify-ci` under a gate that
/// requires CI: waits until the agent's push is being verified, reports a red `ci/build` for it
/// (the agent is sent back and pushes the next commit), waits for that, and reports a green one.
/// The inbox worker of `node` applies the reports.
pub async fn drive_ci(chat: &Chat, node: &Node, thread: &str) {
    use orch_core::CiConclusion::{Failure, Success};
    chat.wait_state(thread, "verifying").await;
    node.receive(
        "generic",
        "golden-delivery-1",
        golden_ci_report(1, Failure, "1 test failed: tests::login"),
    )
    .await;
    eventually(
        "the agent was sent back and its second push is being verified",
        || async {
            let t = chat.thread(thread).await;
            (t["job"]["attempt"] == 2 && t["state"] == "verifying").then_some(())
        },
    )
    .await;
    node.receive(
        "generic",
        "golden-delivery-2",
        golden_ci_report(2, Success, "3 tests passed"),
    )
    .await;
}
