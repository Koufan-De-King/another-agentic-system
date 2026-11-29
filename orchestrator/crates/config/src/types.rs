//! The keys of the configuration file ([`docs/api/config.md`](../../../../docs/api/config.md)).
//!
//! Every struct is closed (`deny_unknown_fields`, so the schema says `additionalProperties:
//! false`), camel-cased, and free of `#[serde(flatten)]` (serde does not support it together with
//! `deny_unknown_fields`). The doc comment of a key is its description in the generated JSON
//! Schema, so an editor shows it. A secret is a [`SecretRef`], never a value.
//!
//! The ranges and defaults here are the schema's too: the shape pass reports a value out of range
//! with its key path, and the rules pass checks what a range cannot say.

use std::collections::BTreeMap;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// The default of `server.listen`.
pub const DEFAULT_LISTEN: &str = "0.0.0.0:8080";

/// The default of `server.internal.listen`: the port the chart publishes as `internal`, never
/// named by an Ingress or an edge route.
pub const DEFAULT_INTERNAL_LISTEN: &str = "0.0.0.0:8081";

/// A reference to a secret: where its value is read from at startup, never the value.
///
/// `{ env: NAME }` reads the environment variable `NAME` (it must be set and not empty);
/// `{ file: PATH }` reads the file at `PATH` (a relative path is relative to the directory of the
/// configuration file; one trailing newline is cut; at most 64 KiB). A plain string where a secret
/// goes is an error.
#[derive(Clone, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum SecretRef {
    /// The name of an environment variable that holds the secret.
    Env(String),
    /// The path of a file that holds the secret.
    File(String),
}

impl Serialize for SecretRef {
    /// As the one-entry mapping it is written as in the file, `{ env: NAME }`, in JSON and in
    /// YAML alike (the derived form would be a YAML tag).
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeMap as _;
        let mut map = serializer.serialize_map(Some(1))?;
        match self {
            SecretRef::Env(name) => map.serialize_entry("env", name)?,
            SecretRef::File(path) => map.serialize_entry("file", path)?,
        }
        map.end()
    }
}

impl std::fmt::Debug for SecretRef {
    /// A reference is not a secret: it prints as written in the file.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SecretRef::Env(name) => write!(f, "{{ env: {name} }}"),
            SecretRef::File(path) => write!(f, "{{ file: {path} }}"),
        }
    }
}

/// A URL that is written in the file, or read from a secret reference when a deployment keeps it
/// out of git (the gateway's address, next to its key).
///
/// A plain string is the URL itself, as it always was. `{ env: NAME }` and `{ file: PATH }` read
/// it at startup the way a [`SecretRef`] does (same trimming, same 64 KiB limit); the value read
/// is then held to the same rule a written URL is. A URL is not a secret: `--print-config` shows
/// the reference and the value is never logged as if it were public, but it is not redacted
/// as a credential either.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum UrlRef {
    /// The URL, as written in the file.
    Literal(String),
    /// Where the URL is read from at startup.
    Ref(SecretRef),
}

impl std::fmt::Debug for UrlRef {
    /// As written in the file: the URL or the reference.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            UrlRef::Literal(url) => write!(f, "{url:?}"),
            UrlRef::Ref(reference) => write!(f, "{reference:?}"),
        }
    }
}

/// The configuration of the orchestrator (`version: 1`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[schemars(title = "Orchestrator configuration")]
pub struct Config {
    /// The version of this file's format. This build reads `1`.
    #[schemars(range(min = 1, max = 1))]
    pub version: u32,
    /// The process: the address it listens on, its role, the interaction surfaces it mounts.
    #[serde(default)]
    pub server: Server,
    /// Logging.
    #[serde(default)]
    pub log: Log,
    /// The Postgres database, the one place the system keeps state.
    pub database: Database,
    /// The dispatcher: the outbox rows worked at once, and the lease on them.
    #[serde(default)]
    pub dispatcher: Dispatcher,
    /// The inbox worker: timers and stored reports.
    #[serde(default)]
    pub inbox: Inbox,
    /// The agents: a file, in-process agents, the platform's registry.
    #[serde(default)]
    pub agents: Agents,
    /// The deployment's layer of the verification gate (ADR 0018).
    #[serde(default)]
    pub gate: Gate,
    /// What a step records.
    #[serde(default)]
    pub steps: Steps,
    /// Asked agents: how deep, how many and how long an agent may ask the agents the person
    /// mentioned (ADR 0026, the thread tool `ask_agent`).
    #[serde(default)]
    pub asks: Asks,
    /// The usage ledger of the people (ADR 0065): how many months it keeps and, optionally, the
    /// prices `GET /api/me/usage` puts on a month. Absent: 24 months kept and nothing priced.
    #[serde(default)]
    pub usage: Usage,
    /// How long threads are kept (`retention.threads.days`, default 90). Absent: 90 days.
    #[serde(default)]
    pub retention: Retention,
    /// The OpenAI-compatible endpoints the orchestrator asks itself (ADR 0005, ADR 0035).
    #[serde(default)]
    pub models: Models,
    /// The utility tasks that use a model: a task that is absent is off (ADR 0035).
    #[serde(default)]
    pub tasks: Tasks,
    /// The artifact store: where the files agents hand over are kept (ADR 0032). Absent: no store,
    /// and a file an agent hands over is refused with "no artifact store configured".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub artifacts: Option<Artifacts>,
    /// Where a person's own credentials (the tokens and keys of the MCP servers they add) are
    /// kept, sealed (ADR 0046). Absent: no store, and nothing is kept. Read and checked by every
    /// role, and used when `userToolServers.enabled` is true.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub secrets: Option<UserSecrets>,
    /// People's own MCP servers (ADR 0046): whether they may add them, what the orchestrator may
    /// connect to for them, and the OAuth client it presents. Absent: off, and nothing changes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_tool_servers: Option<UserToolServers>,
    /// The person's own agents on the platform (the `AgentProvisioner`): the Platform API's URL,
    /// which kinds are made, and what the orchestrator presents to it. Absent: off, and nothing
    /// changes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provisioner: Option<Provisioner>,
    /// What the web is told (`GET /api/config`).
    #[serde(default)]
    pub ui: Ui,
    /// The thread tools: the endpoint agents call back, and the key of its tokens.
    #[serde(default)]
    pub thread_tools: ThreadTools,
    /// Sharing a thread by a revocable link (ADR 0040): the cap on what a deployment allows, the
    /// secret the links are made with, what a public reader may see. Absent: nothing can be
    /// shared (`mode: disabled`).
    #[serde(default)]
    pub sharing: Sharing,
    /// Deleting an account (ADR 0098): how long the kept counts stay, the note the dialog shows, and
    /// the variable that holds the pseudonym's key.
    #[serde(default)]
    pub account: Account,
    /// The MCP server surface (ADR 0019).
    #[serde(default)]
    pub mcp: Mcp,
    /// The CI webhook surfaces (ADR 0017).
    #[serde(default)]
    pub webhooks: Webhooks,
    /// Authentication.
    #[serde(default)]
    pub auth: Auth,
    /// The prompt statement the orchestrator signs on the cloud path (ADR 0087, the note of
    /// 2026-11-25): the `aud` it is for and the signer. Absent: signing is off, and **no statement
    /// metadata goes with an agent's messages**, even to an agent whose card lists the
    /// `prompt-statement/v1` extension.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt_statement: Option<PromptStatement>,
    /// The MCP servers a person may attach to a conversation (ADR 0024), in the order the web
    /// lists them. Absent or empty: nothing is attachable. At most 64.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[schemars(length(max = 64))]
    pub tool_servers: Vec<ToolServer>,
}

/// The kinds of agent made for each person. The shared chat agent is never one of them.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "kebab-case")]
pub enum ProvisionedKind {
    /// A coding agent (a task to a pull request).
    Coder,
    /// A workspace agent.
    Workspace,
}

impl ProvisionedKind {
    /// The name used in the file.
    pub const fn as_str(self) -> &'static str {
        match self {
            ProvisionedKind::Coder => "coder",
            ProvisionedKind::Workspace => "workspace",
        }
    }
}

/// What the orchestrator presents to the Platform API: a bearer token from a development issuer, or
/// its workload certificate on the TLS connection.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "kebab-case", deny_unknown_fields)]
pub enum ProvisionerCredentials {
    /// A token from an OIDC issuer by the OAuth `client_credentials` grant, with the extension
    /// parameters of the local stack's `mock-oidc` (`user`, `audience`, `roles`). A development
    /// adapter: use another in a deployment.
    #[serde(rename_all = "camelCase")]
    DevOidc {
        /// The issuer's token endpoint (`http` or `https`, no user name or password).
        token_url: String,
        /// The client id.
        client_id: String,
        /// The client secret.
        client_secret: SecretRef,
        /// The user the token is for (a `mock-oidc` extension), none.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        user: Option<String>,
        /// The audience (a `mock-oidc` extension), none.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        audience: Option<String>,
        /// The roles of the token (a `mock-oidc` extension), none: the user's own. The token
        /// must carry `platform:agents.own`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        roles: Option<Vec<String>>,
    },
    /// The orchestrator's **workload certificate**, presented on the TLS connection to the platform
    /// (ANR-809): a client-authentication certificate signed by an OpenBao PKI role over the pod's
    /// Kubernetes service-account login, its key made in memory and renewed before it expires.
    /// Nothing is sent without it, and no `Authorization` header is. Needs an `https`
    /// `provisioner.url` and no secret: the service-account token is read from its file at each
    /// login.
    #[serde(rename_all = "camelCase")]
    OpenbaoPki {
        /// OpenBao's address: an `https` URL with a host and no user name, password, query or
        /// fragment (the service-account token goes to it).
        #[schemars(length(min = 1, max = 2048))]
        address: String,
        /// A file of PEM certificates OpenBao's certificate is checked against, besides the system's
        /// own roots (a private authority). Absent: the system's roots alone. Relative to the
        /// configuration file's directory, read at startup.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[schemars(length(min = 1, max = 1024))]
        ca_file: Option<String>,
        /// The Kubernetes auth method's mount (default `kubernetes`).
        #[serde(default = "default_pki_kubernetes_mount")]
        #[schemars(length(min = 1, max = 128))]
        kubernetes_mount: String,
        /// The role of that method the pod's service account logs in as.
        #[schemars(length(min = 1, max = 128))]
        auth_role: String,
        /// The file the pod's service-account token is read from, at each login (an absolute path;
        /// default `/var/run/secrets/kubernetes.io/serviceaccount/token`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[schemars(length(min = 1, max = 1024))]
        service_account_token_file: Option<String>,
        /// The PKI secrets engine's mount: parts of `A-Z a-z 0-9 . _ -` joined by `/`.
        #[schemars(length(min = 1, max = 128))]
        pki_mount: String,
        /// The PKI role that signs this certificate: its own, for this one use, with client
        /// authentication only (ADR 0110).
        #[schemars(length(min = 1, max = 128))]
        pki_role: String,
        /// The SPIFFE id the certificate must carry as its one name, `spiffe://<trust domain>/<path>`
        /// in the plain form (lower-case host, no port, query or fragment).
        #[schemars(length(min = 1, max = 2048))]
        spiffe_id: String,
        /// The life asked of each certificate in seconds, 60 to 604800 (default 86400): with no
        /// revocation list, a certificate's life is its revocation window. The role's `max_ttl` may
        /// cut it.
        #[serde(default = "default_pki_ttl_secs")]
        #[schemars(range(min = 60, max = 604_800))]
        ttl_secs: u64,
        /// A certificate is renewed once it has this many seconds left (default 28800); less than
        /// `ttlSecs`.
        #[serde(default = "default_pki_renewal_margin_secs")]
        #[schemars(range(min = 1, max = 604_799))]
        renewal_margin_secs: u64,
        /// A file of PEM certificates the platform's listener is checked against, besides the
        /// system's own roots (a private authority). Absent: the system's roots alone. Relative to
        /// the configuration file's directory, read at startup.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[schemars(length(min = 1, max = 1024))]
        server_ca_file: Option<String>,
    },
}

fn default_pki_kubernetes_mount() -> String {
    "kubernetes".to_owned()
}

const fn default_pki_ttl_secs() -> u64 {
    86_400
}

const fn default_pki_renewal_margin_secs() -> u64 {
    28_800
}

/// The default of `provisioner.requestTimeoutSecs`.
pub const DEFAULT_PROVISIONER_REQUEST_SECS: u64 = 5;
/// The default of `provisioner.readyTimeoutSecs`.
pub const DEFAULT_PROVISIONER_READY_SECS: u64 = 120;

const fn default_provisioner_request_secs() -> u64 {
    DEFAULT_PROVISIONER_REQUEST_SECS
}

const fn default_provisioner_ready_secs() -> u64 {
    DEFAULT_PROVISIONER_READY_SECS
}

/// A person's own agents on the platform. **Off unless the section is present.**
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Provisioner {
    /// The Platform API's base URL, `http` or `https`, with a host and no user name or password.
    pub url: String,
    /// The kinds made for each person (`coder`, `workspace`), at least one, each once. The shared
    /// chat agent is never provisioned.
    #[schemars(length(min = 1, max = 2))]
    pub kinds: Vec<ProvisionedKind>,
    /// The agent form of each kind (the platform's form without `name`, `owner`, `account` and `suspend`),
    /// one for every kind in `kinds`.
    #[serde(default)]
    pub forms: BTreeMap<ProvisionedKind, serde_json::Map<String, serde_json::Value>>,
    /// What the orchestrator presents to the platform.
    pub credentials: ProvisionerCredentials,
    /// Seconds one request to the platform may take, 1 to 60 (default 5).
    #[serde(default = "default_provisioner_request_secs")]
    #[schemars(range(min = 1, max = 60))]
    pub request_timeout_secs: u64,
    /// Seconds to wait for a made or resumed agent to be ready, 1 to 600 (default 120).
    #[serde(default = "default_provisioner_ready_secs")]
    #[schemars(range(min = 1, max = 600))]
    pub ready_timeout_secs: u64,
}

/// What this process runs. A closed enum owned by the host library (`adam-host`); the names are
/// the same for every host. `all`: the control plane and the workers, in one process.
/// `control-plane`: the HTTP server, the resource API and the surfaces, no dispatcher. `worker`:
/// the dispatcher, and a router with only `/healthz` and `/readyz`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum Role {
    /// The control plane and the workers, in one process.
    #[default]
    All,
    /// The HTTP server, the resource API and the surfaces; no dispatcher.
    ControlPlane,
    /// The dispatcher, and a router with only `/healthz` and `/readyz`.
    Worker,
}

