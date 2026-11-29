//! The HTTP edge of the orchestrator over [`orch_app::App`]: authentication through the
//! `Authenticator` port, RFC 9457 problems, the resource API (agents, thread list and details, export, cancel, fork, branches) and health, in
//! `docs/api/chat-api.yaml`.
//!
//! Interaction surfaces (AG-UI, MCP) are separate crates. Each builds [`SurfaceRoutes`], and
//! [`router_with_surfaces`] mounts them behind the same identity layer, so a surface cannot forget
//! authentication. The one exception is a [machine route](SurfaceRoutes::machine): a route for a
//! caller that has no oauth2-proxy cookie (an MCP client with a bearer token), which the surface
//! guards itself.
//!
//! Identity is whatever the application's `Authenticator` ([ADR 0033]) makes of the request's
//! credentials: the `Authorization: Bearer` token, and the `X-Auth-Request-Email` header
//! oauth2-proxy sets. Requests it does not authenticate are refused everywhere except `/healthz`,
//! `/readyz` and `/metrics` (fail closed): 401, with `WWW-Authenticate: Bearer` when a bearer token
//! is a credential it reads, or 503 when it cannot tell (the token issuer's keys cannot be
//! fetched). `/readyz` is 503 while it cannot authenticate. **The identity header is only
//! trustworthy behind a proxy that strips client-supplied copies.**
//!
//! [ADR 0033]: ../../../docs/decisions/0033-the-orchestrator-is-an-oauth2-resource-server.md

mod artifacts;
mod attachments;
mod auth;
mod authorize_limit;
mod cbor;
pub mod client_version;
pub mod cors;
mod export;
mod extract;
mod host;
pub mod limiter;
mod metrics;
mod oauth;
pub mod openapi;
mod problem;
mod prompt_signature;
mod prompts;
mod public_auth;
mod routes;
mod search;
mod shared;
pub mod sse;
mod teams;
pub mod trace;
mod usage;
mod user_tools;

use std::sync::Arc;
use std::time::Duration;

use std::convert::Infallible;

use axum::Router;
use axum::extract::{DefaultBodyLimit, Request};
use axum::middleware::from_fn_with_state;
use axum::response::IntoResponse;
use axum::routing::Route;
use axum::routing::{get, patch, post, put};
use orch_app::App;
use orch_ports::Ports;
use tower::{Layer, Service};
use tower_http::request_id::{MakeRequestUuid, PropagateRequestIdLayer, SetRequestIdLayer};
use tower_http::timeout::TimeoutLayer;
use tower_http::trace::TraceLayer;

use crate::limiter::PublicLimiter;

pub use artifacts::{
    CACHE_CONTROL as ARTIFACT_CACHE_CONTROL,
    CONTENT_SECURITY_POLICY as ARTIFACT_CONTENT_SECURITY_POLICY, MAX_SVG_INLINE_BYTES,
};
pub use auth::IDENTITY_HEADER;
pub use authorize_limit::{AuthorizeLimiter, AuthorizeLimits, MAX_PEOPLE};
pub use export::{
    FORMAT as EXPORT_FORMAT, ORCHESTRATOR_REVISION, UNKNOWN as UNKNOWN_BUILD,
    VERSION as EXPORT_VERSION,
};
pub use extract::{ApiJson, ApiQuery};
pub use host::is_host_authority;
pub use limiter::{FAILURE_EXTRA, Limited, LinkKey, PublicAccess, PublicLimits, StreamPermit};
pub use oauth::{
    CALLBACK_PATH as OAUTH_CALLBACK_PATH, ClientMetadata, ClientMetadataError,
    RESERVED_PATHS as CLIENT_METADATA_RESERVED_PATHS,
};
pub use orch_prompt_statement::Received;
pub use problem::{ApiError, Problem};
pub use prompt_signature::{check_prompt_signature, prompt_claims};
pub use public_auth::BrowserAuth;
pub use routes::parse_thread_id;
pub use shared::too_many_streams;

