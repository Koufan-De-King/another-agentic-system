//! `POST /agui/agents/{agentId}`.

use axum::Extension;
use axum::body::{Bytes, to_bytes};
use axum::extract::{Path, Request, State};
use axum::http::StatusCode;
use axum::response::sse::Sse;
use axum::response::{IntoResponse, Response};
use orch_agui_projection::Projector;
use orch_agui_projection::{
    InputError, SignedSource, ThreadMeta, ThreadView, Translation, held_message_ids,
    release_selector, thread_id_of, translate_with_warnings,
};
use orch_agui_proto::RunAgentInput;
use orch_api::sse::{bounded, hold, keep_alive, stream_budget, stream_headers};
use orch_api::{ApiError, Problem, Received, check_prompt_signature, prompt_claims};
use orch_app::{
    App, AppError, ApplyOutcome, Creation, FirstMessage, GateLayer, Inbound, NewThread,
    THREAD_GATE_KEY, THREAD_LOCALE_KEY, THREAD_MENTIONS_KEY, THREAD_MODEL_KEY,
    THREAD_REASONING_KEY, THREAD_TIER_KEY, THREAD_TOOLS_KEY, THREAD_UI_CATALOG_KEY,
    check_catalog_schemas, locale, mentions, pick, tier,
};
use orch_core::{
    AccessTier, AgentId, AgentTarget, Event, Input, LocaleHint, Mention, ModelPick, Origin,
    PromptClaims, ThreadId, ThreadRecord, UiCatalogData, fork_message, is_fork_at, report,
};
use orch_ports::{Clock, Ports, Principal};

use crate::refuse::{check_accept, check_json, input_error};
use crate::snapshots;
use crate::stream::{Feed, Start, frames};
use crate::{Intake, MAX_BODY_BYTES, State as SurfaceState};

/// `forwardedProps["vymalo.fork"]` (ADR 0042): the run creates its thread as a fork.
const THREAD_FORK_KEY: &str = "vymalo.fork";
/// Longest `runId` or message id we record in the log.
const MAX_ID_BYTES: usize = 256;
/// A request that keeps racing another for the same thread gives up after this many looks.
const MAX_ATTEMPTS: usize = 3;

pub(crate) async fn run<P: Ports>(
    State(state): State<SurfaceState<P>>,
    Extension(principal): Extension<Principal>,
    Path(agent_id): Path<String>,
    request: Request,
) -> Result<Response, ApiError> {
    let (parts, body) = request.into_parts();
    check_accept(&parts.headers)?;
    check_json(&parts.headers)?;
    let bytes = to_bytes(body, MAX_BODY_BYTES).await.map_err(|_| {
        Problem::new(
            StatusCode::PAYLOAD_TOO_LARGE,
            format!("the request body is larger than {MAX_BODY_BYTES} bytes, or could not be read"),
        )
    })?;
    let parsed = RunAgentInput::parse(&bytes)
        .map_err(|e| Problem::bad_request(format!("invalid run input: {}", report(&e))))?;
    if !parsed.dropped.is_empty() {
        tracing::warn!(dropped = ?parsed.dropped, "members of the run input that AG-UI does not define were dropped");
    }
    let input = parsed.input;
    check_ids(&input)?;
    let gate = gate_request(&input)?;
    let catalog = catalog_request(&input)?;
    let tools = tools_request(&input)?;
    let mentioned = mentions_request(&input)?;
    let tiered = tier_request(&input)?;
    let locale = locale_request(&input)?;
    let picked = pick_request(&input)?;
    let fork = fork_request(&input, gate.is_some(), &tools)?;
    let thread = thread_id_of(&input).map_err(|e| input_error(&e))?;
    // A request that names an agent by an alias is about the agent (ADR 0049).
    let agent = state.app.canonical_agent(&AgentId::new(agent_id.as_str()));
    // What a signature covers is what was sent (ADR 0087): the segment before the alias, and the
    // body's own bytes.
    let arrived = Arrived {
        body: &bytes,
        agent: &agent_id,
        intake: &state.intake,
    };
    // Read from the registry now (ADR 0022): an agent the platform removed is "no such agent",
    // and a registry that cannot say is a 503, never a 404. So is an agent whose audience leaves
    // the person out (ADR 0045): what they may not read is, to them, not there. The one exception
    // is the person's own thread on that agent, which they already have: a message to it is
    // refused further on, 403, as when `agent.invoke` stops covering its agent (decision 1.8).
    if state.app.find_agent(&principal, &agent).await?.is_none()
        && !(state.app.resolve_agent(&agent).await?.is_some()
            && continues_own_thread(&state.app, &principal, &agent, thread).await?)
    {
        return Err(Problem::not_found("no such agent").into());
    }
    for _ in 0..MAX_ATTEMPTS {
        if let Some(feed) = attempt(
            &state,
            &principal,
            &agent,
            thread,
            &input,
            &arrived,
            &Requested {
                gate: gate.as_ref(),
                catalog: catalog.as_ref(),
                tools: &tools,
                mentions: &mentioned,
                tier: tiered,
                locale: locale.as_ref(),
                pick: picked.as_ref(),
                fork,
            },
        )
        .await?
        {
            // As long as the shortest of the token the run was started with (ADR 0033), an hour,
            // and the deployment's lifetime (ADR 0082): the client reopens and attaches with the
            // same `runId`.
            let budget = stream_budget(&principal, state.app.ports().clock().now(), state.lifetime);
            let stream = hold(bounded(frames(feed), budget), state.app.open_subscriber());
            let sse = Sse::new(stream).keep_alive(keep_alive(state.keepalive));
            return Ok((stream_headers(), sse).into_response());
        }
    }
    // Another request for this thread kept winning the race.
    Err(AppError::Contended.into())
}