impl Role {
    /// The name used in the file.
    pub const fn as_str(self) -> &'static str {
        match self {
            Role::All => "all",
            Role::ControlPlane => "control-plane",
            Role::Worker => "worker",
        }
    }

    /// Whether this process serves the HTTP routes (and so mounts the surfaces).
    pub const fn runs_control_plane(self) -> bool {
        matches!(self, Role::All | Role::ControlPlane)
    }
}

/// An interaction surface: a set of HTTP routes the orchestrator can mount. `agui`: the AG-UI
/// routes the web speaks (ADR 0012). `mcp`: the MCP server at `/mcp` (ADR 0019; needs
/// `mcp.tokensFile` and `mcp.allowedHosts`). `thread-tools`: the per-thread MCP endpoint
/// (`thread-tools/v1`; needs `threadTools.url` and `secret`). `webhook-generic`: `POST
/// /webhooks/ci`, the generic signed CI report (needs `webhooks.generic`). `webhook-github`:
/// `POST /webhooks/github`, GitHub's own deliveries (needs `webhooks.github`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum Surface {
    /// The AG-UI routes the web speaks (ADR 0012).
    Agui,
    /// The MCP server at `/mcp` (ADR 0019). Needs `mcp.tokensFile` and `mcp.allowedHosts`.
    Mcp,
    /// The per-thread MCP endpoint (`thread-tools/v1`). Needs `threadTools.url` and `secret`.
    ThreadTools,
    /// `POST /webhooks/ci`, the generic signed CI report. Needs `webhooks.generic`.
    WebhookGeneric,
    /// `POST /webhooks/github`, GitHub's own deliveries. Needs `webhooks.github`.
    WebhookGithub,
}

impl Surface {
    /// The name used in the file.
    pub const fn as_str(self) -> &'static str {
        match self {
            Surface::Agui => "agui",
            Surface::Mcp => "mcp",
            Surface::ThreadTools => "thread-tools",
            Surface::WebhookGeneric => "webhook-generic",
            Surface::WebhookGithub => "webhook-github",
        }
    }
}

/// The process: where it listens, what it runs, what it mounts.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Server {
    /// The socket address to listen on (default `0.0.0.0:8080`). Replaces `LISTEN_ADDR`.
    #[serde(default = "default_listen")]
    pub listen: String,
    /// What this process runs (default `all`). `ORCH_ROLE` and `--role` stay as a process
    /// override: a control plane and its workers share one file.
    #[serde(default)]
    pub role: Role,
    /// Names this replica in outbox leases (default `$HOSTNAME-<uuid>`). `ORCH_INSTANCE_ID` and
    /// `--instance-id` stay as a process override.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(length(min = 1))]
    pub instance_id: Option<String>,
    /// The surfaces to mount, as far as the build has them (default `[agui]`). Replaces
    /// `ORCH_SURFACES`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(length(min = 1))]
    pub surfaces: Option<Vec<Surface>>,
    /// The deployment's canonical API origin, the `aud` a person's signed prompt is for (ADR 0087,
    /// decision 2). It is taken from here and **never** from a request (`Host` and `X-Forwarded-*`
    /// included); a signing app takes it from its own configuration. Written in its normal form: `http`
    /// or `https`, a lower-case host (an international name as punycode), a port only when it is not the
    /// scheme's default, and nothing after it, not even a slash, for example
    /// `https://chat.example.com`; a `production` process takes `http` only for the loopback.
    /// **Required when `auth.signingClients` lists a client** (absent or empty, the process does not
    /// start); with none listed it may be absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub public_origin: Option<String>,
    /// The public origin of the chat, for example `https://chat.example.com`: the MCP surface
    /// gives `start_job` a `web_url` from it. Replaces `ORCH_PUBLIC_URL`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub public_url: Option<String>,
    /// Seconds a graceful shutdown may take (default 15). Replaces `SHUTDOWN_GRACE_SECS`.
    #[serde(default = "default_shutdown_grace_secs")]
    #[schemars(range(min = 1))]
    pub shutdown_grace_secs: u64,
    /// `development` (default) or `production`. A `production` process refuses
    /// `auth.mode: proxy_header` (and so `auth.devUser`): the identity header is only as good as
    /// the proxy that strips it (ADR 0033).
    #[serde(default)]
    pub environment: Environment,
    /// Calls from a page of another origin (CORS, ADR 0047): the desktop and mobile apps, or a web
    /// served elsewhere. Absent: no CORS header is sent, and a browser refuses every cross-origin
    /// call, which is what the web on the edge's own origin needs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cors: Option<ServerCors>,
    /// The lowest application version this deployment serves: one to four dotted decimal numbers
    /// (`1.4.0`). A client states its version in the request header `X-Client-Version`; a request
    /// of the resource API from a lower version, or from a client that states none or an unreadable
    /// one, is refused with the problem `client_update_required` (status 426), which the
    /// application shows as "update the application" (`docs/api/client-version.md`). Absent: no
    /// client is refused. A hard cutover raises it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_client_version: Option<String>,
    /// What one page of a thread's history may hold (ADR 0059, `docs/api/history.md`).
    #[serde(default)]
    pub history: ServerHistory,
    /// The **internal listener** of the credential broker's run routes (ADR 0084 decision 5): a
    /// second port, never through the edge, that serves `POST /internal/runs`,
    /// `DELETE /internal/runs/{run}` and `GET /internal/runs/{run}/lease` and nothing else. Absent:
    /// no second listener.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub internal: Option<ServerInternal>,
}

/// The internal listener the run routes are served on (ADR 0084 decision 5): its own address, the
/// orchestrator's bearer token (the bind and the unbind), one token per agent (the lease) and, when
/// the deployment runs the operator's meter, the meter's (the account, ADR 0108).
/// Every token is a reference; a value is never in the file. Only a process that serves routes
/// binds it, so a worker that shares the file reads and checks the section and opens nothing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ServerInternal {
    /// The socket address to listen on (default `0.0.0.0:8081`). It must differ from
    /// `server.listen`: one process cannot bind two listeners on one address.
    #[serde(default = "default_internal_listen")]
    pub listen: String,
    /// The orchestrator's own bearer token, the one `POST /internal/runs` and
    /// `DELETE /internal/runs/{run}` present. At least 32 bytes.
    pub token: SecretRef,
    /// The token of each agent, by agent id: the one `GET /internal/runs/{run}/lease` presents, and
    /// it may lease only the runs bound to it. At least 32 bytes each, and no two the same.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub agents: BTreeMap<String, SecretRef>,
    /// The token of the operator's pod-minute meter: the one caller of
    /// `GET /internal/runs/{run}/account`, which answers the person's identity-provider `sub`
    /// (ADR 0108). **Refused unless `auth.jwt.userClaim` is `sub`** (exit 78 naming this key): a
    /// deployment that keys its people by e-mail has no account to give the meter. At least 32
    /// bytes, and not the token of another caller. Absent: nobody may ask.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub meter: Option<SecretRef>,
}

/// The bounds of a page of a thread's history (`server.history`, ADR 0059): the route
/// `GET /agui/threads/{threadId}/history` and its two shared variants. The newest chain of a page is
/// returned whole whatever its size.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ServerHistory {
    /// The most turns a page holds, 1 to 1000 (default 100): the largest `limit` a request may ask
    /// for and the most a `since` read goes back.
    #[serde(default = "default_history_max_turns")]
    #[schemars(range(min = 1, max = 1000))]
    pub max_turns: u32,
    /// The most bytes of frames a page holds, as JSON, 64 KiB to 64 MiB (default 4 MiB): chains
    /// older than the newest that do not fit are left out.
    #[serde(default = "default_history_max_page_bytes")]
    #[schemars(range(min = 65_536, max = 67_108_864))]
    pub max_page_bytes: u64,
}

fn default_history_max_turns() -> u32 {
    100
}

fn default_history_max_page_bytes() -> u64 {
    4 * 1024 * 1024
}

impl Default for ServerHistory {
    fn default() -> Self {
        ServerHistory {
            max_turns: default_history_max_turns(),
            max_page_bytes: default_history_max_page_bytes(),
        }
    }
}

/// The origins that may call this API from a page of their own (`server.cors`, ADR 0047). The answer
/// allows the methods of the API, the request headers `Authorization`, `DPoP`, `Content-Type`,
/// `Accept`, `Last-Event-ID`, `X-Web-Revision` and `X-Client-Version`, exposes `WWW-Authenticate`, `Date` and
/// `Content-Disposition`, and **never credentials**: a cross-origin caller sends a DPoP-bound token,
/// never a cookie.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ServerCors {
    /// Each an origin compared exactly with the request's `Origin`: `scheme://host[:port]`, with no
    /// path, query, fragment, credentials or trailing slash, for example `tauri://localhost` or
    /// `http://tauri.localhost`. Never `*` or `null`. In production `http://` is refused, but for
    /// `localhost`, `127.0.0.1`, `[::1]` and a name under `.localhost` (Tauri's own on Windows and
    /// Android).
    #[schemars(length(min = 1))]
    pub allowed_origins: Vec<String>,
}

/// Where this process runs. `production` makes the configuration refuse what is only for a
/// single user on a local machine.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum Environment {
    /// A local or shared development stack.
    #[default]
    Development,
    /// A deployment that serves real people.
    Production,
}

fn default_listen() -> String {
    DEFAULT_LISTEN.to_owned()
}

fn default_internal_listen() -> String {
    DEFAULT_INTERNAL_LISTEN.to_owned()
}

fn default_shutdown_grace_secs() -> u64 {
    15
}

impl Default for Server {
    fn default() -> Self {
        Server {
            listen: default_listen(),
            role: Role::default(),
            instance_id: None,
            surfaces: None,
            public_origin: None,
            public_url: None,
            shutdown_grace_secs: default_shutdown_grace_secs(),
            environment: Environment::default(),
            cors: None,
            min_client_version: None,
            history: ServerHistory::default(),
            internal: None,
        }
    }
}

/// The format of a log line: `json`, one object per line, what a log collector wants; or `text`,
/// human-readable lines for local development.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum LogFormat {
    /// One JSON object per line: what a log collector wants.
    #[default]
    Json,
    /// Human-readable lines for local development.
    Text,
}

impl LogFormat {
    /// The name used in the file.
    pub const fn as_str(self) -> &'static str {
        match self {
            LogFormat::Json => "json",
            LogFormat::Text => "text",
        }
    }
}

/// Logging. The filter is `log.filter` (default `info,rmcp=off`: `rmcp=off`, the MCP library, is added to a
/// filter that does not name `rmcp`); `RUST_LOG` still wins while it is set, and is deprecated.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Log {
    /// The format of a log line (default `json`). Replaces `LOG_FORMAT`.
    #[serde(default)]
    pub format: LogFormat,
    /// The `tracing` filter of the process (default `info`): what `RUST_LOG` used to say, in the
    /// file. Its grammar is the `tracing_subscriber` one (`info`, `orch_app=debug,warn`), so a
    /// deployment that tuned `RUST_LOG` moves the same text here.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub filter: Option<String>,
}

/// The Postgres database.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Database {
    /// The connection string, a secret. Replaces `DATABASE_URL`.
    pub url: SecretRef,
    /// The connection string of the database itself, a secret, for what cannot go through a
    /// transaction-mode pooler (PgBouncer): the migrations at boot, the `LISTEN` connection of the
    /// wakeup, and the commands that open the database. Optional: without it everything uses `url`,
    /// as before. When it is set, `url` is the pooled endpoint of every other connection. It must not
    /// be the same text as `url`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub direct_url: Option<SecretRef>,
    /// The pool size, at least 2 (default 10): the alias of `pool.maxConnections`, kept so that a
    /// file written before `pool` keeps working; the new name is preferred. Setting both to
    /// different numbers is an error. Replaces `DATABASE_MAX_CONNECTIONS`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 2))]
    pub max_connections: Option<u64>,
    /// The pool on `url`: its size, the connections it keeps, how long a call waits and how long a
    /// connection lives. Every key is optional and the defaults are what the pool always did.
    #[serde(default, skip_serializing_if = "DatabasePool::is_empty")]
    pub pool: DatabasePool,
    /// How long one statement of a request may run, in milliseconds (default 30000; `0` is no
    /// limit). Applied to every transaction as a `SET LOCAL statement_timeout`, so a transaction
    /// that the planner or a lock makes misbehave gives its pooled connection back instead of
    /// holding it (a transaction-mode pooler is unaffected: the setting ends with the
    /// transaction). The `LISTEN` connection and the migrations are exempt. Replaces
    /// `DATABASE_STATEMENT_TIMEOUT_MS`.
    #[serde(default = "default_statement_timeout_ms")]
    pub statement_timeout_ms: u64,
}

/// The pool of `database.url` (ADR 0076, amended 2026-11-28). Deadpool has a size and the three
/// timeouts of a wait, a creation and a recycling; the minimum, the idle timeout and the lifetime
/// are kept by a task of the orchestrator (`orch-pg-connect`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DatabasePool {
    /// The most connections the pool holds, at least 2 (default 10). The same setting as the alias
    /// `database.maxConnections`, whose name is older. Replaces `DATABASE_POOL_MAX_CONNECTIONS`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 2))]
    pub max_connections: Option<u64>,
    /// Connections kept open when idle, from `0` (the default) to `maxConnections`: the pool opens
    /// them in the background and an idle timeout never closes below them. Replaces
    /// `DATABASE_POOL_MIN_CONNECTIONS`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_connections: Option<u64>,
    /// How long a call waits for a connection, for the making of one and for the check of one it
    /// takes back, in milliseconds, at least 1 (default 30000). Replaces
    /// `DATABASE_POOL_ACQUIRE_TIMEOUT_MS`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1))]
    pub acquire_timeout_ms: Option<u64>,
    /// An idle connection above `minConnections` is closed after this many milliseconds; `0` is
    /// never (the default). Replaces `DATABASE_POOL_IDLE_TIMEOUT_MS`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idle_timeout_ms: Option<u64>,
    /// A connection is replaced once it is this many milliseconds old (when it is idle); `0` is
    /// never (the default). Replaces `DATABASE_POOL_MAX_LIFETIME_MS`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_lifetime_ms: Option<u64>,
}

impl DatabasePool {
    /// No key is set.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self == &Self::default()
    }
}

