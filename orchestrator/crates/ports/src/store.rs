use std::future::Future;
use std::time::Duration;

use jiff::Timestamp;
use orch_core::{
    Actor, AgentId, AgentTarget, AgentTaskState, BoxError, Classify, ErrorClass, Event, EventBody,
    EventKind, ForkKind, ForkNode, Job, NONCE_LEN, PushedRef, ShareLevel, ShareNonce, ThreadId,
    ThreadRecord, ThreadState, UiDelivery, UserId, WatchKey,
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::inbox::{
    InboxFinal, InboxId, InboxItem, InboxLease, NewInbox, NewTimer, Parking, Received,
};

/// Identifier of an outbox row. It doubles as the A2A `messageId` of the delegated message.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct OutboxId(pub Uuid);

impl std::fmt::Display for OutboxId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(f)
    }
}

/// A thread to create together with its first [`Commit`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewThreadRecord {
    /// Thread id (UUIDv7, so ids sort by creation time).
    pub id: ThreadId,
    /// Owner.
    pub owner: UserId,
    /// Title.
    pub title: String,
    /// Description: a fork starts with its parent's (ADR 0035); `None` for every other thread.
    pub description: Option<String>,
    /// Target agent and release.
    pub target: AgentTarget,
    /// The A2A context every task of this thread shares, when it is known at creation: `None` for
    /// every thread the orchestrator creates (ADR 0055: the agent assigns the context with its
    /// first answer, and the binding adopts it, [`BindingUpdate::context_id`]). `Some` seeds a
    /// thread that already has one (the tests of the binding).
    pub context_id: Option<String>,
    /// The thread of the owner's list this one is nested under (ADR 0042, decision 3): a fork's
    /// row of the list, [`rail_parent_of_fork`](orch_core::rail_parent_of_fork); `None` for a
    /// thread of the list's own. It must be a top-level thread of the same owner, else
    /// [`StoreError::Corrupt`] and nothing is written. The store ranks the new thread: on top of
    /// the owner's list when it is a top-level one.
    pub rail_parent: Option<ThreadId>,
    /// The thread this one is a child of and the session it is (ADR 0072): set by
    /// [`ThreadStore::open_child_thread`] and required there; [`ThreadStore::create_thread`] and
    /// [`ThreadStore::fork_thread`] refuse a thread that sets it ([`StoreError::Refused`]
    /// `child_of`), so a child is only ever made with its place in the parent's sessions.
    pub child_of: Option<orch_core::ChildOf>,
    /// Creation time.
    pub now: Timestamp,
}

/// The longest session id a store keeps, in characters (the column's CHECK). The core's bound is
/// tighter ([`orch_core::MAX_SESSION_ID_BYTES`]); this one only keeps a row sane.
pub const MAX_CHILD_SESSION_CHARS: usize = 512;

/// What [`ThreadStore::open_child_thread`] did.
#[derive(Debug, Clone, PartialEq)]
pub enum ChildThread {
    /// The child was made: the thread as it is after its first commit, and that commit's events.
    Created {
        /// The new thread.
        thread: ThreadRecord,
        /// The events of the first commit, with their `seq`.
        events: Vec<Event>,
    },
    /// The parent has a child for this session already (made by this call's racing twin or by an
    /// earlier one): the thread as it is. Nothing was written.
    Existing(ThreadRecord),
}

/// Where a new thread is cut from, for [`ThreadStore::fork_thread`] (ADR 0029).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ForkOrigin {
    /// The thread to copy, which must be the new thread's owner's.
    pub parent: ThreadId,
    /// The last event of the parent to copy (0 copies none). The parent's log must reach it.
    pub cut: i64,
    /// How the fork is made: an `edit` is a sibling of its parent in a family of edits.
    pub kind: ForkKind,
}

/// How [`ThreadStore::list_threads`] orders the owner's threads (ADR 0042).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ListOrder {
    /// Newest first: `id` descending (ids are UUIDv7), a flat list of rows.
    #[default]
    Recent,
    /// The owner's own order: top-level threads by section (pinned, then the rest, then archived)
    /// and by their ranks, each followed by its children newest first. `limit` counts the
    /// top-level threads, so a page never splits a block, and `before` is the last of them.
    Rail,
}

/// Which of the owner's threads [`ThreadStore::list_threads`] lists by what is archived (ADR 0042).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ArchivedFilter {
    /// Threads that are not archived. Under [`ListOrder::Rail`], the children of an archived
    /// thread are archived with their block, so they are not listed either.
    #[default]
    Exclude,
    /// Archived threads only. Under [`ListOrder::Rail`]: archived top-level threads by
    /// `archived_at` descending, each with all its children, and the archived children of a thread
    /// that is not archived, each on its own.
    Only,
    /// All of them. Under [`ListOrder::Rail`]: every top-level thread, archived ones last, each
    /// with all its children.
    Include,
}

/// What [`ThreadStore::list_threads`] is asked for (contract `listThreads`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ThreadListing {
    /// Exclusive cursor. Under [`ListOrder::Recent`] any thread of the owner's, under
    /// [`ListOrder::Rail`] the last top-level thread of the page before; an unknown or foreign one
    /// (and, under `Rail`, one that is nested under another or that the filter does not list)
    /// yields an empty list.
    pub before: Option<ThreadId>,
    /// How many threads (top-level threads under `Rail`) to list.
    pub limit: u32,
    /// Also list the threads made by an edit of a message ([`ForkKind::Edit`]): branches of a
    /// conversation the list already shows (ADR 0029).
    pub include_edits: bool,
    /// The order.
    pub order: ListOrder,
    /// What of the archived to list.
    pub archived: ArchivedFilter,
}

impl ThreadListing {
    /// Newest first with no archived thread: what the listing was before the owner could arrange
    /// it.
    pub fn recent(before: Option<ThreadId>, limit: u32, include_edits: bool) -> Self {
        Self {
            before,
            limit,
            include_edits,
            order: ListOrder::Recent,
            archived: ArchivedFilter::Exclude,
        }
    }

    /// The same listing in the owner's own order.
    #[must_use]
    pub fn in_rail_order(mut self) -> Self {
        self.order = ListOrder::Rail;
        self
    }

    /// The same listing of another part of the archived.
    #[must_use]
    pub fn archived(mut self, archived: ArchivedFilter) -> Self {
        self.archived = archived;
        self
    }
}

/// Where [`Arrangement`] puts a top-level thread among the owner's (ADR 0042, decision 7). An
/// anchor is a top-level thread of the owner's that is not archived and is not the one moved,
/// else [`StoreError::Refused`] `bad_anchor`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Place {
    /// On top of its section.
    Top,
    /// Right before the anchor.
    Before(ThreadId),
    /// Right after the anchor.
    After(ThreadId),
}

/// A change of how the owner's list shows one thread (ADR 0042): written to the row, in no event.
/// Every member left `None` (and `unnest` false) changes nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Arrangement {
    /// Pin or unpin. A thread that is pinned goes to the top of the pinned; one that is unpinned,
    /// to the top of the rest. Refused for a nested thread (`nested_row`): a block is pinned by
    /// its root.
    pub pinned: Option<bool>,
    /// Archive or unarchive. An unarchived thread keeps its place.
    pub archived: Option<bool>,
    /// Eject a nested thread from its parent: it becomes a top-level thread right after the block
    /// it left (on top of the unpinned ones when that block is pinned or archived). Its lineage
    /// (`forked_from`) is untouched. Nothing to do for a thread that is not nested.
    pub unnest: bool,
    /// Move a top-level thread; with `unnest`, the thread ejected. Refused for a nested thread
    /// that is not ejected in the same change (`nested_row`).
    pub place: Option<Place>,
}

/// An event to append. `seq` is assigned by the store.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewEvent {
    /// When it happened (stamped by the application's clock).
    pub at: Timestamp,
    /// Who produced it.
    pub actor: Actor,
    /// Payload.
    pub body: EventBody,
    /// A replayed input carries the same key, so it never produces a second event.
    pub idempotency_key: Option<String>,
}

/// What an outbox row asks the dispatcher to do.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OutboxKind {
    /// Send a message to the agent.
    Delegate,
    /// Cancel the running task.
    Cancel,
    /// Ask the verifier agent to review the pushed commit (ADR 0018). Its task is the row's own
    /// ([`OutboxItem::task_id`]), never the thread's binding: the verifier is not the worker.
    Verify,
    /// Ask the model for a title of the thread (an orchestrator's own request, not an agent's).
    Title,
    /// Ask the model for a description of the thread (ADR 0035).
    Description,
    /// Ask the model for the next things the person could say, under a job's finished answer
    /// (ADR 0035, amended 2026-11-28).
    Suggestions,
    /// Send a message into the agent's **running task** (`steer/v1`, ADR 0036). Claimed beside the
    /// thread's delegation in flight and in order among the thread's other steer rows; a row the
    /// agent cannot take becomes a `delegate` ([`ThreadStore::requeue_as_delegate`]).
    Steer,
    /// Ask an agent the person mentioned to do part of the work, for the job's agent (ADR 0026,
    /// `orch_core::Command::Ask`). Its task is the row's own ([`OutboxItem::task_id`]), never the
    /// thread's binding: the asked agent is not the worker. **Unordered**: it waits behind neither
    /// the thread's delegation (the asking agent is running inside it) nor another ask.
    Ask,
}

fn is_false(value: &bool) -> bool {
    !*value
}

