//! The composition root: builds the concrete adapters, wires them into the application and
//! runs the components the role asks for until told to stop (ADR 0009, ADR 0015).
//!
//! No logic lives here. What the service does is in `orch-app` and `orch-api`, written against
//! the ports; this file only chooses the implementations (Postgres, A2A over HTTP, the system
//! clock) and sequences start and stop.
//!
//! It is built from shared setup plus the components that the role (`ORCH_ROLE`) selects:
//!
//! * **shared setup** ([`setup`]): the pool, migrations, wakeup, the A2A client, the agent
//!   directory and the [`App`], everything every role needs;
//! * **the control plane** ([`control_plane_router`], [`serve`]): the HTTP server (health, the
//!   resource API and the configured surfaces), which serves user inputs and event streams; and,
//!   when `server.internal` is set, the credential broker's run routes on their own listener
//!   ([`run_routes`], ADR 0084 decision 5): the three routes and nothing else;
//! * **the worker** ([`dispatcher`], [`inbox_worker`], [`purge_worker`], [`usage_sweep_worker`], and for a
//!   worker-only process [`serve`] over the health-only router): the dispatcher, which delivers the
//!   outbox to agents, and the inbox worker, which applies timers and reports to their threads, the
//!   purge sweep, which finishes the erasure of the files of deleted threads (ADR 0043), and the
//!   usage retention sweep, which removes the months of the usage ledger older than the retention
//!   (ADR 0065).
//!
//! Every component is a future that ends when its `CancellationToken` is cancelled. [`run`]
//! registers them with [`adam_host::Host`], the supervisor every adam-rs host shares: it starts
//! only what the role asks for, treats the first component to end on its own as fatal, and stops
//! the control plane before the workers, each bounded by `SHUTDOWN_GRACE_SECS`.

use std::future::Future;
use std::io;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use adam_host::Host;
use anyhow::Context;
use axum::Router;
use orch_agent_a2a::{A2aAgentClient, A2aConfig, FileFetch, install_crypto_provider};
use orch_api::{ApiConfig, SurfaceRoutes};
use orch_app::{
    AgentDirectory, App, Dispatcher, DispatcherConfig, InboxWorker, PurgeConfig, PurgeWorker,
    UsageSweepConfig, UsageSweepWorker,
};
use orch_core::BoxError;
use orch_credential_broker::{RunLeaseBroker, SharedTokens};
use orch_ports::{
    AgentTransport, CompositeRegistry, FixedRegistry, PortSet, SystemClock, UuidV7Ids,
};
use orch_store_postgres::{PgRunBindings, PgStore, PgWakeup};
use secrecy::ExposeSecret as _;
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;

use crate::artifacts::ConfiguredArtifacts;
use crate::auth::ConfiguredAuth;
use crate::config::{Config, ConfigError, Surface};
use crate::credentials::ConfiguredCredentials;
use crate::local::{self, Agents, Local};
use crate::model::ConfiguredModel;
use crate::run_bindings::ConfiguredRunBindings;
use crate::user_tools::ConfiguredUserTools;

/// How long the wakeup listener may take to attach before the service starts anyway. It keeps
/// retrying in the background, and consumers poll in the meantime.
const LISTEN_ATTACH_TIMEOUT: Duration = Duration::from_secs(10);

/// Failures of a running service that the exit code tells apart (see `main::exit_code`). A
/// component that stops, ends early or panics is an [`adam_host::HostError`] instead, which the
/// exit code maps too.
#[derive(Debug, thiserror::Error)]
pub enum Fatal {
    /// The listen address could not be bound.
    #[error("cannot listen on {addr}")]
    Listen {
        /// The configured address.
        addr: SocketAddr,
        /// Why the bind failed.
        #[source]
        source: io::Error,
    },
}

/// The routes of one surface, built from its adapter crate.
///
/// The configuration refuses a surface that is not compiled in, and a webhook surface without
/// its secrets, so the error arms below are a second line of defence, not paths a running
/// service takes.
fn surface_routes<P: orch_ports::Ports>(
    surface: Surface,
    app: &Arc<App<P>>,
    sse_keepalive: Duration,
    sse_lifetime: Duration,
    cfg: &Config,
) -> Result<SurfaceRoutes, ConfigError> {
    match surface {
        #[cfg(feature = "surface-agui")]
        Surface::Agui => {
            // What a prompt is asked for and what is kept beside it (ADR 0087): the deployment's
            // `auth.signingClients` and `server.publicOrigin`, read once here. No signing client
            // asks nobody.
            let intake = orch_surface_agui::Intake {
                signing_clients: Arc::from(cfg.auth.signing_clients.clone()),
                public_origin: cfg.public_origin.as_deref().map(Arc::from),
            };
            Ok(orch_surface_agui::routes(
                Arc::clone(app),
                sse_keepalive,
                sse_lifetime,
                intake,
            ))
        }
        #[cfg(not(feature = "surface-agui"))]
        Surface::Agui => {
            let _ = (cfg, app, sse_keepalive, sse_lifetime);
            Err(ConfigError::SurfaceNotCompiled {
                surface: surface.name(),
                feature: surface.feature(),
            })
        }
        #[cfg(feature = "surface-webhook")]
        Surface::WebhookGeneric => {
            let _ = (sse_keepalive, sse_lifetime);
            let generic = cfg
                .webhook_generic
                .clone()
                .ok_or(ConfigError::MissingForSurface {
                    var: "WEBHOOK_GENERIC_SECRETS",
                    surface: surface.name(),
                })?;
            Ok(orch_surface_webhook::generic::routes(
                Arc::clone(app),
                generic,
            ))
        }
        #[cfg(feature = "surface-webhook")]
        Surface::WebhookGithub => {
            let _ = (sse_keepalive, sse_lifetime);
            let github = cfg
                .webhook_github
                .clone()
                .ok_or(ConfigError::MissingForSurface {
                    var: "WEBHOOK_GITHUB_SECRETS",
                    surface: surface.name(),
                })?;
            Ok(orch_surface_webhook::github::routes(
                Arc::clone(app),
                github,
            ))
        }
        #[cfg(not(feature = "surface-webhook"))]
        Surface::WebhookGeneric | Surface::WebhookGithub => {
            let _ = (cfg, app, sse_keepalive, sse_lifetime);
            Err(ConfigError::SurfaceNotCompiled {
                surface: surface.name(),
                feature: surface.feature(),
            })
        }
        #[cfg(feature = "surface-mcp")]
        Surface::Mcp => mcp_routes(app, cfg),
        #[cfg(not(feature = "surface-mcp"))]
        Surface::Mcp => {
            let _ = (app, cfg);
            Err(ConfigError::SurfaceNotCompiled {
                surface: surface.name(),
                feature: surface.feature(),
            })
        }
        #[cfg(feature = "surface-thread-tools")]
        Surface::ThreadTools => thread_tools_routes(app, cfg),
        #[cfg(not(feature = "surface-thread-tools"))]
        Surface::ThreadTools => {
            let _ = (app, cfg);
            Err(ConfigError::SurfaceNotCompiled {
                surface: surface.name(),
                feature: surface.feature(),
            })
        }
    }
}