/// The pool's numbers with every default and the alias applied ([`Database::pool_values`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PoolValues {
    /// The most connections.
    pub max_connections: u64,
    /// Connections kept open when idle.
    pub min_connections: u64,
    /// The wait for a connection, in milliseconds.
    pub acquire_timeout_ms: u64,
    /// An idle connection above the minimum is closed after this; `0` is never.
    pub idle_timeout_ms: u64,
    /// A connection is replaced after this; `0` is never.
    pub max_lifetime_ms: u64,
}

impl Database {
    /// The size the file asks for: `pool.maxConnections`, else its alias `maxConnections`.
    #[must_use]
    pub fn effective_max_connections(&self) -> Option<u64> {
        self.pool.max_connections.or(self.max_connections)
    }

    /// The pool's numbers, the defaults applied.
    #[must_use]
    pub fn pool_values(&self) -> PoolValues {
        PoolValues {
            max_connections: self
                .effective_max_connections()
                .unwrap_or(DEFAULT_POOL_MAX_CONNECTIONS),
            min_connections: self.pool.min_connections.unwrap_or(0),
            acquire_timeout_ms: self
                .pool
                .acquire_timeout_ms
                .unwrap_or(DEFAULT_POOL_ACQUIRE_TIMEOUT_MS),
            idle_timeout_ms: self.pool.idle_timeout_ms.unwrap_or(0),
            max_lifetime_ms: self.pool.max_lifetime_ms.unwrap_or(0),
        }
    }
}

/// The default `database.pool.maxConnections`.
pub const DEFAULT_POOL_MAX_CONNECTIONS: u64 = 10;
/// The default `database.pool.acquireTimeoutMs`.
pub const DEFAULT_POOL_ACQUIRE_TIMEOUT_MS: u64 = 30_000;

fn default_statement_timeout_ms() -> u64 {
    30_000
}

/// The dispatcher.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Dispatcher {
    /// Outbox rows processed at once (default 32). Replaces `DISPATCHER_CONCURRENCY`.
    #[serde(default = "default_concurrency")]
    #[schemars(range(min = 1))]
    pub concurrency: u64,
    /// Seconds a crashed replica's claim blocks others, at least 3 (default 30). Also how long a
    /// local agent's run stays leased. Replaces `OUTBOX_LEASE_SECS`.
    #[serde(default = "default_lease_secs")]
    #[schemars(range(min = 3))]
    pub outbox_lease_secs: u64,
    /// Which due rows a claim takes first when more are waiting than there are free slots, `fair`
    /// or `fifo` (default `fair`, ADR 0066).
    /// `fifo` is the oldest-first order the dispatcher had before, kept as a switch to roll back to.
    #[serde(default)]
    pub order: DispatcherOrder,
}

/// The order the dispatcher claims due rows in (ADR 0066).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum DispatcherOrder {
    /// The person with the fewest jobs running gets the next free slot; among equals, the oldest row.
    /// With one person, the same as `fifo`.
    #[default]
    Fair,
    /// The oldest row first, whoever it is for.
    Fifo,
}

impl DispatcherOrder {
    /// The name used in the file.
    pub const fn as_str(self) -> &'static str {
        match self {
            DispatcherOrder::Fair => "fair",
            DispatcherOrder::Fifo => "fifo",
        }
    }
}

fn default_concurrency() -> u64 {
    32
}

fn default_lease_secs() -> u64 {
    30
}

impl Default for Dispatcher {
    fn default() -> Self {
        Dispatcher {
            concurrency: default_concurrency(),
            outbox_lease_secs: default_lease_secs(),
            order: DispatcherOrder::default(),
        }
    }
}

/// The inbox worker.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Inbox {
    /// Seconds a worker's claim on a row lasts, at least 3 (default 30). Replaces
    /// `INBOX_LEASE_SECS`.
    #[serde(default = "default_lease_secs")]
    #[schemars(range(min = 3))]
    pub lease_secs: u64,
    /// Seconds between the worker's polls, at least 1 (default 2). Replaces `INBOX_POLL_SECS`.
    #[serde(default = "default_poll_secs")]
    #[schemars(range(min = 1))]
    pub poll_secs: u64,
    /// Seconds a report that matches no watch waits before it expires, at least 1 (default
    /// 86400). Replaces `INBOX_PARKED_TTL_SECS`.
    #[serde(default = "default_parked_ttl_secs")]
    #[schemars(range(min = 1))]
    pub parked_ttl_secs: u64,
    /// Claims of one row before it is given up on, at least 1 (default 10). Replaces
    /// `INBOX_MAX_ATTEMPTS`.
    #[serde(default = "default_inbox_max_attempts")]
    #[schemars(range(min = 1))]
    pub max_attempts: u64,
}

fn default_poll_secs() -> u64 {
    2
}

fn default_parked_ttl_secs() -> u64 {
    86_400
}

fn default_inbox_max_attempts() -> u64 {
    10
}

impl Default for Inbox {
    fn default() -> Self {
        Inbox {
            lease_secs: default_lease_secs(),
            poll_secs: default_poll_secs(),
            parked_ttl_secs: default_parked_ttl_secs(),
            max_attempts: default_inbox_max_attempts(),
        }
    }
}

/// The agents of this deployment.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Agents {
    /// The agents file: a YAML list of `{id, name, transport?, cardUrl?, tokenEnv?, agent?,
    /// gate?}`, relative to this file's directory. Required unless `registry.url` is set.
    /// Replaces `AGENTS_FILE`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(length(min = 1))]
    pub file: Option<String>,
    /// Runs of local agents stepped at once, at least 1 (default 4). A build without the Cargo
    /// feature `agent-local` refuses the key. Replaces `AGENT_LOCAL_CONCURRENCY`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1))]
    pub local_concurrency: Option<u64>,
    /// The platform's agent registry (`agent-registry/v1`, ADR 0022). A build without the Cargo
    /// feature `registry-platform` refuses it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub registry: Option<Registry>,
}

/// The platform's agent registry, read live beside the agents file.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Registry {
    /// The full URL of the document, `http` or `https`, with a host and no user name or
    /// password. Replaces `AGENT_REGISTRY_URL`.
    pub url: String,
    /// The bearer token sent to the registry, when it wants one. Replaces
    /// `AGENT_REGISTRY_TOKEN`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token: Option<SecretRef>,
    /// The bearer token sent to every agent the registry lists. Replaces
    /// `AGENT_REGISTRY_AGENT_TOKEN`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_token: Option<SecretRef>,
    /// Seconds one read may take, 1 to 60 (default 3). Replaces `AGENT_REGISTRY_TIMEOUT_SECS`.
    #[serde(default = "default_registry_timeout_secs")]
    #[schemars(range(min = 1, max = 60))]
    pub timeout_secs: u64,
    /// The most seconds a copy of the document is kept, 1 to 3600 (default 60). Replaces
    /// `AGENT_REGISTRY_MAX_AGE_SECS`.
    #[serde(default = "default_registry_max_age_secs")]
    #[schemars(range(min = 1, max = 3600))]
    pub max_age_secs: u64,
}

fn default_registry_timeout_secs() -> u64 {
    3
}

fn default_registry_max_age_secs() -> u64 {
    60
}

/// A source a job's work can be required to pass (ADR 0018). `ci`: CI reports the pushed commit
/// green (needs `gate.ci.required` and a CI webhook surface). `agent-checks`: the agent's own
/// `checks` artifact passes. `verifier`: another agent reviews the pushed commit (needs
/// `gate.verifier`).
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "kebab-case")]
pub enum GateSource {
    /// CI reports the pushed commit green. Needs `gate.ci.required` and a CI webhook surface.
    Ci,
    /// The agent's own `checks` artifact passes.
    AgentChecks,
    /// Another agent reviews the pushed commit. Needs `gate.verifier`.
    Verifier,
}

impl GateSource {
    /// The name used in the file.
    pub const fn as_str(self) -> &'static str {
        match self {
            GateSource::Ci => "ci",
            GateSource::AgentChecks => "agent-checks",
            GateSource::Verifier => "verifier",
        }
    }
}

/// The deployment's layer of the verification gate. The members have the names of an agent
/// entry's `gate` in the agents file.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Gate {
    /// The sources every job's work must pass before it is done (default none: an agent that
    /// completes is done). Replaces `ORCH_GATE`.
    #[serde(default)]
    pub require: Vec<GateSource>,
    /// Attempts a job's agent gets under a gate, the first included, at least 1 and at most
    /// `maxAttemptsCap` (default 3, lowered to the cap when the cap is lower). Replaces
    /// `ORCH_MAX_ATTEMPTS`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1))]
    pub max_attempts: Option<u64>,
    /// The most a target or a thread may raise the attempts to, 1 to 100 (default 10). Replaces
    /// `ORCH_MAX_ATTEMPTS_CAP`.
    #[serde(default = "default_max_attempts_cap")]
    #[schemars(range(min = 1, max = 100))]
    pub max_attempts_cap: u64,
    /// The agent that verifies the pushed work: the id of another configured agent. Needed when
    /// the gate requires `verifier`. Replaces `ORCH_VERIFIER`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(length(min = 1))]
    pub verifier: Option<String>,
    /// Seconds the verifier has to answer before the thread waits for the user, at least 1
    /// (default 1800). Replaces `ORCH_VERIFIER_TIMEOUT_SECS`.
    #[serde(default = "default_verifier_timeout_secs")]
    #[schemars(range(min = 1))]
    pub verifier_timeout_secs: u64,
    /// Seconds between a verification's looks at its thread, at least 1 (default 5). Replaces
    /// `ORCH_VERIFIER_WATCH_SECS`.
    #[serde(default = "default_verifier_watch_secs")]
    #[schemars(range(min = 1))]
    pub verifier_watch_secs: u64,
    /// The CI checks of the deployment's gate.
    #[serde(default)]
    pub ci: GateCi,
}

fn default_max_attempts_cap() -> u64 {
    10
}

fn default_verifier_timeout_secs() -> u64 {
    1800
}

fn default_verifier_watch_secs() -> u64 {
    5
}

impl Default for Gate {
    fn default() -> Self {
        Gate {
            require: Vec::new(),
            max_attempts: None,
            max_attempts_cap: default_max_attempts_cap(),
            verifier: None,
            verifier_timeout_secs: default_verifier_timeout_secs(),
            verifier_watch_secs: default_verifier_watch_secs(),
            ci: GateCi::default(),
        }
    }
}

/// The CI settings of the deployment's gate.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct GateCi {
    /// The names of the CI checks that must pass: GitHub's check name or workflow name, or the
    /// `name` of a generic report. A gate that requires `ci` must name at least one, here or in
    /// an agent's `gate.ci.required`. Replaces `ORCH_CI_REQUIRED`.
    #[serde(default)]
    pub required: Vec<String>,
    /// Seconds a job waits for the CI reports its gate needs before it is blocked, at least 1
    /// (default 3600). Replaces `ORCH_CI_TIMEOUT_SECS`.
    #[serde(default = "default_ci_timeout_secs")]
    #[schemars(range(min = 1))]
    pub timeout_secs: u64,
}

fn default_ci_timeout_secs() -> u64 {
    3600
}

impl Default for GateCi {
    fn default() -> Self {
        GateCi {
            required: Vec::new(),
            timeout_secs: default_ci_timeout_secs(),
        }
    }
}

/// What a step records.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Steps {
    /// Whether a step's input and output (what a tool was called with and what it returned) are
    /// recorded in the log, redacted and capped (ADR 0030; default `true`). Replaces
    /// `ORCH_STEPS_RECORD_IO`.
    #[serde(default = "default_true")]
    pub record_tool_io: bool,
}

fn default_true() -> bool {
    true
}

impl Default for Steps {
    fn default() -> Self {
        Steps {
            record_tool_io: true,
        }
    }
}

/// The limits on asked agents (ADR 0026, `docs/api/thread-tools-v1.md` `ask_agent`): the owner's
/// decision 6 of plan 11 is the defaults.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Asks {
    /// How deep a chain of asks may go, 1 to 4 (default 2): the addressed agent asks A (depth 1),
    /// A may ask B (depth 2), and B cannot ask. Replaces
    /// `ORCH_ASK_MAX_DEPTH`.
    #[serde(default = "default_ask_depth")]
    #[schemars(range(min = 1, max = 4))]
    pub max_depth: u64,
    /// How many asks one job may make, those that ended included, 1 to 64 (default 16). Replaces
    /// `ORCH_ASK_MAX_PER_JOB`.
    #[serde(default = "default_ask_per_job")]
    #[schemars(range(min = 1, max = 64))]
    pub max_per_job: u64,
    /// How many asks of a thread may run at once, 1 to 16 (default 4). Replaces
    /// `ORCH_ASK_MAX_RUNNING`.
    #[serde(default = "default_ask_running")]
    #[schemars(range(min = 1, max = 16))]
    pub max_running: u64,
    /// Seconds an ask may run before it ends `timed_out` and the asked agent is told to stop, 10
    /// to 7200 (default 1800). An agent may ask for less in a call, never for more. Replaces
    /// `ORCH_ASK_TIMEOUT_SECS`.
    #[serde(default = "default_ask_timeout_secs")]
    #[schemars(range(min = 10, max = 7200))]
    pub timeout_secs: u64,
}

fn default_ask_depth() -> u64 {
    2
}

fn default_ask_per_job() -> u64 {
    16
}

fn default_ask_running() -> u64 {
    4
}

fn default_ask_timeout_secs() -> u64 {
    1800
}

impl Default for Asks {
    fn default() -> Self {
        Asks {
            max_depth: default_ask_depth(),
            max_per_job: default_ask_per_job(),
            max_running: default_ask_running(),
            timeout_secs: default_ask_timeout_secs(),
        }
    }
}

/// The default of `retention.threads.days`: ninety days.
pub const DEFAULT_THREAD_RETENTION_DAYS: u64 = 90;
/// The most `retention.threads.days` may be: a hundred years.
pub const MAX_THREAD_RETENTION_DAYS: u64 = 36_500;

/// What the orchestrator keeps and for how long.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Retention {
    /// The threads of the people.
    #[serde(default)]
    pub threads: ThreadRetention,
}

/// The retention of threads: a thread with no active job whose last event is older than `days` is
/// erased by the sweep, through the same path as the person's own delete.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ThreadRetention {
    /// How many days a thread is kept after its last event, 1 to 36500 (default 90).
    #[serde(default = "default_thread_retention_days")]
    #[schemars(range(min = 1, max = 36500))]
    pub days: u64,
}

fn default_thread_retention_days() -> u64 {
    DEFAULT_THREAD_RETENTION_DAYS
}

impl Default for ThreadRetention {
    fn default() -> Self {
        ThreadRetention {
            days: DEFAULT_THREAD_RETENTION_DAYS,
        }
    }
}

