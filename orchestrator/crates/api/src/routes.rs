use axum::Extension;
use axum::Json;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use orch_app::{Permission, Scope};
use orch_core::{
    AgentInfo, AgentTarget, ShareLevel, ThreadId, ThreadRecord, Timestamp, Visibility,
    check_description, check_title, report,
};
use orch_ports::{
    ArchivedFilter, Arrangement, Authenticator, ListOrder, Place, Ports, Principal, ThreadListing,
};
use serde::{Deserialize, Serialize};

use crate::ApiState;
use crate::check_prompt_signature;
use crate::extract::{ApiJson, ApiQuery};
use crate::problem::{ApiError, Problem};

type ApiResult<T> = Result<T, ApiError>;

/// Parses a `{threadId}`; anything that is not a UUID is simply a thread that does not exist.
///
/// Public because every surface that addresses a thread by path needs the same rule.
pub fn parse_thread_id(raw: &str) -> Result<ThreadId, ApiError> {
    raw.parse::<ThreadId>()
        .map_err(|_| ApiError::App(orch_app::AppError::NotFound))
}

pub(crate) async fn healthz<P: Ports>(State(state): State<ApiState<P>>) -> Response {
    if state.app.is_shutting_down() {
        plain(StatusCode::SERVICE_UNAVAILABLE, "shutting down")
    } else {
        plain(StatusCode::OK, "ok")
    }
}

pub(crate) async fn readyz<P: Ports>(State(state): State<ApiState<P>>) -> Response {
    if !state.app.is_ready().await {
        return plain(StatusCode::SERVICE_UNAVAILABLE, "not ready");
    }
    // Ready to serve means ready to authenticate: while the issuer's keys have never been
    // fetched, every request would be refused (ADR 0033).
    if let Err(error) = state.app.ports().auth().ready().await {
        tracing::warn!(%error, "not ready: cannot authenticate");
        return plain(
            StatusCode::SERVICE_UNAVAILABLE,
            "not ready: cannot authenticate",
        );
    }
    plain(StatusCode::OK, "ready")
}

fn plain(status: StatusCode, body: &'static str) -> Response {
    let mut r = (status, body).into_response();
    r.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/plain; charset=utf-8"),
    );
    r
}

pub(crate) async fn not_found() -> Problem {
    Problem::not_found("no such route")
}

pub(crate) async fn method_not_allowed() -> Problem {
    Problem::new(StatusCode::METHOD_NOT_ALLOWED, "method not allowed")
}

pub(crate) async fn list_agents<P: Ports>(
    State(state): State<ApiState<P>>,
    Extension(principal): Extension<Principal>,
) -> ApiResult<Json<Vec<AgentInfo>>> {
    Ok(Json(state.app.list_agents(&principal).await?.agents))
}

/// Contract `Registry`: how each source of agents answered on the last read.
#[derive(Serialize)]
pub(crate) struct RegistryStatus {
    sources: Vec<SourceView>,
}

/// Contract `RegistrySource`.
#[derive(Serialize)]
pub(crate) struct SourceView {
    name: String,
    status: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    detail: Option<String>,
}

/// `GET /api/registry`: whether each source of agents (the deployment's own list, the platform's
/// registry) could be read, so a client can say when the list is incomplete. The registry is read
/// now and the answer is never cached; no agent card is read, and no URL or credential is in it.
pub(crate) async fn registry_status<P: Ports>(
    State(state): State<ApiState<P>>,
    Extension(principal): Extension<Principal>,
) -> ApiResult<Response> {
    let sources = state
        .app
        .registry_sources(&principal)
        .await?
        .into_iter()
        .map(|source| SourceView {
            name: source.name,
            status: if source.available {
                "ok"
            } else {
                "unavailable"
            },
            // A source that answered has nothing to explain.
            detail: source.detail.filter(|_| !source.available),
        })
        .collect();
    let mut response = Json(RegistryStatus { sources }).into_response();
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    Ok(response)
}

#[derive(Deserialize)]
pub(crate) struct ListThreadsQuery {
    limit: Option<i64>,
    before: Option<String>,
    branches: Option<String>,
    order: Option<String>,
    archived: Option<String>,
    owner: Option<String>,
}

pub(crate) async fn list_threads<P: Ports>(
    State(state): State<ApiState<P>>,
    Extension(principal): Extension<Principal>,
    ApiQuery(q): ApiQuery<ListThreadsQuery>,
) -> ApiResult<Json<Vec<serde_json::Value>>> {
    let limit = q.limit.unwrap_or(50);
    if !(1..=100).contains(&limit) {
        return Err(Problem::bad_request("limit must be between 1 and 100").into());
    }
    let before = q
        .before
        .map(|b| {
            b.parse::<ThreadId>()
                .map_err(|_| Problem::bad_request("before must be a thread id"))
        })
        .transpose()?;
    let limit = u32::try_from(limit).unwrap_or(50);
    // The threads made by an edit are branches of one in the list: hidden unless asked for.
    let include_edits = match q.branches.as_deref() {
        None => false,
        Some("include") => true,
        Some(_) => return Err(Problem::bad_request("branches must be `include`").into()),
    };
    // `recent` is what the list always was; `rail` is the person's own order (ADR 0042).
    let order = match q.order.as_deref() {
        None | Some("recent") => ListOrder::Recent,
        Some("rail") => ListOrder::Rail,
        Some(_) => return Err(Problem::bad_request("order must be `recent` or `rail`").into()),
    };
    let archived = match q.archived.as_deref() {
        None | Some("exclude") => ArchivedFilter::Exclude,
        Some("only") => ArchivedFilter::Only,
        Some("include") => ArchivedFilter::Include,
        Some(_) => {
            return Err(
                Problem::bad_request("archived must be `exclude`, `only` or `include`").into(),
            );
        }
    };
    // Only the caller's own: there is no listing of another person's threads or of everyone's,
    // for any role (ADR 0039). A client that still asks is told, not silently given its own.
    if q.owner.is_some() {
        return Err(Problem::bad_request("owner is not supported (ADR 0039)").into());
    }
    let threads = state
        .app
        .list_threads(
            &principal,
            ThreadListing {
                before,
                limit,
                include_edits,
                order,
                archived,
            },
        )
        .await?;
    // The owner's own list says which of their threads are shared and at what: the sidebar shows
    // it. The link is not in a list, only in the thread itself.
    Ok(Json(
        threads
            .iter()
            .map(|thread| thread_json(&state, thread, false))
            .collect(),
    ))
}