/// Everything configurable about the router.
#[derive(Debug, Clone)]
pub struct ApiConfig {
    /// Interval of the SSE `: keepalive` comment (15 s per the contract; shorter in tests).
    /// Not used by the resource API itself: surfaces read it and pass it to their streams.
    pub sse_keepalive: Duration,
    /// How long an SSE stream stays open before it ends and the client reopens it with
    /// `Last-Event-ID` (60 s, the contract's lifetime per ADR 0082; shorter in tests). The budget
    /// of a stream is the shortest of this, the credential's expiry plus its leeway, and
    /// [`MAX_STREAM`](sse::MAX_STREAM). Not used by the resource API itself: surfaces read it and
    /// pass it to their streams, like [`sse_keepalive`](Self::sse_keepalive).
    pub sse_lifetime: Duration,
    /// Request timeout for everything except the SSE stream.
    pub request_timeout: Duration,
    /// The rate limit of the public routes (ADR 0040, section 10): `Some` builds the limiter, and
    /// the default is the ADR's starting numbers. `None` builds none, and the public routes then
    /// answer the uniform 404 to everything: **public sharing fails closed without a limiter**,
    /// and [`ApiConfig::check`] refuses a `sharing.mode: public` that has none, so the order the
    /// owner asked for (the limit before `public`) is enforced by the code.
    pub public_limits: Option<PublicLimits>,
    /// What a browser signs in with, served at `GET /api/public/auth` (ADR 0054, decision 7):
    /// `Some` when `auth.browser` is configured, and the route is a 404 otherwise.
    pub browser_auth: Option<BrowserAuth>,
    /// The origins whose pages may call every route from their own origin (CORS, ADR 0047): the
    /// desktop and mobile apps. Empty (the default): no CORS header is sent and a browser refuses
    /// every cross-origin call. See [`cors`] for what is allowed; credentials never are.
    pub cors_allowed_origins: Vec<String>,
    /// How often one person may start an OAuth authorization of a server of their own (ADR 0046,
    /// slice 4c): ten a minute by default, per person and per process. See [`AuthorizeLimits`].
    pub authorize_limits: AuthorizeLimits,
    /// How often one person may search their threads (ADR 0068): a burst of 20 and then two a second
    /// by default, per person and per process. See [`AuthorizeLimits`] (the same bucket).
    pub search_limits: AuthorizeLimits,
    /// The Client ID Metadata Document of this orchestrator, served at the path of its client
    /// identifier outside sign-in (ADR 0046, slice 4c): `Some` when `userToolServers.oauth
    /// .clientMetadataUrl` is set and credentials are kept, and no such route is mounted otherwise.
    pub client_metadata: Option<ClientMetadata>,
    /// `server.minClientVersion`: the lowest application version served. `Some`: a request of the
    /// resource API whose client states a lower version (header `X-Client-Version`), an unreadable
    /// one or none gets the problem of [`client_version`]. `None` (the default): no client is refused.
    pub min_client_version: Option<client_version::ClientVersion>,
    /// How long the counts of the usage ledger stay after an account is erased (ADR 0098):
    /// `account.erase.keepDays`, 90 by default. No content is kept, only counts.
    pub account_keep_days: u32,
    /// `auth.signingClients` (ADR 0087, decision 1): the clients whose prompts must carry
    /// `vymalo.promptSignature` on the resource API's routes that write a person's words,
    /// `startChildSession` and `forkThread`. Empty (the default) asks nobody. A composer that mounts the AG-UI
    /// surface gives it the same list.
    pub signing_clients: Vec<String>,
    /// `server.publicOrigin` (ADR 0087, decision 2): the deployment's canonical API origin, and the
    /// `aud` of the claims kept beside a person's envelope on `startChildSession` (the note of
    /// 2026-11-28), **never** taken from a request. `None` (the default): an envelope is carried
    /// with no claims. The configuration refuses a signing client without it, so a deployment that
    /// asks for a signature has one. A composer that mounts the AG-UI surface gives it the same
    /// origin.
    pub public_origin: Option<Arc<str>>,
}

impl Default for ApiConfig {
    fn default() -> Self {
        ApiConfig {
            sse_keepalive: Duration::from_secs(15),
            sse_lifetime: Duration::from_secs(60),
            request_timeout: Duration::from_secs(30),
            public_limits: Some(PublicLimits::default()),
            browser_auth: None,
            cors_allowed_origins: Vec::new(),
            authorize_limits: AuthorizeLimits::default(),
            search_limits: AuthorizeLimits {
                burst: 20,
                refill: Duration::from_millis(500),
            },
            client_metadata: None,
            min_client_version: None,
            signing_clients: Vec::new(),
            public_origin: None,
            account_keep_days: 90,
        }
    }
}

/// Why an [`ApiConfig`] cannot serve the application it is given.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum ApiConfigError {
    /// `sharing.mode: public` and no limiter for the public routes.
    #[error("sharing.mode is public but the public routes have no rate limiter")]
    PublicWithoutLimiter,
}