/// The default of `usage.retentionMonths`.
pub const DEFAULT_USAGE_RETENTION_MONTHS: u64 = 24;
/// The most `usage.retentionMonths` may be: a hundred years.
pub const MAX_USAGE_RETENTION_MONTHS: u64 = 1200;
/// The most entries `usage.prices.models` may have.
pub const MAX_USAGE_PRICED_MODELS: usize = 256;

/// The usage ledger of the people (ADR 0065): a record, per person and UTC month, of the tokens
/// their threads used and the time their commands used in a sandbox, kept in counts. The prices
/// are applied when the month is read, so changing them re-prices every month.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Usage {
    /// How many UTC calendar months of the ledger are kept, 1 to 1200 (default 24). The current
    /// month is one of them: 24 keeps this month and the 23 before it. A sweep removes the older
    /// months, 1000 tasks at a time, every hour, in every process that runs workers.
    #[serde(default = "default_usage_retention_months")]
    #[schemars(range(min = 1, max = 1200))]
    pub retention_months: u64,
    /// The prices `GET /api/me/usage` puts on a month. Absent: nothing is priced, every line of
    /// the answer says so, and its total is incomplete.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prices: Option<UsagePrices>,
}

fn default_usage_retention_months() -> u64 {
    DEFAULT_USAGE_RETENTION_MONTHS
}

impl Default for Usage {
    fn default() -> Self {
        Usage {
            retention_months: DEFAULT_USAGE_RETENTION_MONTHS,
            prices: None,
        }
    }
}

/// The prices of a deployment: one currency, a price per million tokens for each model, and
/// optionally a price for the sandbox. **Every price is a decimal string**, never a YAML number
/// (a float cannot hold `0.1`): digits, then optionally a point and one to six more digits, at
/// most `1000000`, such as `"0.40"`. It is read exactly, into millionths of the currency unit.
/// A model or a sandbox with no price is said so in the answer and is never counted as free.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct UsagePrices {
    /// The currency of every price and of the totals: exactly three upper-case ASCII letters, such
    /// as `EUR` (the shape of an ISO 4217 code; whether it names a currency is not checked).
    pub currency: String,
    /// The models that have a price, at most 256. A usage line matches the entry with the same
    /// `provider` (an absent provider matches a line that reports none) and the same `model`,
    /// exactly (no case folding, no prefix). Two entries for one provider and model are refused.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[schemars(length(max = 256))]
    pub models: Vec<UsageModelPrice>,
    /// The price of the time commands used in a sandbox. Absent: sandbox lines are unpriced.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sandbox: Option<UsageSandboxPrice>,
}

/// The price of one model, per million tokens.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct UsageModelPrice {
    /// The provider as the agent reports it (such as `openai`). Absent: the entry matches the
    /// lines that report no provider, and only those. At most 128 bytes, no control character.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    /// The model as the agent reports it. At most 128 bytes, no control character.
    pub model: String,
    /// The price of a million input tokens that were not read from a cache. Tokens written to a
    /// cache are input tokens and are priced here. A decimal string such as `"0.40"`.
    pub input: String,
    /// The price of a million input tokens read from a provider's cache. A model with no
    /// discount says its `input` again. A decimal string such as `"0.10"`.
    pub cached_input: String,
    /// The price of a million output tokens. Reasoning tokens are output tokens and are priced
    /// here. A decimal string such as `"1.60"`.
    pub output: String,
}

/// The price of the time commands used in a sandbox, from the CPU and the memory its pods asked
/// for (the requests, not what was used). A sandbox whose pod asked for neither is unpriced.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct UsageSandboxPrice {
    /// The price of one CPU core for one hour. A decimal string such as `"0.04"`.
    pub cpu_core_hour: String,
    /// The price of one GiB of memory for one hour. A decimal string such as `"0.005"`.
    pub gib_hour: String,
}

/// The model endpoints.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Models {
    /// Endpoints by name (a slug: `a-z`, `0-9` and `-`, up to 32 characters). The legacy
    /// `ORCH_MODEL_*` variables are the endpoint named `default`.
    #[serde(default)]
    pub endpoints: BTreeMap<String, Endpoint>,
}

/// An OpenAI-compatible endpoint (ADR 0005).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Endpoint {
    /// The base URL, up to and not including `/chat/completions`, `http` or `https`: written
    /// here, or read from `{ env: NAME }` or `{ file: PATH }` when it is kept in a secret store.
    /// Replaces `ORCH_MODEL_BASE_URL`.
    pub base_url: UrlRef,
    /// The bearer token the endpoint wants, when it wants one. Replaces `ORCH_MODEL_API_KEY`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_key: Option<SecretRef>,
    /// Seconds one question may take, at least 1 (default 20). Replaces
    /// `ORCH_MODEL_TIMEOUT_SECS`.
    #[serde(default = "default_model_timeout_secs")]
    #[schemars(range(min = 1))]
    pub timeout_secs: u64,
}

fn default_model_timeout_secs() -> u64 {
    20
}

/// The utility tasks: what the orchestrator asks a model for on its own account, each with the
/// endpoint, model, prompt and language rule it runs with (ADR 0035). A task that is absent is
/// off.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Tasks {
    /// The thread title. Absent: titles are off.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<TitleTask>,
    /// The thread description. Absent: threads have none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<DescriptionTask>,
    /// The suggestions offered under a job's finished answer. Absent: none are offered.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub suggestions: Option<SuggestionsTask>,
}

/// The title task: after the agent's first reply, the model is asked for a 3 to 6 word title.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TitleTask {
    /// The name of an endpoint in `models.endpoints`.
    #[schemars(length(min = 1))]
    pub endpoint: String,
    /// The model's name at the endpoint. Replaces `ORCH_TITLE_MODEL`.
    #[schemars(length(min = 1))]
    pub model: String,
    /// The guidance that says what to write and in what style, in place of the core's own; read
    /// once at startup. The core always adds the form of the answer, the data clause, the fence
    /// around the conversation and the language line, last, whatever this says.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub system: Option<Prompt>,
    /// Most tokens of answer, 1 to 256 (default 32).
    #[serde(default = "default_title_max_tokens")]
    #[schemars(range(min = 1, max = 256))]
    pub max_tokens: u32,
    /// The language of the title: the person's (`conversation`, the default) or a fixed one.
    #[serde(default)]
    pub language: Language,
}

fn default_title_max_tokens() -> u32 {
    32
}

/// The description task: when a job ends or pauses for the person, the model is asked for a
/// sentence or two on what the thread is about now.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DescriptionTask {
    /// The name of an endpoint in `models.endpoints`.
    #[schemars(length(min = 1))]
    pub endpoint: String,
    /// The model's name at the endpoint.
    #[schemars(length(min = 1))]
    pub model: String,
    /// The guidance that says what to write and in what style, in place of the core's own; read
    /// once at startup. The core always adds the form of the answer, the data clause, the fence
    /// around the conversation and the language line, last, whatever this says.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub system: Option<Prompt>,
    /// Most tokens of answer, 1 to 1024 (default 160).
    #[serde(default = "default_description_max_tokens")]
    #[schemars(range(min = 1, max = 1024))]
    pub max_tokens: u32,
    /// The language of the description: the person's (`conversation`, the default) or a fixed one.
    #[serde(default)]
    pub language: Language,
    /// Where a description is cut, at a word: 40 to 500 characters (default 300).
    #[serde(default = "default_description_max_chars")]
    #[schemars(range(min = 40, max = 500))]
    pub max_chars: u32,
    /// When a new description is asked for.
    #[serde(default)]
    pub recompute: Recompute,
}

fn default_description_max_tokens() -> u32 {
    160
}

fn default_description_max_chars() -> u32 {
    300
}

/// When a new description is asked for.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Recompute {
    /// How many messages (of the person, and the agent's final words) the conversation has to have
    /// grown by since the last description before a new one is asked for, at least 1 (default 4).
    /// Fewer is no model call.
    #[serde(default = "default_min_new_messages")]
    #[schemars(range(min = 1))]
    pub min_new_messages: u32,
}

fn default_min_new_messages() -> u32 {
    4
}

/// The suggestions task: after a job's final answer, the model is asked for at most three short
/// next things the person could say (ADR 0035, amended 2026-11-28).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SuggestionsTask {
    /// The name of an endpoint in `models.endpoints`.
    #[schemars(length(min = 1))]
    pub endpoint: String,
    /// The model's name at the endpoint.
    #[schemars(length(min = 1))]
    pub model: String,
    /// The guidance that says what to write and in what style, in place of the core's own; read
    /// once at startup. The core always adds the form of the answer (at most three suggestions,
    /// one per line, at most 80 characters each), the data clause, the fence around the
    /// conversation and the language line, last, whatever this says.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub system: Option<Prompt>,
    /// Most tokens of answer, 1 to 512 (default 200).
    #[serde(default = "default_suggestions_max_tokens")]
    #[schemars(range(min = 1, max = 512))]
    pub max_tokens: u32,
    /// The language of the suggestions: the person's (`conversation`, the default) or a fixed one.
    #[serde(default)]
    pub language: Language,
}

fn default_suggestions_max_tokens() -> u32 {
    200
}

impl Default for Recompute {
    fn default() -> Self {
        Recompute {
            min_new_messages: default_min_new_messages(),
        }
    }
}

/// A prompt, given inline or by file: `{ inline: TEXT }` or `{ file: PATH }` (a relative path is
/// relative to the directory of the configuration file). UTF-8, 1 to 4096 bytes once the space
/// around it is cut. A file is read once, at startup.
#[derive(Clone, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum Prompt {
    /// The text itself.
    Inline(String),
    /// The path of a file that holds the text.
    File(String),
}

impl Serialize for Prompt {
    /// As the one-entry mapping it is written as in the file, `{ inline: TEXT }` or
    /// `{ file: PATH }`, in JSON and in YAML alike (the derived form would be a YAML tag, which the
    /// loader refuses).
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeMap as _;
        let mut map = serializer.serialize_map(Some(1))?;
        match self {
            Prompt::Inline(text) => map.serialize_entry("inline", text)?,
            Prompt::File(path) => map.serialize_entry("file", path)?,
        }
        map.end()
    }
}

impl std::fmt::Debug for Prompt {
    /// The reference is printed as written in the file; the text of an inline prompt is not a
    /// secret, but it is long, so it is cut.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Prompt::Inline(text) => write!(f, "{{ inline: {} bytes }}", text.len()),
            Prompt::File(path) => write!(f, "{{ file: {path} }}"),
        }
    }
}

/// The language a task writes in: `conversation` is the language the person writes in, found in
/// their messages and checked on the answer; any other is fixed, named in the request and checked
/// against its own script. The set is the core's, closed.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum Language {
    /// The language of the person's messages.
    #[default]
    Conversation,
    /// English.
    English,
    /// French.
    French,
    /// German.
    German,
    /// Spanish.
    Spanish,
    /// Portuguese.
    Portuguese,
    /// Italian.
    Italian,
    /// Chinese.
    Chinese,
    /// Japanese.
    Japanese,
    /// Korean.
    Korean,
    /// A language written in Cyrillic.
    Cyrillic,
    /// A language written in Arabic script.
    Arabic,
    /// Hebrew.
    Hebrew,
    /// Greek.
    Greek,
    /// A language written in Devanagari.
    Devanagari,
    /// Thai.
    Thai,
}

impl Language {
    /// The name used in the file, which is the name `orch_core` reads
    /// (`LanguageRule::from_config_name`).
    pub const fn as_str(self) -> &'static str {
        match self {
            Language::Conversation => "conversation",
            Language::English => "english",
            Language::French => "french",
            Language::German => "german",
            Language::Spanish => "spanish",
            Language::Portuguese => "portuguese",
            Language::Italian => "italian",
            Language::Chinese => "chinese",
            Language::Japanese => "japanese",
            Language::Korean => "korean",
            Language::Cyrillic => "cyrillic",
            Language::Arabic => "arabic",
            Language::Hebrew => "hebrew",
            Language::Greek => "greek",
            Language::Devanagari => "devanagari",
            Language::Thai => "thai",
        }
    }
}

/// What the web is told about how to show things: the one part of the file it can read, served as
/// `GET /api/config` (ADR 0034). **It has no secret and never will**: a test asserts that its
/// schema holds no secret reference.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Ui {
    /// Whether the web shows a thread's description (default true). The API returns it either
    /// way.
    #[serde(default = "default_true")]
    pub show_descriptions: bool,
    /// How the web opens a long thread (ADR 0059). `GET /api/config` serves it only when the
    /// process mounts the AG-UI surface, which is where the history route is, so its presence is
    /// the capability.
    #[serde(default)]
    pub history: UiHistory,
    /// The interface languages this deployment offers (ADR 0085): the web draws a picker from them
    /// and sends the person's choice with each message. Each is a language tag an interface offers —
    /// a language, an optional script of four letters and an optional region of two letters or three
    /// digits — and the list is the four of the design when the file names none. The schema refuses
    /// an empty list and more than 32 entries; the rules pass refuses an entry that is not such a tag
    /// and two entries that are the same tag case-insensitively.
    #[serde(default = "default_languages")]
    #[schemars(length(min = 1, max = 32), default = "default_languages")]
    pub languages: Vec<String>,
}

/// The languages an interface offers from day 0 (ADR 0085): British English, French, Swiss
/// German and Friulian.
pub const DEFAULT_LANGUAGES: [&str; 4] = ["en-GB", "fr-FR", "gsw-CH", "fur-IT"];

/// The most `ui.languages` may list, 32: a picker, not a directory. The schema attribute on
/// [`Ui::languages`] carries the same number as a literal.
pub const MAX_UI_LANGUAGES: usize = 32;

fn default_languages() -> Vec<String> {
    DEFAULT_LANGUAGES
        .iter()
        .map(|tag| (*tag).to_owned())
        .collect()
}

impl Default for Ui {
    fn default() -> Self {
        Ui {
            show_descriptions: true,
            history: UiHistory::default(),
            languages: default_languages(),
        }
    }
}

/// `ui.history`: what the web asks for when it opens a thread at its end (ADR 0059). Both counts
/// are at most `server.history.maxTurns`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct UiHistory {
    /// The turns the web asks for when it opens a thread, 1 to 100 (default 12).
    #[serde(default = "default_initial_turns")]
    #[schemars(range(min = 1, max = 100))]
    pub initial_turns: u32,
    /// The turns of the first older page the web asks for on scrolling up, 1 to 100 (default 20);
    /// each later page asks for more, up to `server.history.maxTurns`.
    #[serde(default = "default_page_turns")]
    #[schemars(range(min = 1, max = 100))]
    pub page_turns: u32,
    /// Whether the web opens a thread from its history (default true): the newest turns first, the
    /// older ones as the person scrolls up. `false` opens it as it always did, by replaying the
    /// whole log.
    #[serde(default = "default_windowed")]
    pub windowed: bool,
}