/// The MCP server's routes. The tokens, hosts and public URL were validated when the
/// configuration was read; the crate checks them again, and a failure is the same kind of error
/// (exit 78), not a panic.
#[cfg(feature = "surface-mcp")]
fn mcp_routes<P: orch_ports::Ports>(
    app: &Arc<App<P>>,
    cfg: &Config,
) -> Result<SurfaceRoutes, ConfigError> {
    let invalid = |var: &'static str| {
        move |e: &dyn std::fmt::Display| ConfigError::Invalid {
            var,
            reason: e.to_string(),
        }
    };
    // Only reachable with the surface mounted, which the configuration reads the settings for.
    let settings = cfg
        .mcp
        .as_ref()
        .ok_or(ConfigError::Missing("MCP_TOKENS_FILE"))?;
    let tokens = orch_surface_mcp::TokenTable::with_roles(settings.tokens.iter().cloned())
        .map_err(|e| invalid("MCP_TOKENS_FILE")(&e))?;
    let mut config =
        orch_surface_mcp::McpConfig::new(tokens, settings.allowed_hosts.iter().cloned())
            .map_err(|e| invalid("MCP_ALLOWED_HOSTS")(&e))?
            .with_wait_max(settings.wait_max)
            .map_err(|e| invalid("MCP_WAIT_MAX_SECS")(&e))?;
    config = config
        .with_wait_limits(settings.wait_max_concurrent, settings.wait_max_per_user)
        .map_err(|e| invalid("MCP_WAIT_MAX_CONCURRENT")(&e))?
        .with_allowed_origins(settings.allowed_origins.iter().cloned())
        .map_err(|e| invalid("MCP_ALLOWED_ORIGINS")(&e))?;
    if let Some(url) = &settings.public_url {
        config = config
            .with_public_url(url)
            .map_err(|e| invalid("ORCH_PUBLIC_URL")(&e))?;
    }
    tracing::info!(
        tokens = settings.tokens.len(),
        allowed_hosts = %settings.allowed_hosts.join(","),
        web_url = settings.public_url.is_some(),
        wait_max_secs = settings.wait_max.as_secs(),
        wait_max_concurrent = settings.wait_max_concurrent,
        wait_max_per_user = settings.wait_max_per_user,
        allowed_origins = settings.allowed_origins.len(),
        "the MCP server is mounted at /mcp"
    );
    Ok(orch_surface_mcp::routes(Arc::clone(app), config))
}

/// The thread-tools endpoint's routes. The keys and hosts were validated when the configuration
/// was read; the crate checks the hosts again, and a failure is the same kind of error (exit 78),
/// not a panic.
#[cfg(feature = "surface-thread-tools")]
fn thread_tools_routes<P: orch_ports::Ports>(
    app: &Arc<App<P>>,
    cfg: &Config,
) -> Result<SurfaceRoutes, ConfigError> {
    // Only reachable with the surface mounted, which the configuration reads the settings for.
    let settings = cfg
        .thread_tools
        .as_ref()
        .ok_or(ConfigError::Missing("THREAD_TOOLS_SECRET"))?;
    let config = orch_surface_thread_tools::ThreadToolsConfig::new(
        settings.issuer.keys().clone(),
        settings.allowed_hosts.iter().cloned(),
    )
    .map_err(|e| ConfigError::Invalid {
        var: "THREAD_TOOLS_ALLOWED_HOSTS",
        reason: e.to_string(),
    })?;
    let config = with_relay(app, cfg, config)?;
    // `ask_agent` (ADR 0026): the addressed agent asks an agent the person mentioned. It is part of
    // the surface, not a feature of its own: it is offered only for a job in which the person
    // mentioned someone, and the limits are `asks` of the configuration.
    let config = config.with_provider(orch_surface_thread_tools::AskTools::new(Arc::clone(app)));
    tracing::info!(
        ask_max_depth = cfg.asks.depth,
        ask_max_per_job = cfg.asks.per_job,
        ask_max_running = cfg.asks.running,
        ask_timeout_secs = cfg.asks.timeout.as_secs(),
        "ask_agent is offered on the thread-tools endpoint"
    );
    // `request_upload` (ADR 0058): a slot for a file too large for the message. Added only where
    // `artifacts.upload` is configured; it is then listed to an agent whose live card lists
    // `uploads/v1`, and only while the store can presign.
    let config = if app.upload_settings().is_some() {
        tracing::info!(
            offered = app.upload_offer().is_some(),
            "request_upload is on the thread-tools endpoint"
        );
        config.with_provider(orch_surface_thread_tools::UploadTools::new(Arc::clone(app)))
    } else {
        config
    };
    // The window tools (ADR 0092, `windows-v1`) on the FAKE adapter: made-up frames, no network. It is
    // a build option for the dev stack and the tests (`window-fake`, off in the image that ships), until
    // a real adapter lands (slice 4); a deployment that wants windows with no adapter has none.
    #[cfg(feature = "window-fake")]
    let config = {
        tracing::warn!(
            "the window tools are on the FAKE adapter (the `window-fake` build): frames are made up"
        );
        config.with_provider(orch_surface_thread_tools::WindowTools::new(Arc::new(
            orch_window::testkit::FakeWindow::new(),
        )))
    };
    tracing::info!(
        allowed_hosts = %settings.allowed_hosts.join(","),
        "the thread-tools endpoint is mounted at {}",
        orch_surface_thread_tools::ROUTE
    );
    Ok(orch_surface_thread_tools::routes(Arc::clone(app), config))
}