/// Payload of an outbox row (stored as JSON).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OutboxPayload {
    /// Delegate `text` (with the release selected at thread creation).
    Delegate {
        /// User text.
        text: String,
        /// Selected release channel or revision.
        release: Option<String>,
        /// The message starts the thread's next job (ADR 0020): it is sent as a new A2A task
        /// whatever the binding says of the last one. Absent (`false`) in a row written before
        /// the field existed.
        #[serde(default, skip_serializing_if = "is_false")]
        new_job: bool,
        /// What to tell the agent of the person's UI catalog (ADR 0023): the catalog itself, or a
        /// reference to the current one. Absent when the thread has none, and in a row written
        /// before the field existed. Public data, never a secret.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        ui_catalog: Option<UiDelivery>,
        /// The agents `text` mentions (ADR 0026, `mentions/v1`), with their offsets in `text`:
        /// the references the person sent, as the `user_message` records them. Absent when there
        /// are none and in a row written before the field existed. The agent is told them only
        /// when its live card lists the extension.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        mentions: Vec<orch_core::Mention>,
        /// The access tier the person picked for the message (ADR 0061, `access-tier/v1`),
        /// already checked when the message was written. Absent when the message names none and
        /// in a row written before the field existed. The dispatcher reads the card again when it
        /// sends: the message goes with the tier only if the card still honours it, else the job
        /// fails and nothing is sent.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tier: Option<orch_core::AccessTier>,
        /// The cap of the person's role (`max_tier`) when the message could be given no `tier`
        /// because the agent's card offered none when it was written. The dispatcher reads the
        /// card again when it sends: an agent that offers tiers by then is sent the highest one
        /// within the cap, and the job fails (nothing is sent) when it has none or lists the
        /// extension badly; an agent that still offers none gets the plain message. Absent for a
        /// message with a `tier`, for a person with no cap and in a row written before the field
        /// existed.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tier_cap: Option<orch_core::AccessTier>,
        /// The interface locale the person's screen named for the message (ADR 0085, `locale/v1`).
        /// Absent when the message names none and in a row written before the field existed. The
        /// dispatcher puts it on the request; the adapter sends it only to an agent whose live card
        /// lists the extension. A hint, not a promise: a card without the extension gets the plain
        /// message, and the log never holds it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        locale: Option<orch_core::LocaleHint>,
        /// The model and reasoning effort the person picked for the message (ADR 0086, `model-pick/v1`),
        /// resolved and checked against the live card when the message was written, as its
        /// `user_message` records it. The adapter sends it and refuses a card that no longer
        /// offers it: a pick is never dropped.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pick: Option<orch_core::ModelPick>,
        /// The person's prompt signature for the message (ADR 0087, decision 2): the compact JWS
        /// their app sent, checked for presence at intake and kept here byte for byte. It is
        /// **not conversation content**: it is in no event, frame, step or export. The row keeps
        /// it so that a redelivery sends the same bytes. The dispatcher puts it on the agent's
        /// request and the adapter never decodes it. *(Amended 2026-11-28, ANR-1376: the row was
        /// called the only durable place it has. The job ledger may hold it too, for the one held
        /// message of a Stop & send, [`Job::after_stop_signed_prompt`](orch_core::Job), until
        /// that message gets its row: the held text is in the ledger already, and a side table
        /// would be a migration and a new store operation for one field. The thread export takes
        /// it out of the ledger, and `Debug` shows its length.)*
        #[serde(default, skip_serializing_if = "Option::is_none")]
        signed_prompt: Option<orch_core::SignedPrompt>,
        /// The client the person's token was issued to (`azp`, ADR 0087), as the intake received it:
        /// the dispatcher names it in the prompt statement it signs for this message. **Not
        /// conversation content and not a secret**: it is in no event, frame, step or export, and
        /// the row keeps it so that a redelivery signs the same `azp`. Absent in a row written
        /// before the field existed, and for a message with no client to name.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        client: Option<String>,
        /// The credential's token subject (`sub`, ADR 0087, ANR-1429), as the intake received it: the
        /// statement's `sub`, an opaque subject the issuer assigned and **never** the owner key (the
        /// e-mail). **Not conversation content**: it is in no event, frame, step or export, and the
        /// row keeps it so that a redelivery signs the same `sub`. `None` for a credential that
        /// names no token subject (the proxy header, an MCP static token): the dispatcher then
        /// builds no statement rather than name an e-mail.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        subject: Option<String>,
    },
    /// Delegate the user's action on an A2UI surface (ADR 0013), with the time it happened. It is
    /// a `delegate` row like a message: the same claim, resume and retry rules apply.
    Action {
        /// The action.
        action: orch_core::UiActionData,
        /// When the user acted.
        at: Timestamp,
        /// Selected release channel or revision.
        release: Option<String>,
        /// What to tell the agent of the person's UI catalog, as for
        /// [`OutboxPayload::Delegate`].
        #[serde(default, skip_serializing_if = "Option::is_none")]
        ui_catalog: Option<UiDelivery>,
        /// The access tier the action is sent under (ADR 0061): the tier of the person's last
        /// message of the job, as for [`OutboxPayload::Delegate`]. A row written before the field
        /// existed has none.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tier: Option<orch_core::AccessTier>,
        /// The cap that goes with `tier`, as for [`OutboxPayload::Delegate`].
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tier_cap: Option<orch_core::AccessTier>,
    },
    /// Cancel. `job` is the job of the thread the person asked to stop (ADR 0020): a row claimed
    /// after that job ended and the next began is finished without calling the agent. A row
    /// written before the field existed has none and means the thread's current job. (Such a row
    /// was stored as the bare string `"cancel"`; the Postgres codec reads it as `{"cancel": {}}`.)
    Cancel {
        /// The job to cancel, when the row says.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        job: Option<u32>,
    },
    /// Ask `verifier` to review `pushed` (ADR 0018). `attempt` and `verification` say which
    /// verification of the job this answers: a row whose verification is over is dropped, and
    /// the verdict it produces carries them, so the core can tell a stale one.
    Verify {
        /// The attempt the request was made in.
        attempt: u32,
        /// The verification it was made in.
        verification: u32,
        /// The agent that reviews.
        verifier: AgentId,
        /// What it reviews (for the operator: the prompt is `text`).
        pushed: PushedRef,
        /// The prompt, written by the core.
        text: String,
    },
    /// Ask the model for a title of the thread (`orch_core::Command::RequestTitle`). `ask` is the
    /// number of the request in the thread's ledger. The conversation to title is read from the
    /// log when the row is worked, so the row holds nothing of it.
    Title {
        /// Which request.
        ask: u8,
    },
    /// Ask the model for a description of the thread (`orch_core::Command::RequestDescription`,
    /// ADR 0035): `job` is the job whose end asks. The conversation is read from the log when the
    /// row is worked, so the row holds nothing of it.
    Description {
        /// The job whose end asks.
        job: u32,
    },
    /// Ask the model for the next things the person could say, under the final answer of `job`
    /// (`orch_core::Command::RequestSuggestions`, ADR 0035, amended 2026-11-28). The answer is one
    /// `thread_suggested` event, scoped to the job.
    Suggestions {
        /// The job whose end asks.
        job: u32,
    },
    /// Send `text` to the agent's running task (`orch_core::Command::Steer`, ADR 0036). It holds
    /// what the delegation it may become holds, so that the fallback is that delegation byte for
    /// byte; the message itself carries no catalog (`steer/v1` has none).
    Steer {
        /// User text.
        text: String,
        /// Selected release channel or revision, for the delegation it may become: a steer goes to
        /// a task that runs, so it is never sent with one.
        release: Option<String>,
        /// What to tell the agent of the person's UI catalog, as for
        /// [`OutboxPayload::Delegate`]: used only when the row becomes a delegation.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        ui_catalog: Option<UiDelivery>,
        /// The agents `text` mentions (ADR 0026, `mentions/v1`), as for
        /// [`OutboxPayload::Delegate`]: a steer is told them like a delegation is (when the live
        /// card lists `mentions/v1`), and the delegation it becomes keeps them. Absent when there
        /// are none and in a row written before the field existed.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        mentions: Vec<orch_core::Mention>,
        /// The access tier of the message, as for [`OutboxPayload::Delegate`]: a steer carries it
        /// into the running task, and the delegation it becomes keeps it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tier: Option<orch_core::AccessTier>,
        /// The cap that goes with `tier`, as for [`OutboxPayload::Delegate`]: a steer that cannot be
        /// given a tier under it is not sent into the task but becomes the delegation, which fails
        /// with the reason.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tier_cap: Option<orch_core::AccessTier>,
        /// The interface locale the person's screen named for the message, as for
        /// [`OutboxPayload::Delegate`]: a steer carries it into the running task, and the delegation
        /// it becomes keeps it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        locale: Option<orch_core::LocaleHint>,
        /// The model and reasoning effort the person picked for the message (ADR 0086, `model-pick/v1`),
        /// resolved and checked against the live card when the message was written, as its
        /// `user_message` records it. The adapter sends it and refuses a card that no longer
        /// offers it: a pick is never dropped.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pick: Option<orch_core::ModelPick>,
        /// The person's prompt signature for the message (ADR 0087), as for
        /// [`OutboxPayload::Delegate`]: a steer carries it into the running task, and the delegation
        /// it becomes keeps it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        signed_prompt: Option<orch_core::SignedPrompt>,
        /// The client the person's token was issued to (`azp`), as for
        /// [`OutboxPayload::Delegate`]: a steer carries it into the running task's statement, and
        /// the delegation it becomes keeps it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        client: Option<String>,
        /// The credential's token subject (`sub`, ADR 0087, ANR-1429), as the intake received it: the
        /// statement's `sub`, an opaque subject the issuer assigned and **never** the owner key (the
        /// e-mail). **Not conversation content**: it is in no event, frame, step or export, and the
        /// row keeps it so that a redelivery signs the same `sub`. `None` for a credential that
        /// names no token subject (the proxy header, an MCP static token): the dispatcher then
        /// builds no statement rather than name an e-mail.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        subject: Option<String>,
    },
    /// Ask `agent` to do `text` for the job's agent (`orch_core::Command::Ask`, ADR 0026). `job` and
    /// `ask` say which ask of which job this is: a row whose ask has ended (its deadline, a stop,
    /// the end of the asking task) is dropped, and the result it produces carries `ask`, so the core
    /// can tell a late one. The context the message is sent in is `context` (the one the asked
    /// agent assigned to its earlier asks of the job), none for the first.
    Ask {
        /// The job the ask belongs to.
        job: u32,
        /// The ask's number in the job, from 1.
        ask: u32,
        /// The agent asked.
        agent: AgentId,
        /// How deep in a chain of asks: 1 for the addressed agent's ask. The asked agent's grant to
        /// the thread's tools carries it.
        depth: u8,
        /// What it is asked: untrusted text from an agent.
        text: String,
        /// The task to continue, when the agent's last ask of this job ended waiting for an
        /// answer; absent for a new task.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        continue_task: Option<String>,
        /// For a new task, the earlier tasks of this agent in this job it refers to, oldest first.
        /// Absent when there are none.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        reference_task_ids: Vec<String>,
        /// The A2A context the agent assigned to its earlier asks of this job, which this message
        /// goes on in (ADR 0055). Absent for the agent's first ask of the job, which names no
        /// context and lets the agent start one, and in a row written before the agent assigned
        /// contexts: such a row that continues or refers to a task was sent in
        /// [`ask_context`](orch_core::ask_context), and the dispatcher falls back to it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        context: Option<String>,
        /// The cap of the person's role on the asked agent (`max_tier`, ADR 0061), from the mention
        /// that made it askable. The dispatcher sends the ask under the highest tier the agent's
        /// live card offers within the lower of its default and the cap, and fails the ask (no task
        /// started) when it has none or lists the extension badly; a card that offers no tier gets
        /// the plain message. Absent when no role of the person caps the agent, and in a row
        /// written before the field existed.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tier_cap: Option<orch_core::AccessTier>,
    },
    /// Follow a round of a session (`orch_core::Command::Observe`, ADR 0072) without sending
    /// anything: it is a `delegate` row for the claim, the lease, the resume and the per-thread
    /// order, but the dispatcher never sends it. The thread is the child's; the row names the
    /// round the session's agent started.
    Observe {
        /// The session's id.
        session: String,
        /// The round's number, from 1.
        round: u32,
        /// The round's A2A task.
        task_id: String,
        /// Who started the round, when the report said (`orch_core::Command::Observe`): the
        /// dispatcher passes it to `Input::RoundStarted`. Absent in a row written before the field.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        by: Option<orch_core::SessionBy>,
    },
    /// Start a session a person asked for (`orch_core::Command::StartSession`, ADR 0072): the
    /// thread is the parent's. It rides the `steer` lane, beside the delegation in flight, so a
    /// start never waits behind a working parent; it is never sent as a steer and never becomes a
    /// delegation ([`OutboxPayload::steer_as_delegate`] is `None`). An older build that does not
    /// know the payload finishes the row dead, as it does an `Observe`.
    SessionStart {
        /// The id of the person's request: the outcome names it.
        request: String,
        /// The helper.
        agent: String,
        /// What the helper is for.
        description: String,
        /// What the helper is asked first.
        text: String,
        /// Whether the session goes idle after a round.
        keep_open: bool,
        /// The access tier of the first round, as for [`OutboxPayload::Delegate`].
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tier: Option<orch_core::AccessTier>,
        /// The cap that goes with `tier`, as for [`OutboxPayload::Delegate`].
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tier_cap: Option<orch_core::AccessTier>,
        /// The person's prompt signature of `text`, as for [`OutboxPayload::Delegate`]: kept here
        /// byte for byte and put on round 1's request. A row written before the field existed has
        /// none.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        signed_prompt: Option<orch_core::SignedPrompt>,
    },
    /// Close the session this child thread is (`orch_core::Command::CloseSession`, ADR 0072): on
    /// the `steer` lane, so a close with `cancel` reaches a working round now. As
    /// [`OutboxPayload::SessionStart`], never a delegation.
    SessionClose {
        /// Cancel the working round first.
        cancel: bool,
    },
}