/// Whether `thread` is the person's own and talks to `agent` (an alias of it counts, ADR 0049).
async fn continues_own_thread<P: Ports>(
    app: &std::sync::Arc<App<P>>,
    principal: &Principal,
    agent: &AgentId,
    thread: ThreadId,
) -> Result<bool, ApiError> {
    match app.find_thread(principal, thread).await {
        Ok(Some(record)) => Ok(app.canonical_agent(&record.target.agent_id) == *agent),
        // not theirs, not there, or a person who may not write: not a continuation
        Ok(None) | Err(AppError::NotFound | AppError::Forbidden { .. }) => Ok(false),
        Err(other) => Err(other.into()),
    }
}

/// The gate the run asks for, `forwardedProps["vymalo.gate"]` (ADR 0018): `{require?,
/// maxAttempts?}`. It is read whether or not the run creates the thread, so a malformed one is
/// a 400 every time. It applies when the run creates the thread, whose gate is fixed then; a run
/// that continues a thread and asks for a different gate is a 409 (see `attempt`). Whether the
/// request is allowed (it may add sources and change the attempts within the cap, never remove
/// a source) is decided by [`App::create_thread_as`].
fn gate_request(input: &RunAgentInput) -> Result<Option<GateLayer>, Problem> {
    let Some(value) = input
        .forwarded_props
        .as_ref()
        .and_then(|props| props.get(THREAD_GATE_KEY))
    else {
        return Ok(None);
    };
    GateLayer::from_json(value).map_err(|e| Problem::bad_request(e.to_string()))
}

/// The UI catalog the run carries, `forwardedProps["vymalo.uiCatalog"]` (ADR 0023): `{catalogId,
/// version, digest, catalog}`, the screen's component catalog. Like the gate it is read on every
/// run, so a malformed one is refused every time, before anything is written: the envelope rules
/// of [`UiCatalogData::from_json`] (**400**, **413** for a catalog over 64 KiB) and the schema
/// check of [`check_catalog_schemas`] (**400**). It is applied only when the run applies an input:
/// a run that attaches to one already in the log ignores it, which is what makes a retry of the
/// same request harmless.
fn catalog_request(input: &RunAgentInput) -> Result<Option<UiCatalogData>, ApiError> {
    let Some(value) = input
        .forwarded_props
        .as_ref()
        .and_then(|props| props.get(THREAD_UI_CATALOG_KEY))
        .filter(|value| !value.is_null())
    else {
        return Ok(None);
    };
    let catalog = UiCatalogData::from_json(value).map_err(|e| {
        let status = if e.is_too_large() {
            StatusCode::PAYLOAD_TOO_LARGE
        } else {
            StatusCode::BAD_REQUEST
        };
        Problem::new(status, format!("invalid {THREAD_UI_CATALOG_KEY}: {e}"))
    })?;
    check_catalog_schemas(&catalog)
        .map_err(|e| Problem::bad_request(format!("invalid {THREAD_UI_CATALOG_KEY}: {e}")))?;
    Ok(Some(catalog))
}

/// The MCP servers the run attaches, `forwardedProps["vymalo.tools"]` (ADR 0024): an array of
/// server ids, `[]` or absent for none. Like the gate it is read on every run, so one that is not an
/// array of strings is a 400 every time, before anything is written. It applies when the run creates
/// the thread; on a run that continues one it is ignored (with a warning: use
/// `PUT /api/threads/{id}/tools`), which is also what makes a retry of the creating run harmless.
/// Whether each id names a server the deployment offers for the agent, and how many there are, is
/// decided by [`App::create_thread_as`] (422).
fn tools_request(input: &RunAgentInput) -> Result<Vec<String>, Problem> {
    let Some(value) = input
        .forwarded_props
        .as_ref()
        .and_then(|props| props.get(THREAD_TOOLS_KEY))
        .filter(|value| !value.is_null())
    else {
        return Ok(Vec::new());
    };
    let malformed =
        || Problem::bad_request(format!("{THREAD_TOOLS_KEY} must be an array of server ids"));
    value
        .as_array()
        .ok_or_else(malformed)?
        .iter()
        .map(|id| id.as_str().map(str::to_owned).ok_or_else(malformed))
        .collect()
}

/// The agents the run's message mentions, `forwardedProps["vymalo.mentions"]` (ADR 0026,
/// [`mentions-v1`](../../../../docs/api/mentions-v1.md)): an array of at most 16 references
/// `{agentId, label, start, end, cardUrl?}`, `null` or absent for none. Like the gate it is read on
/// every run, so one that is not an array of references of that shape is a **400** every time,
/// before anything is written. Whether the references hold against the message, the registry and
/// the person's roles (**422**, **503**) is decided by [`App`] when the message is applied
/// ([`mentions::check`] and [`App::create_thread_as`] or [`App::submit`]), before it is written.
fn mentions_request(input: &RunAgentInput) -> Result<Vec<Mention>, Problem> {
    let Some(value) = input
        .forwarded_props
        .as_ref()
        .and_then(|props| props.get(THREAD_MENTIONS_KEY))
    else {
        return Ok(Vec::new());
    };
    mentions::parse(value).map_err(|e| Problem::bad_request(e.to_string()))
}