fn default_windowed() -> bool {
    true
}

fn default_initial_turns() -> u32 {
    12
}

fn default_page_turns() -> u32 {
    20
}

impl Default for UiHistory {
    fn default() -> Self {
        UiHistory {
            initial_turns: default_initial_turns(),
            page_turns: default_page_turns(),
            windowed: default_windowed(),
        }
    }
}

/// The most `artifacts.maxFileBytes` may be, 256 MiB: a file is written whole (it is held in memory
/// once), so the cap is a memory bound as much as a policy.
pub const MAX_FILE_BYTES_LIMIT: u64 = 256 * 1024 * 1024;

/// The default of `artifacts.maxFileBytes`, 10 MiB.
pub const DEFAULT_MAX_FILE_BYTES: u64 = 10 * 1024 * 1024;

/// The most `artifacts.maxPerJobBytes` may be, 4 GiB.
pub const MAX_PER_JOB_BYTES_LIMIT: u64 = 4 * 1024 * 1024 * 1024;

/// The default of `artifacts.maxPerJobBytes`, 100 MiB.
pub const DEFAULT_MAX_PER_JOB_BYTES: u64 = 100 * 1024 * 1024;

/// The default of `artifacts.s3.region`.
pub const DEFAULT_S3_REGION: &str = "us-east-1";

/// The most `artifacts.upload.maxBytes` may be, 5 GiB: what one S3 `PUT` takes. A multipart upload
/// is not built (ADR 0058).
pub const MAX_UPLOAD_BYTES_LIMIT: u64 = 5 * 1024 * 1024 * 1024;

/// The default of `artifacts.upload.ttlSecs`, five minutes: how long a presigned URL lives.
pub const DEFAULT_UPLOAD_TTL_SECS: u64 = 300;

/// The shortest `artifacts.upload.ttlSecs`.
pub const MIN_UPLOAD_TTL_SECS: u64 = 30;

/// The longest `artifacts.upload.ttlSecs`, an hour.
pub const MAX_UPLOAD_TTL_SECS: u64 = 3600;

/// The default of `artifacts.s3.presignTtlSecs`, five minutes: how long the URL a download is
/// redirected to works (the two shared routes use at most a minute of it).
pub const DEFAULT_PRESIGN_TTL_SECS: u64 = 300;

/// The shortest `artifacts.s3.presignTtlSecs`.
pub const MIN_PRESIGN_TTL_SECS: u64 = 30;

/// The longest `artifacts.s3.presignTtlSecs`, an hour.
pub const MAX_PRESIGN_TTL_SECS: u64 = 3600;

/// Which store keeps the files, one of the implementations of the `ArtifactStore` port. A build
/// that does not have the Cargo feature of the one named refuses it (exit 78), never ignores it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum ArtifactStoreKind {
    /// A directory (`artifacts.fs.root`), for development and a single node. Needs the Cargo
    /// feature `artifacts-fs`. Every role of the deployment must see the same directory.
    Fs,
    /// An S3 bucket (`artifacts.s3`), AWS or any S3-compatible server. Needs the Cargo feature
    /// `artifacts-s3`.
    S3,
}

impl ArtifactStoreKind {
    /// The name used in the file.
    pub const fn as_str(self) -> &'static str {
        match self {
            ArtifactStoreKind::Fs => "fs",
            ArtifactStoreKind::S3 => "s3",
        }
    }

    /// The Cargo feature of the `orchestrator` package that compiles the store in.
    pub const fn feature(self) -> &'static str {
        match self {
            ArtifactStoreKind::Fs => "artifacts-fs",
            ArtifactStoreKind::S3 => "artifacts-s3",
        }
    }
}

/// The artifact store (ADR 0032): the files an agent hands over, kept by the hash of their
/// content. The event log keeps only the reference.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Artifacts {
    /// Which store: `fs` (a directory, for development and one node) or `s3` (a bucket). The
    /// section of the store chosen is required, and the other one is an error.
    pub store: ArtifactStoreKind,
    /// The directory store. Required with `store: fs`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fs: Option<ArtifactsFs>,
    /// The S3 store. Required with `store: s3`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub s3: Option<ArtifactsS3>,
    /// The largest file kept, in bytes: 1 to 268435456 (256 MiB), default 10485760 (10 MiB). A
    /// larger file is not kept: the agent's artifact is shown without it, with an error.
    #[serde(default = "default_max_file_bytes")]
    #[schemars(range(min = 1, max = 268_435_456))]
    pub max_file_bytes: u64,
    /// The most bytes of files one job keeps (a job is one run of an agent): 1 to 4294967296
    /// (4 GiB), default 104857600 (100 MiB). A job also keeps at most 50 files. A file that would go
    /// over either is not kept, like one over `maxFileBytes`.
    #[serde(default = "default_max_per_job_bytes")]
    #[schemars(range(min = 1, max = 4_294_967_296u64))]
    pub max_per_job_bytes: u64,
    /// The hosts a `url` part of an agent's artifact may be fetched from (`files.example.com`,
    /// `10.0.0.5:8080`: a host name or address, with or without a port, no scheme, path, wildcard
    /// or credentials). Default none: a `url` part stays a link. A host here is **trusted**: the
    /// orchestrator reads a file from it on an agent's say-so, over `http` or `https`, with no
    /// redirect followed, no credential sent, within `maxFileBytes`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fetch_hosts: Vec<String>,
    /// Large files by a presigned upload (`uploads/v1`, ADR 0058). Absent: the extension is off
    /// and `raw` is the only way a file reaches a thread. Present: needs `store: s3` with
    /// `s3.publicEndpoint`, `threadTools` and the `thread-tools` surface.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upload: Option<ArtifactsUpload>,
}

/// Large files by a presigned upload (`uploads/v1`, ADR 0058): an agent whose card lists the
/// extension asks the thread tools for a slot, sends the bytes straight to the bucket, and names
/// the upload in its artifact. The limits of the files a job keeps (`artifacts.maxPerJobBytes` and
/// 50 files) count uploaded files too.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ArtifactsUpload {
    /// The most bytes one uploaded file may be: 1 to 5368709120 (5 GiB, what one S3 `PUT` takes),
    /// and not more than `artifacts.maxPerJobBytes` (a larger file could never be kept), so the
    /// most in practice is 4 GiB, the ceiling of `maxPerJobBytes` itself. Told to the agent in the
    /// message, and checked again when it asks for a slot and when it names the upload.
    #[schemars(range(min = 1, max = 5_368_709_120u64))]
    pub max_bytes: u64,
    /// Seconds a slot's URL works: 30 to 3600 (default 300). Told to the agent in the message.
    #[serde(default = "default_upload_ttl_secs")]
    #[schemars(range(min = 30, max = 3600))]
    pub ttl_secs: u64,
}

fn default_upload_ttl_secs() -> u64 {
    DEFAULT_UPLOAD_TTL_SECS
}

fn default_max_file_bytes() -> u64 {
    DEFAULT_MAX_FILE_BYTES
}

fn default_max_per_job_bytes() -> u64 {
    DEFAULT_MAX_PER_JOB_BYTES
}

/// The directory store.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ArtifactsFs {
    /// The directory the files are kept in; relative to this file's directory. It is made (mode
    /// 0700) when it is not there. The worker that keeps a file and the control plane that serves
    /// it must see the same directory: one machine, or a shared volume.
    #[schemars(length(min = 1))]
    pub root: String,
}

/// The S3 store. The bucket is addressed in the path of the endpoint when there is one, and as a
/// host name of AWS otherwise. The credentials are static: this build does not read `AWS_*`
/// variables or an instance profile.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ArtifactsS3 {
    /// The bucket, which must exist: 3 to 63 characters, lower case letters, digits, `-` and `.`,
    /// starting and ending with a letter or a digit.
    pub bucket: String,
    /// The region (default `us-east-1`, which S3-compatible servers that have none expect).
    #[serde(default = "default_s3_region")]
    #[schemars(length(min = 1, max = 32))]
    pub region: String,
    /// The server's URL, `http` or `https`, for a server other than AWS (`https://minio.example.com`).
    /// Absent: AWS S3 in `region`. An `http` endpoint sends the files in the clear.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoint: Option<String>,
    /// The URL agents reach the bucket at, when it is not `endpoint` (ADR 0058, A2): `https://`, with a
    /// host and no credentials, query or fragment (`http://` only outside `server.environment:
    /// production`). **The host of every presigned URL**: SigV4 signs the `Host`, so a URL for the
    /// Service the orchestrator reaches the bucket at does not work at the public name. The store
    /// signs for it and never calls it. Absent: nothing is presigned, and `artifacts.upload` is an
    /// error. The bucket is addressed in the path, as for `endpoint`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub public_endpoint: Option<String>,
    /// How a file is sent to the person who reads it (ADR 0058, A1): `stream` (the default) sends
    /// the bytes through the orchestrator, as for the directory store; `redirect` answers the
    /// download routes with a `302` to a presigned `GET` on `publicEndpoint`, so a large file does
    /// not cross the orchestrator. **Opt-in, and the browser must be allowed to follow it**: the
    /// web fetches a file with `fetch` and its `connect-src` does not list the files host, so
    /// `redirect` turned on for the stock web breaks every file in it. Needs `publicEndpoint`.
    #[serde(default)]
    pub downloads: ArtifactDownloads,
    /// Seconds the URL of a redirected download works: 30 to 3600 (default 300). The two shared
    /// routes (`/api/shared`, `/api/public/shared`) use at most 60 of them, so a revoked link
    /// stops serving within a minute. Used by `downloads: redirect`, and checked whatever
    /// `downloads` is: a value out of range is refused even when files are streamed.
    #[serde(default = "default_presign_ttl_secs")]
    #[schemars(range(min = 30, max = 3600))]
    pub presign_ttl_secs: u64,
    /// A prefix every key is put under (`orchestrator/prod`: `a-z`, `A-Z`, `0-9`, `.`, `_`, `-`
    /// and `/`, no `..`, at most 128 characters), so one bucket serves several deployments.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(length(min = 1, max = 128))]
    pub prefix: Option<String>,
    /// The access key id, a secret.
    pub access_key_id: SecretRef,
    /// The secret access key, a secret.
    pub secret_access_key: SecretRef,
    /// Seconds one request may take, 1 to 3600 (default 60).
    #[serde(default = "default_s3_timeout_secs")]
    #[schemars(range(min = 1, max = 3600))]
    pub timeout_secs: u64,
}

/// How the download routes send a file of an S3 store (`artifacts.s3.downloads`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum ArtifactDownloads {
    /// The bytes go through the orchestrator, streamed from the store.
    #[default]
    Stream,
    /// A `302` to a presigned `GET` on `artifacts.s3.publicEndpoint`.
    Redirect,
}

/// The most keys `secrets.pg.keys` may list: two during a rotation, a few left over from earlier ones.
pub const MAX_USER_SECRET_KEYS: usize = 16;

/// Which store keeps a person's secrets, one of the implementations of the `SecretStore` port. A
/// build that does not have the Cargo feature of the one named refuses it (exit 78), never ignores
/// it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum SecretStoreKind {
    /// A table of the orchestrator's own Postgres (`secrets.pg`), each secret sealed with
    /// AES-256-GCM under a key of this file. Needs the Cargo feature `secrets-pg`.
    Pg,
    /// A KV v2 mount of a self-hosted OpenBao or Vault (`secrets.openbao`), which seals what it
    /// keeps. Needs the Cargo feature `secrets-openbao`.
    Openbao,
}

impl SecretStoreKind {
    /// The name used in the file.
    pub const fn as_str(self) -> &'static str {
        match self {
            SecretStoreKind::Pg => "pg",
            SecretStoreKind::Openbao => "openbao",
        }
    }

    /// The Cargo feature of the `orchestrator` package that compiles the store in.
    pub const fn feature(self) -> &'static str {
        match self {
            SecretStoreKind::Pg => "secrets-pg",
            SecretStoreKind::Openbao => "secrets-openbao",
        }
    }
}

/// The store of a person's own credentials (ADR 0046): the tokens, keys and client secrets of the
/// MCP servers people add, kept by `(person, server)`, sealed at rest.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct UserSecrets {
    /// Which store: `pg` (a sealed table in the orchestrator's own database) or `openbao` (a KV v2
    /// mount of a self-hosted OpenBao). The section of the store chosen is required.
    pub store: SecretStoreKind,
    /// The sealed Postgres store. Required with `store: pg`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pg: Option<UserSecretsPg>,
    /// The OpenBao store. Required with `store: openbao`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub openbao: Option<UserSecretsOpenbao>,
}

/// The OpenBao (or Vault) KV v2 store: where it is, which mount, and the token it is let in with.
/// OpenBao seals what it keeps, so there is no key here. The token is a reference, never a value.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct UserSecretsOpenbao {
    /// The server's address: an `https` URL with a host and no credential, query or fragment
    /// (`https://bao.internal:8200`). A token never travels in the clear.
    #[schemars(length(min = 1, max = 2048))]
    pub address: String,
    /// The KV v2 mount (`secret` by default): 1 to 128 characters of `A-Z a-z 0-9 . _ -` and `/`,
    /// not starting or ending with `/`.
    #[serde(default = "default_openbao_mount")]
    #[schemars(length(min = 1, max = 128))]
    pub mount: String,
    /// The token the orchestrator reads and writes with, a secret.
    pub token: SecretRef,
    /// A file of PEM certificates the server's certificate is checked against, besides the system's
    /// own roots (a private authority). Absent: the system's roots alone. Relative to the
    /// configuration file's directory, read at startup.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(length(min = 1, max = 1024))]
    pub ca_file: Option<String>,
}

fn default_openbao_mount() -> String {
    "secret".to_owned()
}

/// The sealed Postgres store: the keys that seal, and the one that does now.
///
/// To rotate a key: add it to `keys`, make it `current`, restart, run `orchestrator secrets
/// rewrap`, and when it reports every secret under the new key, remove the old key from `keys`. A
/// secret sealed under a key that is not listed cannot be read (that server is unavailable until
/// the key is back).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct UserSecretsPg {
    /// The keys, 1 to 16. Any of them opens what it sealed.
    #[schemars(length(min = 1, max = 16))]
    pub keys: Vec<UserSecretKey>,
    /// The id of the key that seals every new secret and every secret that is re-sealed. It names
    /// one of `keys`.
    pub current: String,
}