/// The relay of the attached MCP servers (ADR 0024), a provider of the endpoint: the deployment's
/// `toolServers`, each with its endpoint (the URL and the credentials the configuration resolved),
/// called through the MCP client; and, when `userToolServers` is enabled (ADR 0046), the servers
/// people added themselves, through a second client that judges every connection with the egress
/// policy the broker was composed with. Nothing is added when no server is listed and the feature is
/// off.
#[cfg(feature = "tool-relay")]
fn with_relay<P: orch_ports::Ports>(
    app: &Arc<App<P>>,
    cfg: &Config,
    config: orch_surface_thread_tools::ThreadToolsConfig,
) -> Result<orch_surface_thread_tools::ThreadToolsConfig, ConfigError> {
    use orch_ports::UserToolPorts as _;

    let people = app.user_tools().mode().is_enabled();
    if cfg.tool_servers.is_empty() && !people {
        return Ok(config);
    }
    let invalid = |reason: String| ConfigError::Invalid {
        var: "toolServers",
        reason,
    };
    let servers = cfg
        .tool_servers
        .iter()
        .map(|info| {
            let endpoint = cfg
                .tool_endpoints
                .iter()
                .find(|e| e.id == info.id)
                .cloned()
                .ok_or_else(|| invalid(format!("the server {:?} has no endpoint", info.id)))?;
            Ok((info.clone(), endpoint))
        })
        .collect::<Result<Vec<_>, ConfigError>>()?;
    let client = orch_tools_mcp::McpToolClient::new().map_err(|e| invalid(e.to_string()))?;
    let mut relay = orch_surface_thread_tools::RelayTools::new(Arc::clone(app), client, servers)
        .map_err(|e| invalid(e.to_string()))?;
    if people {
        // a person's URL is a stranger's: the client judges the URL and the address of every
        // connection, with the policy the bundle exposes (the broker's own)
        let guarded = orch_tools_mcp::McpToolClient::guarded(app.user_tools().egress().clone())
            .map_err(|e| ConfigError::Invalid {
                var: "userToolServers",
                reason: e.to_string(),
            })?;
        relay = relay.with_user_servers(guarded);
        tracing::info!(
            "the MCP servers people added themselves are relayed on the thread-tools endpoint, \
             through a client that judges every connection"
        );
    }
    tracing::info!(
        servers = %cfg.tool_servers.iter().map(|s| s.id.as_str()).collect::<Vec<_>>().join(","),
        "the attached MCP servers are relayed on the thread-tools endpoint"
    );
    Ok(config.with_provider(relay))
}

/// Without the feature the servers a deployment lists can be attached and no agent can use them:
/// the operator is told once, at startup.
#[cfg(all(feature = "surface-thread-tools", not(feature = "tool-relay")))]
fn with_relay<P: orch_ports::Ports>(
    app: &Arc<App<P>>,
    cfg: &Config,
    config: orch_surface_thread_tools::ThreadToolsConfig,
) -> Result<orch_surface_thread_tools::ThreadToolsConfig, ConfigError> {
    use orch_ports::UserToolPorts as _;

    if !cfg.tool_servers.is_empty() {
        tracing::warn!(
            "toolServers are listed, but this build has no relay (Cargo feature `tool-relay`): attached servers give an agent no tools"
        );
    }
    if app.user_tools().mode().is_enabled() {
        tracing::warn!(
            "userToolServers is enabled, but this build has no relay (Cargo feature `tool-relay`): the servers people attach give an agent no tools"
        );
    }
    Ok(config)
}

/// The platform's registry type: the real one with the feature `registry-platform`, else a type
/// that exists and is never built (the registry is then always `None`).
#[cfg(feature = "registry-platform")]
type Platform = orch_registry_platform::PlatformRegistry;
#[cfg(not(feature = "registry-platform"))]
type Platform = FixedRegistry;

/// The agents a person can pick (ADR 0022): the deployment's own list, then the platform's
/// registry when `AGENT_REGISTRY_URL` is set. Static dispatch over both, one build either way.
type Registry = CompositeRegistry<FixedRegistry, Option<Platform>>;

type Stack = PortSet<
    PgStore,
    PgWakeup,
    Agents,
    SystemClock,
    UuidV7Ids,
    ConfiguredModel,
    Registry,
    ConfiguredAuth,
    ConfiguredArtifacts,
    ConfiguredUserTools,
    crate::config::ConfiguredSigner,
>;

/// The platform's registry client, when `AGENT_REGISTRY_URL` is set.
#[cfg(feature = "registry-platform")]
fn platform_registry(cfg: &Config) -> Result<Option<Platform>, ConfigError> {
    use orch_registry_platform::{BuildError, PlatformConfig, PlatformRegistry};

    let Some(settings) = &cfg.registry else {
        return Ok(None);
    };
    let mut client = PlatformConfig::new(settings.url.clone())
        .with_timeout(settings.timeout)
        .with_max_age(settings.max_age);
    if let Some(token) = &settings.token {
        client = client.with_token(token.clone());
    }
    if let Some(token) = &settings.agent_token {
        client = client.with_agent_token(token.clone());
    }
    if settings.url.starts_with("http://")
        && (settings.token.is_some() || settings.agent_token.is_some())
    {
        tracing::warn!("a bearer token is sent to the agent registry over plain http");
    }
    let registry = PlatformRegistry::new(client).map_err(|e| ConfigError::Invalid {
        var: match e {
            BuildError::BadToken("agent") => "AGENT_REGISTRY_AGENT_TOKEN",
            BuildError::BadToken(_) => "AGENT_REGISTRY_TOKEN",
            BuildError::BadUrl | BuildError::Http(_) => "AGENT_REGISTRY_URL",
        },
        reason: e.to_string(),
    })?;
    tracing::info!(
        agents_file = cfg.agents.len(),
        timeout_secs = settings.timeout.as_secs(),
        max_age_secs = settings.max_age.as_secs(),
        "the agent registry of the platform is read live beside AGENTS_FILE"
    );
    Ok(Some(registry))
}