/// The access tier the run's message names, `forwardedProps["vymalo.tier"]` (ADR 0061,
/// [`access-tier-v1`](../../../../docs/api/access-tier-v1.md)): one of `plan`, `edits`, `auto`,
/// `bypass`, `null` or absent for none. Like the mentions it is read on every run, so one that is
/// not one of the four words is a **400** every time, before anything is written. Whether the
/// person's roles allow it and the agent's live card honours it (**422**, **503**) is decided by
/// [`App`] when the message is applied ([`App::create_thread_as`], [`App::submit`] and the fork's
/// first message), before it is written: it is never silently dropped.
fn tier_request(input: &RunAgentInput) -> Result<Option<AccessTier>, Problem> {
    let Some(value) = input
        .forwarded_props
        .as_ref()
        .and_then(|props| props.get(THREAD_TIER_KEY))
    else {
        return Ok(None);
    };
    tier::parse(value).map_err(|e| Problem::bad_request(e.to_string()))
}

/// The interface locale of the run's message, `forwardedProps["vymalo.locale"]` (ADR 0085,
/// [`locale-v1`](../../../../docs/api/locale-v1.md)): a BCP 47 tag, `null` or absent for none. Like
/// the tier it is read on every run, so one that is not a tag is a **400** every time, before
/// anything is written. Nothing else checks it: it is a hint, recorded on the `user_message` (the
/// log is the state) and carried on the message to an agent whose live card lists the extension,
/// and shown by no projection.
fn locale_request(input: &RunAgentInput) -> Result<Option<LocaleHint>, Problem> {
    let Some(value) = input
        .forwarded_props
        .as_ref()
        .and_then(|props| props.get(THREAD_LOCALE_KEY))
    else {
        return Ok(None);
    };
    locale::parse(value).map_err(|e| Problem::bad_request(e.to_string()))
}

/// The model and the reasoning effort of the run's message, `forwardedProps["vymalo.model"]` and
/// `["vymalo.reasoningEffort"]` (ADR 0086, [`model-pick-v1`](../../../../docs/api/model-pick-v1.md)):
/// a string each, `null` or absent for none. Read on every run, so a value that is not one is a
/// **400** every time. Unlike the locale it is **not a hint**: the application checks it against
/// the agent's live card and refuses (422) what is not offered, before anything is written.
fn pick_request(input: &RunAgentInput) -> Result<Option<ModelPick>, Problem> {
    let Some(props) = input.forwarded_props.as_ref() else {
        return Ok(None);
    };
    pick::parse(props.get(THREAD_MODEL_KEY), props.get(THREAD_REASONING_KEY))
        .map_err(|e| Problem::bad_request(e.to_string()))
}

/// Where the run's thread is cut from, `forwardedProps["vymalo.fork"]` (ADR 0042, decision 8):
/// `{from, after}`, the thread to fork (a UUID) and an event of the turn to copy up to the end of.
/// With it the run creates its thread as a fork of `from` and its message is the fork's first,
/// in one transaction ([`App::fork_and_send`]). Like the gate it is read on every run, so one that
/// is not an object of exactly those two members, or whose `from` is not a UUID or `after` not an
/// integer, is a **400** every time, before anything is written; so is one that comes with
/// `vymalo.gate` or `vymalo.tools` (a fork has the deployment's gate and its parent's tools,
/// ADR 0029). It is applied only when the run creates the thread; a thread that exists already is
/// the replay of the fork when it is that fork, else a **409** (see `attempt`).
fn fork_request(
    input: &RunAgentInput,
    gate: bool,
    tools: &[String],
) -> Result<Option<ForkRun>, Problem> {
    let Some(value) = input
        .forwarded_props
        .as_ref()
        .and_then(|props| props.get(THREAD_FORK_KEY))
        .filter(|value| !value.is_null())
    else {
        return Ok(None);
    };
    let malformed = || {
        Problem::bad_request(format!(
            "{THREAD_FORK_KEY} must be {{\"from\": the thread to fork, \"after\": an event of the turn to copy}}"
        ))
    };
    let object = value.as_object().ok_or_else(malformed)?;
    if object.keys().any(|key| key != "from" && key != "after") {
        return Err(malformed());
    }
    let from = object
        .get("from")
        .and_then(|v| v.as_str())
        .and_then(|from| from.parse::<ThreadId>().ok())
        .ok_or_else(malformed)?;
    let after = object
        .get("after")
        .and_then(|v| v.as_i64())
        .ok_or_else(malformed)?;
    if gate || !tools.is_empty() {
        return Err(Problem::bad_request(format!(
            "{THREAD_FORK_KEY} cannot come with {THREAD_GATE_KEY} or {THREAD_TOOLS_KEY}: a fork \
             has the deployment's gate and the tools of the thread it was cut from"
        )));
    }
    Ok(Some(ForkRun { from, after }))
}

/// The thread a run forks and where (`vymalo.fork`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ForkRun {
    from: ThreadId,
    after: i64,
}

/// Gives the mentions of the run to the first input that is a message (a stop included), once:
/// they are the message's own, and offsets index its text. Every other input is left as it is.
fn mentioning(mut input: Input, mentions: &mut Vec<Mention>) -> Input {
    if let Input::UserMessage { mentions: own, .. } | Input::StopAndSend { mentions: own, .. } =
        &mut input
    {
        *own = std::mem::take(mentions);
    }
    input
}