impl OutboxPayload {
    /// The kind matching this payload.
    pub fn kind(&self) -> OutboxKind {
        match self {
            OutboxPayload::Delegate { .. }
            | OutboxPayload::Action { .. }
            | OutboxPayload::Observe { .. } => OutboxKind::Delegate,
            OutboxPayload::Cancel { .. } => OutboxKind::Cancel,
            OutboxPayload::Verify { .. } => OutboxKind::Verify,
            OutboxPayload::Title { .. } => OutboxKind::Title,
            OutboxPayload::Description { .. } => OutboxKind::Description,
            OutboxPayload::Suggestions { .. } => OutboxKind::Suggestions,
            OutboxPayload::Steer { .. }
            | OutboxPayload::SessionStart { .. }
            | OutboxPayload::SessionClose { .. } => OutboxKind::Steer,
            OutboxPayload::Ask { .. } => OutboxKind::Ask,
        }
    }

    /// The delegation a steer stands for when it is not sent into the task: the same text, release,
    /// catalog and mentions, a message of the job it was written in (`new_job` false). `None` for
    /// any other payload. The stores' [`requeue_as_delegate`](ThreadStore::requeue_as_delegate) rewrites the
    /// row with it.
    pub fn steer_as_delegate(&self) -> Option<OutboxPayload> {
        match self {
            OutboxPayload::Steer {
                text,
                release,
                ui_catalog,
                mentions,
                tier,
                tier_cap,
                locale,
                pick,
                signed_prompt,
                client,
                subject,
            } => Some(OutboxPayload::Delegate {
                text: text.clone(),
                release: release.clone(),
                new_job: false,
                ui_catalog: ui_catalog.clone(),
                mentions: mentions.clone(),
                tier: *tier,
                tier_cap: *tier_cap,
                locale: locale.clone(),
                pick: pick.clone(),
                signed_prompt: signed_prompt.clone(),
                client: client.clone(),
                subject: subject.clone(),
            }),
            OutboxPayload::Delegate { .. }
            | OutboxPayload::Action { .. }
            | OutboxPayload::Cancel { .. }
            | OutboxPayload::Verify { .. }
            | OutboxPayload::Title { .. }
            | OutboxPayload::Description { .. }
            | OutboxPayload::Suggestions { .. }
            | OutboxPayload::Observe { .. }
            | OutboxPayload::SessionStart { .. }
            | OutboxPayload::SessionClose { .. }
            | OutboxPayload::Ask { .. } => None,
        }
    }
}

/// A new outbox row, written in the same transaction as the state change that caused it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewOutbox {
    /// Row id.
    pub id: OutboxId,
    /// What to do.
    pub payload: OutboxPayload,
}

/// Partial update of a thread's agent binding; `None` fields are left as they are.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BindingUpdate {
    /// The A2A context an agent answered in. **Adopted once**: the store sets it only while the
    /// binding has none, so the first context the agent assigned stands and a later, different one
    /// (a poll that names another) never replaces it (ADR 0055).
    pub context_id: Option<String>,
    /// The A2A task id.
    pub task_id: Option<String>,
    /// Last known task state.
    pub task_state: Option<AgentTaskState>,
    /// Agent revision that served the task.
    pub revision: Option<String>,
}

/// A change of a thread's share, written to its row in the commit of the `thread_shared` or
/// `thread_unshared` event that says so (ADR 0040).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SharingChange {
    /// Set the level and the nonce the link is built on, and `shared_at` to the commit's `now`
    /// ([`Command::SetSharing`](orch_core::Command::SetSharing)). A nonce that another thread
    /// has is [`StoreError::Corrupt`] and nothing is written: nonces are unique across threads.
    Set {
        /// Who may read.
        level: ShareLevel,
        /// The capability.
        nonce: ShareNonce,
    },
    /// Make the thread private and forget the nonce
    /// ([`Command::ClearSharing`](orch_core::Command::ClearSharing)).
    Clear,
}

