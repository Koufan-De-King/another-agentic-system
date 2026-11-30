//! `GET /agui/threads/{threadId}/connect`: the thread's AG-UI events for a viewer, replayed from
//! the start or from a cursor, then followed live across runs.
//!
//! The stream is [`orch_agui_projection::Connect`] driven by the log: the handler reads the
//! thread's events from the first through [`App::event_stream`] (a log read that then follows
//! new events by wakeup, or by polling where there is none), and [`Connect`] folds them, drops
//! what the client holds already, and says when a `?mode=run` stream is over. Nothing about the
//! stream lives in the process: a client whose replica dies reconnects to any other with
//! `Last-Event-ID` and gets the rest of what the log says. Closing the connection never cancels a
//! run.
//!
//! Every refusal is an RFC 9457 problem and comes before the first stream byte: 404 for a thread
//! that does not exist for the caller (missing, malformed id, or someone else's, all the same
//! answer, whatever the caller's roles: ADR 0039), 403 for roles that hold no `thread.read`, 400 for a cursor or `mode` that is not understood, 406 for an `Accept` that excludes
//! `text/event-stream`.

use std::collections::VecDeque;
use std::convert::Infallible;
use std::sync::Arc;

use axum::Extension;
use axum::extract::{Path, State};
use axum::http::HeaderMap;
use axum::response::sse::{Event as SseEvent, Sse};
use axum::response::{IntoResponse, Response};
use futures::stream::BoxStream;
use futures::{Stream, StreamExt};
use orch_agui_projection::{Connect, FileRoute, Follow, Frame, LiveOverlay};
use orch_api::sse::{
    MAX_STREAM, bounded, hold, keep_alive, shared_stream_headers, stream_budget, stream_headers,
};
use orch_api::{ApiError, ApiQuery, Problem, PublicAccess, parse_thread_id, too_many_streams};
use orch_app::{FeedItem, SharedRead};
use orch_ports::{Clock, Ports, Principal};
use serde::Deserialize;

use crate::State as SurfaceState;
use crate::refuse::check_accept;
use crate::run::meta_of;
use crate::snapshots::{Key, Snapshots};
use crate::stream::{sse, sse_head};

/// The query of the connect route.
#[derive(Debug, Deserialize)]
pub(crate) struct ConnectQuery {
    mode: Option<Mode>,
}

/// `?mode=`: the only value besides the default (stay open) is `run`.
#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Mode {
    Run,
}

/// `Last-Event-ID` as the cursor: a non-negative integer (the `seq` of a resume point), absent or
/// empty for "from the start".
fn cursor_of(headers: &HeaderMap) -> Result<i64, Problem> {
    let Some(raw) = headers.get("last-event-id") else {
        return Ok(0);
    };
    let text = raw
        .to_str()
        .map_err(|_| Problem::bad_request("Last-Event-ID is not text"))?
        .trim();
    if text.is_empty() {
        return Ok(0);
    }
    text.parse::<i64>().ok().filter(|n| *n >= 0).ok_or_else(|| {
        Problem::bad_request("Last-Event-ID must be a non-negative integer (the id: of a frame)")
    })
}