/// One key of the sealed store.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct UserSecretKey {
    /// The key's name, written beside every secret it seals: 1 to 64 characters of `A-Z`, `a-z`,
    /// `0-9`, `.`, `_` and `-`, not used twice in `keys` (`k1`, `2026-10`).
    pub id: String,
    /// The key, a secret: 64 hexadecimal characters, 32 random bytes, as `openssl rand -hex 32`
    /// writes them (white space around them is cut).
    pub key: SecretRef,
}

/// People's own MCP servers (ADR 0046): a person adds a server of their own (a URL and how to
/// authenticate to it), and the orchestrator calls it for them with a credential it keeps for them.
/// **Off unless `enabled` is `true`**: with it off nothing is built, nothing is read from `secrets`
/// and nothing about the deployment's own `toolServers` changes. Adding a server also needs the
/// permission `tools.user.add`, which no role holds by default.
///
/// With `enabled` and no `secrets` section only servers that want no authentication (`none`) can be
/// added: a credential has nowhere to be kept, and the orchestrator refuses to keep one.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct UserToolServers {
    /// Whether people may add MCP servers of their own (default `false`). When `true`, an id in
    /// `toolServers` may not start with `u-`: the ids of a person's servers do.
    #[serde(default)]
    pub enabled: bool,
    /// What the orchestrator may connect to for a person's server.
    #[serde(default)]
    pub egress: UserToolServersEgress,
    /// The OAuth client the orchestrator presents to the authorization servers of those servers.
    #[serde(default)]
    pub oauth: UserToolServersOauth,
}

/// The most entries of `userToolServers.egress.allow` or `deny`.
pub const MAX_EGRESS_PATTERNS: usize = 256;

/// The deployment's lists for the URL a person types (ADR 0046, decision 5). **Without them every
/// public host is allowed over `https`, and every private, loopback, link-local (the cloud's
/// metadata address among them) and reserved address is refused**, judged on the address a
/// connection is made to and not on the name. An entry is a host name (`mcp.example.com`), an
/// address (`203.0.113.7`, `[2001:db8::7]`) or `*.` and a domain (`*.example.com`: any subdomain,
/// not the domain itself).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct UserToolServersEgress {
    /// Hosts a person's server may be at, none (default: every public host). When it has entries,
    /// every host it does not name is refused. A host named exactly (or an address) may also
    /// resolve to a private address: that is an operator's choice. A `*.` entry never lifts the
    /// ban on private addresses, and nothing here lifts the ban on link-local, multicast and the
    /// other special ranges. At most 256 entries.
    #[serde(default)]
    #[schemars(length(max = 256))]
    pub allow: Vec<String>,
    /// Hosts that are refused whatever else is said, none. Same entries as `allow`; always wins.
    /// At most 256 entries.
    #[serde(default)]
    #[schemars(length(max = 256))]
    pub deny: Vec<String>,
    /// Also take `http` URLs (default `false`): for a development stack, where a server runs on a
    /// local port. **Refused when `server.environment` is `production`**: a credential would travel
    /// in the clear.
    #[serde(default)]
    pub allow_http: bool,
}

/// The default of `userToolServers.oauth.clientName`.
pub const DEFAULT_OAUTH_CLIENT_NAME: &str = "another-agentic-system";

fn default_oauth_client_name() -> String {
    DEFAULT_OAUTH_CLIENT_NAME.to_owned()
}

/// The OAuth client the orchestrator is to the authorization servers of a person's MCP servers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct UserToolServersOauth {
    /// The name of this orchestrator as an authorization server shows it to the person on the consent
    /// page: sent when a client is registered dynamically (RFC 7591) and written in the Client ID
    /// Metadata Document. 1 to 80 characters of one line, not blank (default
    /// `another-agentic-system`). **Say what the orchestrator is** (for example `Acme Chat`), never a
    /// person, a team or a server: anybody who holds `tools.user.add` can send a person the link to
    /// authorize a server of their own, and that name is what the person reads before they consent.
    #[serde(default = "default_oauth_client_name")]
    pub client_name: String,
    /// The `https` URL, with a path, of this orchestrator's Client ID Metadata Document, none
    /// (default). With it, an authorization server that supports such documents is given this URL
    /// as the `client_id` and registers nothing; the orchestrator serves the document at that URL.
    /// Without it that step of the registration order is skipped (a pre-registered client and
    /// dynamic registration remain). At most 2 KiB, no user name, password or fragment.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_metadata_url: Option<String>,
    /// The address the person's browser comes back to after they authorize a server at its
    /// authorization server (the `redirect_uri` of the authorization, ADR 0046, slice 4c), none
    /// (default: `server.publicUrl` and `/api/user-tool-servers/oauth/callback`). Needed when
    /// `server.publicUrl` is not set, or is not an origin the orchestrator's API is reached at.
    /// `https`, or (outside production) `http` on `127.0.0.1` or `[::1]`; no user name, password,
    /// query or fragment; at most 2 KiB. **Its path must be exactly
    /// `/api/user-tool-servers/oauth/callback`**, the only path the orchestrator serves the
    /// callback at: the key moves the origin, never the path (the process exits 78 otherwise).
    /// **The edge must let a `GET` of this path through to the orchestrator with no sign-in**: the
    /// browser that comes back carries no session.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub callback_url: Option<String>,
}

impl Default for UserToolServersOauth {
    fn default() -> Self {
        UserToolServersOauth {
            client_name: default_oauth_client_name(),
            client_metadata_url: None,
            callback_url: None,
        }
    }
}

/// The path of the OAuth callback on this orchestrator (ADR 0046): `GET`, outside sign-in. The
/// default `userToolServers.oauth.callbackUrl` is `server.publicUrl` and this.
pub const OAUTH_CALLBACK_PATH: &str = "/api/user-tool-servers/oauth/callback";

impl Config {
    /// The address the browser comes back to after a person authorizes a server of their own (ADR
    /// 0046, slice 4c): `userToolServers.oauth.callbackUrl` if it is set, else `server.publicUrl`
    /// and [`OAUTH_CALLBACK_PATH`], else none. Not checked here: the rules do that.
    #[must_use]
    pub fn user_tool_callback_url(&self) -> Option<String> {
        if let Some(url) = self
            .user_tool_servers
            .as_ref()
            .and_then(|section| section.oauth.callback_url.as_ref())
        {
            return Some(url.clone());
        }
        let origin = url::Url::parse(self.server.public_url.as_deref()?).ok()?;
        origin.join(OAUTH_CALLBACK_PATH).ok().map(String::from)
    }
}

fn default_presign_ttl_secs() -> u64 {
    DEFAULT_PRESIGN_TTL_SECS
}

fn default_s3_region() -> String {
    DEFAULT_S3_REGION.to_owned()
}

fn default_s3_timeout_secs() -> u64 {
    60
}

/// The thread tools (`thread-tools/v1`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ThreadTools {
    /// The base URL under which agents reach this orchestrator, `http` or `https`. Both or
    /// neither of `url` and `secret`. Replaces `THREAD_TOOLS_URL`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// The HMAC key of the tokens, a secret of at least 32 bytes. Replaces
    /// `THREAD_TOOLS_SECRET`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub secret: Option<SecretRef>,
    /// The previous key, for verifying only (a rotation): a secret of at least 32 bytes, not the
    /// current one. Replaces `THREAD_TOOLS_SECRET_PREVIOUS`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_secret: Option<SecretRef>,
    /// Seconds a token lives, 60 to 86400 (default 7200). Replaces
    /// `THREAD_TOOLS_TOKEN_TTL_SECS`.
    #[serde(default = "default_token_ttl_secs")]
    #[schemars(range(min = 60, max = 86400))]
    pub token_ttl_secs: u64,
    /// The `Host` values the endpoint accepts, each `host` or `host:port` (default: the host of
    /// `url`). Replaces `THREAD_TOOLS_ALLOWED_HOSTS`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(length(min = 1))]
    pub allowed_hosts: Option<Vec<String>>,
}

fn default_token_ttl_secs() -> u64 {
    7200
}

impl Default for ThreadTools {
    fn default() -> Self {
        ThreadTools {
            url: None,
            secret: None,
            previous_secret: None,
            token_ttl_secs: default_token_ttl_secs(),
            allowed_hosts: None,
        }
    }
}

/// What a deployment allows a thread to be shared as (ADR 0040): the **cap** on every thread's
/// visibility. What is served is the narrower of the thread's own visibility and this, read when a
/// link is opened: lowering it narrows every link at once with no data change, and raising it
/// again brings them back. It is read once at startup, so a change is a restart, which also ends
/// every open stream.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SharingMode {
    /// Nothing is shared and nothing can be: every link answers 404, and an owner can still take
    /// a link down.
    #[default]
    Disabled,
    /// Signed-in people who have the link may read a thread its owner shared.
    Internal,
    /// Anybody who has the link may read a thread its owner shared, signed in or not. Needs the
    /// rate limit of the public routes, which is always on.
    Public,
}

impl SharingMode {
    /// The name used in the file.
    pub const fn as_str(self) -> &'static str {
        match self {
            SharingMode::Disabled => "disabled",
            SharingMode::Internal => "internal",
            SharingMode::Public => "public",
        }
    }
}

/// Sharing a thread by a revocable link (ADR 0040).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Sharing {
    /// The cap: `disabled` (the default), `internal` or `public`.
    #[serde(default)]
    pub mode: SharingMode,
    /// The secret a link's MAC is made under: a secret of at least 32 bytes, never the same as
    /// `threadTools.secret`. Required unless `mode` is `disabled`. Losing it ends every link until
    /// the owners copy them again (the server recomputes a link from the thread's row).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub secret: Option<SecretRef>,
    /// The previous secret, for verifying only (a rotation): links made under either still open.
    /// A secret of at least 32 bytes, not the current one. Needs `secret`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_secret: Option<SecretRef>,
    /// What a public reader may see beyond the default. Only with `mode: public`: a key that does
    /// nothing is an error.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub public: Option<SharingPublic>,
    /// The limits of the public routes, per process. Only with `mode: public`; the defaults are
    /// the ADR's starting numbers, not yet measured under load.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rate_limit: Option<SharingRateLimit>,
}

/// Deleting an account (ADR 0098): the section of the same name.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Account {
    /// The erase itself.
    #[serde(default)]
    pub erase: AccountErase,
}

/// How the erase behaves (`account.erase`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AccountErase {
    /// How long the kept counts of the usage ledger stay after an account is erased, in days
    /// (default 90, at least 1). No content is kept, only counts under a pseudonym.
    #[serde(default = "default_keep_days")]
    #[schemars(range(min = 1))]
    pub keep_days: u32,
    /// What the confirmation dialog says cannot be erased and why (default empty): backups until
    /// they expire, the agent's own store, the identity provider's account. The deployment's words,
    /// never a promise the orchestrator cannot keep.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub identity_note: Option<String>,
    /// The **name** of the environment variable that holds the secret the kept counts are
    /// pseudonymised under, never the secret itself (like an agent's `tokenEnv`). A deployment
    /// that grants `account.delete` to a role without it is refused at startup.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pseudonym_key_env: Option<String>,
}

impl Default for AccountErase {
    fn default() -> Self {
        Self {
            keep_days: default_keep_days(),
            identity_note: None,
            pseudonym_key_env: None,
        }
    }
}

/// The default `account.erase.keepDays`: ADR 0094's 90, taken by ADR 0098.
const fn default_keep_days() -> u32 {
    90
}

/// What a public reader sees beyond the default (`sharing.public`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SharingPublic {
    /// A public reader sees the input and output of steps, not only their labels (default
    /// `false`). They are already redacted and capped (ADR 0030), and are where tools echo the
    /// most.
    #[serde(default)]
    pub step_io: bool,
    /// A public reader can open the thread's files (default `false`).
    #[serde(default)]
    pub files: bool,
}

/// The limits of the public routes (ADR 0040, section 10): a token bucket per link and one for all
/// of them, and a ceiling on open streams. Every failure of these routes counts against the shared
/// bucket, so guessing tokens is throttled.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SharingRateLimit {
    /// Requests a second for one link, 1 to 1000 (default 10).
    #[serde(default = "default_per_link")]
    #[schemars(range(min = 1, max = 1000))]
    pub per_link_per_second: u64,
    /// Requests a second for all links together, 1 to 10000 (default 100).
    #[serde(default = "default_total")]
    #[schemars(range(min = 1, max = 10000))]
    pub total_per_second: u64,
    /// Open streams for one link, 1 to 100 (default 5).
    #[serde(default = "default_streams_per_link")]
    #[schemars(range(min = 1, max = 100))]
    pub streams_per_link: u64,
    /// Open streams for all links together, 1 to 1000 (default 50).
    #[serde(default = "default_streams_total")]
    #[schemars(range(min = 1, max = 1000))]
    pub streams_total: u64,
}

fn default_per_link() -> u64 {
    10
}

fn default_total() -> u64 {
    100
}

fn default_streams_per_link() -> u64 {
    5
}

fn default_streams_total() -> u64 {
    50
}

impl Default for SharingRateLimit {
    fn default() -> Self {
        SharingRateLimit {
            per_link_per_second: default_per_link(),
            total_per_second: default_total(),
            streams_per_link: default_streams_per_link(),
            streams_total: default_streams_total(),
        }
    }
}

/// The MCP server surface.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Mcp {
    /// The tokens file: a YAML list of `{user, tokenEnv}`, relative to this file's directory.
    /// Required when `mcp` is mounted by a role that serves routes. Replaces `MCP_TOKENS_FILE`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(length(min = 1))]
    pub tokens_file: Option<String>,
    /// The `Host` values the server accepts, each `host` or `host:port`. Required when `mcp` is
    /// mounted by a role that serves routes. Replaces `MCP_ALLOWED_HOSTS`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(length(min = 1))]
    pub allowed_hosts: Option<Vec<String>>,
    /// Browser origins let through, each `http(s)://host[:port]` (default none). Replaces
    /// `MCP_ALLOWED_ORIGINS`.
    #[serde(default)]
    pub allowed_origins: Vec<String>,
    /// The largest `timeout_secs` of `wait_for_job`, 1 to 86400 (default 3600). Replaces
    /// `MCP_WAIT_MAX_SECS`.
    #[serde(default = "default_wait_max_secs")]
    #[schemars(range(min = 1, max = 86400))]
    pub wait_max_secs: u64,
    /// The most `wait_for_job` calls this process holds open, at least 1 (default 256). Replaces
    /// `MCP_WAIT_MAX_CONCURRENT`.
    #[serde(default = "default_wait_max_concurrent")]
    #[schemars(range(min = 1))]
    pub wait_max_concurrent: u64,
    /// The most one user may hold open, at least 1 (default 16). Replaces
    /// `MCP_WAIT_MAX_PER_USER`.
    #[serde(default = "default_wait_max_per_user")]
    #[schemars(range(min = 1))]
    pub wait_max_per_user: u64,
}