/// Gives the access tier of the run to the first input that is a message (a stop included), once:
/// it is the message's own. Every other input is left as it is.
fn tiering(mut input: Input, tier: &mut Option<AccessTier>) -> Input {
    if let Input::UserMessage { tier: own, .. } | Input::StopAndSend { tier: own, .. } = &mut input
    {
        *own = tier.take();
    }
    input
}

/// Gives the interface locale of the run to the first input that is a message (a stop included),
/// once: it is the message's own, as its tier is. Every other input is left as it is.
fn localizing(mut input: Input, locale: &mut Option<LocaleHint>) -> Input {
    if let Input::UserMessage { locale: own, .. } | Input::StopAndSend { locale: own, .. } =
        &mut input
    {
        *own = locale.take();
    }
    input
}

/// Gives the model pick of the run to the first input that is a message (a stop included), once: it
/// is the message's own, as its tier is. Every other input is left as it is.
fn picking(mut input: Input, picked: &mut Option<ModelPick>) -> Input {
    if let Input::UserMessage { pick: own, .. } | Input::StopAndSend { pick: own, .. } = &mut input
    {
        *own = picked.take();
    }
    input
}

/// Gives the first input that is a message or an action the catalog the run carried, once. Every
/// variant is listed, so that a new input must be decided here.
fn carrying(mut input: Input, catalog: &mut Option<UiCatalogData>) -> Input {
    match &mut input {
        Input::UserMessage { catalog: own, .. }
        | Input::StopAndSend { catalog: own, .. }
        | Input::UiAction { catalog: own, .. } => *own = catalog.take(),
        Input::Redeliver { .. }
        | Input::Cancel { .. }
        | Input::Agent { .. }
        | Input::DeliveryFailed { .. }
        | Input::CancelledBeforeStart
        | Input::CancelRejected { .. }
        | Input::CiReported(_)
        | Input::VerifierReported { .. }
        | Input::VerifierFailed { .. }
        | Input::Step { .. }
        | Input::Answer { .. }
        | Input::TimerFired(_)
        | Input::Rename { .. }
        | Input::Share { .. }
        | Input::Unshare { .. }
        | Input::Titled { .. }
        | Input::TitleDeclined { .. }
        | Input::SetDescription { .. }
        | Input::Described { .. }
        | Input::DescriptionDeclined { .. }
        | Input::Suggested { .. }
        | Input::SuggestionsDeclined { .. }
        | Input::SetTools { .. }
        | Input::AgentBuild { .. }
        | Input::Ask { .. }
        | Input::AskSent { .. }
        | Input::AskFinished { .. }
        | Input::AskFailed { .. }
        | Input::AskUsage { .. }
        | Input::ChildSession { .. }
        | Input::ChildSessionSaid(_)
        | Input::RoundStarted { .. }
        | Input::StartSession { .. }
        | Input::SessionStartEnded { .. }
        | Input::CloseSession { .. }
        | Input::SessionCloseFailed { .. }
        | Input::RoundSent { .. } => {}
    }
    input
}

/// The ids we write into the log are bounded.
fn check_ids(input: &RunAgentInput) -> Result<(), Problem> {
    let too_long = std::iter::once(input.run_id.as_str())
        .chain(input.messages.iter().map(|m| m.id().as_str()))
        .any(|id| id.len() > MAX_ID_BYTES);
    if too_long {
        return Err(Problem::bad_request(format!(
            "ids must be at most {MAX_ID_BYTES} bytes"
        )));
    }
    Ok(())
}

pub(crate) fn meta_of(thread: &ThreadRecord) -> ThreadMeta {
    ThreadMeta {
        thread_id: thread.id,
        title: thread.title.clone(),
        description: thread.description.clone(),
        target: thread.target.clone(),
        gate: thread.job.gate.clone(),
        // the helper and `keep_open` are fixed when the session opens, so the current ledger gives
        // the card the same on every replay of the log
        child: thread
            .job
            .child
            .as_ref()
            .map(|c| orch_agui_projection::ChildMeta {
                agent: c.agent.clone(),
                keep_open: c.keep_open,
            }),
    }
}

/// Every event of the thread, oldest first.
async fn whole_log<P: Ports>(
    app: &App<P>,
    principal: &Principal,
    id: ThreadId,
) -> Result<Vec<Event>, AppError> {
    snapshots::load_events(app, principal, id, 0).await
}