pub(crate) async fn connect<P: Ports>(
    State(state): State<SurfaceState<P>>,
    Extension(principal): Extension<Principal>,
    Path(id): Path<String>,
    ApiQuery(query): ApiQuery<ConnectQuery>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    check_accept(&headers)?;
    let cursor = cursor_of(&headers)?;
    let follow = match query.mode {
        Some(Mode::Run) => Follow::ThroughRun,
        None => Follow::Forever,
    };
    // 404 is decided here, before any stream byte is sent.
    let thread = parse_thread_id(&id)?;
    let record = state.app.get_thread(&principal, thread).await?;
    let head = record.last_seq;
    // The log the viewer does not hold yet. When this process has folded the thread already and
    // the viewer's cursor is at or after what it holds, the projection is folded on to the cursor
    // and the stream starts there, instead of folding the whole log again on every reconnect
    // (ANR-1701). Otherwise — a first look at the thread, a cursor behind the cache — the log is
    // folded from the first event, as it always was, because the frames before the cursor are the
    // ones such a viewer needs.
    let held = cursor.clamp(0, head);
    let folded = match state.snapshots.checkpoint(&record) {
        Some(seq) if seq <= held => Some(
            state
                .snapshots
                .fold_until(&state.app, &principal, &record, held)
                .await?,
        ),
        _ => None,
    };
    let (connect, after) = match folded {
        Some(folded) => (
            Connect::resuming(folded.projector, folded.seq, held, head, follow),
            folded.seq,
        ),
        None => (Connect::new(meta_of(&record), cursor, head, follow), 0),
    };
    // From the first event the stream needs: the whole log, or what the cache did not hold. What
    // the fold up to the cursor was silent about is what makes the preamble the same on every
    // replica. `head` is `record.last_seq`; what arrives after it is live.
    // The log, and the live text of the thread's replies mixed in (ADR 0027).
    let live = state.app.thread_feed(&principal, thread, after).await?;
    tracing::debug!(
        %thread,
        cursor = connect.cursor(),
        head,
        from = after,
        ?follow,
        "a viewer connected"
    );
    // The stream lasts as long as the shortest of the token it was opened with (ADR 0033), an hour,
    // and the deployment's lifetime (ADR 0082): the client reconnects with `Last-Event-ID` and a
    // fresh token, and is shown what it missed.
    let budget = stream_budget(&principal, state.app.ports().clock().now(), state.lifetime);
    let frames = hold(
        bounded(
            frames(
                connect,
                live,
                Some((Arc::clone(&state.snapshots), Key::of(&record))),
            ),
            budget,
        ),
        state.app.open_subscriber(),
    );
    let sse = Sse::new(frames).keep_alive(keep_alive(state.keepalive));
    Ok((stream_headers(), sse).into_response())
}

/// `GET /agui/shared/{token}/connect`: the shared thread's AG-UI events for a **signed-in reader**
/// (ADR 0040, section 8): the connect stream over the reader projection, read-only, replayed from the
/// start or a cursor and then followed. It ends when the link is taken down, replaced or narrowed
/// below `internal`, at the person's token expiry, and at the deployment's lifetime (ADR 0082), at
/// most an hour. 404 for every link that does not work; 403 for roles that hold no `thread.read`.
pub(crate) async fn connect_shared<P: Ports>(
    State(state): State<SurfaceState<P>>,
    Extension(principal): Extension<Principal>,
    Path(token): Path<String>,
    ApiQuery(query): ApiQuery<ConnectQuery>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    check_accept(&headers)?;
    let cursor = cursor_of(&headers)?;
    let read = state.app.open_shared(&principal, &token).await?;
    let budget = stream_budget(&principal, state.app.ports().clock().now(), state.lifetime);
    let files = FileRoute::shared(&token);
    shared_response(&state, &read, &query, cursor, budget, None, files)
}

/// `GET /agui/public/shared/{token}/connect`: the same for **anybody** (outside the identity layer),
/// only for a thread served as `public`, with the public projection. It holds one of the link's
/// stream permits for as long as it is open (429 when the link, or all links together, have theirs),
/// and ends at the deployment's lifetime like any stream (ADR 0082; an hour at most): there is no
/// credential to bound it by, and the reader reopens with its last `id:`.
pub(crate) async fn connect_public<P: Ports>(
    State(state): State<SurfaceState<P>>,
    Extension(access): Extension<PublicAccess>,
    Path(token): Path<String>,
    ApiQuery(query): ApiQuery<ConnectQuery>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    check_accept(&headers)?;
    let cursor = cursor_of(&headers)?;
    let read = state.app.open_public(&token).await?;
    // After the link is known to work: a token that does not takes no room from a link that does.
    let permit = match access.stream_permit() {
        Ok(permit) => permit,
        Err(limited) => return Ok(too_many_streams(limited)),
    };
    let files = FileRoute::public(&token);
    shared_response(
        &state,
        &read,
        &query,
        cursor,
        state.lifetime.min(MAX_STREAM),
        Some(permit),
        files,
    )
}