/// Without the feature there is no registry (a URL for one was refused when the configuration
/// was read).
#[cfg(not(feature = "registry-platform"))]
fn platform_registry(_cfg: &Config) -> Result<Option<Platform>, ConfigError> {
    Ok(None)
}

/// The A2A client's configuration: the defaults, and the issuer of the thread-tools grants when the
/// keys and the URL are set (every role has them: the worker sends, the control plane serves).
fn a2a_config(cfg: &Config) -> A2aConfig {
    #[allow(unused_mut)]
    let mut a2a = A2aConfig::default();
    #[cfg(feature = "surface-thread-tools")]
    if let Some(settings) = &cfg.thread_tools {
        tracing::info!(
            url = settings.issuer.base_url(),
            ttl_secs = settings.issuer.ttl().as_secs(),
            keys = ?settings.issuer.keys(),
            "agents that list thread-tools/v1 are given a grant"
        );
        a2a.thread_tools = Some(Arc::clone(&settings.issuer));
        // The endpoint the grants open offers `ask_agent` (see `thread_tools_routes`), so an agent
        // that lists `mentions/v1` and `thread-tools/v1` is told it may coordinate the agents the
        // person mentioned with it.
        a2a.asks = true;
    }
    // A `url` part of an agent's artifact is read only from the hosts the operator listed, and only
    // where there is a store to keep it in (ADR 0032).
    if let Some(artifacts) = cfg.artifacts.as_ref().filter(|a| !a.fetch_hosts.is_empty()) {
        tracing::info!(
            hosts = ?artifacts.fetch_hosts,
            "an agent's url parts are fetched from these hosts"
        );
        a2a.fetch_files = Some(FileFetch::new(
            artifacts.fetch_hosts.clone(),
            artifacts.max_file_bytes,
        ));
    }
    let _ = cfg;
    a2a
}

/// What every role needs, built once by [`setup`].
struct Shared {
    /// Kept to close the pool at the very end.
    store: PgStore,
    app: Arc<App<Stack>>,
    /// The local agents (`transport: local`), when `AGENTS_FILE` lists any.
    local: Option<Local>,
}

/// Connects, migrates and builds the [`App`] every role runs on.
async fn setup(cfg: &Config) -> anyhow::Result<Shared> {
    // `0` is no bound, as `database.statementTimeoutMs` says it.
    let statement_timeout = (cfg.database_statement_timeout_ms > 0)
        .then(|| Duration::from_millis(cfg.database_statement_timeout_ms));
    let store = PgStore::connect_with_settings(
        &cfg.database_url,
        &cfg.database_pool_settings(),
        statement_timeout,
    )
    .await
    .context("cannot connect to Postgres (DATABASE_URL)")?;
    // Idempotent and serialised by the migrator's advisory lock (sqlx's, taken by orch-pg-migrate):
    // every replica may run it at boot. That lock is a session lock, so with a pooler in front
    // (`database.directUrl`) the migrations run on a connection of the database itself, and so does
    // the `LISTEN` of the wakeup: both need a session that a transaction-mode pooler cannot keep.
    // Everything else uses the pool.
    match cfg.database_direct_url.as_deref() {
        Some(direct) => {
            tracing::info!(
                "database.directUrl is set: the migrations and the LISTEN connection use it, \
                 everything else database.url"
            );
            PgStore::migrate_direct(direct)
                .await
                .context("cannot apply the database migrations (database.directUrl)")?;
        }
        None => store
            .migrate()
            .await
            .context("cannot apply the database migrations")?,
    }
    tracing::info!("database migrations applied");
    // Threads the search index has not been through are not found until a message or the backfill indexes
    // them: say so once, with the command to run (one capped count, at startup).
    crate::search::warn_when_unindexed(&store).await;

    let pool = store.pool().clone();
    let wakeup = match cfg.database_direct_url.as_deref() {
        Some(direct) => PgWakeup::start_direct(pool, direct)
            .context("cannot start the wakeup listener (database.directUrl)")?,
        None => PgWakeup::start(pool),
    };
    if !wakeup.wait_listening(LISTEN_ATTACH_TIMEOUT).await {
        tracing::warn!("the wakeup listener is not attached yet; falling back to polling");
    }

    let a2a = A2aAgentClient::new(a2a_config(cfg)).context("cannot build the A2A client")?;
    // The prompt statement of the cloud path (ADR 0087): the signer `promptStatement` selected,
    // built at startup from its key and chain, and the `aud` it signs for. A file with no
    // `promptStatement` (or one built without `prompt-signer-static`, which the file's rules
    // refuse) hands the client nothing, and every message is today's.
    let a2a = match (cfg.prompt_signer.as_signer(), &cfg.prompt_statement_aud) {
        (Some(signer), Some(aud)) => {
            tracing::info!(
                aud = %aud,
                "prompt statements are signed for the model gateway (promptStatement, ADR 0087)"
            );
            a2a.with_prompt_signer(Some(signer))
                .with_statement_aud(aud.clone())
        }
        _ => a2a,
    };
    // After the orchestrator's own migrations, before the app: every role creates the local
    // agents' journal too (idempotent, and serialised by its own advisory lock).
    let local = Local::start(cfg).await?;
    let agents = local::compose(a2a, local.as_ref());
    for agent in &cfg.agents {
        let e = &agent.endpoint;
        match &e.transport {
            AgentTransport::A2a { card_url, bearer }
                if bearer.is_some() && card_url.starts_with("http://") =>
            {
                tracing::warn!(agent = %e.id, "a bearer token is sent to this agent over plain http");
            }
            AgentTransport::A2a { .. } | AgentTransport::Local { .. } => {}
        }
    }
    let auth = ConfiguredAuth::build(cfg)?;
    if cfg.role.runs_control_plane() {
        tracing::info!(mode = auth.describe(), "requests are authenticated");
        if let Some(user) = &cfg.auth_dev_user {
            tracing::warn!(
                %user,
                "AUTH_DEV_USER is set: requests without X-Auth-Request-Email are served as this user. \
                 Never use this in production."
            );
        }
        if cfg.auth.mode.reads_header() {
            tracing::warn!(
                mode = cfg.auth.mode.as_str(),
                "X-Auth-Request-Email is trusted: this is safe only behind a proxy that strips the \
                 copies a client sends; auth.mode jwt validates tokens instead (ADR 0033)"
            );
        }
        // The loopback listener with no authenticator (ADR 0099 decision 6): say it plainly, with
        // the address, so an operator never mistakes it for a deployment.
        if cfg.auth.mode.is_unauthenticated() {
            tracing::warn!(
                addr = %cfg.listen_addr,
                "auth.mode internal has no authenticator: every request on this loopback listener \
                 is the one local user. Never bind another address (ADR 0099)"
            );
        }
        // Only a control plane serves downloads.
        if let Some(artifacts) = &cfg.artifacts {
            artifacts.warn_about_redirect();
        }
    }

    // The database is migrated and reachable by now, so the app starts ready.
    let directory = AgentDirectory::new(cfg.agents.clone()).with_aliases(cfg.agent_aliases.clone());
    let platform = platform_registry(cfg)?;
    // Every role: a worker keeps the files an agent hands over, the control plane serves them.
    let artifacts = ConfiguredArtifacts::build(cfg.artifacts.as_ref())
        .await
        .map_err(ConfigError::Artifacts)?;
    // People's own MCP servers (ADR 0046): built only when `userToolServers.enabled`, and only by a
    // process that serves routes (`all`, `control-plane`): the API and the thread-tools endpoint are
    // where they are used, and a worker opens nothing for them. The ports are held by the application
    // and no route uses them yet.
    let user_tools = crate::user_tools::build_for_role(
        cfg.role,
        cfg.user_tools.as_ref(),
        &cfg.database_url,
        cfg.database_direct_url.as_deref(),
        &store,
    )
    .await?;
    // A person's own agents (ANR-806): built from the file here, so that a bad `provisioner` section
    // stops the process at startup (78) and not at a person's first message, and handed to the
    // application, whose message path makes or resumes the agent before it dispatches.
    #[cfg_attr(not(feature = "provisioner-platform"), allow(unused_mut))]
    let mut app_config = cfg.app_config();
    #[cfg(feature = "provisioner-platform")]
    if let Some(settings) = &cfg.provisioner {
        app_config.provisioning = Some(crate::provisioner::provisioning(settings)?);
    }
    let app: Arc<App<Stack>> = Arc::new(
        App::new(
            PortSet {
                artifacts,
                user_tools,
                store: store.clone(),
                wakeup,
                agents,
                clock: SystemClock,
                ids: UuidV7Ids,
                model: ConfiguredModel::build(&cfg.models)
                    .context("cannot build the model endpoints (models.endpoints)")?,
                auth,
                registry: CompositeRegistry::new(directory.fixed_registry(), platform),
                // The prompt signer the file selected, if any (ADR 0087): ANR-1431 is its first
                // user, and nothing reads it yet.
                prompt_signer: cfg.prompt_signer.clone(),
            },
            directory,
            app_config,
        )
        .map_err(|e| ConfigError::Gate {
            context: "the verification gate",
            reason: e.to_string(),
        })?,
    );
    let pools = store.pool().clone();
    app.set_pool_probe(Arc::new(move || {
        let s = pools.stats();
        vec![orch_app::PoolReading {
            pool: "thread-store",
            max: s.max,
            in_use: s.in_use(),
            idle: s.idle,
            waiting: s.waiting,
        }]
    }));
    Ok(Shared { store, app, local })
}