/// The thread as the contract's `Thread`, with the `share` of its owner's view when it is shared
/// (ADR 0040): what it is stored as, what is served now and, when `with_url`, the link. Only the
/// owner ever gets the link, and these routes are the owner's.
pub(crate) fn thread_json<P: Ports>(
    state: &ApiState<P>,
    thread: &ThreadRecord,
    with_url: bool,
) -> serde_json::Value {
    let mut value = serde_json::to_value(thread).unwrap_or(serde_json::Value::Null);
    if let (Some(view), Some(object)) = (state.app.share_view(thread), value.as_object_mut()) {
        let mut share = serde_json::Map::new();
        share.insert("visibility".to_owned(), view.visibility.as_str().into());
        share.insert("effective".to_owned(), view.effective.as_str().into());
        if with_url && let Some(url) = view.url {
            share.insert("url".to_owned(), url.into());
        }
        object.insert("share".to_owned(), serde_json::Value::Object(share));
    }
    value
}

pub(crate) async fn get_thread<P: Ports>(
    State(state): State<ApiState<P>>,
    Extension(principal): Extension<Principal>,
    Path(id): Path<String>,
) -> ApiResult<Response> {
    let thread = state
        .app
        .get_thread(&principal, parse_thread_id(&id)?)
        .await?;
    let shared = thread.share.is_some();
    let mut response = Json(thread_json(&state, &thread, true)).into_response();
    if shared {
        // It carries the link: never kept by a cache.
        response
            .headers_mut()
            .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    }
    Ok(response)
}

/// What the owner is told of a share: `PUT`, `POST …/rotate`.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ShareResponse {
    visibility: ShareLevel,
    effective: Visibility,
    #[serde(skip_serializing_if = "Option::is_none")]
    url: Option<String>,
    shared_at: Timestamp,
}