/// The idempotency key of an input: a retry of the same message (or of the same answer or
/// action, which have no message id) is the same input.
fn key_of(thread: ThreadId, input: &Input) -> Option<String> {
    match input {
        Input::UserMessage {
            message_id: Some(id),
            ..
        }
        | Input::StopAndSend {
            message_id: Some(id),
            ..
        } => Some(format!("agui:{thread}:msg:{id}")),
        Input::UserMessage {
            run_id: Some(id), ..
        }
        | Input::StopAndSend {
            run_id: Some(id), ..
        } => Some(format!("agui:{thread}:run:{id}")),
        // An action has no message id: its run id is the key, like an answer's.
        Input::UiAction { action, .. } => action
            .run_id
            .as_ref()
            .map(|id| format!("agui:{thread}:run:{id}")),
        Input::UserMessage { .. }
        | Input::StopAndSend { .. }
        | Input::Redeliver { .. }
        | Input::Cancel { .. }
        | Input::Agent { .. }
        | Input::DeliveryFailed { .. }
        | Input::CancelledBeforeStart
        | Input::CancelRejected { .. }
        | Input::CiReported(_)
        | Input::VerifierReported { .. }
        | Input::VerifierFailed { .. }
        | Input::Step { .. }
        | Input::Answer { .. }
        | Input::TimerFired(_)
        | Input::Rename { .. }
        | Input::Share { .. }
        | Input::Unshare { .. }
        | Input::Titled { .. }
        | Input::TitleDeclined { .. }
        | Input::SetDescription { .. }
        | Input::Described { .. }
        | Input::DescriptionDeclined { .. }
        | Input::Suggested { .. }
        | Input::SuggestionsDeclined { .. }
        | Input::SetTools { .. }
        | Input::AgentBuild { .. }
        | Input::Ask { .. }
        | Input::AskSent { .. }
        | Input::AskFinished { .. }
        | Input::AskFailed { .. }
        | Input::AskUsage { .. }
        | Input::ChildSession { .. }
        | Input::ChildSessionSaid(_)
        | Input::RoundStarted { .. }
        | Input::StartSession { .. }
        | Input::SessionStartEnded { .. }
        | Input::CloseSession { .. }
        | Input::SessionCloseFailed { .. }
        | Input::RoundSent { .. } => None,
    }
}

/// What a run asks for beside its messages, read before anything is written: from its
/// `forwardedProps`, the gate, the UI catalog, the MCP servers to attach, the agents the message
/// mentions, the access tier of the message, the model and reasoning pick, and the thread to make
/// the thread a fork of; and, from the **new message's metadata**, the person's prompt signature
/// (ADR 0087), which the projection reads into the input it builds (the presence check is
/// `check_prompt_signature`'s, on that input).
struct Requested<'a> {
    gate: Option<&'a GateLayer>,
    catalog: Option<&'a UiCatalogData>,
    tools: &'a [String],
    mentions: &'a [Mention],
    tier: Option<AccessTier>,
    locale: Option<&'a LocaleHint>,
    pick: Option<&'a ModelPick>,
    fork: Option<ForkRun>,
}

/// What the check of a prompt signature needs (ADR 0087): the request as it arrived, which is what
/// a signature covers, and the deployment's [`Intake`].
struct Arrived<'a> {
    /// The body's bytes.
    body: &'a Bytes,
    /// The `agentId` path segment, percent-decoded once (by the router), alias and all.
    agent: &'a str,
    /// Who must sign, and the `aud` of the claims. Never read from the request.
    intake: &'a Intake,
}

/// The claims of the person's signed message (ADR 0087, decision 2), made from the part of the
/// request `source` names, **as it arrived**.
///
/// **The body is read again as plain JSON, and nothing here is hashed from the typed
/// [`RunAgentInput`].** [`RunAgentInput::parse`] drops every member AG-UI does not define, inside a
/// content part too (and inside a `resume` entry), so `content` serialised from the typed view can
/// differ from what the person's app hashed, and the verifier would refuse a message nobody
/// touched. The raw `forwardedProps` is read the same way.
fn claims_of(
    arrived: &Arrived<'_>,
    aud: &str,
    thread: &str,
    source: &SignedSource,
    envelope: &str,
) -> Result<PromptClaims, ApiError> {
    // the same bytes the typed view was parsed from, so none of this can fail
    let unreadable = || AppError::internal("the signed part of a parsed request is not there");
    let body: serde_json::Value = serde_json::from_slice(arrived.body).map_err(|_| unreadable())?;
    let (array, index, member) = match source {
        SignedSource::Message { index, .. } => ("messages", *index, "content"),
        SignedSource::Resume { index, .. } => ("resume", *index, "payload"),
    };
    let content = body
        .get(array)
        .and_then(|entries| entries.get(index))
        .and_then(|entry| entry.get(member))
        .ok_or_else(unreadable)?;
    Ok(prompt_claims(
        aud,
        &Received {
            thread,
            agent: arrived.agent,
            msg: source.msg(),
            content,
            forwarded_props: body.get("forwardedProps"),
        },
        envelope,
    ))
}