/// Binds the listen address. Every role needs it: a control plane serves its API there, a worker
/// serves its probes. Returns the listener and the address it actually holds (a port of `0` is the
/// operating system's choice).
async fn listen(cfg: &Config) -> anyhow::Result<(TcpListener, SocketAddr)> {
    let listener = TcpListener::bind(cfg.listen_addr)
        .await
        .map_err(|source| Fatal::Listen {
            addr: cfg.listen_addr,
            source,
        })?;
    let bound = listener.local_addr().context("listener address")?;
    let surfaces = if cfg.role.runs_control_plane() {
        cfg.surfaces
            .iter()
            .map(|s| s.name())
            .collect::<Vec<_>>()
            .join(",")
    } else {
        String::new()
    };
    tracing::info!(
        addr = %bound,
        agents = cfg.agents.len(),
        surfaces = %surfaces,
        "orchestrator listening"
    );
    Ok((listener, bound))
}

/// The internal listener of the broker's run routes and its router (ADR 0084 decision 5), when the
/// configuration has `server.internal` and this role serves routes: the broker's three run routes
/// and **nothing else** — no surface, no health, no edge route. `None` without the section, and for
/// a role that serves no routes (a worker that shares the file binds nothing).
async fn run_routes(
    cfg: &Config,
    store: &PgStore,
) -> anyhow::Result<Option<(TcpListener, Router)>> {
    let Some(settings) = cfg.internal.as_ref() else {
        return Ok(None);
    };
    if !cfg.role.runs_control_plane() {
        return Ok(None);
    }
    let listener = TcpListener::bind(settings.listen)
        .await
        .map_err(|source| Fatal::Listen {
            addr: settings.listen,
            source,
        })?;
    tracing::info!(
        addr = %listener.local_addr().context("internal listener address")?,
        agents = settings.agent_tokens.len(),
        meter = settings.meter_token.is_some(),
        injector = settings.injector_token.is_some(),
        "the run routes listen"
    );
    let tokens = run_route_tokens(settings);
    let leases = RunLeaseBroker::new(
        PgRunBindings::from_pool(store.pool().clone()),
        ConfiguredCredentials::build(&cfg.models),
    )
    .with_tombstone_retention(tombstone_retention(settings));
    let router = orch_credential_broker::router(Arc::new(leases), Arc::new(tokens));
    Ok(Some((listener, router)))
}

/// Who may call the run routes: the orchestrator, each agent, when the deployment runs the
/// model-credential injector, the injector (`server.internal.injector`, ADR 0084 decision 2), and,
/// when it runs the operator's meter, the meter (ADR 0108; the configuration only reads its token
/// under `auth.jwt.userClaim: sub`). Without the injector's token no caller presents as
/// `RunCaller::Injector` and its every lease lookup is a `401`.
fn run_route_tokens(settings: &crate::config::InternalSettings) -> SharedTokens {
    let agents = settings
        .agent_tokens
        .iter()
        .map(|(agent, token)| (token.expose_secret().to_owned(), agent.clone()));
    let tokens = SharedTokens::new(settings.orchestrator_token.expose_secret(), agents);
    let tokens = match &settings.injector_token {
        Some(injector) => tokens.with_injector(injector.expose_secret()),
        None => tokens,
    };
    match &settings.meter_token {
        Some(meter) => tokens.with_meter(meter.expose_secret()),
        None => tokens,
    }
}