fn share_response(view: orch_app::ShareView) -> Response {
    let mut response = Json(ShareResponse {
        visibility: view.visibility,
        effective: view.effective,
        url: view.url,
        shared_at: view.shared_at,
    })
    .into_response();
    // It carries the link.
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

/// `PUT /api/threads/{threadId}/share` with `{"visibility": "internal" | "public"}`: shares the
/// thread, widens or narrows its share (see [`orch_app::App::share_thread`]). 200 with what the
/// owner is told, link included; the same visibility as the thread has is the current link and
/// writes nothing. 400 for a body that is not exactly that, `private` included (stop sharing with
/// `DELETE`), 403 without `thread.share` and 403 `sharing_disabled` under a `disabled` cap, 404 for
/// a thread that is not the caller's, 409 `over_cap` above the deployment's cap.
pub(crate) async fn put_share<P: Ports>(
    State(state): State<ApiState<P>>,
    Extension(principal): Extension<Principal>,
    Path(id): Path<String>,
    ApiJson(body): ApiJson<serde_json::Map<String, serde_json::Value>>,
) -> ApiResult<Response> {
    let id = parse_thread_id(&id)?;
    let mut visibility = None;
    for (member, value) in body {
        match (member.as_str(), value) {
            ("visibility", serde_json::Value::String(text)) => visibility = Some(text),
            ("visibility", _) => {
                return Err(Problem::bad_request("`visibility` must be a string").into());
            }
            (other, _) => {
                return Err(Problem::bad_request(format!("unknown member `{other}`")).into());
            }
        }
    }
    let level = match visibility.as_deref() {
        Some("internal") => ShareLevel::Internal,
        Some("public") => ShareLevel::Public,
        Some("private") => {
            return Err(Problem::bad_request(
                "to stop sharing, DELETE the share; `visibility` is `internal` or `public`",
            )
            .into());
        }
        Some(_) => {
            return Err(Problem::bad_request("`visibility` is `internal` or `public`").into());
        }
        None => return Err(Problem::bad_request("`visibility` is required").into()),
    };
    Ok(share_response(
        state.app.share_thread(&principal, id, level).await?,
    ))
}

/// `POST /api/threads/{threadId}/share/rotate`: a new link, so the old one is a 404 from now on, at
/// the visibility the thread has (see [`orch_app::App::rotate_share`]). 200 as `PUT`; 403 without
/// `thread.share` or `sharing_disabled`; 404 for a thread that is not the caller's; 409
/// `not_shared` for a thread that is private.
pub(crate) async fn rotate_share<P: Ports>(
    State(state): State<ApiState<P>>,
    Extension(principal): Extension<Principal>,
    Path(id): Path<String>,
) -> ApiResult<Response> {
    Ok(share_response(
        state
            .app
            .rotate_share(&principal, parse_thread_id(&id)?)
            .await?,
    ))
}

/// `DELETE /api/threads/{threadId}/share`: takes the link down (see
/// [`orch_app::App::unshare_thread`]). 204, also for a thread that is not shared. **Needs only
/// ownership** and is never refused for the cap: 404 for a thread that is not the caller's, and
/// nothing else.
pub(crate) async fn delete_share<P: Ports>(
    State(state): State<ApiState<P>>,
    Extension(principal): Extension<Principal>,
    Path(id): Path<String>,
) -> ApiResult<StatusCode> {
    state
        .app
        .unshare_thread(&principal, parse_thread_id(&id)?)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

/// A thread id given in a body: a malformed one is a request that is wrong (400), not a thread
/// that is missing.
fn body_thread_id(value: &serde_json::Value, member: &str) -> Result<ThreadId, ApiError> {
    value
        .as_str()
        .and_then(|text| text.parse::<ThreadId>().ok())
        .ok_or_else(|| Problem::bad_request(format!("`{member}` must be a thread id")).into())
}

/// `place` of the body of `PATCH /api/threads/{threadId}/rail`: `"top"`, `{"before": id}` or
/// `{"after": id}`.
fn parse_place(value: &serde_json::Value) -> Result<Place, ApiError> {
    match value {
        serde_json::Value::String(text) if text == "top" => Ok(Place::Top),
        serde_json::Value::Object(object) if object.len() == 1 => {
            match (object.get("before"), object.get("after")) {
                (Some(id), None) => Ok(Place::Before(body_thread_id(id, "place.before")?)),
                (None, Some(id)) => Ok(Place::After(body_thread_id(id, "place.after")?)),
                _ => Err(Problem::bad_request(
                    "`place` is `top`, `{\"before\": id}` or `{\"after\": id}`",
                )
                .into()),
            }
        }
        _ => Err(
            Problem::bad_request("`place` is `top`, `{\"before\": id}` or `{\"after\": id}`")
                .into(),
        ),
    }
}

/// `PATCH /api/threads/{threadId}/rail` (`arrangeThread`): pins, archives, moves or ejects one of
/// the caller's threads in their own list (see [`orch_app::App::arrange_thread`]), in no event of
/// its log. Needs `thread.read` and ownership, not `thread.write` (ADR 0042, decision 10).
///
/// The body is an object with `pinned` and/or `archived` (booleans), `nested: false` (eject from the
/// parent), `place` (`"top"`, `{"before": id}` or `{"after": id}`) and nothing else, and at least
/// one: 400 for a body that is not that, an unknown member or an id that is not one. 422 for
/// `nested: true` (nesting by dragging is not built), for `nested_row` (a nested thread pinned or
/// placed without being ejected) and `bad_anchor` (the thread to place it by is gone, archived,
/// nested or the thread itself). 404 for a thread that is not the caller's. 200 with the thread,
/// also when the row already is what was asked, which writes nothing.
pub(crate) async fn arrange_thread<P: Ports>(
    State(state): State<ApiState<P>>,
    Extension(principal): Extension<Principal>,
    Path(id): Path<String>,
    ApiJson(body): ApiJson<serde_json::Map<String, serde_json::Value>>,
) -> ApiResult<Json<serde_json::Value>> {
    let id = parse_thread_id(&id)?;
    let mut change = Arrangement::default();
    let mut nest = false;
    let mut members = 0;
    for (member, value) in &body {
        members += 1;
        match (member.as_str(), value) {
            ("pinned", serde_json::Value::Bool(pinned)) => change.pinned = Some(*pinned),
            ("archived", serde_json::Value::Bool(archived)) => change.archived = Some(*archived),
            ("nested", serde_json::Value::Bool(nested)) => {
                nest = *nested;
                change.unnest = !*nested;
            }
            ("place", place) => change.place = Some(parse_place(place)?),
            (name @ ("pinned" | "archived" | "nested"), _) => {
                return Err(Problem::bad_request(format!("`{name}` must be a boolean")).into());
            }
            (other, _) => {
                return Err(Problem::bad_request(format!("unknown member `{other}`")).into());
            }
        }
    }
    if members == 0 {
        return Err(
            Problem::bad_request("`pinned`, `archived`, `nested` or `place` is required").into(),
        );
    }
    if nest {
        return Err(orch_app::AppError::Unprocessable(
            "nesting a thread by dragging is not supported; only `nested: false` (eject) is"
                .to_owned(),
        )
        .into());
    }
    let thread = state.app.arrange_thread(&principal, id, change).await?;
    Ok(Json(thread_json(&state, &thread, false)))
}

/// `DELETE /api/threads/{threadId}` (`deleteThread`): deletes the caller's thread **and every thread
/// made from it by an edit**, and erases them: the log, the outbox, the link and the files (see
/// [`orch_app::App::delete_thread`], ADR 0043). Forks are kept. 204 once the log is deleted, the
/// files gone or on their way (a purge row finishes them when the artifact store was down); a
/// second `DELETE` is a 404.
///
/// 403 without `thread.delete` (it does **not** need `thread.write`); 404 for a thread that is not
/// the caller's, whatever their roles, and for one that does not exist; 409 `thread_active` while
/// the thread, or an edit of it, is `queued`, `working` or `verifying` or has a running ask (stop it,
/// wait for it to end, then delete it); 503 `Retry-After` when the thread kept changing under the
/// delete.
pub(crate) async fn delete_thread<P: Ports>(
    State(state): State<ApiState<P>>,
    Extension(principal): Extension<Principal>,
    Path(id): Path<String>,
) -> ApiResult<StatusCode> {
    state
        .app
        .delete_thread(&principal, parse_thread_id(&id)?)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Changes what a person writes about the thread (see [`orch_app::App::rename_thread`] and
/// [`orch_app::App::describe_thread`]): 200 with the thread, 400 for a title or a description that
/// cannot be used, 403 without `thread.write`, 404 for a thread that is not the caller's.
///
/// The body is an object with a `title` string and/or a `description` string (empty clears it) and
/// nothing else, and at least one: a member this API does not know is refused, so that a client
/// that thinks it can change more learns it cannot. Both are checked before either is written, so
/// a 400 changes nothing. (It is read as a map, not as a struct, because a struct also reads from
/// a JSON array.)
pub(crate) async fn patch_thread<P: Ports>(
    State(state): State<ApiState<P>>,
    Extension(principal): Extension<Principal>,
    Path(id): Path<String>,
    ApiJson(body): ApiJson<serde_json::Map<String, serde_json::Value>>,
) -> ApiResult<Json<serde_json::Value>> {
    let id = parse_thread_id(&id)?;
    let (mut title, mut description) = (None, None);
    // The thread's default model and reasoning effort (ADR 0086): absent leaves it, `null` clears it.
    let (mut model, mut effort) = (None, None);
    for (member, value) in body {
        match (member.as_str(), value) {
            ("title", serde_json::Value::String(text)) => title = Some(text),
            ("title", _) => return Err(Problem::bad_request("`title` must be a string").into()),
            ("description", serde_json::Value::String(text)) => description = Some(text),
            ("description", _) => {
                return Err(Problem::bad_request("`description` must be a string").into());
            }
            ("model", value) => {
                model =
                    Some(orch_app::pick::parse_model(&value).map_err(orch_app::AppError::from)?);
            }
            ("reasoningEffort", value) => {
                effort =
                    Some(orch_app::pick::parse_effort(&value).map_err(orch_app::AppError::from)?);
            }
            (other, _) => {
                return Err(Problem::bad_request(format!("unknown member `{other}`")).into());
            }
        }
    }
    if title.is_none() && description.is_none() && model.is_none() && effort.is_none() {
        return Err(Problem::bad_request(
            "`title`, `description`, `model` or `reasoningEffort` is required",
        )
        .into());
    }
    // Both are checked before either is written (the application checks again).
    if let Some(title) = &title {
        check_title(title).map_err(|e| Problem::bad_request(e.to_string()))?;
    }
    if let Some(description) = &description {
        check_description(description).map_err(|e| Problem::bad_request(e.to_string()))?;
    }
    let mut thread = None;
    // The default pick first: it is the one that can be refused (422), and a refusal changes nothing.
    let mut pick = None;
    if model.is_some() || effort.is_some() {
        let (record, now) = state
            .app
            .set_thread_pick(&principal, id, model, effort)
            .await?;
        (thread, pick) = (Some(record), Some(now));
    }
    if let Some(title) = title {
        thread = Some(state.app.rename_thread(&principal, id, &title).await?);
    }
    if let Some(description) = description {
        thread = Some(
            state
                .app
                .describe_thread(&principal, id, &description)
                .await?,
        );
    }
    let Some(thread) = thread else {
        return Err(Problem::bad_request(
            "`title`, `description`, `model` or `reasoningEffort` is required",
        )
        .into());
    };
    let mut body = serde_json::to_value(&thread)
        .map_err(|_| orch_app::AppError::internal("the thread cannot be shown"))?;
    if let (Some(pick), Some(object)) = (pick, body.as_object_mut()) {
        // what the thread's default is now, in the words the request used
        object.insert("model".into(), serde_json::json!(pick.model));
        object.insert(
            "reasoningEffort".into(),
            serde_json::json!(pick.reasoning_effort),
        );
    }
    Ok(Json(body))
}

/// Contract `ToolServer`: a server a person may attach to a conversation (ADR 0024). The URL, the
/// headers, the credentials, the allow-list of its tools and the timeout are not here and never
/// will be: this is what the picker shows.
///
/// A deployment's server has the first five members and nothing else, exactly as before. One of the
/// person's own servers (ADR 0046) adds `own`, `status` and `reason`, and has neither a description,
/// an icon nor an `agents` list; its URL and its kind are in `GET /api/user-tool-servers`.
#[derive(Serialize)]
pub(crate) struct ToolServerView {
    id: String,
    name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    description: Option<String>,
    /// A `data:` URI, drawn as it is; never a URL to fetch.
    #[serde(skip_serializing_if = "Option::is_none")]
    icon: Option<String>,
    /// The agents it may be attached for; absent when it may be for every agent.
    #[serde(skip_serializing_if = "Option::is_none")]
    agents: Option<Vec<String>>,
    /// `true` for one of the person's own servers; absent for the deployment's.
    #[serde(skip_serializing_if = "Option::is_none")]
    own: Option<bool>,
    /// `ready`, `needs_auth` or `unavailable`: of the person's own servers only.
    #[serde(skip_serializing_if = "Option::is_none")]
    status: Option<&'static str>,
    /// Why it is not `ready`: a closed list of codes.
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<&'static str>,
}

impl ToolServerView {
    fn of_own(server: &orch_app::OwnToolServer) -> Self {
        ToolServerView {
            id: server.id().to_string(),
            name: server.name().to_owned(),
            description: None,
            icon: None,
            agents: None,
            own: Some(true),
            status: Some(server.status().as_str()),
            reason: server.reason().map(orch_app::OwnReason::as_str),
        }
    }
}

/// `GET /api/tool-servers`: the servers the deployment offers for attaching, in the order it lists
/// them, then the person's own (ADR 0046), sorted by name, each with a `status` and a `reason`. 403
/// for a person whose roles do not grant `thread.write`.
///
/// The own servers are the definitions' state and the deployment's rules and **ask the broker for
/// nothing** (no lease): the broker marks a grant that ended, and the relay marks a server that
/// answered 401. When the feature is off the answer is what it always was, byte for byte. When a
/// definition of the person's does not read back, or the store of definitions is down, their own
/// servers are left out of this list (the deployment's stay; a warning in the log says so for a
/// store that is down) and `GET /api/user-tool-servers` says why.
pub(crate) async fn list_tool_servers<P: Ports>(
    State(state): State<ApiState<P>>,
    Extension(principal): Extension<Principal>,
) -> ApiResult<Response> {
    let mut servers: Vec<ToolServerView> = state
        .app
        .list_tool_servers(&principal)?
        .iter()
        .map(|s| ToolServerView {
            id: s.id.clone(),
            name: s.name.clone(),
            description: s.description.clone(),
            icon: s.icon.clone(),
            agents: s
                .agents
                .as_ref()
                .map(|agents| agents.iter().map(ToString::to_string).collect()),
            own: None,
            status: None,
            reason: None,
        })
        .collect();
    match state.app.list_own_tool_servers(&principal).await {
        Ok(orch_app::OwnServers::Listed(own)) => {
            servers.extend(own.iter().map(ToolServerView::of_own));
        }
        // off, or a definition that does not read back: the deployment's servers only
        Ok(_) => {}
        // The picker is also how the deployment's servers are attached, and they do not depend on
        // the person's definitions: leave the person's own out for now, as for a row that does
        // not read back. `GET /api/user-tool-servers` says storage is down (503). The warning
        // names no person and no server: only the cause, which holds neither.
        Err(error) => {
            tracing::warn!(
                error = %report(&error),
                "a person's own MCP servers could not be listed for the picker; the deployment's servers are offered"
            );
        }
    }
    let mut response = Json(servers).into_response();
    // The deployment's list changes with its configuration, and the person's with what they do.
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    Ok(response)
}

/// Contract `ThreadTools`: the servers attached to a thread, after a change.
#[derive(Serialize)]
pub(crate) struct ThreadTools {
    servers: Vec<String>,
}

/// `PUT /api/threads/{threadId}/tools` with `{"servers": [ids]}`: sets the MCP servers attached to
/// a thread, whatever its state (see [`orch_app::App::set_tools`]). 200 with the set after the
/// change (the same set is a 200 with no change), 400 for a body that is not exactly an object with
/// a `servers` array of strings or an id that is not one, 403 without `thread.write`, 404 for a
/// thread that is not the caller's, 422 for a
/// server that is unknown or not offered for the thread's agent, and for more than 16.
pub(crate) async fn put_thread_tools<P: Ports>(
    State(state): State<ApiState<P>>,
    Extension(principal): Extension<Principal>,
    Path(id): Path<String>,
    ApiJson(body): ApiJson<serde_json::Map<String, serde_json::Value>>,
) -> ApiResult<Json<ThreadTools>> {
    let id = parse_thread_id(&id)?;
    let mut servers = None;
    for (member, value) in body {
        match (member.as_str(), value) {
            ("servers", serde_json::Value::Array(items)) => {
                let ids = items
                    .into_iter()
                    .map(|item| match item {
                        serde_json::Value::String(id) => Ok(id),
                        _ => Err(Problem::bad_request(
                            "`servers` must be an array of strings",
                        )),
                    })
                    .collect::<Result<Vec<_>, _>>()?;
                servers = Some(ids);
            }
            ("servers", _) => {
                return Err(Problem::bad_request("`servers` must be an array of strings").into());
            }
            (other, _) => {
                return Err(Problem::bad_request(format!("unknown member `{other}`")).into());
            }
        }
    }
    let servers = servers.ok_or_else(|| Problem::bad_request("`servers` is required"))?;
    let thread = state.app.set_tools(&principal, id, servers).await?;
    Ok(Json(ThreadTools {
        servers: thread.job.tools,
    }))
}

/// `GET /api/config`: the public subset of the configuration, exactly `{"ui": {...}}`
/// ([ADR 0034](../../../docs/decisions/0034-one-yaml-configuration-secrets-by-reference.md)).
/// Behind the identity layer like every `/api` route. It changes only when the process restarts.
/// `GET /api/config`: the `ui` section of the configuration, and `search`, the capability of this
/// build (ADR 0068, ADR 0067 rule 3): the member is there because this process serves `searchThreads`.
/// `prompts` is the same for the prompt library (ADR 0070): the routes are always on, and the numbers are
/// what they enforce.
#[derive(Serialize)]
pub(crate) struct PublicConfigView<'a> {
    #[serde(flatten)]
    config: &'a orch_app::PublicConfig,
    search: crate::search::SearchCapability,
    prompts: crate::prompts::PromptsCapability,
    teams: crate::teams::TeamsCapability,
}

pub(crate) async fn public_config<P: Ports>(
    State(state): State<ApiState<P>>,
) -> Json<serde_json::Value> {
    let view = PublicConfigView {
        config: state.app.public_config(),
        search: crate::search::SearchCapability::default(),
        prompts: crate::prompts::PromptsCapability::default(),
        teams: crate::teams::TeamsCapability::default(),
    };
    Json(serde_json::to_value(view).unwrap_or(serde_json::Value::Null))
}

pub(crate) async fn cancel_thread<P: Ports>(
    State(state): State<ApiState<P>>,
    Extension(principal): Extension<Principal>,
    Path(id): Path<String>,
) -> ApiResult<StatusCode> {
    state.app.cancel(&principal, parse_thread_id(&id)?).await?;
    Ok(StatusCode::ACCEPTED)
}

/// The body of `POST /api/threads/{id}/sessions` (contract `ChildSessionStart`).
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct StartSessionBody {
    id: ThreadId,
    agent: String,
    /// Required by the contract; an absent one is the agent's own refusal, `bad_description`.
    description: Option<String>,
    text: String,
    #[serde(default)]
    keep_open: bool,
    /// As `forwardedProps["vymalo.tier"]`: one of the four words, or `null`.
    tier: Option<serde_json::Value>,
    /// The metadata of `text`, as an AG-UI message's: only
    /// [`PROMPT_SIGNATURE_KEY`](orch_core::PROMPT_SIGNATURE_KEY) is read.
    metadata: Option<serde_json::Map<String, serde_json::Value>>,
}

/// The answer to `startChildSession`: the request's id, which the parent's
/// `child_session_start_ended` names.
#[derive(Serialize)]
pub(crate) struct StartSessionAccepted {
    request: ThreadId,
}

/// `POST /api/threads/{id}/sessions` (`startChildSession`, ADR 0072): a person starts a helper
/// session from the thread. Asynchronous: 202 with the request's id, and the outcome is the
/// parent's `child_session_start_ended`.
pub(crate) async fn start_child_session<P: Ports>(
    State(state): State<ApiState<P>>,
    Extension(principal): Extension<Principal>,
    Path(id): Path<String>,
    ApiJson(body): ApiJson<StartSessionBody>,
) -> ApiResult<Response> {
    let parent = parse_thread_id(&id)?;
    let tier = match &body.tier {
        Some(value) => {
            orch_app::tier::parse(value).map_err(|e| Problem::bad_request(e.to_string()))?
        }
        None => None,
    };
    // The person's prompt signature, read as the AG-UI run reads a message's: a member that is not
    // text names none. The string is passed on as it arrived.
    let signed_prompt = body
        .metadata
        .as_ref()
        .and_then(|metadata| metadata.get(orch_core::PROMPT_SIGNATURE_KEY))
        .and_then(serde_json::Value::as_str)
        .map(str::to_owned);
    // ADR 0087, decision 3: `text` is the person's words, so a signing client's start is signed or
    // refused, here, before the application reads, makes or writes anything.
    // what is carried on is what the check answers: bounded, and never empty
    let signed_prompt =
        check_prompt_signature(&principal, &state.signing_clients, signed_prompt.as_deref())?
            // No claims: the contract does not say what a helper start signs (no message id, no
            // `content`, no `forwardedProps`), so none is made up (ADR 0087). It is signed and not
            // verifiable until it does.
            .map(|envelope| {
                orch_core::SignedPrompt::envelope_only(envelope.to_owned(), orch_core::Source::Chat)
            });
    state
        .app
        .start_child_session(
            &principal,
            parent,
            orch_app::StartChildSession {
                request: body.id.to_string(),
                agent: body.agent,
                description: body.description,
                text: body.text,
                keep_open: body.keep_open,
                tier,
                signed_prompt,
            },
        )
        .await?;
    let mut response = (
        StatusCode::ACCEPTED,
        Json(StartSessionAccepted { request: body.id }),
    )
        .into_response();
    if let Ok(location) = HeaderValue::from_str(&format!("/api/threads/{parent}")) {
        response.headers_mut().insert(header::LOCATION, location);
    }
    Ok(response)
}

/// The body of `POST /api/threads/{id}/session/close` (contract `ChildSessionClose`), which may be
/// absent.
#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct CloseSessionBody {
    #[serde(default)]
    cancel: bool,
}

/// The answer to `closeChildSession`.
#[derive(Serialize)]
pub(crate) struct CloseSessionAccepted {
    state: &'static str,
}

/// `POST /api/threads/{id}/session/close` (`closeChildSession`, ADR 0072): asks the agent to close
/// the helper session this thread is. The body may be absent (`cancel` is then false); 202 says
/// what the orchestrator's record holds after the request.
pub(crate) async fn close_child_session<P: Ports>(
    State(state): State<ApiState<P>>,
    Extension(principal): Extension<Principal>,
    Path(id): Path<String>,
    body: axum::body::Bytes,
) -> ApiResult<(StatusCode, Json<CloseSessionAccepted>)> {
    let child = parse_thread_id(&id)?;
    let body: CloseSessionBody = if body.iter().all(u8::is_ascii_whitespace) {
        CloseSessionBody::default()
    } else {
        serde_json::from_slice(&body)
            .map_err(|e| Problem::bad_request(format!("invalid body: {e}")))?
    };
    let closed = state
        .app
        .close_child_session(&principal, child, body.cancel)
        .await?;
    Ok((
        StatusCode::ACCEPTED,
        Json(CloseSessionAccepted {
            state: match closed {
                orch_app::ChildCloseState::Closing => "closing",
                orch_app::ChildCloseState::Closed => "closed",
            },
        }),
    ))
}

/// The thread as one downloadable JSON document (see [`crate::export`]). Authorised exactly like
/// reading the thread: the same identity layer, the same `thread.read`, the same 404 for a thread
/// the caller may not read or that does not exist.
pub(crate) async fn export_thread<P: Ports>(
    State(state): State<ApiState<P>>,
    Extension(principal): Extension<Principal>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> ApiResult<Response> {
    let id = parse_thread_id(&id)?;
    let export = state.app.export_thread(&principal, id).await?;
    // The build of the web that asks says so itself (ADR 0053): the file is assembled here, so the
    // web's revision can only reach it as a header of the request.
    let web = crate::export::web_revision(
        headers
            .get(crate::export::WEB_REVISION_HEADER)
            .and_then(|v| v.to_str().ok()),
    );
    // Pretty, because a person opens it, and a developer diffs it.
    let body = serde_json::to_vec_pretty(&crate::export::document(&export, web))
        .map_err(|e| orch_app::AppError::internal(format!("export document: {e}")))?;
    let mut response = (StatusCode::OK, body).into_response();
    let headers = response.headers_mut();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    // The id is a UUID, so the file name needs no escaping.
    if let Ok(disposition) =
        HeaderValue::from_str(&format!("attachment; filename=\"thread-{id}.json\""))
    {
        headers.insert(header::CONTENT_DISPOSITION, disposition);
    }
    // The chat, with whatever it holds: never kept by a shared cache or the browser's.
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    Ok(response)
}

/// The longest `messageId` a fork's message may carry (`ForkRequest.messageId`, as AG-UI's ids).
const MAX_MESSAGE_ID_BYTES: usize = 256;

/// The body of `POST /api/threads/{id}/fork`: where to cut (`after`, with a `text` when the fork is
/// made with its first message, or `replace` with the new `text`), and optionally the agent the
/// fork talks to and the id of the new thread.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ForkBody {
    after: Option<i64>,
    replace: Option<i64>,
    text: Option<String>,
    message_id: Option<String>,
    target: Option<AgentTarget>,
    id: Option<ThreadId>,
    /// The access tier of the fork's message or of the edit (ADR 0061): one of the four words, or
    /// `null`; read as `forwardedProps["vymalo.tier"]` is.
    tier: Option<serde_json::Value>,
    /// The interface locale of the fork's message or of the edit (ADR 0085): a BCP 47 tag, or
    /// `null`; read as `forwardedProps["vymalo.locale"]` is.
    locale: Option<serde_json::Value>,
    /// The model alias of the fork's message or of the edit (ADR 0086), or `null`; read as
    /// `forwardedProps["vymalo.model"]` is.
    model: Option<serde_json::Value>,
    /// The reasoning effort of the fork's message or of the edit (ADR 0086), or `null`; read as
    /// `forwardedProps["vymalo.reasoningEffort"]` is.
    reasoning_effort: Option<serde_json::Value>,
    /// The person's prompt signature for the fork's message or for the edit (ADR 0087, decision 3):
    /// a compact JWS, read as the AG-UI run reads `metadata["vymalo.promptSignature"]`. Required for
    /// a signing client (`auth.signingClients`) when the body writes the person's words, never
    /// logged, and in no event. Kept as a [`SignedPrompt`](orch_core::SignedPrompt) with **no
    /// claims**: this body does not say what an AG-UI message's signature covers, so it is signed
    /// and not verifiable yet.
    prompt_signature: Option<String>,
}

impl ForkBody {
    fn into_request(self) -> Result<orch_app::ForkRequest, Problem> {
        if self
            .message_id
            .as_deref()
            .is_some_and(|id| id.len() > MAX_MESSAGE_ID_BYTES)
        {
            return Err(Problem::bad_request(format!(
                "`messageId` must be at most {MAX_MESSAGE_ID_BYTES} bytes"
            )));
        }
        let tier = match &self.tier {
            Some(value) => {
                orch_app::tier::parse(value).map_err(|e| Problem::bad_request(e.to_string()))?
            }
            None => None,
        };
        let locale = match &self.locale {
            Some(value) => {
                orch_app::locale::parse(value).map_err(|e| Problem::bad_request(e.to_string()))?
            }
            None => None,
        };
        let pick = orch_app::pick::parse(self.model.as_ref(), self.reasoning_effort.as_ref())
            .map_err(|e| Problem::bad_request(e.to_string()))?;
        let at = match (self.after, self.replace) {
            // The fork is made with its first message when there is one (ADR 0042, decision 8):
            // no mentions and no UI catalog travel on this route, the AG-UI run carries them.
            (Some(seq), None) => {
                if self.message_id.is_some() && self.text.is_none() {
                    return Err(Problem::bad_request("`messageId` goes with `text`"));
                }
                // a tier is the tier of a message, and is never dropped without a word
                if tier.is_some() && self.text.is_none() {
                    return Err(Problem::bad_request("`tier` goes with `text`"));
                }
                // a locale is a message's too
                if locale.is_some() && self.text.is_none() {
                    return Err(Problem::bad_request("`locale` goes with `text`"));
                }
                // so is a pick, and it is checked against the card, never dropped
                if pick.is_some() && self.text.is_none() {
                    return Err(Problem::bad_request(
                        "`model` and `reasoningEffort` go with `text`",
                    ));
                }
                // a signature is a message's too (ADR 0087): a fork that writes no words carries none
                if self.prompt_signature.is_some() && self.text.is_none() {
                    return Err(Problem::bad_request("`promptSignature` goes with `text`"));
                }
                orch_app::ForkAt::AfterTurn {
                    seq,
                    first: self.text.map(|text| orch_app::FirstMessage {
                        text,
                        message_id: self.message_id,
                        run_id: None,
                        origin: orch_core::Origin::default(),
                        ui_catalog: None,
                        mentions: Vec::new(),
                        tier,
                        locale,
                        pick,
                        signed_prompt: self.prompt_signature.map(|envelope| {
                            orch_core::SignedPrompt::envelope_only(
                                envelope,
                                orch_core::Source::Chat,
                            )
                        }),
                    }),
                }
            }
            (None, Some(seq)) => orch_app::ForkAt::Replace {
                seq,
                text: self
                    .text
                    .ok_or_else(|| Problem::bad_request("`replace` needs the new `text`"))?,
                message_id: self.message_id,
                tier,
                locale,
                pick,
                signed_prompt: self.prompt_signature.map(|envelope| {
                    orch_core::SignedPrompt::envelope_only(envelope, orch_core::Source::Chat)
                }),
            },
            (Some(_), Some(_)) => {
                return Err(Problem::bad_request("give `after` or `replace`, not both"));
            }
            (None, None) => return Err(Problem::bad_request("give `after` or `replace`")),
        };
        Ok(orch_app::ForkRequest {
            at,
            target: self.target,
            id: self.id,
        })
    }
}

/// Forks the thread (see [`orch_app::App::fork_thread`]): 201 with the new thread and its
/// `Location`; 200 with the existing one when the body's `id` is a fork of this thread made
/// already (for `after` with `text`, the fork that very request made). `after` with `text` makes
/// the fork with its first message, `queued` (ADR 0042). 400 for a body that cannot be read or a text or target that cannot be used, 403 for an
/// agent their roles do not allow, 404 for a thread that is not the caller's, 409 while the turn is going on (`turn_open`) or for an id
/// another thread has, 422 for a point that is not in the log or not a person's message.
///
/// A fork with `text` (its first message, or the replacement an edit makes) writes and delegates
/// the person's words, so it is a prompt (ADR 0087, decision 3): a signing client's body must carry
/// `promptSignature`, checked here — before anything is written — with the same 403
/// `prompt_signature_invalid` as the AG-UI run.
///
/// The body is read as an object first, so that an array or a member this API does not know is
/// refused, not skipped.
pub(crate) async fn fork_thread<P: Ports>(
    State(state): State<ApiState<P>>,
    Extension(principal): Extension<Principal>,
    Path(id): Path<String>,
    ApiJson(body): ApiJson<serde_json::Map<String, serde_json::Value>>,
) -> ApiResult<Response> {
    let id = parse_thread_id(&id)?;
    let mut body: ForkBody = serde_json::from_value(serde_json::Value::Object(body))
        .map_err(|e| Problem::bad_request(format!("invalid body: {e}")))?;
    // ADR 0087, decision 3: a fork that writes the person's words — its first message, or the
    // replacement an edit makes — is a prompt, and a signing client's must carry its envelope. A
    // fork with no message writes no words and is never refused for one. The check is the AG-UI
    // run's own (`orch_api::check_prompt_signature`), and it runs before `fork_thread` writes
    // anything. What is carried on is **what the check answers**, not what the body held: bounded,
    // and empty (or too long) from a client that is not a signing one dropped rather than passed on.
    if body.text.is_some() {
        body.prompt_signature = crate::check_prompt_signature(
            &principal,
            &state.signing_clients,
            body.prompt_signature.as_deref(),
        )?
        .map(str::to_owned);
    }
    let forked = state
        .app
        .fork_thread(&principal, id, body.into_request()?)
        .await?;
    let status = if forked.created {
        StatusCode::CREATED
    } else {
        StatusCode::OK
    };
    let location = format!("/api/threads/{}", forked.thread.id);
    let mut response = (status, Json(forked.thread)).into_response();
    if let Ok(location) = HeaderValue::from_str(&location) {
        response.headers_mut().insert(header::LOCATION, location);
    }
    Ok(response)
}

/// Contract `Branches`.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct BranchesView {
    root: ThreadId,
    points: Vec<BranchPointView>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct BranchPointView {
    seq: i64,
    index: usize,
    siblings: Vec<SiblingBody>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct SiblingBody {
    thread_id: ThreadId,
    seq: i64,
    title: String,
}

/// The messages of the thread that have other versions (see [`orch_app::App::branches`]).
pub(crate) async fn list_branches<P: Ports>(
    State(state): State<ApiState<P>>,
    Extension(principal): Extension<Principal>,
    Path(id): Path<String>,
) -> ApiResult<Json<BranchesView>> {
    let branches = state
        .app
        .branches(&principal, parse_thread_id(&id)?)
        .await?;
    Ok(Json(BranchesView {
        root: branches.root,
        points: branches
            .points
            .into_iter()
            .map(|p| BranchPointView {
                seq: p.seq,
                index: p.index,
                siblings: p
                    .siblings
                    .into_iter()
                    .map(|s| SiblingBody {
                        thread_id: s.thread_id,
                        seq: s.seq,
                        title: s.title,
                    })
                    .collect(),
            })
            .collect(),
    }))
}

/// Contract `Me`: who the caller is and what their roles let them do.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Me {
    user: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    email: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    name: Option<String>,
    roles: Vec<String>,
    permissions: Vec<PermissionView>,
    agents: AgentsView,
    /// What the deployment lets this person share their threads as (ADR 0040): its cap when their
    /// roles hold `thread.share`, else `disabled`.
    sharing: &'static str,
    /// The highest access tier the person may pick for a message (ADR 0061): the highest cap of
    /// their roles (`auth.roles.<role>.maxTier`), absent when any of their roles has none. A hint
    /// for the screen, never a check.
    #[serde(skip_serializing_if = "Option::is_none")]
    max_tier: Option<&'static str>,
}

/// Contract `Permission`.
#[derive(Serialize)]
struct PermissionView {
    permission: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    scope: Option<&'static str>,
}

/// Contract `MeAgents`: the agents the person's roles name, for each agent permission.
#[derive(Serialize)]
struct AgentsView {
    read: Vec<String>,
    invoke: Vec<String>,
}

/// `GET /api/me`: who the caller is, the roles that count, and what those roles grant. It is for
/// a client to show what its person may do and hide what they may not; it is never a check, the
/// orchestrator enforces every request. It answers a person whose roles grant nothing (every
/// other route is 403 for them), so a client can say why.
pub(crate) async fn me<P: Ports>(
    State(state): State<ApiState<P>>,
    Extension(principal): Extension<Principal>,
) -> Response {
    let access = state.app.access(&principal);
    let me = Me {
        user: principal.user.to_string(),
        email: principal.email.clone(),
        name: principal.name.clone(),
        roles: access.roles().map(ToString::to_string).collect(),
        permissions: access
            .permissions()
            .into_iter()
            .map(|(permission, scope)| PermissionView {
                permission: permission.as_str(),
                scope: scope.map(Scope::as_str),
            })
            .collect(),
        agents: AgentsView {
            read: access.agents(Permission::AgentRead).patterns(),
            invoke: access.agents(Permission::AgentInvoke).patterns(),
        },
        sharing: state.app.sharing_mode_for(&principal).as_str(),
        max_tier: access.max_tier().map(orch_core::AccessTier::as_str),
    };
    let mut response = Json(me).into_response();
    // Who a person is and what they may do changes with their token: never kept.
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}