/// Everything that changes in one transaction.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Commit {
    /// The thread state after the commit.
    pub new_state: ThreadState,
    /// The job ledger after the commit, written in the same transaction as the state and under
    /// the same version check; `None` leaves the stored job as it is. On
    /// [`ThreadStore::create_thread`] `None` starts the thread with [`Job::default`] (no gate).
    pub job: Option<Job>,
    /// Events to append (seq assigned by the store, contiguous).
    pub events: Vec<NewEvent>,
    /// Outbox rows to insert as `pending`, due immediately.
    pub outbox: Vec<NewOutbox>,
    /// Binding fields to update.
    pub binding: Option<BindingUpdate>,
    /// Time of the commit (`updated_at`, outbox timestamps).
    pub now: Timestamp,
    /// The claim this commit is made under, for a commit that reports what a dispatcher
    /// worker learned from an agent; `None` for API commits. When set, the store applies the
    /// commit only while the row is still `inflight` under exactly this claim (see [`Lease`]),
    /// otherwise it writes nothing and answers [`CommitOutcome::Fenced`].
    /// [`ThreadStore::create_thread`] ignores it: a thread that does not exist yet has no
    /// outbox row to be claimed.
    pub lease: Option<Lease>,
    /// Watches to insert for this thread ([`Command::Watch`](orch_core::Command::Watch)). In
    /// the same transaction the store re-arms every `parked` inbox row whose correlation is one
    /// of these keys (`pending`, due at `now`), so a report that arrived before its watch is
    /// not lost. Inserting a key that is watched already is a no-op: the first thread keeps it
    /// (a store may log that another thread asked for it).
    pub watches: Vec<WatchKey>,
    /// Timers to arm ([`Command::Schedule`](orch_core::Command::Schedule)): each becomes an
    /// inbox row with `source = "timer"`, due `after` this commit's `now`, and a key derived
    /// from the thread and the timer ([`NewTimer::idempotency_key`]), so arming the same timer
    /// twice is one row.
    pub timers: Vec<NewTimer>,
    /// The inbox claim this commit is made under, for a commit that applies an inbox row to the
    /// thread; `None` otherwise. When set, the store applies the commit only while the row is
    /// still `inflight` under exactly this claim (otherwise it writes nothing and answers
    /// [`CommitOutcome::Fenced`]) and marks the row `applied` in the same transaction.
    /// [`ThreadStore::create_thread`] ignores it.
    ///
    /// A commit that carries this and nothing else (see
    /// [`only_finishes_inbox`](Self::only_finishes_inbox)) is how an input that changes nothing
    /// finishes its row. It is checked against `expected_version` like any commit, so a "nothing
    /// to do" decided on a thread that has moved since is refused
    /// ([`StoreError::VersionConflict`]) and decided again, and the input is never dropped
    /// behind the thread's back. It leaves the thread as it is: no version bump, no
    /// `updated_at`, no wakeup.
    pub inbox: Option<InboxLease>,
    /// With [`lease`](Self::lease): also finish the claimed outbox row as this, in the same
    /// transaction (and under the same fence). It is how a row that hands its work on (a
    /// redelivered message that starts the next job, ADR 0020) ends together with what it did,
    /// so a crash between the two cannot leave the work done and the row claimable again.
    /// Ignored without a lease and by [`ThreadStore::create_thread`].
    pub finishes_outbox: Option<OutboxFinal>,
    /// The thread's new title ([`Command::SetTitle`](orch_core::Command::SetTitle)), written to
    /// the thread in the same transaction as the `thread_titled` event that says so; `None`
    /// leaves the title as it is. Ignored by [`ThreadStore::create_thread`], which takes the
    /// title from the new thread.
    pub title: Option<String>,
    /// The thread's new description ([`Command::SetDescription`](orch_core::Command::SetDescription)),
    /// written to the thread in the same transaction as the `thread_described` event that says so;
    /// `None` leaves it as it is, and `Some("")` clears it. Ignored by
    /// [`ThreadStore::create_thread`], which takes the description from the new thread.
    pub description: Option<String>,
    /// The thread's new share ([`Command::SetSharing`](orch_core::Command::SetSharing) or
    /// [`Command::ClearSharing`](orch_core::Command::ClearSharing)), written to the thread in the
    /// same transaction as the `thread_shared` or `thread_unshared` event that says so (ADR 0040);
    /// `None` leaves it as it is. Ignored by [`ThreadStore::create_thread`] and
    /// [`ThreadStore::fork_thread`]: a new thread, a fork included, is private.
    pub sharing: Option<SharingChange>,
    /// Finish the thread's unsent messages (`delegate` and `steer` rows, bar a round to follow and a
    /// person's start or close of a session) as `skipped`, in this transaction and
    /// before this commit's own rows are inserted (the rows
    /// [`skip_unsent_delegates`](ThreadStore::skip_unsent_delegates) finishes: `pending`, or
    /// `inflight` with an expired lease, and never sent). It is how the commit that starts the
    /// next job after a Stop & send (ADR 0036) supersedes the abandoned job's delegations: done
    /// by a separate call before the commit, a second worker that decided the same thing could
    /// skip the row the first one had just written. A commit that is refused (a version
    /// conflict, a lost fence, a duplicate) skips nothing. Ignored by
    /// [`ThreadStore::create_thread`].
    pub skip_unsent_delegates: bool,
}

impl Commit {
    /// Whether this commit writes nothing to the thread but the completion of its inbox row:
    /// an `inbox` claim and no events, outbox rows, binding update, job, title, description, watches or timers.
    /// (A store also requires `new_state` to be the thread's current state before it leaves the
    /// thread untouched.)
    pub fn only_finishes_inbox(&self) -> bool {
        self.inbox.is_some()
            && self.events.is_empty()
            && self.outbox.is_empty()
            && self.binding.is_none()
            && self.job.is_none()
            && self.title.is_none()
            && self.description.is_none()
            && self.sharing.is_none()
            && self.watches.is_empty()
            && self.timers.is_empty()
    }
}

/// Result of [`ThreadStore::commit`].
// One value per commit, matched at a handful of call sites; the thread carries its job ledger,
// which makes `Applied` large. Boxing it would only add a deref to every one of them.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CommitOutcome {
    /// Written.
    Applied {
        /// The thread after the commit.
        thread: ThreadRecord,
        /// The events as stored, with their `seq`.
        events: Vec<Event>,
    },
    /// An idempotency key was already present: nothing was written.
    Duplicate,
    /// The commit's [`Lease`] is no longer the row's current claim (another worker claimed the
    /// row since, or it finished, or it was skipped): nothing was written.
    Fenced,
}

/// The answer of [`ThreadStore::admit_commit`] (ADR 0081, decisions 1 to 4).
// Same size trade-off as `CommitOutcome`.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Admission {
    /// The person had room: the commit was made, with this outcome.
    Admitted(CommitOutcome),
    /// The person already has `running` unfinished jobs, the limit or more: nothing was written.
    NoRoom {
        /// The person's unfinished jobs when the answer was given.
        running: u32,
    },
}

/// The A2A side of a thread.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentBinding {
    /// Thread.
    pub thread_id: ThreadId,
    /// Agent.
    pub agent_id: AgentId,
    /// The A2A context the thread's tasks share, **as the agent assigned it**; `None` until the
    /// agent's first answer has been read (ADR 0055). A thread created before ADR 0055 has its own
    /// id here, the context its first message was sent in, and keeps using it.
    pub context_id: Option<String>,
    /// Current/last task id.
    pub task_id: Option<String>,
    /// Last known task state.
    pub task_state: Option<AgentTaskState>,
    /// Revision that served the task.
    pub revision: Option<String>,
}

/// The order [`ThreadStore::claim_outbox`] takes the rows that are due in (ADR 0066). The rows that
/// may be claimed at all are the same under both; only the choice among them differs.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ClaimOrder {
    /// By load, then by age: the person with the fewest jobs running gets the next free slot
    /// (see [`ThreadStore::claim_outbox`]).
    #[default]
    Fair,
    /// Oldest first, whoever the row is for: the order of the claim before ADR 0066.
    Fifo,
}

/// Lifecycle of an outbox row.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OutboxStatus {
    /// Waiting to be claimed (possibly after a backoff).
    Pending,
    /// Claimed by a dispatcher under a lease.
    Inflight,
    /// Done.
    Delivered,
    /// Gave up.
    Dead,
    /// Obsolete (thread finished or cancelled before it ran).
    Skipped,
}

impl OutboxStatus {
    /// `pending` or `inflight`.
    pub fn is_open(self) -> bool {
        match self {
            OutboxStatus::Pending | OutboxStatus::Inflight => true,
            OutboxStatus::Delivered | OutboxStatus::Dead | OutboxStatus::Skipped => false,
        }
    }
}

/// A worker's claim on an outbox row, and the fencing token of everything it writes.
///
/// `attempt` is the row's `attempts` counter as [`ThreadStore::claim_outbox`] left it: it grows
/// by one on every claim, so of two claims of the same row the later one has the larger
/// number. A store acts on behalf of a lease only while the row is `inflight`, held by
/// `owner`, at exactly `attempt`. A worker that was paused past its lease and resumes after
/// the row was claimed again (even by the same `owner` name) therefore has a token that no
/// longer matches, and every write it tries is refused. Expiry alone does not revoke a
/// lease: an expired claim nobody took over is still the current one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Lease {
    /// The row.
    pub id: OutboxId,
    /// The claimer's name.
    pub owner: String,
    /// The row's `attempts` at claim time.
    pub attempt: u32,
}

/// An outbox row as seen by the dispatcher.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutboxItem {
    /// Row id (the A2A `messageId` for delegations).
    pub id: OutboxId,
    /// Thread.
    pub thread_id: ThreadId,
    /// Kind.
    pub kind: OutboxKind,
    /// Payload.
    pub payload: OutboxPayload,
    /// Status.
    pub status: OutboxStatus,
    /// How many times it has been claimed (including the current claim). It never goes down: it
    /// is the fencing token of [`Lease`].
    pub attempts: u32,
    /// How many of those claims do not count against the dispatcher's caps: a claim that only
    /// waited ([`ThreadStore::wait_outbox`]: a stop waiting for a delegation still in flight)
    /// failed at nothing, so it is given back. See [`counted_attempts`](Self::counted_attempts).
    pub refunded: u32,
    /// Set once the A2A message reached the agent and a task id is known.
    pub sent_at: Option<Timestamp>,
    /// The verifier's, or the asked agent's, A2A task, for a `verify` or an `ask` row once its
    /// message reached the agent ([`ThreadStore::mark_verify_sent`]); `None` for every other row,
    /// whose task is on the thread's binding.
    pub task_id: Option<String>,
    /// Earliest next claim.
    pub next_attempt_at: Timestamp,
    /// Current lease holder.
    pub lease_owner: Option<String>,
    /// Lease expiry.
    pub lease_until: Option<Timestamp>,
    /// Last error text.
    pub last_error: Option<String>,
    /// Creation time.
    pub created_at: Timestamp,
}

impl OutboxItem {
    /// The claims that count against the dispatcher's caps and backoff, the current one
    /// included: those that ended in a failure to retry, or in a worker that vanished (its lease
    /// lapsed). A claim that ended in [`ThreadStore::wait_outbox`] is not among them. The lease
    /// is still the raw [`attempts`](Self::attempts); a question of whether an earlier claim may
    /// have sent the message is too.
    pub fn counted_attempts(&self) -> u32 {
        self.attempts.saturating_sub(self.refunded)
    }

    /// The claim this row was handed out under: `None` while nobody holds it (`lease_owner`
    /// is unset).
    pub fn lease(&self) -> Option<Lease> {
        self.lease_owner.as_ref().map(|owner| Lease {
            id: self.id,
            owner: owner.clone(),
            attempt: self.attempts,
        })
    }
}

/// A thread the retention sweep may erase ([`ThreadStore::idle_threads`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IdleThread {
    /// The thread.
    pub id: ThreadId,
    /// Its owner.
    pub owner: UserId,
    /// When its conversation last changed.
    pub updated_at: Timestamp,
}