/// How long an ended run's person is kept for the meter (ADR 0108 decision 6): the default bound when
/// the deployment runs a meter, and **nothing** otherwise, so that where no caller can read it no
/// person's id outlives the run.
fn tombstone_retention(settings: &crate::config::InternalSettings) -> Duration {
    if settings.meter_token.is_some() {
        orch_ports::ACCOUNT_TOMBSTONE
    } else {
        Duration::ZERO
    }
}

/// The `Host` values an **unauthenticated** listener accepts (ADR 0099 decision 6): the address it
/// was bound to, and the loopback names of its port. A browser on this machine reaches
/// `127.0.0.1` from a page of a foreign origin through DNS rebinding, so the loopback socket is
/// not a credential on its own; what such a page cannot send is the `Host` the person's own client
/// sends. `None` in every mode that authenticates: there a credential is refused or accepted on
/// its own, and the guard would only refuse a deployment's own proxy (whose `Host` is the public
/// name).
fn host_authorities(cfg: &Config, bound: SocketAddr) -> Option<Vec<String>> {
    if !cfg.auth.mode.is_unauthenticated() {
        return None;
    }
    let port = bound.port();
    let mut authorities = vec![bound.to_string()];
    for name in ["127.0.0.1", "[::1]", "localhost"] {
        let authority = format!("{name}:{port}");
        if !authorities.contains(&authority) {
            authorities.push(authority);
        }
    }
    Some(authorities)
}

/// The control plane's router over `app`: health, the resource API and the configured surfaces.
/// `bound` is the address the listener holds (`server.listen` with the port the operating system
/// chose, when the file says `0`), which the `Host` guard of an unauthenticated listener names.
fn control_plane_router(
    cfg: &Config,
    app: &Arc<App<Stack>>,
    bound: SocketAddr,
) -> Result<Router, ConfigError> {
    // What the web signs in with (ADR 0054): the issuer is the one the tokens say, `auth.jwt.issuer`.
    let browser_auth = match (&cfg.auth.browser, &cfg.auth.jwt) {
        (Some(browser), Some(jwt)) => Some(orch_api::BrowserAuth {
            issuer: jwt.issuer.clone(),
            client_id: browser.client_id.clone(),
            scope: browser.scope.clone(),
        }),
        _ => None,
    };
    // The orchestrator's own OAuth client, served where the file says its identifier is (ADR 0046,
    // slice 4c): only where credentials are kept, since nothing else would send an authorization
    // server to fetch it.
    let client_metadata = cfg
        .user_tools
        .as_ref()
        .map(crate::user_tools::UserToolsSettings::client_metadata)
        .transpose()
        .map_err(|reason| ConfigError::Document(vec![reason]))?
        .flatten();
    if let Some(document) = &client_metadata {
        tracing::info!(
            path = document.path(),
            "the Client ID Metadata Document of the OAuth client is served (userToolServers.oauth.clientMetadataUrl)"
        );
    }
    let api = ApiConfig {
        public_limits: Some(cfg.public_limits),
        browser_auth,
        cors_allowed_origins: cfg.cors_allowed_origins.clone(),
        min_client_version: cfg
            .min_client_version
            .as_deref()
            .map(|v| {
                v.parse().map_err(
                    |e: orch_api::client_version::NotAVersion| ConfigError::Invalid {
                        var: "server.minClientVersion",
                        reason: e.to_string(),
                    },
                )
            })
            .transpose()?,
        client_metadata,
        // the same list and origin the AG-UI surface is given (ADR 0087): `startChildSession`
        // asks the list and keeps the claims `server.publicOrigin` gives them an `aud` for
        signing_clients: cfg.auth.signing_clients.clone(),
        public_origin: cfg.public_origin.as_deref().map(Arc::from),
        // the guard of a listener that authenticates nobody (ADR 0099 decision 6): `None` in
        // every mode that authenticates, so those are byte for byte what they were
        host_authorities: host_authorities(cfg, bound),
        ..ApiConfig::default()
    };
    // Public sharing needs the rate limit of the public routes (ADR 0040, section 10): the order
    // the owner asked for, the limit before `public`, is enforced here and not only by care.
    api.check(app)
        .map_err(|e| ConfigError::Document(vec![format!("sharing.mode: {e}")]))?;
    if cfg.surfaces.is_empty() {
        tracing::warn!(
            "no interaction surface is mounted: only the resource API and health are served"
        );
    }
    let surfaces = cfg
        .surfaces
        .iter()
        .map(|&surface| surface_routes(surface, app, api.sse_keepalive, api.sse_lifetime, cfg))
        .collect::<Result<Vec<_>, _>>()?;
    Ok(orch_api::router_with_surfaces(
        Arc::clone(app),
        api,
        surfaces,
    ))
}

/// Serves `router` on `listener` until `stop` is cancelled, then drains its connections.
async fn serve(
    listener: TcpListener,
    router: Router,
    stop: CancellationToken,
) -> Result<(), BoxError> {
    axum::serve(listener, router)
        .with_graceful_shutdown(stop.cancelled_owned())
        .await
        .map_err(|e| Box::new(e) as BoxError)
}

/// The worker's dispatcher over `app`. It runs until its token is cancelled, then stops its
/// workers and releases their leases. The broker that binds each run comes from the configuration
/// (ADR 0084): [`ConfiguredRunBindings::Off`] when no URL is set, so nothing is bound.
fn dispatcher(
    cfg: &Config,
    app: &Arc<App<Stack>>,
) -> Result<Arc<Dispatcher<Stack, ConfiguredRunBindings>>, ConfigError> {
    let run_bindings = ConfiguredRunBindings::build(cfg.run_binding.as_ref())?;
    Ok(Dispatcher::with_run_bindings(
        Arc::clone(app),
        dispatcher_config(cfg),
        cfg.instance_id.clone(),
        run_bindings,
    ))
}