impl ApiConfig {
    /// Checks that this configuration can serve `app`: a deployment that allows public sharing has
    /// the limiter of the public routes (ADR 0040, section 10). A binary calls it at startup and
    /// refuses to start (exit 78) when it fails.
    ///
    /// # Errors
    /// [`ApiConfigError::PublicWithoutLimiter`].
    pub fn check<P: Ports>(&self, app: &App<P>) -> Result<(), ApiConfigError> {
        if app.sharing().mode() == orch_app::SharingMode::Public && self.public_limits.is_none() {
            return Err(ApiConfigError::PublicWithoutLimiter);
        }
        Ok(())
    }
}

pub(crate) struct ApiState<P: Ports> {
    pub(crate) app: Arc<App<P>>,
    /// The brake on starting an OAuth authorization (per person, in this process).
    pub(crate) authorize: Arc<AuthorizeLimiter>,
    /// The brake on searching (per person, in this process).
    pub(crate) search: Arc<AuthorizeLimiter>,
    /// The searches this process runs at once, for everybody (`search::MAX_CONCURRENT_SEARCHES`).
    pub(crate) search_slots: Arc<tokio::sync::Semaphore>,
    /// [`ApiConfig::signing_clients`].
    pub(crate) signing_clients: Arc<[String]>,
    /// [`ApiConfig::public_origin`]: the `aud` of the claims a route keeps beside an envelope.
    pub(crate) public_origin: Option<Arc<str>>,
    /// [`ApiConfig::account_keep_days`]: how long the counts kept by an erase stay.
    pub(crate) account_keep_days: u32,
}

impl<P: Ports> Clone for ApiState<P> {
    fn clone(&self) -> Self {
        ApiState {
            app: Arc::clone(&self.app),
            authorize: Arc::clone(&self.authorize),
            search: Arc::clone(&self.search),
            search_slots: Arc::clone(&self.search_slots),
            signing_clients: Arc::clone(&self.signing_clients),
            public_origin: self.public_origin.clone(),
            account_keep_days: self.account_keep_days,
        }
    }
}

/// The routes an interaction surface contributes, already bound to their own state.
///
/// `plain` routes get the request timeout; `streaming` routes (SSE) do not. Both sit behind
/// the identity layer once mounted by [`router_with_surfaces`], and a handler can take
/// `Extension<orch_ports::Principal>` (who is calling and their roles; pass it to the application,
/// which enforces ADR 0033). `machine` routes sit behind neither. `public` routes (ADR 0040) sit
/// outside the identity layer too, but behind the rate limit and the headers of the public routes.
#[derive(Debug, Default)]
pub struct SurfaceRoutes {
    plain: Router,
    streaming: Router,
    machine: Router,
    public: Router,
}

impl SurfaceRoutes {
    /// No routes.
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds request/response routes (subject to the request timeout).
    #[must_use]
    pub fn plain(mut self, routes: Router) -> Self {
        self.plain = self.plain.merge(routes);
        self
    }

    /// Adds streaming routes (no timeout).
    #[must_use]
    pub fn streaming(mut self, routes: Router) -> Self {
        self.streaming = self.streaming.merge(routes);
        self
    }

    /// Adds machine routes (ADR 0016, ADR 0019): routes for a caller that is not a person behind
    /// oauth2-proxy, so they sit **outside** the identity layer, and outside the request timeout
    /// (a machine route may be a long call).
    ///
    /// `guard` is the surface's own authentication, a tower layer (an HMAC check, a bearer check)
    /// that wraps `routes` here, so a machine route cannot be added without one. It must fail
    /// closed and never read `X-Auth-Request-Email` (the edge does not set it on these paths, and
    /// a client can send anything): the caller's identity is whatever the surface's own credential
    /// says it is.
    #[must_use]
    pub fn machine<L>(mut self, routes: Router, guard: L) -> Self
    where
        L: Layer<Route> + Clone + Send + Sync + 'static,
        L::Service: Service<Request> + Clone + Send + Sync + 'static,
        <L::Service as Service<Request>>::Response: IntoResponse + 'static,
        <L::Service as Service<Request>>::Error: Into<Infallible> + 'static,
        <L::Service as Service<Request>>::Future: Send + 'static,
    {
        self.machine = self.machine.merge(routes.layer(guard));
        self
    }