/// A count of the open outbox rows at one instant, for metrics and autoscaling
/// ([`ThreadStore::outbox_stats`]). A row is open while it is `pending` or `inflight`; the
/// three counts partition the open rows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct OutboxStats {
    /// Rows a worker could claim now: `pending` and due, or `inflight` with an expired lease.
    pub due: u64,
    /// Rows `pending` in backoff, not due yet.
    pub waiting: u64,
    /// Rows `inflight` with a live lease: a worker is on them.
    pub leased: u64,
    /// The earliest moment a currently due row became due (its `next_attempt_at`, or its
    /// `lease_until` when the lease lapsed). `None` when nothing is due.
    pub oldest_due_at: Option<Timestamp>,
}

/// Final disposition of an outbox row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OutboxFinal {
    /// Handled.
    Delivered,
    /// Gave up; carries the last error.
    Dead {
        /// Error text.
        error: String,
    },
    /// Obsolete.
    Skipped,
}

/// Store failure.
///
/// Adapters box their driver's error as the `source` (ADR 0009: no driver type in a port). A
/// message describes this layer only; [`report`](orch_core::report) prints the chain.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum StoreError {
    /// The thread does not exist.
    #[error("not found")]
    NotFound,
    /// The thread changed since it was read; re-read and retry.
    #[error("version conflict")]
    VersionConflict,
    /// The request is well formed, and what it names cannot be done: a stable name for the client
    /// to act on (`bad_anchor`: the thread to place it by is gone, nested, archived or the thread
    /// itself; `nested_row`: a nested thread cannot be pinned or placed). Nothing was written.
    #[error("refused: {0}")]
    Refused(&'static str),
    /// The backing store could not be reached, or gave up on a transient condition
    /// (connection loss, pool timeout, deadlock, serialization failure).
    #[error("store unavailable")]
    Unavailable {
        /// The driver's error.
        #[source]
        source: BoxError,
    },
    /// Stored data could not be decoded, or breaks an invariant.
    #[error("corrupt data: {detail}")]
    Corrupt {
        /// What is wrong, without secrets.
        detail: String,
        /// The decoding error, when there is one.
        #[source]
        source: Option<BoxError>,
    },
    /// The store failed in a way retrying cannot fix (a rejected statement, a missing table):
    /// a bug or a broken deployment.
    #[error("store failed")]
    Internal {
        /// The driver's error.
        #[source]
        source: BoxError,
    },
}

impl StoreError {
    /// A transient store failure.
    pub fn unavailable(source: impl Into<BoxError>) -> Self {
        StoreError::Unavailable {
            source: source.into(),
        }
    }

    /// Bad stored data with no lower error.
    pub fn corrupt(detail: impl Into<String>) -> Self {
        StoreError::Corrupt {
            detail: detail.into(),
            source: None,
        }
    }

    /// Bad stored data caused by `source`.
    pub fn corrupt_with(detail: impl Into<String>, source: impl Into<BoxError>) -> Self {
        StoreError::Corrupt {
            detail: detail.into(),
            source: Some(source.into()),
        }
    }

    /// A failure retrying cannot fix.
    pub fn internal(source: impl Into<BoxError>) -> Self {
        StoreError::Internal {
            source: source.into(),
        }
    }
}

impl Classify for StoreError {
    fn class(&self) -> ErrorClass {
        match self {
            StoreError::NotFound => ErrorClass::NotFound,
            StoreError::VersionConflict => ErrorClass::Conflict,
            StoreError::Refused(_) => ErrorClass::Rejected,
            StoreError::Unavailable { .. } => ErrorClass::Transient,
            StoreError::Corrupt { .. } => ErrorClass::Corrupt,
            StoreError::Internal { .. } => ErrorClass::Internal,
        }
    }
}