fn default_wait_max_secs() -> u64 {
    3600
}

fn default_wait_max_concurrent() -> u64 {
    256
}

fn default_wait_max_per_user() -> u64 {
    16
}

impl Default for Mcp {
    fn default() -> Self {
        Mcp {
            tokens_file: None,
            allowed_hosts: None,
            allowed_origins: Vec::new(),
            wait_max_secs: default_wait_max_secs(),
            wait_max_concurrent: default_wait_max_concurrent(),
            wait_max_per_user: default_wait_max_per_user(),
        }
    }
}

/// The webhook surfaces.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Webhooks {
    /// `POST /webhooks/ci`. Required when the surface `webhook-generic` is mounted by a role
    /// that serves routes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub generic: Option<WebhookGeneric>,
    /// `POST /webhooks/github`. Required when the surface `webhook-github` is mounted by a role
    /// that serves routes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub github: Option<WebhookGithub>,
}

/// The generic signed CI report.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct WebhookGeneric {
    /// One or two shared secrets, each at least 32 bytes: a report is accepted when its
    /// signature matches either, so a secret can be rotated. Replaces `WEBHOOK_GENERIC_SECRETS`
    /// (one variable holding one or two comma-separated secrets).
    #[schemars(length(min = 1, max = 2))]
    pub secrets: Vec<SecretRef>,
    /// Seconds the `X-Vymalo-Timestamp` may differ from the clock, either way, at least 1
    /// (default 300). Replaces `WEBHOOK_GENERIC_MAX_SKEW_SECS`.
    #[serde(default = "default_max_skew_secs")]
    #[schemars(range(min = 1))]
    pub max_skew_secs: u64,
}

fn default_max_skew_secs() -> u64 {
    300
}

/// GitHub's own `check_run` and `workflow_run` deliveries.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct WebhookGithub {
    /// One or two secrets of the GitHub webhook, each at least 32 bytes. Replaces
    /// `WEBHOOK_GITHUB_SECRETS` (one variable holding one or two comma-separated secrets).
    #[schemars(length(min = 1, max = 2))]
    pub secrets: Vec<SecretRef>,
    /// Seconds old the signed completion time of an event may be, at least 1 (default 86400).
    /// Replaces `WEBHOOK_GITHUB_MAX_AGE_SECS`.
    #[serde(default = "default_github_max_age_secs")]
    #[schemars(range(min = 1))]
    pub max_age_secs: u64,
}

fn default_github_max_age_secs() -> u64 {
    86_400
}

/// Authentication and what a person may do (ADR 0033).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Auth {
    /// How a request says who it is from (default `proxy_header`, which changes nothing):
    /// `proxy_header` trusts the identity header oauth2-proxy sets (and `devUser`), `jwt` is an
    /// OAuth2 resource server that validates the bearer token against the issuer's keys (it
    /// needs `jwt`), `jwt_or_proxy_header` takes the token when there is one and the header when
    /// there is not (the migration, for one release). A mode whose Cargo feature (`auth-jwt`,
    /// `auth-header`) is not in the build is refused.
    #[serde(default)]
    pub mode: AuthMode,
    /// The token issuer and what is read from its tokens. Required by the modes that read tokens,
    /// refused by `proxy_header`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub jwt: Option<Jwt>,
    /// DPoP-bound tokens (RFC 9449, ADR 0054): the orchestrator then also takes `Authorization: DPoP
    /// <token>` with a `DPoP` proof, and refuses a token that is bound to a key when it is sent as
    /// `Bearer`. Absent (the default), the `DPoP` scheme is refused and bearer tokens are exactly what
    /// they were. Only with a mode that reads tokens.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dpop: Option<AuthDpop>,
    /// How the web signs a person in by itself (ADR 0054): its public client of the issuer, served at
    /// `GET /api/public/auth` so that the web needs no configuration of its own. Absent (the default),
    /// that route is a 404 and the web keeps the edge's cookie. Needs a mode that reads tokens and
    /// `dpop`, since the web's tokens are bound to its key.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub browser: Option<AuthBrowser>,
    /// The e-mail served for requests without `X-Auth-Request-Email`. Development only: the
    /// orchestrator logs a warning, and only `auth.mode: proxy_header` takes it. Replaces
    /// `AUTH_DEV_USER`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(length(min = 1))]
    pub dev_user: Option<String>,
    /// The role of a person none of whose roles is one of `roles`: a valid token whose roles claim
    /// holds none that is defined here, or no roles claim at all, and every request of the proxy
    /// header, which carries none. It must be one of `roles`. Written `null`, nobody gets a role by
    /// default: such a person is refused (403) by everything but `GET /api/me`. Absent, it is
    /// `user` when `roles` is absent too (so that a deployment that configures nothing is as it
    /// was), and `null` when `roles` is given (a deployment that defines its roles names the
    /// default, or has none).
    #[serde(
        default,
        deserialize_with = "default_role_value",
        skip_serializing_if = "Option::is_none"
    )]
    #[schemars(schema_with = "default_role_schema")]
    pub default_role: Option<Option<String>>,
    /// The signing clients (ADR 0087, decision 1): the clients of the issuer (the token's `azp`, or
    /// `client_id`) whose prompts must carry `vymalo.promptSignature`, for example the desktop, iOS and
    /// Android clients. Each is a client id with no space, at most 64 are listed, none twice, and none is
    /// `auth.browser.clientId` (the web is not asked for a signature). Absent or empty (the default), no
    /// client is a signing client and nothing changes.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[schemars(length(max = 64))]
    pub signing_clients: Vec<String>,
    /// What each role grants, by the name the identity provider gives the role (a group, a realm
    /// role: `auth.jwt.rolesClaim`), compared exactly. A role that is not defined here grants
    /// nothing. Absent: `user` (everything but `admin`, over one's own threads) and `admin` (also
    /// `admin`: operational, and no more access to threads than a user has, ADR 0039). Given, it
    /// replaces both.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub roles: Option<BTreeMap<String, AuthRole>>,
}

/// The prompt statement the orchestrator signs on the cloud path (ADR 0087, the note of 2026-11-25).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PromptStatement {
    /// The statement's `aud`: the model gateway's origin, the one the verifier behind its
    /// authorizer expects (ADR 0087, the note of 2026-11-25). It is a deployment's value, so it is
    /// configuration and not a constant. Written in its normal form like `server.publicOrigin`:
    /// `http` or `https`, a lower-case host (an international name as punycode), a port only when it
    /// is not the scheme's default, and nothing after it, not even a slash, for example
    /// `https://gateway.example.com`; a `production` process takes `http` only for the loopback.
    pub aud: String,
    /// The signer. `static` is the only one built: an Ed25519 key and a certificate chain from
    /// files, never renewed, **for tests**; it needs the Cargo feature `prompt-signer-static` of
    /// the binary and is refused when `server.environment` is `production` (a deployment's signer is
    /// certified by a PKI, its own change). The section is absent when nothing is signed.
    pub signer: PromptSignerKind,
    /// `promptStatement.static`: the key and chain of the static signer. Required with
    /// `signer: static`, and refused with any other signer.
    #[serde(default, skip_serializing_if = "Option::is_none", rename = "static")]
    pub static_signer: Option<PromptStatementStatic>,
}

/// Which prompt signer the deployment uses (ADR 0087). Closed, so a kind added later fails to
/// compile wherever one is matched.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum PromptSignerKind {
    /// An Ed25519 key and a certificate chain read from files, never renewed or revoked. It is
    /// **not for a deployment**: it is the test signer, refused when `server.environment` is
    /// `production`, and it needs the binary's off-by-default Cargo feature `prompt-signer-static`.
    Static,
}

impl PromptSignerKind {
    /// The name used in the file.
    pub const fn as_str(self) -> &'static str {
        match self {
            PromptSignerKind::Static => "static",
        }
    }
}

/// The static prompt signer's two files (ADR 0087). **Not for a deployment.**
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PromptStatementStatic {
    /// The Ed25519 private key the statement is signed with, a PKCS#8 PEM block
    /// (`openssl genpkey -algorithm ed25519`), **a secret** by reference. A value that is not one
    /// stops the process at startup (exit 78), naming this key and never its text.
    pub key: SecretRef,
    /// A file of PEM certificates: the leaf first, the root left out. Relative to the configuration
    /// file's directory, read at startup. A certificate is public, but it is read through the same
    /// door as a secret.
    #[schemars(length(min = 1, max = 1024))]
    pub chain: String,
}

/// How DPoP proofs are checked (`auth.dpop`, RFC 9449, ADR 0054).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AuthDpop {
    /// The origins the clients call this API at, for example `https://chat.example.com`: a proof's
    /// `htu` must be one of them followed by the request's path. The orchestrator sits behind a
    /// proxy and cannot rebuild the public URL itself. Each is an absolute `http(s)` origin with no
    /// path, query or fragment, and at least one is needed. In production `http://` is refused, but
    /// for `localhost`, `127.0.0.1` and `[::1]`.
    #[schemars(length(min = 1))]
    pub public_origins: Vec<String>,
    /// Seconds old a proof's `iat` may be, 1 to 600 (default 60). A proof's `jti` is remembered for
    /// this long and `futureSkewSeconds` more, in the memory of the process.
    #[serde(default = "default_dpop_max_age_seconds")]
    #[schemars(range(min = 1, max = 600))]
    pub max_age_seconds: u64,
    /// Seconds a proof's `iat` may be ahead of this process's clock, 0 to 60 (default 5).
    #[serde(default = "default_dpop_future_skew_seconds")]
    #[schemars(range(min = 0, max = 60))]
    pub future_skew_seconds: u64,
}

/// The default of `auth.dpop.maxAgeSeconds`.
pub const DEFAULT_DPOP_MAX_AGE_SECONDS: u64 = 60;

/// The default of `auth.dpop.futureSkewSeconds`.
pub const DEFAULT_DPOP_FUTURE_SKEW_SECONDS: u64 = 5;

fn default_dpop_max_age_seconds() -> u64 {
    DEFAULT_DPOP_MAX_AGE_SECONDS
}

fn default_dpop_future_skew_seconds() -> u64 {
    DEFAULT_DPOP_FUTURE_SKEW_SECONDS
}

/// The web's sign-in (`auth.browser`, ADR 0054): what `GET /api/public/auth` says besides the issuer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AuthBrowser {
    /// The web's OAuth client id at the issuer (`auth.jwt.issuer`): a public client, so there is no
    /// secret to give. Non-empty, no space.
    #[schemars(length(min = 1))]
    pub client_id: String,
    /// The scope the web asks for: scope tokens separated by single spaces (default
    /// `openid email profile offline_access`).
    #[serde(default = "default_browser_scope")]
    #[schemars(length(min = 1))]
    pub scope: String,
}

/// The default of `auth.browser.scope`.
pub const DEFAULT_BROWSER_SCOPE: &str = "openid email profile offline_access";

fn default_browser_scope() -> String {
    DEFAULT_BROWSER_SCOPE.to_owned()
}

/// `Some(None)` for `defaultRole: null`, `Some(Some(name))` for a name; `None` (absent) is the
/// serde default. `Option<Option<T>>` alone reads `null` as absent.
fn default_role_value<'de, D>(deserializer: D) -> Result<Option<Option<String>>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Option::<String>::deserialize(deserializer).map(Some)
}

/// The schema of `auth.defaultRole`: a non-empty text, or `null`, which is a value here (nobody
/// gets a role by default) and so is kept when the schema is tidied (`x-null-is-a-value`).
fn default_role_schema(_: &mut schemars::SchemaGenerator) -> schemars::Schema {
    schemars::json_schema!({
        "description": "The role of a person none of whose roles is one of `roles`; `null` for no default role.",
        "type": ["string", "null"],
        "minLength": 1,
        "x-null-is-a-value": true
    })
}

/// What a role grants (ADR 0033).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AuthRole {
    /// The permissions the role holds. Empty: the role is known and grants nothing.
    pub permissions: Vec<AuthPermission>,
    /// How far `thread.read`, `artifact.read` and `thread.write` reach: `own`, the person's own
    /// threads, which is the default and the only scope there is. `any` is refused: no role reads
    /// or acts on another person's thread (ADR 0039); share the thread instead. The key is kept
    /// for `version: 1` files. Only with a role that holds one of those three.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<AuthScopes>,
    /// The agents `agent.read` and `agent.invoke` are about: agent ids, or `"*"` for every agent
    /// (default `["*"]`). An id that no agent has matches nothing. Only with a role that holds
    /// one of those two.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agents: Option<Vec<String>>,
    /// The highest access tier a person with this role may pick for a message (ADR 0061,
    /// `access-tier/v1`): `plan`, `edits`, `auto` or `bypass`, in that order of how much the agent
    /// does alone. A ceiling, not a permission; a message that names none is sent under the highest
    /// tier of the agent that is not above the lower of its default and the cap. Absent (the
    /// default): no cap. For an agent, a person with several roles has the highest cap of the
    /// roles that let them invoke it, and one of those roles without a cap leaves them none. Only
    /// with a role that holds `agent.invoke`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_tier: Option<AuthTier>,
    /// The limits of a person with this role, checked before a run starts (ADR 0081). Absent: the
    /// defaults of [`AuthLimits`], and **nothing is enforced** for this role: `runsAtOnce` and
    /// `admissionWaitSecs` act only when the block is present. `messagesPerMinute`,
    /// `tokensPerPeriod`, `runsAtOnce` and `admissionWaitSecs` are enforced; the others follow.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limits: Option<AuthLimits>,
}

impl AuthRole {
    /// The limits of this role: what it says, with the defaults of [`AuthLimits`] for what it
    /// leaves out.
    #[must_use]
    pub fn effective_limits(&self) -> AuthLimits {
        self.limits.clone().unwrap_or_default()
    }
}

/// The default of [`AuthLimits::runs_at_once`] and [`AuthLimits::model_calls_in_flight`].
pub const DEFAULT_RUNS_AT_ONCE: u32 = 4;