/// The dispatcher's settings from the configuration: the slots, the order a claim takes the due rows
/// in (`dispatcher.order`, ADR 0066), the lease and the heartbeat that renews it.
pub(crate) fn dispatcher_config(cfg: &Config) -> DispatcherConfig {
    DispatcherConfig {
        concurrency: cfg.dispatcher_concurrency,
        order: cfg.dispatcher_order,
        lease: cfg.outbox_lease,
        heartbeat: cfg.outbox_lease / 3,
        verify_watch: cfg.verifier_watch,
        ..DispatcherConfig::default()
    }
}

/// The worker's inbox worker over `app`: it applies the timers that came due and the reports
/// that webhooks stored. It runs until its token is cancelled, then releases its leases.
fn inbox_worker(cfg: &Config, app: &Arc<App<Stack>>) -> Arc<InboxWorker<Stack>> {
    InboxWorker::new(Arc::clone(app), cfg.inbox.clone(), cfg.instance_id.clone())
}

/// The worker's purge sweep over `app`: it erases the files of the threads that were deleted and
/// whose inline purge did not finish (ADR 0043). It runs until its token is cancelled.
fn purge_worker(cfg: &Config, app: &Arc<App<Stack>>) -> Arc<PurgeWorker<Stack>> {
    PurgeWorker::new(
        Arc::clone(app),
        PurgeConfig::default(),
        cfg.instance_id.clone(),
    )
}

/// The worker's usage retention sweep over `app`: it removes the months of the usage ledger older than
/// `usage.retentionMonths`, once at start and then every hour (ADR 0065). It runs until its token is
/// cancelled.
fn usage_sweep_worker(app: &Arc<App<Stack>>) -> Arc<UsageSweepWorker<Stack>> {
    UsageSweepWorker::new(Arc::clone(app), UsageSweepConfig::default())
}

/// The worker's thread retention sweep over `app`: it erases the threads idle for longer than
/// `retention.threads.days`, once at start and then every hour.
fn thread_sweep_worker(app: &Arc<App<Stack>>) -> Arc<orch_app::ThreadSweepWorker<Stack>> {
    orch_app::ThreadSweepWorker::new(Arc::clone(app), orch_app::ThreadSweepConfig::default())
}

/// Marks the process as stopping: `/healthz` and `/readyz` turn 503 and open event streams end
/// once caught up, so clients reconnect elsewhere. Idempotent.
fn mark_stopping(app: &App<Stack>) {
    app.set_shutting_down();
    app.set_ready(false);
}

/// Calls [`mark_stopping`] when dropped. A component holds one, so a component that ends or
/// fails on its own (and is dropped, aborted or unwound) marks the process as stopping before
/// the supervisor begins to stop the others.
struct MarkStopping(Arc<App<Stack>>);

impl Drop for MarkStopping {
    fn drop(&mut self) {
        mark_stopping(&self.0);
    }
}