/// Threads, their append-only event logs, the agent binding, the outbox, the watches and the
/// inbox.
///
/// Every mutating method is atomic. Outbox methods that take a [`Lease`] only act on a row
/// that is `inflight`, held by the lease's owner at the lease's attempt, and return `false`
/// otherwise (a lost lease); [`commit`](Self::commit) does the same for its `lease` field and
/// answers [`CommitOutcome::Fenced`]. The inbox methods that take an [`InboxLease`] work the
/// same way, and so does `commit` for its `inbox` field. The inbox is part of this trait and
/// not a port of its own because a commit must be atomic across the thread and the inbox row
/// it applies (ADR 0016).
///
/// **It is also the store of a person's prompt library** ([`PromptStore`](crate::PromptStore), ADR 0070), as it is
/// of their usage ledger and their search index: every `ThreadStore` is one, and an adapter for another database
/// implements it beside its threads. It is likewise the store of a person's **team presets**
/// ([`TeamPresetStore`](crate::TeamPresetStore), ADR 0074).
pub trait ThreadStore:
    crate::UsageLedger
    + crate::ThreadSearch
    + crate::PromptStore
    + crate::TeamPresetStore
    + Send
    + Sync
    + 'static
{
    /// Cheap reachability check (readiness).
    fn ping(&self) -> impl Future<Output = Result<(), StoreError>> + Send;

    /// Atomically inserts the thread (state, job and events from `first`, version 1), its binding
    /// row (agent from the target, context from `new`, then `first.binding`), the events
    /// (seq 1..) and the outbox rows.
    fn create_thread(
        &self,
        new: NewThreadRecord,
        first: Commit,
    ) -> impl Future<Output = Result<(ThreadRecord, Vec<Event>), StoreError>> + Send;

    /// `owner = None` is system access (dispatcher). An owner mismatch yields `Ok(None)`.
    fn get_thread(
        &self,
        owner: Option<&UserId>,
        id: ThreadId,
    ) -> impl Future<Output = Result<Option<ThreadRecord>, StoreError>> + Send;

    /// The owner's threads, as `listing` says (ADR 0042). An unknown or foreign cursor yields an
    /// empty list. A thread made by an edit of another's message ([`ForkKind::Edit`]) is listed
    /// only with `include_edits`: it is a branch of a conversation the list already shows (ADR
    /// 0029). The limit counts the threads listed, so a page is as long as it can be whatever is
    /// hidden.
    ///
    /// [`ListOrder::Recent`]: `id` descending (ids are UUIDv7), the archived filter applied to each
    /// row. [`ListOrder::Rail`]: the owner's own order: top-level threads, pinned first, then the
    /// rest, then the archived ones, by rank (ties by `id` descending; the archived by
    /// `archived_at` descending); each is followed by its children (nested under it), newest
    /// first; see [`ArchivedFilter`] for which of them. The limit counts top-level threads, and the
    /// cursor is the last one of the page before.
    fn list_threads(
        &self,
        owner: &UserId,
        listing: ThreadListing,
    ) -> impl Future<Output = Result<Vec<ThreadRecord>, StoreError>> + Send;

    /// Changes how the owner's list shows `id` (ADR 0042): one row update, in no event, with no
    /// change of `version` or `updated_at` (the conversation did not change). Returns the thread
    /// as it is after; a change that asks for the state the row has writes nothing.
    ///
    /// A thread that is not the owner's, or does not exist, is [`StoreError::NotFound`]. A
    /// [`StoreError::Refused`] writes nothing: `nested_row` for a nested thread that is pinned or
    /// placed without being ejected, `bad_anchor` for a [`Place`] anchor that cannot be one. A new
    /// rank is made from the anchor's neighbours ([`orch_core::between`]); when no key fits
    /// between them (the cap, or two threads of one key) the owner's top-level ranks are re-spread
    /// ([`orch_core::spread`]) in the same transaction first. Two arrangements at once may end
    /// with equal ranks: ties are broken by `id`, and nothing errors.
    fn arrange_thread(
        &self,
        owner: &UserId,
        id: ThreadId,
        change: Arrangement,
        now: Timestamp,
    ) -> impl Future<Output = Result<ThreadRecord, StoreError>> + Send;

    /// Erases threads (ADR 0043): in **one transaction**, the thread and everything that hangs on
    /// it. `threads` names each thread to delete with the `version` the caller read it at: the
    /// thread and every thread made from it by an edit, transitively (the caller chose them; forks
    /// are not among them, they are conversations of their own). Their events, outbox rows,
    /// binding and watches go, the share nonce with the row, and so do the timer rows of the inbox
    /// whose payload names them. One `thread_purges` row per thread is written in the same
    /// transaction (the promise that its files will be erased: [`claim_purges`](Self::claim_purges)),
    /// so there is never a thread gone with no row to finish it. A thread that was forked from one
    /// of them stands alone afterwards ([`ForkedFrom::thread_id`](orch_core::ForkedFrom) unset),
    /// and a thread nested under one of them takes its place in the owner's list
    /// ([`ThreadRecord::rail_parent`]): top-level, with the rank, the pin and the archive of the
    /// thread it was nested under, so that the children keep their order (newest first) where
    /// their parent was. Nothing is written when anything fails.
    ///
    /// # Errors
    /// [`StoreError::NotFound`] when any of them is not the owner's or does not exist (a foreign
    /// thread and a missing one look alike; a thread deleted twice is the second time missing);
    /// [`StoreError::VersionConflict`] when a thread changed since it was read, **or when a
    /// thread made from one of them by an edit is not in `threads`, or a child of one of them
    /// ([`ThreadRecord::child_of`]) is not** (one was made since the caller looked): the caller
    /// reads again and decides again. A child of the deleted parent is erased with it, in the same
    /// transaction, only when the caller named it; the parent of a child that goes alone is left
    /// whole: its sessions ledger (`Job.sessions`) still names the deleted child, which the
    /// application treats as a session whose later reports are dropped. Once a child is gone, a
    /// later [`open_child_thread`](Self::open_child_thread) of the same `(parent, session)` makes a
    /// new child: the store keeps no memory of the deleted one, and the parent's ledger is what
    /// decides whether the application asks. An empty `threads` is `Ok`.
    fn delete_threads(
        &self,
        owner: &UserId,
        threads: &[(ThreadId, i64)],
        now: Timestamp,
    ) -> impl Future<Output = Result<(), StoreError>> + Send;

    /// Threads nobody has touched since `before`, for the retention sweep: top-level threads (no
    /// child session, which goes with its parent) whose state is not `queued`, `working` or
    /// `verifying` and whose `updated_at` is earlier than `before`, oldest first (ties by id),
    /// strictly after the `after` position when given, at most `limit`. Every owner's threads
    /// are read. The rail (pin, archive, order) never changes `updated_at`, so it never keeps a
    /// thread alive. A thread with a running ask is still returned: the application refuses
    /// its delete and moves on.
    fn idle_threads(
        &self,
        before: Timestamp,
        after: Option<(Timestamp, ThreadId)>,
        limit: u32,
    ) -> impl Future<Output = Result<Vec<IdleThread>, StoreError>> + Send;

    /// Claims up to `limit` threads whose files are still to be erased (a `thread_purges` row that
    /// no worker holds, or whose lease has lapsed), oldest deletion first: sets the lease to
    /// `now + lease` for `owner` and counts the attempt. Concurrent claimers never get the same
    /// row. The worker erases the files ([`ArtifactStore::delete_prefix`](crate::ArtifactStore),
    /// idempotent) and then [`finish_purge`](Self::finish_purge); a worker that dies leaves a row
    /// whose lease lapses, and another claims it.
    fn claim_purges(
        &self,
        owner: &str,
        limit: u32,
        lease: Duration,
        now: Timestamp,
    ) -> impl Future<Output = Result<Vec<ThreadId>, StoreError>> + Send;

    /// Removes the purge row of `thread`: its files are gone. Idempotent: a thread with no row
    /// (finished already, by the inline purge or by another worker) is `Ok`. It checks no lease:
    /// erasing the files is idempotent, so two workers that both finish do no harm.
    fn finish_purge(&self, thread: ThreadId)
    -> impl Future<Output = Result<(), StoreError>> + Send;

    /// How many purge rows there are, finished ones being removed: the gauge
    /// `thread_purges_pending`, every replica's rows whichever process answers.
    fn purges_pending(&self) -> impl Future<Output = Result<u64, StoreError>> + Send;

    /// Atomically inserts a thread that begins as a copy of another's log (ADR 0029): the thread
    /// (state, job and events from `first`, version 1, `forked_from` set), its binding (agent from
    /// the target, context from `new`, then `first.binding`), the parent's events `1..=origin.cut`
    /// **as they are** (same `seq`, time, actor and data, no idempotency key), then `first`'s
    /// events as `cut + 1..` and its outbox rows, watches and timers, as
    /// [`create_thread`](Self::create_thread) does.
    ///
    /// The parent must be `new.owner`'s, else [`StoreError::NotFound`] (a foreign thread and a
    /// missing one look alike) and nothing is written; a parent whose log is shorter than the cut,
    /// or a `new.id` that exists, is [`StoreError::Corrupt`]. A parent that is deleted afterwards
    /// leaves the fork whole, with [`ForkedFrom::thread_id`](orch_core::ForkedFrom) unset.
    fn fork_thread(
        &self,
        new: NewThreadRecord,
        origin: ForkOrigin,
        first: Commit,
    ) -> impl Future<Output = Result<(ThreadRecord, Vec<Event>), StoreError>> + Send;

    /// Atomically makes the thread of a helper session (ADR 0072, `docs/orchestrator.md` "Child
    /// sessions"), or says it exists: `new.child_of` names the parent thread and the session's id,
    /// and **a parent has at most one child for a session**, so two callers that open the same
    /// session at once get one thread. The new thread is made as [`create_thread`](Self::create_thread)
    /// makes one (state, job and events from `first`, version 1, binding with `new.context_id` and
    /// `first.binding`, outbox rows, watches and timers), with `first` possibly carrying **no
    /// events** (a child begins without any), and the writes of that commit are in the one
    /// transaction. `new.rail_parent` follows the rules of `create_thread`.
    ///
    /// The parent must be `new.owner`'s, else [`StoreError::NotFound`] (a foreign thread and a
    /// missing one look alike) and nothing is written. It may not be a child itself:
    /// [`StoreError::Refused`] `nested_child`. A `new.child_of` of `None` is
    /// [`StoreError::Refused`] `child_of`, and so is a parent that is the thread itself; a session id
    /// of no character or of more than [`MAX_CHILD_SESSION_CHARS`] is `Refused("child_session")`. A session
    /// the parent has a child for already is [`ChildThread::Existing`], that thread as it is,
    /// whatever `new` and `first` say: nothing is written, not even a wakeup. A parent that is
    /// being deleted cannot gain a child: the call waits for the delete and then finds the parent
    /// missing.
    ///
    /// A child is never moved to another parent, and its row keeps the parent's id and the session
    /// ([`ThreadRecord::child_of`]) for as long as it exists; [`delete_threads`](Self::delete_threads)
    /// says what happens to it when the parent goes.
    fn open_child_thread(
        &self,
        new: NewThreadRecord,
        first: Commit,
    ) -> impl Future<Output = Result<ChildThread, StoreError>> + Send;

    /// The children of `parent`, the owner's, oldest first by creation time (ties by id: ids are the
    /// caller's, so they do not order), at most 1000: every thread
    /// whose [`ThreadRecord::child_of`] names it. A parent that is not the owner's, or does not
    /// exist, has none: empty.
    fn child_threads(
        &self,
        owner: &UserId,
        parent: ThreadId,
    ) -> impl Future<Output = Result<Vec<ThreadRecord>, StoreError>> + Send;

    /// The thread whose share has this nonce, or `None` when no thread does: the lookup behind a
    /// link (ADR 0040). Nobody is asked who: the caller checks the link's MAC and what the
    /// thread is shared at. A thread that was unshared, or shared again with another nonce, is
    /// not found by the old one, and a fork is never found by its parent's.
    fn thread_by_share_nonce(
        &self,
        nonce: &[u8; NONCE_LEN],
    ) -> impl Future<Output = Result<Option<ThreadRecord>, StoreError>> + Send;

    /// The family of edits `thread` belongs to, the owner's: the thread it started from (found by
    /// following edit links up while the parent exists), and every thread made from those by an
    /// edit, oldest first (ties by id), at most 1000. Each [`ForkNode`] says how its thread
    /// relates to its parent: for a thread made by an edit, the parent, the cut and the seq of
    /// the message that replaces the parent's at `cut + 1` (the first message of a person after the
    /// `thread_forked` event). A thread made by [`ForkKind::Fork`], or whose parent is gone, has
    /// no link. A thread that is not the owner's, or does not exist, has no family: empty.
    fn fork_family(
        &self,
        owner: &UserId,
        thread: ThreadId,
    ) -> impl Future<Output = Result<Vec<ForkNode>, StoreError>> + Send;

    /// One transaction. Locks the thread; if `commit.lease` is set and is not the current
    /// claim of its outbox row (see [`Lease`]; the row must belong to this thread) the result
    /// is [`CommitOutcome::Fenced`] (nothing written; the lease is checked before the
    /// version, so a fenced worker never retries); `version != expected_version` gives
    /// [`StoreError::VersionConflict`] (nothing written); an idempotency key already present
    /// in the thread's log gives [`CommitOutcome::Duplicate`] (nothing written); otherwise
    /// appends the events with `seq = last_seq + 1..`, sets state (and the job, when the commit
    /// carries one), bumps version, `last_seq` and `updated_at`, inserts the outbox rows,
    /// applies the binding update, inserts the watches and re-arms the parked inbox rows they
    /// match, arms the timers and marks the commit's inbox row `applied`. The `inbox` claim is
    /// checked like the `lease` one, before the version.
    fn commit(
        &self,
        thread: ThreadId,
        expected_version: i64,
        commit: Commit,
    ) -> impl Future<Output = Result<CommitOutcome, StoreError>> + Send;

    /// [`commit`](Self::commit), made only while `owner` has fewer than `limit` unfinished jobs
    /// (ADR 0081): a job is unfinished while an outbox row of kind [`OutboxKind::Delegate`] of
    /// the person is `pending` or `inflight`. The count and the commit are one step per person:
    /// two calls at once for a person with one place left admit one and refuse the other
    /// ([`Admission::NoRoom`], nothing written). Postgres takes a transaction-scoped advisory lock
    /// on the person, SQLite counts inside its single writer's transaction, memory under a lock.
    ///
    /// **Provided**: the default commits with no limit, so an implementer that has not written the
    /// guard keeps compiling and enforces nothing. Every store of this repository overrides it.
    fn admit_commit(
        &self,
        owner: &UserId,
        limit: u32,
        thread: ThreadId,
        expected_version: i64,
        commit: Commit,
    ) -> impl Future<Output = Result<Admission, StoreError>> + Send {
        let _ = (owner, limit);
        async move {
            self.commit(thread, expected_version, commit)
                .await
                .map(Admission::Admitted)
        }
    }

    /// [`create_thread`](Self::create_thread), made only while `new`'s owner has fewer than
    /// `limit` unfinished jobs (ADR 0081, decision 3): a thread's first message is a job like any
    /// other, so the guard sits in the transaction that creates the thread and its first
    /// delegation, never in a count before a create. Two first messages at once for a person with
    /// one place admit one and refuse the other ([`Admission::NoRoom`], nothing written).
    ///
    /// **Provided**: the default creates with no limit, so an implementer that has not written the
    /// guard keeps compiling and enforces nothing. Every store of this repository overrides it.
    fn admit_create_thread(
        &self,
        limit: u32,
        new: NewThreadRecord,
        first: Commit,
    ) -> impl Future<Output = Result<Admission, StoreError>> + Send {
        let _ = limit;
        async move {
            self.create_thread(new, first)
                .await
                .map(|(thread, events)| {
                    Admission::Admitted(CommitOutcome::Applied { thread, events })
                })
        }
    }

    /// Events with `seq > after`, oldest first.
    fn list_events(
        &self,
        thread: ThreadId,
        after: i64,
        limit: u32,
    ) -> impl Future<Output = Result<Vec<Event>, StoreError>> + Send;

    /// Whether an event of `thread` carries the idempotency `key` (the first event of a commit
    /// carries the key itself): a repeat of that request is a replay, and
    /// [`commit`](Self::commit) will answer [`CommitOutcome::Duplicate`] to it. A read, so a
    /// caller can leave a replay alone before it does work that only a first request needs.
    ///
    /// **Provided**: the default says no, so an implementer that has not written the lookup keeps
    /// compiling and every request is treated as a first one (the commit still refuses the
    /// duplicate). Every store of this repository overrides it.
    fn key_recorded(
        &self,
        thread: ThreadId,
        key: &str,
    ) -> impl Future<Output = Result<bool, StoreError>> + Send {
        let _ = (thread, key);
        async { Ok(false) }
    }

    /// The newest `limit` events of `kind`, newest first: one bounded read for "the last artifact",
    /// which would otherwise be a scan of the whole log.
    fn latest_events(
        &self,
        thread: ThreadId,
        kind: EventKind,
        limit: u32,
    ) -> impl Future<Output = Result<Vec<Event>, StoreError>> + Send;

    /// Up to `limit` `user_message` events of `thread` after `after`, oldest first: the one kind an
    /// asked agent is told about the person (`App::person_said` of `orch-app`), which would
    /// otherwise read every event of the log and drop all but a few (ANR-1701). The events come
    /// back as they are stored, so the caller keeps what it needs and pages on from the last one's
    /// `seq`; a page shorter than `limit` is the end of the log.
    ///
    /// **Provided**: the default pages through [`list_events`](Self::list_events) and keeps the
    /// kind, so an implementer that has not written the query keeps compiling and answers the same,
    /// slower. Every store of this repository overrides it, and every schema of this repository
    /// carries the `(thread_id, kind, seq)` index it reads.
    fn user_messages(
        &self,
        thread: ThreadId,
        after: i64,
        limit: u32,
    ) -> impl Future<Output = Result<Vec<Event>, StoreError>> + Send {
        async move {
            let mut found = Vec::new();
            let mut from = after;
            loop {
                let page = self.list_events(thread, from, limit).await?;
                let short = page.len() < limit as usize;
                for event in page {
                    from = event.seq;
                    if event.kind() == EventKind::UserMessage {
                        found.push(event);
                        if found.len() >= limit as usize {
                            return Ok(found);
                        }
                    }
                }
                if short {
                    return Ok(found);
                }
            }
        }
    }

    /// The `at` of every `user_message` event of `owner`'s threads at or after `since`, oldest
    /// first: what a role's `messages_per_minute` counts before a message is written (ADR 0081,
    /// decisions 2 and 3). A query over the log and never an in-memory counter, so every replica
    /// counts the same and a restart loses nothing. A message a fork copied from its parent counts
    /// for the fork's owner with the parent's time; the orchestrator asks for one minute, so the
    /// result is small by construction and no window is ever kept anywhere else.
    fn messages_since(
        &self,
        owner: &UserId,
        since: Timestamp,
    ) -> impl Future<Output = Result<Vec<Timestamp>, StoreError>> + Send;

    /// The newest `ui_catalog` event of `thread` whose catalog has this `digest`, or `None` when the
    /// thread has none (or no thread has this id): the thread-tools endpoint reads the catalog its
    /// ledger names as current with it (ADR 0023). A query by what the event holds, not a window
    /// of the newest events: the ledger records every new digest, so any number of later,
    /// lower-versioned catalogs can follow the current one in the log.
    fn ui_catalog_event(
        &self,
        thread: ThreadId,
        digest: &str,
    ) -> impl Future<Output = Result<Option<Event>, StoreError>> + Send;

    /// The thread's default model and reasoning effort (ADR 0086), the empty pick when it has none
    /// or no thread has this id. One row read: a default is the orchestrator's convenience and no
    /// event records it, so what reaches an agent is always the one pick a message recorded.
    fn thread_pick(
        &self,
        thread: ThreadId,
    ) -> impl Future<Output = Result<orch_core::ModelPick, StoreError>> + Send;

    /// Replaces the thread's default pick (ADR 0086), in no event and with no change of `version` or
    /// `updated_at`; the empty pick clears it. A thread that is not the owner's, or does not exist, is
    /// [`StoreError::NotFound`]. The default is erased with the thread.
    fn set_thread_pick(
        &self,
        owner: &UserId,
        thread: ThreadId,
        pick: orch_core::ModelPick,
    ) -> impl Future<Output = Result<(), StoreError>> + Send;

    /// The thread's A2A binding.
    fn get_binding(
        &self,
        thread: ThreadId,
    ) -> impl Future<Output = Result<Option<AgentBinding>, StoreError>> + Send;

    /// Claims up to `limit` rows: `pending` and due, or `inflight` with an
    /// expired lease (`lease_until <= now`). A delegate row is claimable only if no older
    /// `pending`/`inflight` delegate row exists for the same thread (per-thread ordering,
    /// including rows claimed earlier in the same call); a steer row likewise waits for an older
    /// open **steer** row of its thread and for nothing else (the delegation in flight stays open
    /// until the agent's turn ends, and a steer is for that very turn: ADR 0036); cancel, verify,
    /// ask, title and description rows are unrestricted (a verification runs while the delegation
    /// that caused it is still being finished, and never waits for a later delegation; an ask is
    /// made by the agent that the delegation in flight is running, so it never waits behind it,
    /// and two asks of a job run side by side). Those are the **candidates**.
    ///
    /// Which candidates are taken when there are more than `limit` is `order` (ADR 0066).
    /// [`ClaimOrder::Fifo`] takes the oldest. [`ClaimOrder::Fair`] gives every candidate a
    /// `load = running + rank` and takes the lowest loads, the older row first among equal ones:
    /// `running` is the number of rows of the row's person (the owner of its thread) that are
    /// `inflight` under a lease that has not expired at `now`, whichever replica holds them and
    /// whatever their kind; `rank` is the row's position (1, 2, ...) among that person's candidates
    /// of this call, ordered by `next_attempt_at` and then oldest first (ANR-1175: a wait or a
    /// retry moves `next_attempt_at` forward, so a row that only waited does not outrank a newer
    /// row that never did; a claim never changes it, so a row recovered after a crash keeps its
    /// place; a row due earlier is never behind one due later, so none is starved). A `cancel` row
    /// is not ordered by load: it goes before every
    /// other and does not count in its person's ranks. Nothing is taken back from a job that runs:
    /// fairness only chooses the next rows, and when one person has work, every slot is theirs.
    /// The rows come back oldest first, whatever the order they were chosen in.
    ///
    /// Sets `inflight`, owner, `lease_until = now + lease`, `attempts += 1`. Concurrent
    /// claimers never get the same row.
    fn claim_outbox(
        &self,
        owner: &str,
        now: Timestamp,
        lease: Duration,
        limit: u32,
        order: ClaimOrder,
    ) -> impl Future<Output = Result<Vec<OutboxItem>, StoreError>> + Send;

    /// Extends the lease. `false` if `lease` is no longer the row's current claim.
    fn renew_lease(
        &self,
        lease: &Lease,
        until: Timestamp,
    ) -> impl Future<Output = Result<bool, StoreError>> + Send;

    /// Sets `sent_at` (the message reached the agent and a task id is known) and applies the
    /// binding update, in one transaction.
    fn mark_sent(
        &self,
        lease: &Lease,
        binding: BindingUpdate,
        now: Timestamp,
    ) -> impl Future<Output = Result<bool, StoreError>> + Send;

    /// For a `verify` or an `ask` row: sets `sent_at` and the row's
    /// [`task_id`](OutboxItem::task_id) (the message reached the verifier, or the asked agent, and
    /// its task is known), and nothing on the thread's binding, which is the worker's. `false` if
    /// `lease` is no longer the row's current claim.
    fn mark_verify_sent(
        &self,
        lease: &Lease,
        task_id: String,
        now: Timestamp,
    ) -> impl Future<Output = Result<bool, StoreError>> + Send;

    /// Puts the row back to `pending`, due at `next_attempt_at`, and records the error.
    fn retry_outbox(
        &self,
        lease: &Lease,
        next_attempt_at: Timestamp,
        error: String,
    ) -> impl Future<Output = Result<bool, StoreError>> + Send;

    /// [`retry_outbox`](Self::retry_outbox) for a claim that did not fail: the worker looked and
    /// found the row has to wait (a stop for a delegation still in flight, which is not an
    /// error of the stop). The row goes back to `pending`, due at `next_attempt_at`, with `note`
    /// as its last error, and the claim is **refunded**
    /// ([`OutboxItem::refunded`] is raised by one), so
    /// [`OutboxItem::counted_attempts`] and with it the dispatcher's caps and backoff see only the
    /// claims that tried something. `attempts` is left as it is, because it is the fencing token.
    /// `false` if `lease` is no longer the row's current claim; then nothing is written.
    ///
    /// **Required**, with no default: a store, or a wrapper of one, that forwarded only
    /// `retry_outbox` would count every wait as a failure again, and a stop that waited would be
    /// refused its listing and cancel attempts (ADR 0103). The case
    /// `a_wait_is_refunded_and_a_retry_and_a_lapse_are_counted` holds every implementation.
    fn wait_outbox(
        &self,
        lease: &Lease,
        next_attempt_at: Timestamp,
        note: String,
    ) -> impl Future<Output = Result<bool, StoreError>> + Send;

    /// Finishes the row.
    fn complete_outbox(
        &self,
        lease: &Lease,
        outcome: OutboxFinal,
        now: Timestamp,
    ) -> impl Future<Output = Result<bool, StoreError>> + Send;

    /// Rewrites a `steer` row the agent did not take into the delegation it stands for
    /// ([`OutboxPayload::steer_as_delegate`]): kind `delegate`, `pending` and due at `now`, the lease
    /// released. The row keeps its place in the thread's order (its position among the outbox rows
    /// and its creation time), so the delegation waits behind the one in flight and goes out in
    /// the order the person wrote; `attempts`, which fences the leases, is not reset. `false` if
    /// `lease` is no longer the row's current claim, or the row is not a `steer` row.
    fn requeue_as_delegate(
        &self,
        lease: &Lease,
        now: Timestamp,
    ) -> impl Future<Output = Result<bool, StoreError>> + Send;

    /// Marks the thread's not-yet-sent messages (`delegate` and `steer` rows, `sent_at` is null) as
    /// `skipped`: those `pending`, and those `inflight` whose lease expired before `now`. A round
    /// to follow and a person's start or close of a session are no messages and stay. Returns the
    /// count.
    fn skip_unsent_delegates(
        &self,
        thread: ThreadId,
        now: Timestamp,
    ) -> impl Future<Output = Result<u32, StoreError>> + Send;

    /// On shutdown: sets `lease_until = now` for rows leased to `owner` so another replica
    /// claims them immediately. Returns the count.
    fn release_leases(
        &self,
        owner: &str,
        now: Timestamp,
    ) -> impl Future<Output = Result<u32, StoreError>> + Send;

    /// Counts the open outbox rows at `now`: `due` is `pending` and due, or `inflight` with an
    /// expired lease (`lease_until <= now`, the [`claim_outbox`](Self::claim_outbox)
    /// predicate); `waiting` is `pending` and not due; `leased` is `inflight` with a live
    /// lease. `oldest_due_at` is the earliest `next_attempt_at` (or lapsed `lease_until`)
    /// among the due rows. Rows in any other status are not counted. Read-only.
    fn outbox_stats(
        &self,
        now: Timestamp,
    ) -> impl Future<Output = Result<OutboxStats, StoreError>> + Send;

    /// Inspection: one outbox row, whatever its status.
    fn get_outbox(
        &self,
        id: OutboxId,
    ) -> impl Future<Output = Result<Option<OutboxItem>, StoreError>> + Send;

    /// Inspection: the thread's `pending`/`inflight` rows, oldest first.
    fn list_open_outbox(
        &self,
        thread: ThreadId,
    ) -> impl Future<Output = Result<Vec<OutboxItem>, StoreError>> + Send;

    // ---------------------------------------------------------------- inbox

    /// Stores an inbound report as a `pending` row, due at `now`. A row with the same
    /// `(source, idempotency_key)` (in any status) makes this [`Received::Duplicate`] and
    /// writes nothing.
    fn receive(
        &self,
        row: NewInbox,
        now: Timestamp,
    ) -> impl Future<Output = Result<Received, StoreError>> + Send;

    /// Claims up to `limit` rows, earliest `available_at` first (then by id): `pending` and
    /// due (`available_at <= now`), or `inflight` with an expired lease (`lease_until <= now`).
    /// Sets `inflight`, owner, `lease_until = now + lease` and `attempts += 1`. Concurrent
    /// claimers never get the same row. A timer whose time has not come is not claimed.
    fn claim_inbox(
        &self,
        owner: &str,
        now: Timestamp,
        lease: Duration,
        limit: u32,
    ) -> impl Future<Output = Result<Vec<InboxItem>, StoreError>> + Send;

    /// Sets a claimed row aside until its watch exists: `inflight` becomes `parked`, stamped
    /// `now`. If the watch for the row's correlation exists by then (a commit added it since
    /// the worker looked), the row goes back to `pending`, due at `now`, and the answer is
    /// [`Parking::Rearmed`]; the check and the write are one step that a concurrent commit
    /// adding the watch cannot interleave with, so a parked row is never left behind a watch.
    /// Either way the claim ends without having failed: the row's claims so far are refunded
    /// ([`InboxItem::refunded`](crate::InboxItem::refunded)), so parking and re-arming never use
    /// up the attempt limit.
    fn park_inbox(
        &self,
        lease: &InboxLease,
        now: Timestamp,
    ) -> impl Future<Output = Result<Parking, StoreError>> + Send;

    /// Puts the claimed row back to `pending`, due at `available_at`, and records the error.
    /// `false` if `lease` is no longer the row's current claim.
    fn retry_inbox(
        &self,
        lease: &InboxLease,
        available_at: Timestamp,
        error: String,
    ) -> impl Future<Output = Result<bool, StoreError>> + Send;

    /// Finishes the claimed row without a thread commit. `false` if `lease` is no longer the
    /// row's current claim (a commit under it already marked the row `applied`, or another
    /// worker holds it now).
    fn complete_inbox(
        &self,
        lease: &InboxLease,
        outcome: InboxFinal,
        now: Timestamp,
    ) -> impl Future<Output = Result<bool, StoreError>> + Send;

    /// Marks `parked` rows whose `parked_at <= parked_at_or_before` as `expired`. Returns the
    /// count. A worker calls it with `now - INBOX_PARKED_TTL_SECS`.
    fn expire_parked_inbox(
        &self,
        parked_at_or_before: Timestamp,
        now: Timestamp,
    ) -> impl Future<Output = Result<u32, StoreError>> + Send;

    /// On shutdown: sets `lease_until = now` for inbox rows leased to `owner` so another
    /// replica claims them immediately, and refunds the released claim (it did not fail, so it
    /// does not count against the attempt limit). Returns the count.
    fn release_inbox_leases(
        &self,
        owner: &str,
        now: Timestamp,
    ) -> impl Future<Output = Result<u32, StoreError>> + Send;

    /// The thread that watches `key` (a [`WatchKey`] as text, which is what a row's
    /// `correlation` holds), if any.
    fn get_watch(
        &self,
        key: &str,
    ) -> impl Future<Output = Result<Option<ThreadId>, StoreError>> + Send;

    /// Inspection: one inbox row, whatever its status.
    fn get_inbox(
        &self,
        id: InboxId,
    ) -> impl Future<Output = Result<Option<InboxItem>, StoreError>> + Send;

    /// Inspection: the inbox row of `(source, idempotency_key)`, whatever its status.
    fn find_inbox(
        &self,
        source: &str,
        idempotency_key: &str,
    ) -> impl Future<Output = Result<Option<InboxItem>, StoreError>> + Send;
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod error_tests {
    use super::*;

    #[test]
    fn class_table() {
        let all = [
            StoreError::NotFound,
            StoreError::VersionConflict,
            StoreError::Refused("bad_anchor"),
            StoreError::unavailable(std::io::Error::other("down")),
            StoreError::corrupt("bad row"),
            StoreError::corrupt_with("bad row", std::io::Error::other("json")),
            StoreError::internal(std::io::Error::other("syntax")),
        ];
        for e in all {
            // Exhaustive: a new variant forces a class decision.
            let expected = match &e {
                StoreError::NotFound => ErrorClass::NotFound,
                StoreError::VersionConflict => ErrorClass::Conflict,
                StoreError::Refused(_) => ErrorClass::Rejected,
                StoreError::Unavailable { .. } => ErrorClass::Transient,
                StoreError::Corrupt { .. } => ErrorClass::Corrupt,
                StoreError::Internal { .. } => ErrorClass::Internal,
            };
            assert_eq!(e.class(), expected, "{e}");
        }
    }

    #[test]
    fn a_display_never_repeats_its_source() {
        for e in [
            StoreError::unavailable(std::io::Error::other("pool timed out")),
            StoreError::corrupt_with("bad row", std::io::Error::other("bad json")),
            StoreError::internal(std::io::Error::other("syntax error")),
        ] {
            let source = std::error::Error::source(&e).expect("a source").to_string();
            assert!(!e.to_string().contains(&source), "{e}");
            assert!(orch_core::report(&e).ends_with(&source));
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod payload_tests {
    use orch_core::{AgentId, Mention};
    use serde_json::json;

    use super::*;

    fn mention() -> Mention {
        Mention {
            tier_cap: None,
            agent_id: AgentId::new("coder"),
            label: "@coder".to_owned(),
            start: 5,
            end: 11,
            card_url: None,
        }
    }

    /// A steer row written before mentions existed has no such member and reads without any; a
    /// steer without any does not write the member; one with them writes and reads them back.
    #[test]
    fn a_steer_payload_reads_without_mentions_and_round_trips_with_them() {
        let old: OutboxPayload =
            serde_json::from_value(json!({"steer": {"text": "hi", "release": null}})).unwrap();
        let OutboxPayload::Steer { mentions, .. } = &old else {
            panic!("a steer");
        };
        assert!(mentions.is_empty());
        assert_eq!(
            serde_json::to_value(&old).unwrap(),
            json!({"steer": {"text": "hi", "release": null}}),
            "an empty set is not written"
        );

        let with = OutboxPayload::Steer {
            tier_cap: None,
            locale: None,
            pick: None,
            signed_prompt: None,
            client: None,
            subject: None,
            text: "echo @coder".to_owned(),
            release: None,
            ui_catalog: None,
            mentions: vec![mention()],
            tier: None,
        };
        let json = serde_json::to_value(&with).unwrap();
        assert_eq!(json["steer"]["mentions"][0]["label"], "@coder");
        assert_eq!(json["steer"]["mentions"].as_array().map(Vec::len), Some(1));
        assert_eq!(serde_json::from_value::<OutboxPayload>(json).unwrap(), with);
        // the delegation it becomes holds the same references
        let Some(OutboxPayload::Delegate { mentions, .. }) = with.steer_as_delegate() else {
            panic!("a delegation");
        };
        assert_eq!(mentions, [mention()]);
    }
}