/// The default of [`AuthLimits::admission_wait_secs`]: how long a run waits for a slot before it
/// parks (ADR 0081, decision 4: "a short queue").
pub const DEFAULT_ADMISSION_WAIT_SECS: u64 = 5;

fn default_runs_at_once() -> u32 {
    DEFAULT_RUNS_AT_ONCE
}

/// What one person may use at a time, by role (ADR 0081 decision 2). A key left out is the
/// default, and a key with no default is no limit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AuthLimits {
    /// The person's jobs that have not finished (queued, working or waiting for an ask). Default 4.
    #[serde(default = "default_runs_at_once")]
    #[schemars(range(min = 1), default = "default_runs_at_once")]
    pub runs_at_once: u32,
    /// The person's messages in the last minute. Absent (the default): no limit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1))]
    pub messages_per_minute: Option<u32>,
    /// The jobs a webhook source starts in the last minute. Absent (the default): no limit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1))]
    pub webhook_jobs_per_minute: Option<u32>,
    /// The person's tokens in the period, from the usage ledger (ADR 0065). Absent (the default):
    /// no limit; a deployment that wants one sets it here.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1))]
    pub tokens_per_period: Option<u64>,
    /// The orchestrator's own model calls in flight for the person (titles, descriptions).
    /// Default 4.
    #[serde(default = "default_runs_at_once")]
    #[schemars(range(min = 1), default = "default_runs_at_once")]
    pub model_calls_in_flight: u32,
    /// Seconds a run waits for a slot before it parks. Absent: [`DEFAULT_ADMISSION_WAIT_SECS`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(min = 1))]
    pub admission_wait_secs: Option<u64>,
}

impl Default for AuthLimits {
    fn default() -> Self {
        Self {
            runs_at_once: DEFAULT_RUNS_AT_ONCE,
            messages_per_minute: None,
            webhook_jobs_per_minute: None,
            tokens_per_period: None,
            model_calls_in_flight: DEFAULT_RUNS_AT_ONCE,
            admission_wait_secs: None,
        }
    }
}

/// An access tier, as `auth.roles.<role>.maxTier` writes it (ADR 0061). The names are the
/// extension's (`docs/api/access-tier-v1.md`); the application maps them to its own closed enum.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "lowercase")]
pub enum AuthTier {
    /// Read and propose.
    Plan,
    /// Change files, commit, push branches, open pull requests.
    Edits,
    /// Everything the agent does as the normal course of its work.
    Auto,
    /// Never asks for permission.
    Bypass,
}

/// A permission of a role. The names are the platform's
/// (`another-agentic-platform` `docs/architecture/08-security.md`, section 52).
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
pub enum AuthPermission {
    /// See an agent in the list and read its card.
    #[serde(rename = "agent.read")]
    AgentRead,
    /// Start a thread on an agent, or send it a message.
    #[serde(rename = "agent.invoke")]
    AgentInvoke,
    /// Read threads: the thread, its log and stream, its export, its branches.
    #[serde(rename = "thread.read")]
    ThreadRead,
    /// Act on threads: start one, send, answer, cancel, rename, describe, fork.
    #[serde(rename = "thread.write")]
    ThreadWrite,
    /// Download the files of the threads the person may read.
    #[serde(rename = "artifact.read")]
    ArtifactRead,
    /// Set, widen, narrow or make a new link for the visibility of one's own thread (ADR 0040).
    /// It takes no scope. Taking a link down is not gated by it: the owner can always revoke.
    #[serde(rename = "thread.share")]
    ThreadShare,
    /// Delete one's own thread: it is erased with its edits and its files (ADR 0043). It takes no
    /// scope and does not need `thread.write`. A role that lists its permissions does not get it by
    /// itself.
    #[serde(rename = "thread.delete")]
    ThreadDelete,
    /// Operational and content-free (ADR 0039): it reaches no person's thread, file or listing.
    /// It names what an endpoint that shows an operator no content may be used by.
    #[serde(rename = "admin")]
    Admin,
    /// Add, edit, authorize and re-key an MCP server of one's own (ADR 0046). It takes no scope
    /// and **no role holds it unless the file lists it: `admin` does not imply it**. Listing, attaching
    /// and removing one's own servers are not gated by it. Only has an effect with
    /// `userToolServers.enabled`.
    #[serde(rename = "tools.user.add")]
    ToolsUserAdd,
    /// Share a prompt of one's own with roles (ADR 0070): any write of a prompt whose result is
    /// shared. It takes no scope and **no role holds it unless the file lists it: `admin` does not
    /// imply it**. Saving, rendering, unsharing and deleting one's own prompts are not gated by it.
    #[serde(rename = "prompts.share")]
    PromptsShare,
    /// Erase one's own account (ADR 0098): every record the person owns, keeping only counts for a
    /// set time. It takes no scope, and **no role holds it by default, `admin` included**: a
    /// deployment grants it to the roles it chooses.
    #[serde(rename = "account.delete")]
    AccountDelete,
}

impl AuthPermission {
    /// The name used in the file.
    pub const fn as_str(self) -> &'static str {
        match self {
            AuthPermission::AgentRead => "agent.read",
            AuthPermission::AgentInvoke => "agent.invoke",
            AuthPermission::ThreadRead => "thread.read",
            AuthPermission::ThreadWrite => "thread.write",
            AuthPermission::ThreadShare => "thread.share",
            AuthPermission::ThreadDelete => "thread.delete",
            AuthPermission::ArtifactRead => "artifact.read",
            AuthPermission::Admin => "admin",
            AuthPermission::ToolsUserAdd => "tools.user.add",
            AuthPermission::PromptsShare => "prompts.share",
            AuthPermission::AccountDelete => "account.delete",
        }
    }
}

/// How far a permission over threads reaches.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum AuthScope {
    /// The threads the person owns: the only scope there is.
    #[default]
    Own,
    /// Everyone's threads. **Refused by the file's rules** (ADR 0039): it is read only so that the
    /// error can name the key and the decision, instead of a type error that says nothing.
    Any,
}

/// The `scope` of a role: one scope for everything, or one for reading and one for writing.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum AuthScopes {
    /// `own`, for reading and for writing alike (`any` is refused, ADR 0039).
    Both(AuthScope),
    /// `{ read: own, write: own }`, each member defaulting to `own` (`any` is refused, ADR 0039).
    Split(SplitScope),
}

/// A scope for reading (`thread.read`, `artifact.read`) and one for writing (`thread.write`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SplitScope {
    /// How far reading reaches (default `own`).
    #[serde(default)]
    pub read: AuthScope,
    /// How far acting reaches (default `own`).
    #[serde(default)]
    pub write: AuthScope,
}

impl AuthScopes {
    /// The scope of reading and the scope of writing.
    pub fn read_write(&self) -> (AuthScope, AuthScope) {
        match self {
            AuthScopes::Both(scope) => (*scope, *scope),
            AuthScopes::Split(split) => (split.read, split.write),
        }
    }
}

/// How a request says who it is from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum AuthMode {
    /// The identity header oauth2-proxy sets after the login. Trustworthy only behind a proxy
    /// that strips client-supplied copies; refused when `server.environment` is `production`.
    #[default]
    ProxyHeader,
    /// An OAuth2 resource server: only a bearer token that validates is an identity.
    Jwt,
    /// A request with a bearer token is the token's (and a bad token is never reconsidered as the
    /// header); a request without one is the identity header's. For the one release of migration.
    JwtOrProxyHeader,
}

impl AuthMode {
    /// The name used in the file.
    pub const fn as_str(self) -> &'static str {
        match self {
            AuthMode::ProxyHeader => "proxy_header",
            AuthMode::Jwt => "jwt",
            AuthMode::JwtOrProxyHeader => "jwt_or_proxy_header",
        }
    }

    /// Whether this mode reads bearer tokens (it needs `auth.jwt` and the feature `auth-jwt`).
    pub const fn reads_tokens(self) -> bool {
        matches!(self, AuthMode::Jwt | AuthMode::JwtOrProxyHeader)
    }

    /// Whether this mode reads the identity header (it needs the feature `auth-header`).
    pub const fn reads_header(self) -> bool {
        matches!(self, AuthMode::ProxyHeader | AuthMode::JwtOrProxyHeader)
    }
}

/// The token issuer, and what is read from its tokens.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Jwt {
    /// The issuer: a token's `iss` must equal it exactly, and unless `jwksUrl` is set its keys
    /// are found from `<issuer>/.well-known/openid-configuration`. An `http(s)` URL with no
    /// credentials, query or fragment, for example `https://idp.example/realms/main`.
    pub issuer: String,
    /// The audiences this API accepts: one of them must be among the token's `aud`. With
    /// oauth2-proxy passing the ID token this is oauth2-proxy's client id.
    #[schemars(length(min = 1))]
    pub audiences: Vec<String>,
    /// Where the issuer's keys (a JWKS) are, when not in its discovery document: for example the
    /// issuer's in-cluster Service, while `issuer` stays its public name (`iss` is still compared
    /// with `issuer`). `https://`, or in production `http://` to a cluster-local name
    /// (`<service>.<namespace>.svc`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub jwks_url: Option<String>,
    /// The claim whose value is the user, and so the owner of what the person creates (default
    /// `email`, which keeps the threads that exist). Trimmed and lower-cased.
    #[serde(default = "default_user_claim")]
    #[schemars(length(min = 1))]
    pub user_claim: String,
    /// The path of the claim that holds the person's roles, with dots for the objects on the way:
    /// `realm_access.roles` (Keycloak), `groups`. None: no roles. A claim whose own name has dots
    /// (`https://example.com/roles`) is found by that name first.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(length(min = 1))]
    pub roles_claim: Option<String>,
}

fn default_user_claim() -> String {
    "email".to_owned()
}

/// The default of `toolServers[].timeoutSecs`.
pub const DEFAULT_TOOL_SERVER_TIMEOUT_SECS: u64 = 120;

/// An MCP server a person may attach to a conversation (ADR 0024, `thread-tools/v1`). The orchestrator calls it for the agent and holds its credentials: they are secret references
/// and appear in no event, no API answer, no log line and no agent message. A person cannot enter
/// a URL: this list is the deployment's.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ToolServer {
    /// The server's id: `a-z`, `0-9` and `-`, starting with a letter or a digit, 1 to 31
    /// characters, unique in the list. No `_`, so the first `__` of a relayed tool's name
    /// (`<id>__<tool>`) is the split.
    #[schemars(length(min = 1))]
    pub id: String,
    /// The name the picker and the steps show, 1 to 80 characters.
    #[schemars(length(min = 1))]
    pub name: String,
    /// What the server is for, at most 500 characters. The web shows it, and the agent is told it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// The server's MCP endpoint (streamable HTTP), `http` or `https`, with a host and no user
    /// name, password, query or fragment: a credential goes in `bearer` or `headers`.
    #[schemars(length(min = 1))]
    pub url: String,
    /// The icon the web draws for the server and for its steps: a `data:` URI,
    /// `data:image/svg+xml;base64,...` (or `image/png`, `image/webp`), at most 8 KiB. An icon at a
    /// URL is never fetched (open question 38), and the icons the server itself offers are
    /// dropped.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
    /// A bearer token the server wants, sent as `Authorization: Bearer <value>` on the
    /// orchestrator's own requests.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bearer: Option<SecretRef>,
    /// Further headers the server wants: the header's name to a secret reference that holds its
    /// value. `Authorization` (use `bearer`), `Accept`, `Content-Type`, `Host`, `Mcp-Session-Id`,
    /// `Mcp-Protocol-Version` and `Last-Event-ID` are refused.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub headers: BTreeMap<String, SecretRef>,
    /// An allow-list of the server's own tool names to relay (default: every tool whose name the
    /// relay can expose: `a-z`, `A-Z`, `0-9`, `_` and `-`, not starting with `_`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(length(min = 1))]
    pub tools: Option<Vec<String>>,
    /// The ids of the agents the server may be attached for (default: every agent). A thread
    /// whose agent is not listed cannot attach it (422).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(length(min = 1))]
    pub agents: Option<Vec<String>>,
    /// Seconds one call may take, 1 to 600 (default 120).
    #[serde(default = "default_tool_server_timeout_secs")]
    #[schemars(range(min = 1, max = 600))]
    pub timeout_secs: u64,
    /// The MCP revision the server speaks, which decides how a session opens: `legacy` (the default) opens with
    /// `initialize`, `2026-07-28` with `server/discover` and no fallback. A server that speaks only `2026-07-28`
    /// refuses `initialize`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub protocol: Option<ToolServerProtocol>,
    /// Sign every request to the server, in place of a bearer (ADR 0080,
    /// `docs/api/signed-tool-requests-v1.md`): each HTTP request carries one header that binds it to its
    /// thread and the thread's owner. Refused together with `bearer`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signing: Option<ToolServerSigning>,
}

fn default_tool_server_timeout_secs() -> u64 {
    DEFAULT_TOOL_SERVER_TIMEOUT_SECS
}

/// The MCP revision a tool server speaks (`toolServers[].protocol`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub enum ToolServerProtocol {
    /// The handshake of every revision before `2026-07-28`: `initialize`.
    #[serde(rename = "legacy")]
    Legacy,
    /// MCP `2026-07-28`: `server/discover`, and every request carries its own protocol version.
    #[serde(rename = "2026-07-28")]
    V2026_07_28,
}

/// The default of `toolServers[].signing.ttlSecs`.
pub const DEFAULT_TOOL_SIGNING_TTL_SECS: u64 = 30;

/// The longest `toolServers[].signing.ttlSecs`, and the longest an object of the contract lives.
pub const MAX_TOOL_SIGNING_TTL_SECS: u64 = 60;

/// How the requests to one tool server are signed (ADR 0080).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ToolServerSigning {
    /// The Ed25519 private key the requests are signed with, a PKCS#8 PEM block (`openssl genpkey -algorithm
    /// ed25519`), by reference. One key for one server: the server pins its public half.
    pub key: SecretRef,
    /// The name the tool server calls itself, 1 to 256 characters of one line: the `aud` of every signed
    /// request, compared by exact string equality. By convention the URL of its MCP endpoint.
    #[schemars(length(min = 1, max = 256))]
    pub audience: String,
    /// Seconds a signed request lives, 1 to 60 (default 30).
    #[serde(default = "default_tool_signing_ttl_secs")]
    #[schemars(range(min = 1, max = 60))]
    pub ttl_secs: u64,
}

fn default_tool_signing_ttl_secs() -> u64 {
    DEFAULT_TOOL_SIGNING_TTL_SECS
}