/// One look at the thread and one try at doing what the request asks. `None` means "look
/// again": a concurrent request with the same ids got there first, and this one is now a retry
/// of it (an attach).
async fn attempt<P: Ports>(
    state: &SurfaceState<P>,
    principal: &Principal,
    agent: &AgentId,
    thread: ThreadId,
    input: &RunAgentInput,
    arrived: &Arrived<'_>,
    requested: &Requested<'_>,
) -> Result<Option<Feed>, ApiError> {
    let Requested {
        gate,
        catalog,
        tools,
        mentions,
        tier,
        locale,
        pick,
        fork,
    } = *requested;
    let user = &principal.user;
    let app = &state.app;
    let snapshots = state.snapshots.as_ref();
    // The thread as the log holds it now, if there is one, and the person may act on it: a run
    // writes (a thread someone else owns is not the caller's to run, ADR 0033). Its projection is
    // the one the cache holds plus the events the log has after it, so a long thread is not folded
    // again on every send (ANR-1701, `snapshots`).
    let known = match app.find_thread(principal, thread).await? {
        Some(record) => {
            let folded = snapshots.fold(app, principal, &record).await?;
            Some((record, folded))
        }
        None => None,
    };
    // The ids the MCP surface derives from a user and a request id are not for a consumer to
    // choose (ADR 0019): a thread could be created under an id another user's `start_job` will
    // need. A job that exists is still continued here.
    if known.is_none() && thread.is_derived() {
        return Err(Problem::bad_request(format!(
            "thread ids of UUID version {} are reserved for jobs started over MCP; mint a \
             UUIDv7 (or any other version) for a new thread",
            ThreadId::DERIVED_VERSION
        ))
        .into());
    }
    // A run that makes its thread a fork, on a thread that exists: the replay of the fork it made
    // when this is that fork (the response to the first attempt was lost: attach, write nothing),
    // any other thread with this id is a conflict (ADR 0042, decision 9).
    let replay = match (&known, fork) {
        (Some((record, _)), Some(fork)) => {
            // A fork's log begins with a copy of its parent's up to the cut, so telling this fork
            // from another one reads the whole log, not the tail the cache may hold.
            let events = whole_log(app, principal, thread).await?;
            let cut = record.forked_from.map_or(0, |f| f.seq);
            let mine = fork_message(&events, cut)
                .is_some_and(|m| m.run_id.as_deref() == Some(input.run_id.as_str()));
            if !(mine && is_fork_at(record, &events, fork.from, fork.after)) {
                return Err(Problem::new(
                    StatusCode::CONFLICT,
                    format!(
                        "a thread with this id exists and is not the fork {THREAD_FORK_KEY} \
                         names; a fork is made once, by the run that creates its thread"
                    ),
                )
                .into());
            }
            true
        }
        _ => false,
    };
    let view = match &known {
        Some((_, folded)) => folded.projector.view(user),
        None => ThreadView::new_thread(user.clone()),
    };
    // A thread keeps the id it was created with, which may be an alias of the agent the URL names
    // (ADR 0049): that is the same agent.
    let requested = match &known {
        Some((record, _)) if app.canonical_agent(&record.target.agent_id) == *agent => {
            &record.target.agent_id
        }
        _ => agent,
    };
    view.ensure_agent(requested).map_err(|e| input_error(&e))?;
    // A thread's gate is fixed when it is created (ADR 0016). A run that continues the thread
    // (a follow-up, an answer, the loser of a race to create it) and asks for a different one
    // is refused, not silently served under the gate the thread has.
    if let (Some((record, _)), Some(request)) = (&known, gate)
        && app.gate_request_changes(&record.job.gate, request)?
    {
        return Err(Problem::new(
            StatusCode::CONFLICT,
            "this run asks for a verification gate different from the one the thread has; a \
             thread's gate is fixed when it is created: send the run without `vymalo.gate`, or \
             with the gate the thread has (see `job` in its state), or start a new thread",
        )
        .into());
    }
    let Translation {
        mut inputs,
        warnings,
        attach,
        signed_source,
    } = translate_with_warnings(input, &view).map_err(|e| input_error(&e))?;
    for warning in &warnings {
        tracing::warn!(%thread, %warning, "part of the run input was ignored");
    }
    // ADR 0087, decisions 1 and 7: a prompt from a signing client must carry its envelope, and it
    // is checked here — after the thread, the agent and the translation are known, and before
    // `create_thread_as`, `fork_and_send` or `submit` writes anything. **Only an input that writes
    // the person's words is a prompt**: an attach, a cancel and a surface action are not, and are
    // never refused for a missing signature. The envelope is the one the projection read from the
    // raw source (the new message's `metadata`, or an answer's `resume` entry), passed on as it
    // arrived or not at all: every client's is bounded here, before a Stop & send can hold it.
    let prompt = inputs.iter_mut().find_map(|input| match input {
        Input::UserMessage { signed_prompt, .. } | Input::StopAndSend { signed_prompt, .. } => {
            Some(signed_prompt)
        }
        _ => None,
    });
    if let Some(signed_prompt) = prompt {
        let received = signed_prompt.as_ref().map(|p| p.envelope.as_str());
        // an empty or over-long value of a client that is not asked for one is not carried
        if check_prompt_signature(principal, &arrived.intake.signing_clients, received)?.is_none() {
            *signed_prompt = None;
        }
        // What a verifier needs beside the envelope is computed here, where the request is still
        // in hand. Without a public origin there is no `aud`, and none is taken from the request:
        // the envelope then goes alone (a deployment that lists a signing client has one).
        if let Some(signed) = signed_prompt
            && let Some(aud) = arrived.intake.public_origin.as_deref()
            && let Some(source) = &signed_source
        {
            signed.claims = Some(claims_of(
                arrived,
                aud,
                input.thread_id.as_str(),
                source,
                signed.envelope.as_str(),
            )?);
        }
    }
    // The client the token was issued to (`azp`, ADR 0087) rides every input that writes the
    // person's words, as the envelope does: to the delegation's outbox row, never the log, so that
    // the dispatcher names it in the statement it signs. `Some("")` is the token-with-no-client
    // sentinel and is passed on as it is; `None` is a credential that names no client at all.
    for input in inputs.iter_mut() {
        match input {
            Input::UserMessage { client, .. } | Input::StopAndSend { client, .. } => {
                *client = principal.client_id.clone();
            }
            _ => {}
        }
    }
    let held = held_message_ids(input);

    let last_seq = known.as_ref().map_or(0, |(_, folded)| folded.seq);

    // Nothing new, and the run exists: an attach. Fold the log again, this time to write that
    // run's frames.
    if replay && !inputs.is_empty() {
        tracing::warn!(%thread, run = %input.run_id, "a replay of a fork was given something new; it was ignored");
    }
    if inputs.is_empty() || replay {
        let Some((record, folded)) = known else {
            // `translate` refuses this with 422; a new thread has no run to attach to.
            return Err(input_error(&InputError::NothingToRun {
                run_id: input.run_id.to_string(),
            }));
        };
        // The run the request names, or, for a resend of a message the log holds under another run
        // id, the run that message opened (ADR 0082). The replay of a fork is the fork's own run.
        let run = match (replay, attach) {
            (false, Some(opened)) => opened,
            (false, None) | (true, _) => input.run_id.to_string(),
        };
        tracing::debug!(%thread, run = %run, "attaching to a run");
        // The response is the log's frames from that run's `RUN_STARTED`. The cache holds a prefix
        // of the fold: when the run opened **after** it, the prefix's own state plus the tail is
        // what the stream needs, and when it opened inside it the whole log is folded, as every
        // attach did before the cache. It is the prefix that decides, never the head: the head's
        // state already holds the run's job, and emitting the earlier frames from it would show a
        // job number the log had not reached at that point (ANR-1701).
        let (projector, backlog) = match folded.prefix {
            Some(prefix) if !prefix.has_run(&run) => (prefix, folded.events),
            _ => (
                Projector::new(meta_of(&record)),
                whole_log(app, principal, thread).await?,
            ),
        };
        return Ok(Some(Feed {
            projector,
            backlog: backlog.into(),
            live: app.thread_feed(principal, thread, last_seq).await?,
            start: Start::Run(run),
            held,
        }));
    }

    // Something new: apply it, then follow the log from where it landed.
    match known {
        None => {
            let [
                Input::UserMessage {
                    text,
                    message_id,
                    run_id,
                    signed_prompt,
                    ..
                },
            ] = inputs.as_slice()
            else {
                return Err(
                    AppError::internal("a new thread was given something else to do").into(),
                );
            };
            let target = AgentTarget {
                agent_id: agent.clone(),
                release: release_selector(input).map(str::to_owned),
            };
            if let Some(fork) = fork {
                return fork_and_stream(
                    app,
                    principal,
                    input,
                    thread,
                    fork,
                    target,
                    FirstMessage {
                        text: text.clone(),
                        message_id: message_id.clone(),
                        run_id: run_id.clone(),
                        origin: Origin::Agui,
                        ui_catalog: catalog.cloned(),
                        mentions: mentions.to_vec(),
                        tier,
                        locale: locale.cloned(),
                        pick: pick.cloned(),
                        signed_prompt: signed_prompt.clone(),
                    },
                    held,
                )
                .await;
            }
            let new = NewThread {
                title: None,
                target,
                text: text.clone(),
            };
            let inbound = Inbound {
                message_id: message_id.clone(),
                run_id: run_id.clone(),
                key: key_of(thread, &inputs[0]),
                gate: gate.cloned(),
                origin: Origin::Agui,
                ui_catalog: catalog.cloned(),
                tools: tools.to_vec(),
                mentions: mentions.to_vec(),
                tier,
                locale: locale.cloned(),
                pick: pick.cloned(),
                signed_prompt: signed_prompt.clone(),
                // The client the token was issued to, for the statement (ADR 0087).
                client: principal.client_id.clone(),
                // The credential's token subject: the statement's `sub`, never the e-mail
                // (ANR-1429). `None` for a credential that names none, and then no statement.
                subject: principal.subject.clone(),
            };
            match app
                .create_thread_as(principal, thread, new, inbound)
                .await?
            {
                Creation::Created {
                    thread: record,
                    events,
                } => {
                    tracing::debug!(%thread, "thread created by a run");
                    Ok(Some(Feed {
                        projector: Projector::new(meta_of(&record)),
                        backlog: std::collections::VecDeque::new(),
                        live: app.thread_feed(principal, thread, 0).await?,
                        start: Start::Seq(events.first().map_or(1, |e| e.seq)),
                        held,
                    }))
                }
                Creation::Exists => Ok(None),
            }
        }
        Some((_, folded)) => {
            if !tools.is_empty() {
                tracing::warn!(%thread, "{THREAD_TOOLS_KEY} on a run that continues a thread was ignored; use PUT /api/threads/{{id}}/tools");
            }
            let mut start = None;
            // A message opens a run named by the request, whatever the thread was doing (a run
            // that was open is finished first, ADR 0036): the response starts at that
            // `RUN_STARTED`, which an event between the read and the write cannot move.
            let opens_run = inputs
                .iter()
                .any(|i| matches!(i, Input::UserMessage { .. } | Input::StopAndSend { .. }));
            // the catalog goes with the first message or action, which is the input it came with
            let mut carried = catalog.cloned();
            // and the mentions with the first message, whose text they index
            let mut mentioned = mentions.to_vec();
            // and the access tier, which is the message's own too
            let mut tiered = tier;
            // and the interface locale, which is the message's own as well
            let mut located = locale.cloned();
            // and the model pick
            let mut picked = pick.cloned();
            for next in inputs {
                let key = key_of(thread, &next);
                let next = carrying(next, &mut carried);
                let next = mentioning(next, &mut mentioned);
                let next = tiering(next, &mut tiered);
                let next = localizing(next, &mut located);
                let next = picking(next, &mut picked);
                match app.submit(principal, thread, next, key).await? {
                    ApplyOutcome::Applied { events, .. } => {
                        start = start.or_else(|| events.first().map(|e| e.seq));
                    }
                    ApplyOutcome::Duplicate => return Ok(None),
                    ApplyOutcome::Fenced => {
                        return Err(
                            AppError::internal("a commit without a lease was fenced").into()
                        );
                    }
                }
            }
            if !mentioned.is_empty() {
                tracing::warn!(%thread, "{THREAD_MENTIONS_KEY} on a run with no message to carry them was ignored");
            }
            if tiered.is_some() {
                tracing::warn!(%thread, "{THREAD_TIER_KEY} on a run with no message to carry it was ignored");
            }
            if located.is_some() {
                tracing::warn!(%thread, "{THREAD_LOCALE_KEY} on a run with no message to carry it was ignored");
            }
            if picked.is_some() {
                tracing::warn!(%thread, "{THREAD_MODEL_KEY} or {THREAD_REASONING_KEY} on a run with no message to carry it was ignored");
            }
            // An input that writes no event (a cancel) is answered by whatever the log says next.
            let start = if opens_run {
                Start::Run(input.run_id.to_string())
            } else {
                Start::Seq(start.unwrap_or(last_seq + 1))
            };
            Ok(Some(Feed {
                projector: folded.projector,
                backlog: std::collections::VecDeque::new(),
                live: app.thread_feed(principal, thread, last_seq).await?,
                start,
                held,
            }))
        }
    }
}