/// Connects, migrates and runs the components of `cfg.role` until `shutdown` resolves or one of
/// them ends on its own (then the result is an error, so the process exits non-zero and is
/// restarted), then stops gracefully:
///
/// 1. `/healthz` and `/readyz` turn 503 (see [`mark_stopping`]);
/// 2. the control plane is drained, then the workers are stopped, each for at most
///    `cfg.shutdown_grace` and aborted after that (the dispatcher and the inbox worker
///    release their leases as they stop); this is the `Host` stop order, and the server always goes first;
/// 3. the pool closes last.
///
/// | role | components |
/// |---|---|
/// | `all` | the HTTP server (control plane), the dispatcher, the inbox worker, the purge sweep, the usage retention sweep and the local agents' worker (workers) |
/// | `control-plane` | the HTTP server; no dispatcher, no inbox worker, no purge sweep, no usage retention sweep, no local agents' worker |
/// | `worker` | the dispatcher, the inbox worker, the purge sweep, the usage retention sweep, the local agents' worker, and the health-only router on `LISTEN_ADDR` |
///
/// The local agents' worker exists only in a build with the feature `agent-local`, and only
/// when `AGENTS_FILE` lists a `transport: local` agent (see [`crate::local`]).
pub async fn run(cfg: Config, shutdown: impl Future<Output = ()>) -> anyhow::Result<()> {
    install_crypto_provider();

    let Shared { store, app, local } = setup(&cfg).await?;

    // Arm the shutdown signal before the address is bound. A future that waits for SIGTERM installs
    // its handler the first time it is polled, and the host polls `shutdown` only once every
    // component has started: a SIGTERM that arrived after the server answered and before that first
    // poll would take the default action and end the process by the signal, with no drain and no
    // "shutting down". From the line `orchestrator listening` on, a SIGTERM is a graceful stop. (One
    // that arrives during `setup`, which can wait for a database for 30 s, still ends the process at
    // once: nothing is served yet, so there is nothing to drain.)
    let mut shutdown = Box::pin(shutdown);
    let early = std::future::poll_fn(|cx| std::task::Poll::Ready(shutdown.as_mut().poll(cx))).await;
    let shutdown = async move {
        if early.is_pending() {
            shutdown.await;
        }
    };

    // Bind and build everything that can fail before any component starts.
    let (listener, bound) = listen(&cfg).await?;
    // The broker's run routes on their own port, when the configuration has one (ADR 0084
    // decision 5). Bound here, with everything else that can fail, before any component starts.
    let run_routes = run_routes(&cfg, &store).await?;
    let grace = Some(cfg.shutdown_grace);
    let host = Host::new(cfg.role)
        .control_plane_drain(grace)
        .worker_grace(grace);

    // Only a worker-only process runs the probes-only server; it is ended by the dispatcher
    // (see below), through this token.
    let probes_stop = CancellationToken::new();
    let host = if cfg.role.runs_control_plane() {
        let router = control_plane_router(&cfg, &app, bound)?;
        let mark = MarkStopping(Arc::clone(&app));
        host.control_plane("the HTTP server", move |stop| async move {
            let _mark = mark;
            serve(listener, router, stop).await
        })
    } else {
        // The health router is a worker-tier component, so the host would cancel it together
        // with the dispatcher. It ignores that token and outlives the dispatcher instead: the
        // dispatcher cancels `probes_stop` as it ends, so probes answer (503) for the whole
        // drain and a liveness probe cannot kill a worker that is draining.
        let router = orch_api::health_router(Arc::clone(&app));
        let mark = MarkStopping(Arc::clone(&app));
        let stop = probes_stop.clone();
        host.worker("the health router", move |_host_stop| async move {
            let _mark = mark;
            serve(listener, router, stop).await
        })
    };

    // The run routes drain with the control plane: they are a route, and the host drains them
    // before the workers. A process that serves no routes never has one (`run_routes` is `None`).
    let host = match run_routes {
        Some((listener, router)) => host.control_plane("the run routes", move |stop| async move {
            serve(listener, router, stop).await
        }),
        None => host,
    };

    let dispatcher = dispatcher(&cfg, &app)?;
    let mark = MarkStopping(Arc::clone(&app));
    let ready_when_started = (!cfg.role.runs_control_plane()).then(|| Arc::clone(&app));
    if ready_when_started.is_some() {
        // A worker is ready once the store is reachable (`/readyz` pings it) and its dispatcher
        // has started. The other roles start ready: the database is migrated and reachable.
        app.set_ready(false);
    }
    let probes_open = probes_stop.drop_guard();
    let host = host.worker("the dispatcher", move |stop| async move {
        let _mark = mark;
        // Dropped when the dispatcher ends, fails or is aborted: that ends the probes server.
        let _probes_open = probes_open;
        if let Some(app) = ready_when_started {
            app.set_ready(true);
        }
        dispatcher.run(stop).await;
        Ok(())
    });

    let inbox = inbox_worker(&cfg, &app);
    let mark = MarkStopping(Arc::clone(&app));
    let host = host.worker("the inbox worker", move |stop| async move {
        let _mark = mark;
        inbox.run(stop).await;
        Ok(())
    });

    let purge = purge_worker(&cfg, &app);
    let mark = MarkStopping(Arc::clone(&app));
    let host = host.worker("the purge sweep", move |stop| async move {
        let _mark = mark;
        purge.run(stop).await;
        Ok(())
    });

    let usage_sweep = usage_sweep_worker(&app);
    let mark = MarkStopping(Arc::clone(&app));
    let host = host.worker("the usage retention sweep", move |stop| async move {
        let _mark = mark;
        usage_sweep.run(stop).await;
        Ok(())
    });

    let thread_sweep = thread_sweep_worker(&app);
    let mark = MarkStopping(Arc::clone(&app));
    let host = host.worker("the thread retention sweep", move |stop| async move {
        let _mark = mark;
        thread_sweep.run(stop).await;
        Ok(())
    });

    // The local agents' worker (roles that run workers) steps runs beside the dispatcher.
    let host = match &local {
        Some(local) => local.register(host),
        None => host,
    };

    let stopping = Arc::clone(&app);
    let outcome = host
        .run(async move {
            shutdown.await;
            tracing::info!("shutting down");
            mark_stopping(&stopping);
        })
        .await;
    if let Some(local) = local {
        local.close().await;
    }
    store.pool().close().await;
    tracing::info!("stopped");
    outcome.map_err(Into::into)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use std::collections::BTreeMap;

    use axum::http::{HeaderMap, HeaderValue, header};
    use orch_core::AgentId;
    use orch_credential_broker::RunCallerAuth as _;
    use orch_ports::RunCaller;
    use secrecy::SecretString;

    use super::{run_route_tokens, tombstone_retention};
    use crate::config::InternalSettings;

    fn settings(meter: Option<&str>) -> InternalSettings {
        settings_with(meter, None)
    }

    fn settings_with(meter: Option<&str>, injector: Option<&str>) -> InternalSettings {
        InternalSettings {
            listen: "127.0.0.1:0".parse().unwrap(),
            orchestrator_token: SecretString::from("orchestrator-token".to_owned()),
            agent_tokens: BTreeMap::from([(
                AgentId::new("coder"),
                SecretString::from("coder-token".to_owned()),
            )]),
            meter_token: meter.map(|token| SecretString::from(token.to_owned())),
            injector_token: injector.map(|token| SecretString::from(token.to_owned())),
        }
    }

    fn bearer(token: &str) -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert(
            header::AUTHORIZATION,
            HeaderValue::from_str(&format!("Bearer {token}")).unwrap(),
        );
        headers
    }

    #[test]
    fn the_configured_meter_token_is_the_meter_and_nobody_else() {
        let tokens = run_route_tokens(&settings(Some("meter-token")));
        assert_eq!(
            tokens.caller(&bearer("meter-token")),
            Some(RunCaller::Meter)
        );
        assert_eq!(
            tokens.caller(&bearer("orchestrator-token")),
            Some(RunCaller::Orchestrator)
        );
        assert_eq!(
            tokens.caller(&bearer("coder-token")),
            Some(RunCaller::Agent(AgentId::new("coder")))
        );
        assert_eq!(tokens.caller(&bearer("other")), None);
    }

    #[test]
    fn the_configured_injector_token_is_the_injector_and_nobody_else() {
        let tokens = run_route_tokens(&settings_with(Some("meter-token"), Some("injector-token")));
        assert_eq!(
            tokens.caller(&bearer("injector-token")),
            Some(RunCaller::Injector)
        );
        assert_eq!(
            tokens.caller(&bearer("meter-token")),
            Some(RunCaller::Meter)
        );
        assert_eq!(
            tokens.caller(&bearer("coder-token")),
            Some(RunCaller::Agent(AgentId::new("coder")))
        );
    }

    #[test]
    fn without_an_injector_token_nobody_is_the_injector() {
        let tokens = run_route_tokens(&settings(None));
        assert_eq!(tokens.caller(&bearer("injector-token")), None);
    }

    #[test]
    fn without_a_meter_token_nobody_is_the_meter() {
        let tokens = run_route_tokens(&settings(None));
        assert_eq!(tokens.caller(&bearer("meter-token")), None);
    }

    #[test]
    fn a_tombstone_is_kept_only_where_a_meter_can_read_it() {
        assert_eq!(
            tombstone_retention(&settings(Some("meter-token"))),
            orch_ports::ACCOUNT_TOMBSTONE,
            "with a meter: the default bound"
        );
        assert_eq!(
            tombstone_retention(&settings(None)),
            std::time::Duration::ZERO,
            "with no meter: nothing is kept, as before ADR 0108"
        );
    }
}