    /// Adds public routes (ADR 0040): routes anybody may call, with no identity, for a thread its
    /// owner shared with the world. They sit **outside** the identity layer, like a machine route,
    /// and have no request timeout (they may stream), but every one passes the **rate limit** and
    /// the headers of the public routes (`Cache-Control: no-store`, `X-Robots-Tag: noindex,
    /// nofollow`); the limiter is in the request's extensions as a [`PublicAccess`], from which a
    /// stream takes its [`StreamPermit`]. A handler must **never** read a credential: the routes
    /// are unauthenticated by construction, and an `Authorization` header is ignored.
    #[must_use]
    pub fn public(mut self, routes: Router) -> Self {
        self.public = self.public.merge(routes);
        self
    }
}

/// `GET /healthz`, `GET /readyz` and `GET /metrics`, bound to `state` and without any layer (no
/// identity, no timeout): the one definition shared by [`router_with_surfaces`] and
/// [`health_router`].
fn health_routes<P: Ports>(state: ApiState<P>) -> Router {
    Router::new()
        .route("/healthz", get(routes::healthz::<P>))
        .route("/readyz", get(routes::readyz::<P>))
        .route("/metrics", get(metrics::serve::<P>))
        .with_state(state)
}

/// The layers every served router carries: body limit, request tracing and request ids.
fn edge_layers(router: Router) -> Router {
    router
        .layer(DefaultBodyLimit::max(1024 * 1024))
        .layer(TraceLayer::new_for_http().make_span_with(trace::RedactedSpan))
        .layer(PropagateRequestIdLayer::x_request_id())
        .layer(SetRequestIdLayer::x_request_id(MakeRequestUuid))
}

/// Builds a router that serves `/healthz`, `/readyz` and `/metrics` and nothing else, for a
/// process that runs no HTTP interface (a worker-only orchestrator) but must answer probes and
/// be scraped.
///
/// It is the same handlers, and the same tracing and request-id layers, as the health routes of
/// [`router_with_surfaces`]; like there, health and metrics need no identity. Every other path
/// is 404.
pub fn health_router<P: Ports>(app: Arc<App<P>>) -> Router {
    edge_layers(health_routes(ApiState {
        app,
        authorize: Arc::new(AuthorizeLimiter::new(AuthorizeLimits::default())),
        search: Arc::new(AuthorizeLimiter::new(AuthorizeLimits::default())),
        search_slots: Arc::new(tokio::sync::Semaphore::new(search::MAX_CONCURRENT_SEARCHES)),
        // no resource route is served here
        signing_clients: Arc::from([]),
        public_origin: None,
        account_keep_days: 90,
    }))
}

/// Builds the router for the resource API and health, with no interaction surface mounted.
pub fn router<P: Ports>(app: Arc<App<P>>, cfg: ApiConfig) -> Router {
    router_with_surfaces(app, cfg, Vec::new())
}