/// Creates `thread` as a fork of the thread the run names, with the run's message as its first
/// (one transaction, [`App::fork_and_send`]), and streams the run the message opens from its
/// `RUN_STARTED`: the copied events and `thread_forked` before it are folded, not written.
///
/// `None` when the fork was made by a request that came first (a concurrent one, or an earlier one
/// whose response was lost): look again, and this one is the replay.
#[allow(clippy::too_many_arguments)]
async fn fork_and_stream<P: Ports>(
    app: &std::sync::Arc<App<P>>,
    principal: &Principal,
    input: &RunAgentInput,
    thread: ThreadId,
    fork: ForkRun,
    target: AgentTarget,
    first: FirstMessage,
    held: std::collections::BTreeSet<String>,
) -> Result<Option<Feed>, ApiError> {
    let forked = app
        .fork_and_send(
            principal,
            fork.from,
            thread,
            fork.after,
            Some(target),
            first,
        )
        .await?;
    if !forked.created {
        return Ok(None);
    }
    tracing::debug!(%thread, from = %fork.from, after = fork.after, "thread created by a run as a fork");
    Ok(Some(Feed {
        projector: Projector::new(meta_of(&forked.thread)),
        backlog: std::collections::VecDeque::new(),
        live: app.thread_feed(principal, thread, 0).await?,
        start: Start::Run(input.run_id.to_string()),
        held,
    }))
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use orch_core::{UiActionData, UiVersion, UserId};
    use serde_json::json;

    use super::*;

    fn catalog() -> UiCatalogData {
        let value = json!({"catalogId": "https://agents.vymalo.com/a2ui/catalogs/chat",
            "components": {"Note": {"type": "object"}}});
        UiCatalogData {
            catalog_id: "https://agents.vymalo.com/a2ui/catalogs/chat".to_owned(),
            version: 1,
            digest: orch_core::catalog_digest(&value).unwrap(),
            catalog: value,
        }
    }

    fn message() -> Input {
        Input::UserMessage {
            tier_cap: None,
            locale: None,
            pick: None,
            user: UserId::new("a@b.c"),
            text: "hi".to_owned(),
            message_id: None,
            run_id: None,
            origin: Origin::Agui,
            catalog: None,
            mentions: Vec::new(),
            tier: None,
            signed_prompt: None,
            client: None,
            subject: None,
        }
    }

    fn action() -> Input {
        Input::UiAction {
            tier_cap: None,
            user: UserId::new("a@b.c"),
            action: UiActionData {
                tier: None,
                tier_cap: None,
                surface_id: "s".to_owned(),
                name: "go".to_owned(),
                source_component_id: "b".to_owned(),
                context: serde_json::Map::new(),
                version: UiVersion::V1_0,
                run_id: None,
            },
            catalog: None,
            tier: None,
        }
    }

    #[test]
    fn the_catalog_goes_with_the_first_message_or_action_and_only_once() {
        let mut carried = Some(catalog());
        let Input::UserMessage { catalog: first, .. } = carrying(message(), &mut carried) else {
            panic!("a message stays a message");
        };
        assert_eq!(first, Some(catalog()));
        assert_eq!(carried, None);
        let Input::UserMessage {
            catalog: second, ..
        } = carrying(message(), &mut carried)
        else {
            panic!("a message stays a message");
        };
        assert_eq!(second, None);

        let mut carried = Some(catalog());
        let Input::UiAction { catalog: taken, .. } = carrying(action(), &mut carried) else {
            panic!("an action stays an action");
        };
        assert_eq!(taken, Some(catalog()));
        assert_eq!(carried, None);
    }

    #[test]
    fn a_stop_does_not_take_the_catalog() {
        let mut carried = Some(catalog());
        let stop = Input::Cancel {
            user: UserId::new("a@b.c"),
        };
        assert_eq!(carrying(stop.clone(), &mut carried), stop);
        assert_eq!(carried, Some(catalog()), "left for an input that records");
    }
}