/// The stream of a shared thread: [`Connect`] over [`App::shared_feed`](orch_app::App::shared_feed).
/// `files` is the route the reader fetches the thread's kept files by: the link's own, since the
/// owner's is a 404 for somebody who has the link and not the thread.
fn shared_response<P: Ports>(
    state: &SurfaceState<P>,
    read: &SharedRead,
    query: &ConnectQuery,
    cursor: i64,
    budget: std::time::Duration,
    permit: Option<orch_api::StreamPermit>,
    files: FileRoute,
) -> Result<Response, ApiError> {
    let follow = match query.mode {
        Some(Mode::Run) => Follow::ThroughRun,
        None => Follow::Forever,
    };
    let record = read.thread();
    let connect =
        Connect::new(meta_of(record), cursor, record.last_seq, follow).with_file_route(files);
    let live = state.app.shared_feed(read, 0);
    tracing::debug!(
        thread = %record.id,
        cursor = connect.cursor(),
        head = record.last_seq,
        "a reader of a shared thread connected"
    );
    let frames = hold(
        bounded(frames(connect, live, None), budget),
        (permit, state.app.open_subscriber()),
    );
    let sse = Sse::new(frames).keep_alive(keep_alive(state.keepalive));
    Ok((shared_stream_headers(), sse).into_response())
}

/// The SSE messages of a connect stream. It ends when [`Connect::finished`] says so, or when
/// `live` does (the process is shutting down): the client then holds a truncated stream and
/// reconnects with the last `id:` it saw.
///
/// The words of a reply that is still being written (ADR 0027) are frames of the connection's own
/// [`LiveOverlay`], beside the fold of the log: never a resume point, merged by message id with the
/// log's final message. A new connection has an empty overlay, which is why it is told the text so
/// far by the sender's refresh.
///
/// When the log has reached a head that no frame's `id:` names (it ends in events that have no
/// frame, such as `thread_shared`), the stream says it with an `id:` alone, once the frames of
/// that event are written ([`Connect::head_marker`]): a viewer that waits for its `id:` to reach
/// the thread's `lastSeq` would otherwise wait for ever.
///
/// `publisher` is the owner's stream's: once the replay has reached the head the viewer connected
/// at, the projection is filed in the surface's cache, so the next request for this thread folds
/// only what comes after it (ANR-1701). A reader of a share link gets `None`: the log it is shown
/// is rewritten for it, so its projection is not the owner's.
fn frames(
    connect: Connect,
    live: BoxStream<'static, FeedItem>,
    publisher: Option<(Arc<Snapshots>, Key)>,
) -> impl Stream<Item = Result<SseEvent, Infallible>> + Send {
    struct St {
        connect: Connect,
        overlay: LiveOverlay,
        live: BoxStream<'static, FeedItem>,
        pending: VecDeque<Frame>,
        /// The `seq` the log has been read to, to be written as an `id:` alone once `pending` is
        /// empty: it comes after the frames of the event it names.
        head: Option<i64>,
        publisher: Option<(Arc<Snapshots>, Key)>,
        /// The last `seq` folded, which is what a filed projection is of.
        folded: i64,
    }
    let st = St {
        connect,
        overlay: LiveOverlay::new(),
        live,
        pending: VecDeque::new(),
        head: None,
        publisher,
        folded: 0,
    };
    futures::stream::unfold(st, |mut st| async move {
        loop {
            if let Some(frame) = st.pending.pop_front() {
                return Some((Ok(sse(&frame)), st));
            }
            if let Some(seq) = st.head.take() {
                return Some((Ok(sse_head(seq)), st));
            }
            if st.connect.finished() {
                tracing::debug!("a ?mode=run connect stream is over");
                return None;
            }
            let Some(item) = st.live.next().await else {
                tracing::debug!(
                    "the event stream ended (shutdown): the viewer reconnects with its cursor"
                );
                return None;
            };
            match item {
                FeedItem::Event(event) => {
                    let said = st.connect.feed(&event);
                    st.folded = st.folded.max(event.seq);
                    let said = st.overlay.logged(st.connect.projector(), said);
                    st.pending.extend(said);
                    st.head = st.connect.head_marker();
                    // The replay has reached the head the viewer connected at: the projection is
                    // now the fold of the log up to `folded`, which is what a later request wants.
                    if st.connect.caught_up()
                        && let Some((snapshots, key)) = st.publisher.take()
                    {
                        snapshots.put(key, st.folded, st.connect.projector().clone());
                    }
                }
                // Before the replay is over the pieces would be attributed to an old invocation.
                FeedItem::Live(piece) if st.connect.caught_up() => {
                    let said = st.overlay.live(st.connect.projector(), &piece);
                    st.pending.extend(said);
                }
                FeedItem::Live(_) => {}
            }
        }
    })
}