/// Builds the router for the resource API and health, plus the routes of `surfaces`.
///
/// # Panics
///
/// Like axum's `Router::merge`, when two surfaces (or a surface and the resource API) route
/// the same method and path.
pub fn router_with_surfaces<P: Ports>(
    app: Arc<App<P>>,
    cfg: ApiConfig,
    surfaces: Vec<SurfaceRoutes>,
) -> Router {
    let state = ApiState {
        app,
        authorize: Arc::new(AuthorizeLimiter::new(cfg.authorize_limits)),
        search: Arc::new(AuthorizeLimiter::new(cfg.search_limits)),
        search_slots: Arc::new(tokio::sync::Semaphore::new(search::MAX_CONCURRENT_SEARCHES)),
        signing_clients: Arc::from(cfg.signing_clients.clone()),
        public_origin: cfg.public_origin.clone(),
        account_keep_days: cfg.account_keep_days,
    };
    let state_for_me = state.clone();
    let state_for_public = state.clone();
    let identity_app = Arc::clone(&state.app);
    let health = health_routes(state.clone());
    let resource = Router::new()
        .route("/api/agents", get(routes::list_agents::<P>))
        .route("/api/registry", get(routes::registry_status::<P>))
        .route("/api/config", get(routes::public_config::<P>))
        .route("/api/tool-servers", get(routes::list_tool_servers::<P>))
        .route("/api/threads", get(routes::list_threads::<P>))
        .route("/api/search/threads", post(search::search_threads::<P>))
        .route(
            "/api/threads/{thread_id}",
            get(routes::get_thread::<P>)
                .patch(routes::patch_thread::<P>)
                .delete(routes::delete_thread::<P>),
        )
        .route(
            "/api/threads/{thread_id}/rail",
            patch(routes::arrange_thread::<P>),
        )
        .route(
            "/api/threads/{thread_id}/tools",
            put(routes::put_thread_tools::<P>),
        )
        .route(
            "/api/threads/{thread_id}/export",
            get(routes::export_thread::<P>),
        )
        .route(
            "/api/threads/{thread_id}/cancel",
            post(routes::cancel_thread::<P>),
        )
        .route(
            "/api/threads/{thread_id}/sessions",
            post(routes::start_child_session::<P>),
        )
        .route(
            "/api/threads/{thread_id}/session/close",
            post(routes::close_child_session::<P>),
        )
        .route(
            "/api/threads/{thread_id}/fork",
            post(routes::fork_thread::<P>),
        )
        .route(
            "/api/threads/{thread_id}/branches",
            get(routes::list_branches::<P>),
        )
        .route(
            "/api/threads/{thread_id}/artifacts/{sha256}",
            get(artifacts::get_artifact::<P>),
        )
        .route(
            "/api/threads/{thread_id}/attachments",
            post(attachments::upload_attachment::<P>),
        )
        // Sharing by a revocable link (ADR 0040): the owner's routes, then what a signed-in reader
        // of a shared thread asks.
        .route(
            "/api/threads/{thread_id}/share",
            put(routes::put_share::<P>).delete(routes::delete_share::<P>),
        )
        .route(
            "/api/threads/{thread_id}/share/rotate",
            post(routes::rotate_share::<P>),
        )
        .with_state(state.clone())
        .merge(
            // A person's prompt library (ADR 0070): always on, and every answer, the problems
            // included, is never kept by a cache (`prompts::no_store_for_prompts`, below). The body of
            // none of them is ever logged.
            Router::new()
                .route(
                    "/api/prompts",
                    get(prompts::list::<P>).post(prompts::create::<P>),
                )
                .route(
                    "/api/prompts/{id}",
                    get(prompts::get::<P>)
                        .patch(prompts::edit::<P>)
                        .delete(prompts::delete::<P>),
                )
                .route("/api/prompts/{id}/render", post(prompts::render::<P>))
                .with_state(state.clone()),
        )
        .merge(
            // A person's team presets (ADR 0074): always on, never kept by a cache, and the body of
            // none of them is ever logged.
            Router::new()
                .route("/api/teams", get(teams::list::<P>).post(teams::create::<P>))
                .route(
                    "/api/teams/{id}",
                    get(teams::get::<P>)
                        .put(teams::replace::<P>)
                        .delete(teams::delete::<P>),
                )
                .with_state(state.clone()),
        )
        .merge(
            // People's own MCP servers (ADR 0046): 404 for every route while the feature is off,
            // and the body of none of them is ever logged.
            Router::new()
                .route(
                    "/api/user-tool-servers",
                    get(user_tools::list::<P>).post(user_tools::create::<P>),
                )
                .route(
                    "/api/user-tool-servers/{id}",
                    patch(user_tools::edit::<P>).delete(user_tools::delete::<P>),
                )
                .route(
                    "/api/user-tool-servers/{id}/authorize",
                    post(user_tools::authorize::<P>),
                )
                .with_state(state.clone())
                .layer(from_fn_with_state(
                    state.clone(),
                    user_tools::require_enabled::<P>,
                )),
        )
        .merge(
            // What a signed-in reader asks of a shared thread: never cached, never indexed, the
            // refusals included.
            Router::new()
                .route("/api/shared/{token}", get(shared::get_shared::<P>))
                .route(
                    "/api/shared/{token}/artifacts/{sha256}",
                    get(shared::get_shared_artifact::<P>),
                )
                .with_state(state.clone())
                .layer(axum::middleware::map_response(shared::harden_response)),
        );
    let mut plain = resource;
    let mut streaming = Router::new();
    let mut machine = Router::new();
    let mut surface_public = Router::new();
    for surface in surfaces {
        plain = plain.merge(surface.plain);
        streaming = streaming.merge(surface.streaming);
        machine = machine.merge(surface.machine);
        surface_public = surface_public.merge(surface.public);
    }
    let timeout = TimeoutLayer::with_status_code(
        axum::http::StatusCode::SERVICE_UNAVAILABLE,
        cfg.request_timeout,
    );
    let plain = plain.layer(timeout);
    // A person whose roles grant nothing is refused by every route but `/api/me` (ADR 0033), which
    // tells them so. The guard wraps what the resource API and the surfaces route, not `/api/me`.
    let guarded = plain.merge(streaming).layer(from_fn_with_state(
        Arc::clone(&identity_app),
        auth::require_access::<P>,
    ));
    // `/api/me/usage` (ADR 0065) is the caller's own data and asks for an identity only, as `/api/me`
    // does: it has no owner parameter.
    let me = Router::new()
        .route("/api/me", get(routes::me::<P>))
        .route("/api/me/usage", get(usage::my_usage::<P>))
        .with_state(state_for_me)
        .layer(timeout);
    // The public routes of a shared thread (ADR 0040): outside the identity layer, so no identity can
    // ride along, behind the rate limit and the headers. Always mounted, so that a link that does not
    // work (a deployment whose cap is `disabled` or `internal` included) is the one 404 and not a 401.
    let limiter = cfg.public_limits.map(PublicLimiter::new);
    let oauth_limiter = limiter.clone();
    let browser_auth = cfg.browser_auth.map(Arc::new);
    let public = Router::new()
        .route(
            "/api/public/shared/{token}",
            get(shared::get_public_shared::<P>),
        )
        .route(
            "/api/public/shared/{token}/artifacts/{sha256}",
            get(shared::get_public_shared_artifact::<P>),
        )
        .with_state(state_for_public)
        .merge(
            Router::new()
                .route(public_auth::PATH, get(public_auth::get))
                .with_state(browser_auth),
        )
        .layer(timeout)
        .merge(surface_public)
        .layer(from_fn_with_state(limiter, shared::guard));
    // The two public routes of an OAuth authorization (ADR 0046, slice 4c): the callback the person's
    // browser comes back to, which carries no session and finds the person by its `state` alone, and
    // the Client ID Metadata Document the authorization server fetches. Outside the identity layer, the
    // callback a 404 while the feature is off, each behind the rate limit of the public routes under a
    // key of its own. See `oauth.rs`.
    let mut oauth_public = Router::new()
        .route(
            oauth::CALLBACK_PATH,
            get(oauth::callback::<P>).head(oauth::head_is_not_get),
        )
        .with_state(state.clone())
        .layer(from_fn_with_state(
            state.clone(),
            user_tools::require_enabled::<P>,
        ))
        .layer(timeout)
        // outside the timeout, so that its bare 503 is the page of the other answers
        .layer(axum::middleware::map_response(oauth::page_for_a_timeout))
        .layer(from_fn_with_state(
            oauth_limiter.clone(),
            oauth::callback_guard,
        ));
    if let Some(document) = cfg.client_metadata.map(Arc::new) {
        oauth_public = oauth_public.merge(
            Router::new()
                .route(document.path(), get(oauth::client_metadata))
                .with_state(Arc::clone(&document))
                .layer(timeout)
                .layer(from_fn_with_state(oauth_limiter, oauth::document_guard)),
        );
    }
    // The identity layer wraps every non-health path, unknown ones included.
    let api = guarded
        .merge(me)
        .fallback(routes::not_found)
        .method_not_allowed_fallback(routes::method_not_allowed)
        .layer(from_fn_with_state(
            identity_app,
            auth::require_identity::<P>,
        ));
    // A deployment that sets a minimum refuses an older application before anything else of the
    // resource API runs (identity included); the health, public, OAuth and machine routes are not
    // the application's and are not asked.
    // JSON stays the default; `application/cbor` is the second media type of the same bodies.
    let api = api.layer(axum::middleware::from_fn(cbor::negotiate));
    let api = match cfg.min_client_version {
        Some(min) => api.layer(from_fn_with_state(min, client_version::require_minimum)),
        None => api,
    };
    // Machine routes are merged beside the identity-guarded routes, not under them: their surface
    // guards them. A path they do not own falls through to the guarded router's 401/404.
    let router = edge_layers(
        Router::new()
            .merge(health)
            .merge(machine)
            .merge(public)
            .merge(oauth_public)
            .merge(api),
    );
    // A person's prompts are never kept by a cache, whatever answers: the identity layer's 401, the
    // guard's `no_access`, a timeout, a 404 or a 405 included (ADR 0070).
    let router = router.layer(axum::middleware::from_fn(prompts::no_store_for_prompts));
    let router = router.layer(axum::middleware::from_fn(teams::no_store_for_teams));
    // Outermost: a preflight is answered before identity (it carries no credentials), and every
    // answer, a refusal included, says which origin may read it.
    match cors::layer(&cfg.cors_allowed_origins) {
        Some(layer) => router.layer(layer),
        None => router,
    }
}
