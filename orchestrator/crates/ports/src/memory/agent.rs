use orch_cell::Cell;
use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
use std::sync::Arc;

use futures::StreamExt;
use orch_core::{
    AgentId, AgentTaskState, AgentUpdate, ChildSessionsOffer, CommandsListing, CommandsOffer,
    ForkHistory, KnownExtension, LiveChunk, LiveEnd, LocaleListing, LocaleOffer, PickListings,
    Releases, StepKind, StepReport, StepState, TierListing, TierOffer, ToolsGrant,
    TrustedComponent, TrustedHints, TrustedRequestData, UiActionData, UiDelivery, UiVersion,
};
use tokio::sync::Notify;

use crate::testkit::agent_client::ReceivedFile;
use crate::{
    AgentCardInfo, AgentClient, AgentEndpoint, AgentEnvelope, AgentError, AgentStream,
    AttachmentLinks, IdemKey, MentionInfo, SendContent, SendRequest, TaskHandle, TaskSnapshot,
    UiSupport,
};

/// The URL the scripted agent reports as a produced artifact.
pub const PR_URL: &str = "https://github.com/acme/demo/pull/1";

/// The repository the `pushed` script reports in its `branch` artifact.
pub const PUSHED_REPOSITORY: &str = "github.com/acme/demo";

/// The pieces the `stream` scripts send of their reply, in order; [`stream_text`] joins them.
pub const STREAM_PIECES: [&str; 6] = [
    "Streaming ",
    "a reply, ",
    "word by word, ",
    "so the chat ",
    "can show it ",
    "grow.",
];

/// The whole text of the reply the `stream` scripts send.
pub fn stream_text() -> String {
    STREAM_PIECES.concat()
}

/// The id of the stream the `stream` scripts send the reply as, for the task `task`.
pub fn stream_id(task: &str) -> String {
    format!("{task}-reply")
}

/// How long the `stream` scripts wait between two pieces.
const STREAM_PAUSE: std::time::Duration = std::time::Duration::from_millis(40);

/// A recorded call on the scripted agent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Call {
    /// `send_stream`.
    Send(Box<SendCall>),
    /// `resubscribe`.
    Resubscribe {
        /// Task.
        task_id: String,
    },
    /// `get_task`.
    GetTask {
        /// Task.
        task_id: String,
    },
    /// `cancel`.
    Cancel {
        /// Task.
        task_id: String,
    },
    /// `find_task_by_message`.
    Find {
        /// Message id searched.
        message_id: String,
    },
    /// `read_card`.
    ReadCard {
        /// Agent.
        agent: AgentId,
    },
}

/// What a `send_stream` call carried (the `Call::Send` payload; boxed, because it is much larger
/// than any other call the scripted agent records).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SendCall {
    /// Agent the request targeted.
    pub agent: AgentId,
    /// Message id (the outbox row id).
    pub message_id: String,
    /// The A2A context the request named: `None` for the first message of a conversation
    /// (ADR 0055), the context the agent assigned for every later one.
    pub context_id: Option<String>,
    /// Task continued, if any.
    pub task_id: Option<String>,
    /// The earlier tasks the message says it is about (A2A `referenceTaskIds`, ADR 0021).
    pub reference_task_ids: Vec<String>,
    /// Text (for an action: `ui-action <name>`).
    pub text: String,
    /// The A2UI action delivered instead of text, if any.
    pub action: Option<Box<UiActionData>>,
    /// The time an A2UI action carries as its `timestamp` member (the log's own time, ADR
    /// 0013): `None` for anything that is not an action.
    pub action_at: Option<orch_core::Timestamp>,
    /// The files the request carried (ADR 0032 references: no URL).
    pub attachments: Vec<crate::SendAttachment>,
    /// Selected release.
    pub release: Option<String>,
    /// What the request told the agent of the person's UI catalog (ADR 0023).
    pub ui_catalog: Option<Box<UiDelivery>>,
    /// The grant of the thread's tools the request carried (`None` for the verifier): who the
    /// agent is to be given the thread's tools as.
    pub thread_tools: Option<Box<ToolsGrant>>,
    /// The conversation the request told the agent, for the first task of a fork (ADR 0029).
    pub history: Option<Box<ForkHistory>>,
    /// The message was sent into the running task `task_id` as a steer (`steer/v1`, ADR 0036).
    pub steer: bool,
    /// The agents the message mentions, as the dispatcher resolved them (ADR 0026): what an
    /// adapter would tell an agent whose card lists `mentions/v1`.
    pub mentions: Box<[MentionInfo]>,
    /// The access tier the request carried (ADR 0061): what an adapter would activate
    /// `access-tier/v1` with.
    pub tier: Option<orch_core::AccessTier>,
    /// The interface locale the request carried (ADR 0085): what an adapter would activate
    /// `locale/v1` with, when the card lists it.
    pub locale: Option<orch_core::LocaleHint>,
    /// The model and reasoning effort picked for the message (ADR 0086), checked against the live card before anything is written, and carried as the tier is.
    pub pick: Option<orch_core::ModelPick>,
    /// The person's prompt signature the request carried (ADR 0087): what an adapter would pass on
    /// to the agent's message, byte for byte.
    pub signed_prompt: Option<orch_core::SignedPrompt>,
    /// What the adapter was told to build and sign the message's prompt statement for (ADR 0087,
    /// the cloud path): the thread, the person, the token's client and what started the run.
    pub prompt: Option<crate::PromptRequest>,
}

/// How a [`ScriptedAgent`] that plays the verifier answers whatever it is asked
/// ([`ScriptedAgent::set_verifier`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VerdictScript {
    /// `working`, a `verdict` artifact `{passed: true}`, `completed`.
    Pass,
    /// `working`, a `verdict` artifact `{passed: false, findings: [..]}`, `completed`.
    Fail(Vec<String>),
    /// `working`, a `verdict` artifact whose `passed` is not a boolean, `completed`.
    Garbled,
    /// `working`, other artifacts, `completed`: no `verdict`.
    Silent,
    /// `working`, then nothing until cancelled.
    Hang,
    /// `working`, then waits for [`ScriptedAgent::release_gate`], then passes.
    Gated,
    /// `working`, a `verdict` artifact `{passed: true}` at once, then waits for
    /// [`ScriptedAgent::release_gate`], then `completed`: a verdict that is on the task before a
    /// client that comes late subscribes.
    VerdictThenGate,
    /// `working`, then `failed("scripted failure")`.
    Broken,
    /// `working`, then `input-required`: a verifier that wants to talk.
    Asks,
}

struct TaskRec {
    context_id: String,
    state: AgentTaskState,
    detail: Option<String>,
    revision: Option<String>,
    /// The tier the message that started the task named, echoed on the task's `working` status as
    /// an agent that lists `access-tier/v1` does.
    tier: Option<orch_core::AccessTier>,
    log: Vec<AgentEnvelope>,
    message_ids: Vec<String>,
    /// The task is a round of a child session (`sessions` scripts): a poll of it carries the
    /// session it belongs to and its totals, as a real agent's task does (ADR 0072).
    of_session: bool,
}

#[derive(Default)]
struct State {
    tasks: HashMap<String, TaskRec>,
    next_task: u32,
    calls: Vec<Call>,
    /// What makes the links of a message's files ([`ScriptedAgent::set_attachment_links`]).
    attachment_links: Option<Arc<dyn AttachmentLinks>>,
    /// The files each message reached the agent with, by message id.
    files_received: HashMap<String, Vec<ReceivedFile>>,
    cards: HashMap<AgentId, AgentCardInfo>,
    cards_down: HashSet<AgentId>,
    unreachable: HashSet<AgentId>,
    fail_sends: VecDeque<AgentError>,
    fail_cancels: VecDeque<AgentError>,
    /// Runs once, inside the next send, before the message is answered ([`ScriptedAgent::on_next_send`]).
    on_send: Option<Box<dyn FnOnce() + Send + Sync>>,
    no_resubscribe: bool,
    /// Agents that are redeployed with tiers right after their card is next read
    /// ([`ScriptedAgent::redeploy_with_tiers_after_next_card_read`]).
    redeploys: HashMap<AgentId, TierOffer>,
    /// Agents whose next card read waits for [`ScriptedAgent::release_card_read`], after it has
    /// read the card ([`ScriptedAgent::hold_next_card_read`]).
    held_card_reads: HashSet<AgentId>,
    /// How many lookups by message id still fail as `Unreachable` (`usize::MAX`: all of them).
    find_failures: usize,
    /// Agents that play the verifier: every message is answered by the script.
    verifiers: HashMap<AgentId, VerdictScript>,
    /// What the `files` script sends, in order ([`ScriptedAgent::set_files`]).
    files: Vec<AgentUpdate>,
    /// Whether a message that continues a task begins its stream with the task as it stands.
    snapshot_on_continue: bool,
    /// Whether the answer to a steer says the task's sessions before its state.
    steer_lists_sessions: bool,
    /// Answers a message that names a context from another one ([`ScriptedAgent::answer_from_another_context`]).
    foreign_context: bool,
    /// Contexts the agent assigned, one per conversation it started without being given one.
    next_context: u32,
    /// Every context a task of this agent has, assigned or named.
    contexts: HashSet<String>,
    /// Refuse a message that names a context the agent did not create, as kagent does
    /// ([`ScriptedAgent::reject_unknown_contexts`]).
    strict_contexts: bool,
    /// The sessions the agent opened for a person's start (`child-sessions/v1`), by the context
    /// each one has: what a later round or close says of its session.
    sessions: HashMap<String, SessionRec>,
    /// How the report a person's start or close is answered with is wrong
    /// ([`ScriptedAgent::fault_session_answers`]).
    answer_fault: Option<AnswerFault>,
}

/// How a scripted agent gets the session report of the round it makes for a person's start or
/// close wrong, so a client that checks the report fails closed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AnswerFault {
    /// A start is answered in the parent's own context, not one of the session's.
    ParentsOwnContext,
    /// The report names a context other than the task's.
    ReportContext,
    /// The report names another parent context than the one the start was sent in.
    ParentContext,
    /// The report says the round is round 2.
    LaterRound,
    /// The report names another task for its round.
    OtherTask,
    /// The report is about another session.
    OtherSession,
    /// The report says the agent began the session, not the person.
    ByAgent,
}

/// A session this agent opened for a person.
#[derive(Clone)]
struct SessionRec {
    session: String,
    agent: String,
    description: String,
    keep_open: bool,
}

struct Shared {
    state: Cell<State>,
    /// Wakes stream followers and drivers on any change.
    changed: Notify,
    /// Permit-style gate for "gate" and "drop" scripts.
    gate: Notify,
    /// Permit-style gate for a held card read.
    card_gate: Notify,
}

/// A fake [`AgentClient`] driven by the message text, for tests. It behaves like a real
/// agent host: task execution continues when the client disconnects, `resubscribe` works only
/// while a turn is live, and follow-ups continue the same task after `input-required`.
///
/// Scripts (first word of the text):
/// - `echo` (and anything else): `working`, an artifact `echo` with a PR URL, `completed`;
/// - `ask`: `working`, `input-required("Which branch?")`; the follow-up continues the task
///   with `working`, an artifact `answer`, `completed`;
/// - `gate`: `working`, then waits for [`ScriptedAgent::release_gate`], then artifact, `completed`;
/// - `gate-push`: like `gate`, but what follows is the `branch` artifact (a commit pushed to
///   [`PUSHED_REPOSITORY`]) of an agent that pushed, and no `checks`, then `completed`: a job the
///   gate judges (one that pushed nothing is an answer, ADR 0018, 2026-10-04);
/// - `drop`: like `gate`, but the initial stream is cut after two envelopes;
/// - `slow`: `working`, then runs until cancelled;
/// - `ui`: `working`, an A2UI surface `s1` (a `createSurface` and an `updateComponents` with a
///   button), then `input-required("Pick one")`; the follow-up (an action, or a message)
///   continues the task with `working`, an artifact `answer`, `completed`;
/// - `ui-gate`: like `ui`, but the surface is drawn, then the task waits for
///   [`ScriptedAgent::release_gate`] before it says `input-required` (a stream that starts in
///   between never sees the surface);
/// - `trusted`: `working`, a trusted request for `McpCredential` (`trusted-components/v1`, ADR
///   0083), then `input-required("Add your search")`; the follow-up (the receipt, an action)
///   continues the task with `working`, an artifact `answer`, `completed`;
/// - `ask-gate`: like `ask`, but the task waits for [`ScriptedAgent::release_gate`] before it says
///   `input-required` (a question in words, no surface);
/// - `choices`: a question with choices, as adam's `ask_user` asks one: it is `ui` when the request
///   carries a UI catalog (a surface, then `input-required`) and `ask` when it carries none (the
///   question in words);
/// - `steps`: `working`, a sub-agent step `OpenCode` with two commands under it (the second fails),
///   the sub-agent's end, an artifact `echo`, `completed` (the steps are reported the way an agent
///   that speaks `steps/v1` does; ids are prefixed with the task id);
/// - `usage`: `working`, then the tokens of its model calls (`usage/v1`, ADR 0056) as an adapter
///   reports them: `c1` (the agent's own), a sub-agent step `Researcher` (`tool:call_1`), `c2` under it,
///   `c2` again (a replay, under the same key), the step's end, a report that broke the contract
///   (`AgentUpdate::UsageRejected`), the task's totals with a `sandbox` (a pod of one shape, 12 commands,
///   81 234 ms), an artifact `echo`, `completed`;
/// - `usage-sandbox-bad`: `working`, then the task's totals whose `sandbox` the adapter refused
///   (`UsageTotals::sandbox_rejected`; the tokens are kept), `completed`;
/// - `stream`: `working`, then a reply as pieces of live text ([`STREAM_PIECES`], a short pause
///   between them, the last one `Last`; `text-stream/v1`, ADR 0027), then the whole text stated
///   under the stream's id ([`stream_id`]) as an agent message, then `completed` with it as its
///   words; `stream-gate` stops after three pieces until [`ScriptedAgent::release_gate`];
///   `stream-abandon` gives up after two pieces and `failed("the model failed")`s;
/// - `files`: `working`, then the updates given to [`ScriptedAgent::set_files`] (files an adapter
///   reports, ADR 0032: `AgentUpdate::File`, or links), each under its own key, `completed`;
/// - `sessions <helper> [keep] [gate]`: the agent's side of `child-sessions/v1` (ADR 0072): `working`,
///   then the session `<task>-s1` of the helper in the context `<context>/s/<task>-s1`, listed on the
///   task (`AgentUpdate::ChildSessions`, `Listed`), whose round 1 is the task `<task>-r1` (a task of its
///   own, by the agent: the session it belongs to, an artifact `echo`, its totals of 10 tokens in and 5
///   out, `completed`; **already over when it is first listed**, so a client reads it with a poll),
///   the parent's own totals (20 in, 10 out, the helper's tokens included), the message `parent: done`,
///   the listing again (the session `closed`, or `idle` with `keep`) and `completed`. With `gate` the
///   round stays `working` until [`ScriptedAgent::release_gate`] and the parent completes at once, the
///   session still `working`;
/// - `sessions-blocked <helper>`: like `sessions gate`, but the round asks the person (`input-required`)
///   before it waits for [`ScriptedAgent::release_gate`]; then it goes on in the same task (`working`, an
///   artifact, its session closed, `completed`);
/// - `sessions-many <n>`: `n` sessions, each with a round that stays `working` until
///   [`ScriptedAgent::release_gate`] is called once for it; the parent completes at once;
/// - `sessions-foreign`: a session whose round is the parent's own task, of another context, with an
///   artifact on it, as an agent that names a task that is not the session's would;
/// - `sessions-bad`: `working`, a listing the adapter refused (`ChildSessionsRejected`), `completed`;
/// - `failed`: `working`, then `failed("scripted failure")`;
/// - `pushed`: `working`, the artifacts `branch` (a commit pushed to [`PUSHED_REPOSITORY`]) and
///   `checks` (a red run), `completed`: what an agent that pushed reports, which only the agent a
///   thread runs on may say to its gate;
/// - `instant`: `completed` with the text as its words and nothing before it, not even
///   `submitted`: the task is over before its stream says anything, like a fast agent whose
///   stream begins with a snapshot of the finished task;
/// - a message with [`SendRequest::steer`] goes into the running task when the agent's card lists
///   `steer/v1` ([`ScriptedAgent::set_extensions`]): the task says `steered: <text>` as a reply, once
///   per message id, and its first event is the task as it is (after the task's sessions with
///   [`ScriptedAgent::set_steer_lists_sessions`]); an agent that does not list it, a task
///   that ended and an unknown task refuse it as a real agent does;
/// - `fail`: `send_stream` fails with `Rejected`; `down`: with `Unreachable`.
#[derive(Clone)]
pub struct ScriptedAgent {
    shared: Arc<Shared>,
}

impl Default for ScriptedAgent {
    fn default() -> Self {
        Self::new()
    }
}

impl std::fmt::Debug for ScriptedAgent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ScriptedAgent")
    }
}

impl ScriptedAgent {
    /// A scripted agent whose cards have no releases.
    pub fn new() -> Self {
        ScriptedAgent {
            shared: Arc::new(Shared {
                state: Cell::new(State::default()),
                changed: Notify::new(),
                gate: Notify::new(),
                card_gate: Notify::new(),
            }),
        }
    }

    /// Makes `agent`'s card advertise the release-channels extension.
    pub fn with_releases(self, agent: &str, releases: Releases) -> Self {
        self.shared.state.with(|state| {
            state.cards.insert(
                AgentId::new(agent),
                AgentCardInfo {
                    name: Some("Scripted agent".to_owned()),
                    description: Some("scripted agent with releases".to_owned()),
                    version: Some("1.0.0".to_owned()),
                    releases: Some(releases),
                    ui: None,
                    extensions: BTreeSet::new(),
                    access_tier: TierListing::Absent,
                    locale: LocaleListing::Absent,
                    pick: PickListings::default(),
                    commands: CommandsListing::Absent,
                    child_sessions: None,
                    trusted_components: None,
                    build: std::collections::BTreeMap::new(),
                },
            )
        });
        self
    }

    /// Makes `agent`'s card advertise the A2UI extension in these versions (an empty list
    /// removes the advertisement). Takes effect on the next read: nothing is cached.
    pub fn set_ui(&self, agent: &str, versions: &[UiVersion]) {
        self.shared.state.with(|st| {
            let card = st
                .cards
                .entry(AgentId::new(agent))
                .or_insert_with(default_card);
            card.ui = (!versions.is_empty()).then(|| UiSupport {
                versions: versions.to_vec(),
                accepts_inline_catalogs: false,
            });
        })
    }

    /// Makes the agent take the files of a message, each by a link `links` makes when the message
    /// is sent, as the A2A adapter does. Without it a message that has a file is not sent
    /// ([`AgentError::NotSent`]).
    pub fn set_attachment_links(&self, links: Arc<dyn AttachmentLinks>) {
        self.shared
            .state
            .with(|state| state.attachment_links = Some(links));
    }

    /// The files the agent got with the message `message_id`, in order.
    pub fn files_received(&self, message_id: &str) -> Vec<ReceivedFile> {
        self.shared.state.with(|state| {
            state
                .files_received
                .get(message_id)
                .cloned()
                .unwrap_or_default()
        })
    }

    /// Makes `agent`'s card list these extensions of the orchestrator's own (an empty list
    /// removes them). Takes effect on the next read: nothing is cached.
    pub fn set_extensions(&self, agent: &str, extensions: &[KnownExtension]) {
        self.shared.state.with(|st| {
            let card = st
                .cards
                .entry(AgentId::new(agent))
                .or_insert_with(default_card);
            card.extensions = extensions.iter().copied().collect();
        })
    }

    /// Makes `agent`'s card list `access-tier/v1` with this offer (`None` removes it). Takes effect
    /// on the next read: nothing is cached.
    pub fn set_access_tier(&self, agent: &str, offer: Option<TierOffer>) {
        self.shared.state.with(|st| {
            let card = st
                .cards
                .entry(AgentId::new(agent))
                .or_insert_with(default_card);
            card.access_tier = offer.map_or(TierListing::Absent, TierListing::Offered);
        })
    }

    /// Makes `agent`'s card list `locale/v1` with this offer (`None` removes it). Takes effect on
    /// the next read: nothing is cached.
    pub fn set_locale(&self, agent: &str, offer: Option<LocaleOffer>) {
        self.shared.state.with(|st| {
            let card = st
                .cards
                .entry(AgentId::new(agent))
                .or_insert_with(default_card);
            card.locale = offer.map_or(LocaleListing::Absent, LocaleListing::Offered);
        })
    }

    /// Makes `agent`'s card list `model-pick/v1` with these choices (`None` removes it) and
    /// `reasoning/v1` with these levels (`None` removes it). Takes effect on the next read.
    pub fn set_pick(
        &self,
        agent: &str,
        models: Option<orch_core::ModelPickOffer>,
        efforts: Option<orch_core::EffortOffer>,
    ) {
        self.shared.state.with(|st| {
            let card = st
                .cards
                .entry(AgentId::new(agent))
                .or_insert_with(default_card);
            card.pick = PickListings {
                model: models.map_or(orch_core::Listing::Absent, orch_core::Listing::Offered),
                effort: efforts.map_or(orch_core::Listing::Absent, orch_core::Listing::Offered),
            };
        })
    }

    /// Makes `agent`'s card list `locale/v1` with a `locale` member that is not a tag. Takes
    /// effect on the next read.
    pub fn set_locale_malformed(&self, agent: &str) {
        self.shared.state.with(|st| {
            let card = st
                .cards
                .entry(AgentId::new(agent))
                .or_insert_with(default_card);
            card.locale = LocaleListing::Malformed;
        })
    }

    /// Makes `agent`'s card list `access-tier/v1` with `params` that cannot be read. Takes effect
    /// on the next read.
    pub fn set_access_tier_malformed(&self, agent: &str) {
        self.shared.state.with(|st| {
            let card = st
                .cards
                .entry(AgentId::new(agent))
                .or_insert_with(default_card);
            card.access_tier = TierListing::Malformed;
        })
    }

    /// Makes `agent`'s card list `child-sessions/v1` with this offer (`None` removes it). Takes
    /// effect on the next read: nothing is cached. A person's start, a message to a session's
    /// context and a close are then answered with the round's own word about its session, as an
    /// agent that offers sessions does (ADR 0072): the session `s-<message id>` of a start, and the
    /// round `n + 1` of a context that holds `n` rounds.
    pub fn set_child_sessions(&self, agent: &str, offer: Option<ChildSessionsOffer>) {
        self.shared.state.with(|st| {
            let card = st
                .cards
                .entry(AgentId::new(agent))
                .or_insert_with(default_card);
            card.child_sessions = offer;
        })
    }

    /// Makes `agent`'s card list `commands/v1` with this offer (`None` removes it). Takes effect on
    /// the next read: nothing is cached.
    pub fn set_commands(&self, agent: &str, offer: Option<CommandsOffer>) {
        self.shared.state.with(|st| {
            let card = st
                .cards
                .entry(AgentId::new(agent))
                .or_insert_with(default_card);
            card.commands = offer.map_or(CommandsListing::Absent, CommandsListing::Offered);
        })
    }

    /// Makes `agent`'s card list `commands/v1` with `params` that cannot be read. Takes effect on
    /// the next read.
    pub fn set_commands_malformed(&self, agent: &str) {
        self.shared.state.with(|st| {
            let card = st
                .cards
                .entry(AgentId::new(agent))
                .or_insert_with(default_card);
            card.commands = CommandsListing::Malformed;
        })
    }

    /// Makes reading `agent`'s card fail.
    pub fn set_card_down(&self, agent: &str, down: bool) {
        self.shared.state.with(|st| {
            if down {
                st.cards_down.insert(AgentId::new(agent));
            } else {
                st.cards_down.remove(&AgentId::new(agent));
            }
        })
    }

    /// Makes the whole agent unreachable, as if nothing listened at its address: reading its
    /// card, sending, resubscribing, polling, cancelling and searching all fail with
    /// `Unreachable`. (`set_card_down` only affects the card.)
    pub fn set_unreachable(&self, agent: &str) {
        self.shared
            .state
            .with(|state| state.unreachable.insert(AgentId::new(agent)));
    }

    /// The next `n` sends fail with what `error` builds (an `AgentError` is not `Clone`).
    pub fn fail_next_sends(&self, n: usize, error: impl Fn() -> AgentError) {
        self.shared.state.with(|st| {
            for _ in 0..n {
                st.fail_sends.push_back(error());
            }
        })
    }

    /// Runs `hook` once, inside the next send, after the call is recorded and before the task
    /// exists: whatever the test changes in it (a registry entry, say) is changed before the
    /// delegation's caller can see a task. The hook must not call this agent: it runs under its lock.
    pub fn on_next_send(&self, hook: impl FnOnce() + Send + Sync + 'static) {
        self.shared
            .state
            .with(|state| state.on_send = Some(Box::new(hook)));
    }

    /// The next `n` cancels of a task (`CancelTask`) fail with what `error` builds, after the call
    /// is recorded and before the task is touched: it is still running when the call is made again.
    pub fn fail_next_cancels(&self, n: usize, error: impl Fn() -> AgentError) {
        self.shared.state.with(|st| {
            for _ in 0..n {
                st.fail_cancels.push_back(error());
            }
        })
    }

    /// What the `files` script sends: these updates, in order, between `working` and `completed`
    /// (each under the key `a2a:<task>:artifact:file:<position>`, so a replay is a duplicate).
    pub fn set_files(&self, updates: Vec<AgentUpdate>) {
        self.shared.state.with(|state| state.files = updates);
    }

    /// With `true`, the stream of a message that continues a task begins with a snapshot of the task
    /// as it stands (an `input-required` task says `input-required` first), as a real agent's does;
    /// by default it begins with what the task says next.
    pub fn set_snapshot_on_continue(&self, on: bool) {
        self.shared
            .state
            .with(|state| state.snapshot_on_continue = on);
    }

    /// With `true`, the answer to a steer says the running task's sessions (`child-sessions/v1`, ADR
    /// 0072: an empty listing, with no state) before the task's state, as the adapter maps the first
    /// event of an agent whose card offers sessions (adam-rs: the `Task` frame of a root task carries
    /// its `sessions` object, `[]` included). By default the answer is the state alone.
    pub fn set_steer_lists_sessions(&self, on: bool) {
        self.shared
            .state
            .with(|state| state.steer_lists_sessions = on);
    }

    /// Makes the report of the round a person's start or close is answered with wrong in the way
    /// `fault` says (`None`: right again).
    pub fn fault_session_answers(&self, fault: Option<AnswerFault>) {
        self.shared.state.with(|state| state.answer_fault = fault);
    }

    /// With `true`, the task a message that names a context starts says it belongs to another
    /// context (`ctx-foreign`), as an agent that mixes its conversations up would: a client that
    /// binds a thread to one context must not take it (ADR 0072).
    pub fn answer_from_another_context(&self, on: bool) {
        self.shared.state.with(|state| state.foreign_context = on);
    }

    /// With `true`, a message that names a context this agent did not assign (a first message that
    /// carries the orchestrator's own id, say) is refused with `Rejected`, as kagent 1.x answers
    /// `ErrUnauthorized` for a `contextId` that is no Session of its own (ADR 0055). By default a
    /// named context is taken as it is. Either way a message with no context starts a conversation
    /// and the agent assigns it (`ctx-1`, `ctx-2`, ...), which every envelope of its task carries.
    pub fn reject_unknown_contexts(&self, on: bool) {
        self.shared.state.with(|state| state.strict_contexts = on);
    }

    /// Makes `agent` play the verifier: whatever it is sent, it answers as `script` says.
    pub fn set_verifier(&self, agent: &str, script: VerdictScript) {
        self.shared
            .state
            .with(|state| state.verifiers.insert(AgentId::new(agent), script));
    }

    /// The next `n` lookups by message id (`find_task_by_message`) fail as `Unreachable`; with
    /// `usize::MAX` every one does. A lookup that fails says nothing about the message.
    pub fn fail_next_finds(&self, n: usize) {
        self.shared.state.with(|state| state.find_failures = n);
    }

    /// `false` makes `resubscribe` answer `Unsupported`, forcing the `get_task` polling path.
    pub fn set_resubscribe_supported(&self, supported: bool) {
        self.shared
            .state
            .with(|state| state.no_resubscribe = !supported);
    }

    /// Makes `agent` list `offer` under `access-tier/v1` from **right after** its card is next read:
    /// the read that decides what a message is sent under sees the card as it was, and the adapter's
    /// own read for the send sees it redeployed (the window `SendRequest::tier_cap` closes).
    pub fn redeploy_with_tiers_after_next_card_read(&self, agent: &str, offer: TierOffer) {
        self.shared
            .state
            .with(|state| state.redeploys.insert(AgentId::new(agent), offer));
    }

    /// Makes the next read of `agent`'s card return its answer only after
    /// [`ScriptedAgent::release_card_read`]: the sender is held, with the card in hand, while the
    /// test changes the world (the person stops the job, say).
    pub fn hold_next_card_read(&self, agent: &str) {
        self.shared
            .state
            .with(|state| state.held_card_reads.insert(AgentId::new(agent)));
    }

    /// Lets the held card read answer (a permit is kept if none waits yet).
    pub fn release_card_read(&self) {
        self.shared.card_gate.notify_one();
    }

    /// Lets one waiting `gate`/`drop` task continue (a permit is stored if none waits yet).
    pub fn release_gate(&self) {
        self.shared.gate.notify_one();
    }

    /// Every call so far.
    pub fn calls(&self) -> Vec<Call> {
        self.shared.state.with(|state| state.calls.clone())
    }

    /// The `send_stream` calls so far.
    pub fn sends(&self) -> Vec<Call> {
        self.calls()
            .into_iter()
            .filter(|c| matches!(c, Call::Send(_)))
            .collect()
    }
}

fn default_card() -> AgentCardInfo {
    AgentCardInfo {
        name: Some("Scripted agent".to_owned()),
        description: Some("scripted agent".to_owned()),
        version: Some("1.0.0".to_owned()),
        releases: None,
        ui: None,
        extensions: BTreeSet::new(),
        access_tier: TierListing::Absent,
        locale: LocaleListing::Absent,
        pick: PickListings::default(),
        commands: CommandsListing::Absent,
        child_sessions: None,
        trusted_components: None,
        build: std::collections::BTreeMap::new(),
    }
}

fn status_key(task: &str, state: AgentTaskState) -> IdemKey {
    IdemKey::Turn(format!("{task}:status:{state:?}"))
}

impl Shared {
    fn push(
        &self,
        task: &str,
        state: Option<AgentTaskState>,
        detail: Option<String>,
        key: IdemKey,
        update: Option<AgentUpdate>,
    ) {
        let pushed = self.state.with(|st| {
            let Some(rec) = st.tasks.get_mut(task) else {
                return false;
            };
            if let Some(s) = state {
                rec.state = s;
                rec.detail = detail;
            }
            let env = AgentEnvelope {
                task_id: task.to_owned(),
                context_id: rec.context_id.clone(),
                task_state: state,
                revision: rec.revision.clone(),
                key,
                update,
                live: None,
            };
            rec.log.push(env);
            true
        });
        if pushed {
            self.changed.notify_waiters();
        }
    }

    /// A piece of a reply being written: an envelope with no update, never applied. Like a real
    /// agent's chunk it is on the stream and not in a poll.
    fn push_live(&self, task: &str, chunk: LiveChunk) {
        let key = IdemKey::Turn(format!("{task}:live:{}:{}", chunk.message_id, chunk.offset));
        let pushed = self.state.with(|st| {
            let Some(rec) = st.tasks.get_mut(task) else {
                return false;
            };
            rec.log.push(AgentEnvelope {
                task_id: task.to_owned(),
                context_id: rec.context_id.clone(),
                task_state: None,
                revision: rec.revision.clone(),
                key,
                update: None,
                live: Some(chunk),
            });
            true
        });
        if pushed {
            self.changed.notify_waiters();
        }
    }

    /// The pieces `range` of [`STREAM_PIECES`] of the stream `id`, a pause after each.
    async fn stream_pieces(&self, task: &str, id: &str, range: std::ops::Range<usize>) {
        let before: usize = STREAM_PIECES[..range.start].iter().map(|p| p.len()).sum();
        let mut offset = before as u64;
        for n in range {
            let piece = STREAM_PIECES[n];
            self.push_live(
                task,
                LiveChunk {
                    message_id: id.to_owned(),
                    offset,
                    text: piece.to_owned(),
                    end: if n + 1 == STREAM_PIECES.len() {
                        LiveEnd::Last
                    } else {
                        LiveEnd::Open
                    },
                    kind: orch_core::LiveKind::Reply,
                },
            );
            offset += piece.len() as u64;
            tokio::time::sleep(STREAM_PAUSE).await;
        }
    }

    /// The whole text of the reply, as the agent states it: a message under the stream's id, then
    /// the turn ends with it.
    fn state_reply(&self, task: &str, id: &str) {
        self.push(
            task,
            None,
            None,
            IdemKey::Task(format!("a2a:msg:{id}")),
            Some(AgentUpdate::Message {
                message_id: id.to_owned(),
                text: stream_text(),
                is_final: true,
                purpose: None,
            }),
        );
        self.push_status(task, AgentTaskState::Completed, Some(&stream_text()));
    }

    fn push_status(&self, task: &str, state: AgentTaskState, detail: Option<&str>) {
        let tier = (state == AgentTaskState::Working)
            .then(|| {
                self.state
                    .with(|state| state.tasks.get(task).and_then(|t| t.tier))
            })
            .flatten();
        self.push(
            task,
            Some(state),
            detail.map(str::to_owned),
            status_key(task, state),
            Some(AgentUpdate::Status {
                state,
                detail: detail.map(str::to_owned),
                tier,
            }),
        );
    }

    fn push_artifact(&self, task: &str, name: &str, text: String) {
        self.push(
            task,
            None,
            None,
            IdemKey::Task(format!("a2a:{task}:artifact:{name}")),
            Some(AgentUpdate::Artifact {
                name: name.to_owned(),
                mime_type: None,
                uri: Some(PR_URL.to_owned()),
                text: Some(text),
            }),
        );
    }

    /// A step of the task's work, with ids made unique to the thread by the task id.
    fn push_step(&self, task: &str, step: ScriptedStep) {
        let n = self
            .state
            .with(|state| state.tasks.get(task).map_or(0, |t| t.log.len()));
        let id = format!("{task}/{}", step.id);
        self.push(
            task,
            None,
            None,
            IdemKey::Task(format!("a2a:{task}:step:{id}:{n}")),
            Some(AgentUpdate::Step(StepReport {
                id,
                parent: step.parent.map(|p| format!("{task}/{p}")),
                kind: step.kind,
                label: step.label.to_owned(),
                state: step.state,
                icon: step.icon.map(str::to_owned),
                detail: step.detail.map(str::to_owned),
                input: step.input.and_then(|v| v.as_object().cloned()),
                output: step.output,
            })),
        );
    }

    fn push_ui(&self, task: &str, surface: &str, operations: Vec<serde_json::Value>) {
        let n = self
            .state
            .with(|state| state.tasks.get(task).map_or(0, |t| t.log.len()));
        self.push(
            task,
            None,
            None,
            IdemKey::Task(format!("a2a:{task}:ui:{surface}:{n}")),
            Some(AgentUpdate::Ui { operations }),
        );
    }

    /// A trusted component an agent asks the client to draw (`trusted-components/v1`, ADR 0083):
    /// the adapter maps it from a message's metadata, and the `trusted` script sends it.
    fn push_trusted(&self, task: &str, request: TrustedRequestData) {
        let n = self
            .state
            .with(|state| state.tasks.get(task).map_or(0, |t| t.log.len()));
        self.push(
            task,
            None,
            None,
            IdemKey::Task(format!("a2a:{task}:trusted:{n}")),
            Some(AgentUpdate::TrustedRequest(request)),
        );
    }

    /// Waits until `f` holds for the task (checked on every change).
    async fn wait_until(&self, task: &str, f: impl Fn(&TaskRec) -> bool) {
        loop {
            let notified = self.changed.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            let done = self
                .state
                .with(|state| state.tasks.get(task).is_none_or(&f));
            if done {
                return;
            }
            notified.await;
        }
    }

    /// Follows a task's envelope log from `from`, ending after an envelope that ends the turn
    /// (or after `limit` envelopes, to simulate a dropped connection).
    fn follow(self: &Arc<Self>, task: String, from: usize, limit: Option<usize>) -> AgentStream {
        let shared = Arc::clone(self);
        futures::stream::unfold((from, false, 0usize), move |(idx, done, sent)| {
            let shared = Arc::clone(&shared);
            let task = task.clone();
            async move {
                loop {
                    if done || limit.is_some_and(|l| sent >= l) {
                        return None;
                    }
                    let notified = shared.changed.notified();
                    tokio::pin!(notified);
                    notified.as_mut().enable();
                    let next = shared
                        .state
                        .with(|state| state.tasks.get(&task).and_then(|t| t.log.get(idx).cloned()));
                    match next {
                        Some(env) => {
                            let ends = env.task_state.is_some_and(AgentTaskState::ends_turn);
                            return Some((Ok(env), (idx + 1, ends, sent + 1)));
                        }
                        None => notified.await,
                    }
                }
            }
        })
        .boxed()
    }
}

/// One step of the `steps` script.
struct ScriptedStep {
    id: &'static str,
    parent: Option<&'static str>,
    kind: StepKind,
    label: &'static str,
    state: StepState,
    icon: Option<&'static str>,
    detail: Option<&'static str>,
    input: Option<serde_json::Value>,
    output: Option<orch_core::StepOutput>,
}

fn ui_create(surface: &str) -> serde_json::Value {
    serde_json::json!({"version": "1.0", "createSurface": {
        "surfaceId": surface,
        "catalogId": "https://a2ui.org/specification/v1_0/catalogs/basic/catalog.json"}})
}

fn ui_components(surface: &str) -> serde_json::Value {
    serde_json::json!({"version": "1.0", "updateComponents": {
    "surfaceId": surface,
    "components": [
        {"id": "root", "component": "Column", "children": ["title", "go"]},
        {"id": "title", "component": "Text", "text": "Pick one"},
        {"id": "go_label", "component": "Text", "text": "Go"},
        {"id": "go", "component": "Button", "child": "go_label", "variant": "primary",
         "action": {"event": {"name": "go", "context": {"choice": "a"}}}}
    ]}})
}

/// The script of an agent that plays the verifier.
async fn verify(shared: Arc<Shared>, task: String, script: VerdictScript) {
    use AgentTaskState::{Completed, Failed, InputRequired, Working};
    shared.push_status(&task, Working, None);
    let verdict = |data: serde_json::Value| {
        shared.push(
            &task,
            None,
            None,
            IdemKey::Task(format!("a2a:{task}:artifact:verdict")),
            Some(AgentUpdate::Artifact {
                name: "verdict".to_owned(),
                mime_type: Some("application/json".to_owned()),
                uri: None,
                text: Some(data.to_string()),
            }),
        );
    };
    match script {
        VerdictScript::Pass => {
            verdict(serde_json::json!({"passed": true, "findings": []}));
            shared.push_status(&task, Completed, None);
        }
        VerdictScript::Fail(findings) => {
            verdict(serde_json::json!({"passed": false, "findings": findings}));
            shared.push_status(&task, Completed, None);
        }
        VerdictScript::Garbled => {
            verdict(serde_json::json!({"passed": "maybe"}));
            shared.push_status(&task, Completed, None);
        }
        VerdictScript::Silent => {
            shared.push_artifact(&task, "notes", "looks fine to me".to_owned());
            shared.push_status(&task, Completed, None);
        }
        VerdictScript::Hang => {
            shared.wait_until(&task, |t| t.state.is_terminal()).await;
        }
        VerdictScript::Gated => {
            shared.gate.notified().await;
            verdict(serde_json::json!({"passed": true, "findings": []}));
            shared.push_status(&task, Completed, None);
        }
        VerdictScript::VerdictThenGate => {
            verdict(serde_json::json!({"passed": true, "findings": []}));
            shared.gate.notified().await;
            shared.push_status(&task, Completed, None);
        }
        VerdictScript::Broken => shared.push_status(&task, Failed, Some("scripted failure")),
        VerdictScript::Asks => {
            shared.push_status(&task, InputRequired, Some("Which tests?"));
        }
    }
}

async fn drive(shared: Arc<Shared>, task: String, text: String, resumed: bool) {
    use AgentTaskState::{Completed, Failed, InputRequired, Working};
    let script = text.split_whitespace().next().unwrap_or("").to_owned();
    if script == "instant" {
        shared.push_status(&task, Completed, Some(&text));
        return;
    }
    if script == "stepping" {
        // An agent that reports its work only as steps (`steps/v1`) and never says `working`
        // (adam: it says `submitted` until a turn commits): one step that runs, then the turn
        // waits for the gate.
        shared.push_step(
            &task,
            ScriptedStep {
                id: "tool:call_1",
                parent: None,
                kind: StepKind::Tool,
                label: "Reading the parser",
                state: StepState::Running,
                icon: Some("read"),
                detail: None,
                input: None,
                output: None,
            },
        );
        shared.gate.notified().await;
        shared.push_artifact(&task, "echo", format!("echo: {text}"));
        shared.push_status(&task, Completed, None);
        return;
    }
    shared.push_status(&task, Working, None);
    match script.as_str() {
        "ask" if !resumed => shared.push_status(&task, InputRequired, Some("Which branch?")),
        "ask-gate" if !resumed => {
            shared.gate.notified().await;
            shared.push_status(&task, InputRequired, Some("Which branch?"));
        }
        "ask" | "ask-gate" => {
            shared.push_artifact(&task, "answer", format!("answered: {text}"));
            shared.push_status(&task, Completed, None);
        }
        "ui" if !resumed => {
            shared.push_ui(&task, "s1", vec![ui_create("s1"), ui_components("s1")]);
            shared.push_status(&task, InputRequired, Some("Pick one"));
        }
        "ui-gate" if !resumed => {
            shared.push_ui(&task, "s1", vec![ui_create("s1"), ui_components("s1")]);
            shared.gate.notified().await;
            shared.push_status(&task, InputRequired, Some("Pick one"));
        }
        "ui" | "ui-gate" => {
            shared.push_artifact(&task, "answer", format!("answered: {text}"));
            shared.push_status(&task, Completed, None);
        }
        "trusted" if !resumed => {
            shared.push_trusted(
                &task,
                TrustedRequestData {
                    component: TrustedComponent::McpCredential,
                    hints: TrustedHints {
                        name: Some("My search".to_owned()),
                        scopes: vec!["search.read".to_owned()],
                        expires_in_days: Some(30),
                    },
                },
            );
            shared.push_status(&task, InputRequired, Some("Add your search"));
        }
        "trusted" => {
            shared.push_artifact(&task, "answer", format!("answered: {text}"));
            shared.push_status(&task, Completed, None);
        }
        "steps" => {
            let step = |id, parent, kind, label, state, icon, detail| ScriptedStep {
                id,
                parent,
                kind,
                label,
                state,
                icon,
                detail,
                input: None,
                output: None,
            };
            use StepKind::{Command, Subagent};
            use StepState::{Completed as Done, Failed as Bad, Running};
            let open = "tool:call_1";
            for s in [
                step(
                    open,
                    None,
                    Subagent,
                    "OpenCode",
                    Running,
                    Some("agent"),
                    None,
                ),
                step(
                    "acp:1",
                    Some(open),
                    Command,
                    "npm install",
                    Running,
                    Some("execute"),
                    None,
                ),
                step(
                    "acp:1",
                    Some(open),
                    Command,
                    "npm install",
                    Done,
                    Some("execute"),
                    None,
                ),
                ScriptedStep {
                    input: Some(serde_json::json!({"command": "npm test"})),
                    ..step(
                        "acp:2",
                        Some(open),
                        Command,
                        "npm test",
                        Running,
                        Some("test"),
                        None,
                    )
                },
                ScriptedStep {
                    output: Some(orch_core::StepOutput {
                        text: "1 failed".to_owned(),
                        error: true,
                        ..orch_core::StepOutput::default()
                    }),
                    ..step(
                        "acp:2",
                        Some(open),
                        Command,
                        "npm test",
                        Bad,
                        Some("test"),
                        Some("1 failed"),
                    )
                },
                step(open, None, Subagent, "OpenCode", Done, Some("agent"), None),
            ] {
                shared.push_step(&task, s);
            }
            shared.push_artifact(&task, "echo", format!("echo: {text}"));
            shared.push_status(&task, Completed, None);
        }
        "usage" => {
            let call = |call: &str, step: Option<&str>, input: u64, window: u64| {
                orch_core::UsageUpdate::Call(orch_core::UsageCall {
                    task: task.clone(),
                    call: call.to_owned(),
                    step: step.map(|s| format!("{task}/{s}")),
                    provider: Some("openai".to_owned()),
                    model: "glm-5.3".to_owned(),
                    tokens: orch_core::TokenCounts {
                        input_tokens: input,
                        output_tokens: 10,
                        total_tokens: input + 10,
                        ..orch_core::TokenCounts::default()
                    },
                    context_window: Some(window),
                })
            };
            let usage = |key: String, update: orch_core::UsageUpdate| {
                shared.push(
                    &task,
                    None,
                    None,
                    IdemKey::Task(key),
                    Some(AgentUpdate::Usage(update)),
                );
            };
            let researcher = |state| ScriptedStep {
                id: "tool:call_1",
                parent: None,
                kind: StepKind::Subagent,
                label: "Researcher",
                state,
                icon: Some("agent"),
                detail: None,
                input: None,
                output: None,
            };
            usage(format!("a2a:{task}:usage:c1"), call("c1", None, 1000, 8000));
            shared.push_step(&task, researcher(StepState::Running));
            for _ in 0..2 {
                usage(
                    format!("a2a:{task}:usage:c2"),
                    call("c2", Some("tool:call_1"), 300, 4000),
                );
            }
            shared.push_step(&task, researcher(StepState::Completed));
            shared.push(
                &task,
                None,
                None,
                IdemKey::Turn(format!("{task}:usage-rejected")),
                Some(AgentUpdate::UsageRejected(
                    orch_core::UsageInvalid::TotalNotSum,
                )),
            );
            usage(
                format!("a2a:{task}:usage-total"),
                orch_core::UsageUpdate::Total(orch_core::UsageTotals {
                    task: task.clone(),
                    totals: vec![orch_core::ModelTokens {
                        provider: Some("openai".to_owned()),
                        model: "glm-5.3".to_owned(),
                        tokens: orch_core::TokenCounts {
                            input_tokens: 1300,
                            output_tokens: 20,
                            total_tokens: 1320,
                            ..orch_core::TokenCounts::default()
                        },
                    }],
                    sandbox: Some(orch_core::SandboxUsage {
                        environment: orch_core::SandboxEnvironment::Kubernetes,
                        usage: Some(vec![orch_core::SandboxEntry {
                            cpu_millis: Some(250),
                            memory_bytes: Some(536_870_912),
                            commands: 12,
                            milliseconds: 81_234,
                        }]),
                    }),
                    sandbox_rejected: None,
                }),
            );
            shared.push_artifact(&task, "echo", format!("echo: {text}"));
            shared.push_status(&task, Completed, None);
        }
        "usage-sandbox-bad" => {
            // the totals of a task whose `sandbox` member broke the contract: the adapter read the
            // tokens, left the sandbox out and said why (`UsageTotals::sandbox_rejected`)
            shared.push(
                &task,
                None,
                None,
                IdemKey::Task(format!("a2a:{task}:usage-total")),
                Some(AgentUpdate::Usage(orch_core::UsageUpdate::Total(
                    orch_core::UsageTotals {
                        task: task.clone(),
                        totals: vec![orch_core::ModelTokens {
                            provider: Some("openai".to_owned()),
                            model: "glm-5.3".to_owned(),
                            tokens: orch_core::TokenCounts {
                                input_tokens: 1300,
                                output_tokens: 20,
                                total_tokens: 1320,
                                ..orch_core::TokenCounts::default()
                            },
                        }],
                        sandbox: None,
                        sandbox_rejected: Some(orch_core::UsageInvalid::BadCount),
                    },
                ))),
            );
            shared.push_status(&task, Completed, None);
        }
        "stream" => {
            let id = stream_id(&task);
            shared
                .stream_pieces(&task, &id, 0..STREAM_PIECES.len())
                .await;
            shared.state_reply(&task, &id);
        }
        "stream-gate" => {
            let id = stream_id(&task);
            shared.stream_pieces(&task, &id, 0..3).await;
            shared.gate.notified().await;
            shared
                .stream_pieces(&task, &id, 3..STREAM_PIECES.len())
                .await;
            shared.state_reply(&task, &id);
        }
        "stream-abandon" => {
            let id = stream_id(&task);
            shared.stream_pieces(&task, &id, 0..2).await;
            let end: usize = STREAM_PIECES[..2].iter().map(|p| p.len()).sum();
            shared.push_live(
                &task,
                LiveChunk {
                    message_id: id,
                    offset: end as u64,
                    text: String::new(),
                    end: LiveEnd::Abandoned,
                    kind: orch_core::LiveKind::Reply,
                },
            );
            shared.push_status(&task, Failed, Some("the model failed"));
        }
        "sessions" => sessions(&shared, &task, &text).await,
        "sessions-blocked" => sessions_blocked(&shared, &task, &text),
        "sessions-many" => sessions_many(&shared, &task, &text),
        "sessions-foreign" => sessions_foreign(&shared, &task),
        "sessions-bad" => {
            shared.push(
                &task,
                None,
                None,
                IdemKey::Turn(format!("{task}:sessions:bad")),
                Some(AgentUpdate::ChildSessionsRejected(
                    "the session id is empty".to_owned(),
                )),
            );
            shared.push_status(&task, Completed, None);
        }
        "failed" => shared.push_status(&task, Failed, Some("scripted failure")),
        "pushed" => {
            let json = |name: &str, data: serde_json::Value| {
                shared.push(
                    &task,
                    None,
                    None,
                    IdemKey::Task(format!("a2a:{task}:artifact:{name}")),
                    Some(AgentUpdate::Artifact {
                        name: name.to_owned(),
                        mime_type: Some("application/json".to_owned()),
                        uri: None,
                        text: Some(data.to_string()),
                    }),
                );
            };
            json(
                "branch",
                serde_json::json!({
                    "repository": PUSHED_REPOSITORY,
                    "branch": "agent/fix",
                    "commit": "a".repeat(40),
                }),
            );
            json(
                "checks",
                serde_json::json!({
                    "passed": false,
                    "commit": "a".repeat(40),
                    "summary": "1 test failed",
                    "findings": ["tests::login fails"],
                }),
            );
            shared.push_status(&task, Completed, None);
        }
        "files" => {
            let updates = shared.state.with(|state| state.files.clone());
            for (n, update) in updates.into_iter().enumerate() {
                shared.push(
                    &task,
                    None,
                    None,
                    IdemKey::Task(format!("a2a:{task}:artifact:file:{n}")),
                    Some(update),
                );
            }
            shared.push_status(&task, Completed, None);
        }
        "gate" | "drop" => {
            shared.gate.notified().await;
            shared.push_artifact(&task, "echo", format!("echo: {text}"));
            shared.push_status(&task, Completed, None);
        }
        "gate-push" => {
            shared.gate.notified().await;
            shared.push(
                &task,
                None,
                None,
                IdemKey::Task(format!("a2a:{task}:artifact:branch")),
                Some(AgentUpdate::Artifact {
                    name: "branch".to_owned(),
                    mime_type: Some("application/json".to_owned()),
                    uri: None,
                    text: Some(
                        serde_json::json!({
                            "repository": PUSHED_REPOSITORY,
                            "branch": "agent/fix",
                            "commit": "a".repeat(40),
                        })
                        .to_string(),
                    ),
                }),
            );
            shared.push_status(&task, Completed, None);
        }
        "slow" => {
            shared.wait_until(&task, |t| t.state.is_terminal()).await;
        }
        _ => {
            shared.push_artifact(&task, "echo", format!("echo: {text}"));
            shared.push_status(&task, Completed, None);
        }
    }
}

/// The `sessions` script: the parent's task, the session its model started and the round that
/// session runs (see [`ScriptedAgent`]).
async fn sessions(shared: &Arc<Shared>, task: &str, text: &str) {
    use AgentTaskState::{Completed, Working};
    use orch_core::{RoundReport, SessionBy, SessionNews, SessionReport, SessionState};
    let mut words = text.split_whitespace().skip(1);
    let helper = words.next().unwrap_or("helper").to_owned();
    let options: Vec<&str> = words.collect();
    let (keep, gate) = (options.contains(&"keep"), options.contains(&"gate"));
    let session = format!("{task}-s1");
    let round = format!("{task}-r1");
    let parent_context = shared.state.with(|state| {
        state
            .tasks
            .get(task)
            .map(|t| t.context_id.clone())
            .unwrap_or_default()
    });
    let child_context = format!("{parent_context}/s/{session}");
    {
        shared.state.with(|st| {
            st.contexts.insert(child_context.clone());
            st.tasks.insert(
                round.clone(),
                TaskRec {
                    context_id: child_context.clone(),
                    state: Working,
                    detail: None,
                    revision: None,
                    tier: None,
                    log: Vec::new(),
                    message_ids: Vec::new(),
                    of_session: true,
                },
            );
        })
    }
    let over = if keep {
        SessionState::Idle
    } else {
        SessionState::Closed
    };
    let report = |state: SessionState, round_state: AgentTaskState| SessionReport {
        session: session.clone(),
        context_id: child_context.clone(),
        agent: helper.clone(),
        description: format!("{helper} for {task}"),
        keep_open: keep,
        by: Some(SessionBy::Agent),
        state,
        closing: false,
        round: Some(RoundReport {
            number: 1,
            task_id: Some(round.clone()),
            state: Some(round_state),
        }),
        parent_context_id: None,
    };
    let listed = |n: u32, report: SessionReport| {
        shared.push(
            task,
            None,
            None,
            IdemKey::Turn(format!("{task}:sessions:{n}")),
            Some(AgentUpdate::ChildSessions(SessionNews::Listed(vec![
                report,
            ]))),
        );
    };
    let of_round = |n: u32, report: SessionReport| {
        shared.push(
            &round,
            None,
            None,
            IdemKey::Turn(format!("{round}:session:{n}")),
            Some(AgentUpdate::ChildSessions(SessionNews::OfRound(report))),
        );
    };
    let tokens = |input: u64, output: u64| orch_core::TokenCounts {
        input_tokens: input,
        output_tokens: output,
        total_tokens: input + output,
        ..orch_core::TokenCounts::default()
    };
    let total = |task: &str, input: u64, output: u64| {
        AgentUpdate::Usage(orch_core::UsageUpdate::Total(orch_core::UsageTotals {
            task: task.to_owned(),
            totals: vec![orch_core::ModelTokens {
                provider: Some("openai".to_owned()),
                model: "glm-5.3".to_owned(),
                tokens: tokens(input, output),
            }],
            sandbox: None,
            sandbox_rejected: None,
        }))
    };
    listed(1, report(SessionState::Working, Working));
    of_round(1, report(SessionState::Working, Working));
    shared.push_status(&round, Working, None);
    let finish_round = {
        let shared = Arc::clone(shared);
        let round = round.clone();
        let session_report = report(over, Completed);
        let totals = total(&round, 10, 5);
        move || {
            shared.push(
                &round,
                None,
                None,
                IdemKey::Task(format!("a2a:{round}:artifact:echo")),
                Some(AgentUpdate::Artifact {
                    name: "echo".to_owned(),
                    mime_type: None,
                    uri: None,
                    text: Some("helper: done".to_owned()),
                }),
            );
            shared.push(
                &round,
                None,
                None,
                IdemKey::Task(format!("a2a:{round}:usage-total")),
                Some(totals),
            );
            shared.push(
                &round,
                None,
                None,
                IdemKey::Turn(format!("{round}:session:2")),
                Some(AgentUpdate::ChildSessions(SessionNews::OfRound(
                    session_report,
                ))),
            );
            shared.push_status(&round, Completed, None);
        }
    };
    if gate {
        let shared = Arc::clone(shared);
        tokio::spawn(async move {
            shared.gate.notified().await;
            finish_round();
        });
    } else {
        finish_round();
    }
    shared.push(
        task,
        None,
        None,
        IdemKey::Task(format!("a2a:{task}:usage-total")),
        Some(total(task, 20, 10)),
    );
    shared.push(
        task,
        None,
        None,
        IdemKey::Task(format!("a2a:msg:{task}-said")),
        Some(AgentUpdate::Message {
            message_id: format!("{task}-said"),
            text: "parent: done".to_owned(),
            is_final: true,
            purpose: None,
        }),
    );
    if gate {
        listed(2, report(SessionState::Working, Working));
    } else {
        listed(2, report(over, Completed));
    }
    shared.push_status(task, Completed, Some("parent: done"));
}

/// A report about the session `session` of `task`'s context, with round 1 the task `round`.
fn session_report(
    session: &str,
    context: &str,
    helper: &str,
    state: orch_core::SessionState,
    round: &str,
    round_state: AgentTaskState,
) -> orch_core::SessionReport {
    orch_core::SessionReport {
        session: session.to_owned(),
        context_id: context.to_owned(),
        agent: helper.to_owned(),
        description: format!("{helper} {session}"),
        keep_open: false,
        by: Some(orch_core::SessionBy::Agent),
        state,
        closing: false,
        round: Some(orch_core::RoundReport {
            number: 1,
            task_id: Some(round.to_owned()),
            state: Some(round_state),
        }),
        parent_context_id: None,
    }
}

fn parent_context(shared: &Shared, task: &str) -> String {
    shared.state.with(|state| {
        state
            .tasks
            .get(task)
            .map(|t| t.context_id.clone())
            .unwrap_or_default()
    })
}

/// Makes a round task of a session, working, in the child's context.
fn add_round(shared: &Shared, round: &str, context: &str) {
    shared.state.with(|st| {
        st.contexts.insert(context.to_owned());
        st.tasks.insert(
            round.to_owned(),
            TaskRec {
                context_id: context.to_owned(),
                state: AgentTaskState::Working,
                detail: None,
                revision: None,
                tier: None,
                log: Vec::new(),
                message_ids: Vec::new(),
                of_session: true,
            },
        );
    })
}

fn list_sessions(shared: &Shared, task: &str, n: u32, reports: Vec<orch_core::SessionReport>) {
    shared.push(
        task,
        None,
        None,
        IdemKey::Turn(format!("{task}:sessions:{n}")),
        Some(AgentUpdate::ChildSessions(orch_core::SessionNews::Listed(
            reports,
        ))),
    );
}

fn of_round(shared: &Shared, round: &str, n: u32, report: orch_core::SessionReport) {
    shared.push(
        round,
        None,
        None,
        IdemKey::Turn(format!("{round}:session:{n}")),
        Some(AgentUpdate::ChildSessions(orch_core::SessionNews::OfRound(
            report,
        ))),
    );
}

fn sessions_blocked(shared: &Arc<Shared>, task: &str, text: &str) {
    use AgentTaskState::{Completed, InputRequired, Working};
    use orch_core::SessionState;
    let helper = text
        .split_whitespace()
        .nth(1)
        .unwrap_or("helper")
        .to_owned();
    let session = format!("{task}-s1");
    let round = format!("{task}-r1");
    let context = format!("{}/s/{session}", parent_context(shared, task));
    add_round(shared, &round, &context);
    let report = |state, round_state| {
        session_report(&session, &context, &helper, state, &round, round_state)
    };
    list_sessions(
        shared,
        task,
        1,
        vec![report(SessionState::Working, Working)],
    );
    of_round(shared, &round, 1, report(SessionState::Working, Working));
    shared.push_status(&round, Working, None);
    shared.push_status(&round, InputRequired, Some("Which branch?"));
    {
        let shared = Arc::clone(shared);
        let (round, closed) = (round.clone(), report(SessionState::Closed, Completed));
        tokio::spawn(async move {
            shared.gate.notified().await;
            shared.push_status(&round, Working, None);
            shared.push_artifact(&round, "echo", "answered".to_owned());
            of_round(&shared, &round, 2, closed);
            shared.push_status(&round, Completed, None);
        });
    }
    shared.push_status(task, Completed, Some("parent: done"));
}

fn sessions_many(shared: &Arc<Shared>, task: &str, text: &str) {
    use AgentTaskState::{Completed, Working};
    use orch_core::SessionState;
    let n: u32 = text
        .split_whitespace()
        .nth(1)
        .and_then(|n| n.parse().ok())
        .unwrap_or(1);
    let parent = parent_context(shared, task);
    let mut reports = Vec::new();
    for i in 0..n {
        let session = format!("{task}-s{i}");
        let round = format!("{task}-r{i}");
        let context = format!("{parent}/s/{session}");
        add_round(shared, &round, &context);
        reports.push(session_report(
            &session,
            &context,
            "helper",
            SessionState::Working,
            &round,
            Working,
        ));
        let shared = Arc::clone(shared);
        let done = session_report(
            &session,
            &context,
            "helper",
            SessionState::Closed,
            &round,
            Completed,
        );
        tokio::spawn(async move {
            shared.gate.notified().await;
            shared.push_artifact(&round, "echo", "helper: done".to_owned());
            of_round(&shared, &round, 2, done);
            shared.push_status(&round, Completed, None);
        });
    }
    list_sessions(shared, task, 1, reports);
    shared.push_status(task, Completed, Some("parent: done"));
}

fn sessions_foreign(shared: &Arc<Shared>, task: &str) {
    use AgentTaskState::{Completed, Working};
    use orch_core::SessionState;
    let session = format!("{task}-s1");
    // the round is the parent's own task: another context than the session's
    let context = format!("{}/s/{session}", parent_context(shared, task));
    shared
        .state
        .with(|state| state.contexts.insert(context.clone()));
    shared.push_artifact(task, "secret", "the parent's own".to_owned());
    list_sessions(
        shared,
        task,
        1,
        vec![session_report(
            &session,
            &context,
            "helper",
            SessionState::Working,
            task,
            Working,
        )],
    );
    shared.push_status(task, Completed, Some("parent: done"));
}

impl AgentClient for ScriptedAgent {
    async fn read_card(&self, ep: &AgentEndpoint) -> Result<AgentCardInfo, AgentError> {
        let (card, held) = self.shared.state.with(|st| -> Result<_, AgentError> {
            st.calls.push(Call::ReadCard {
                agent: ep.id.clone(),
            });
            if st.cards_down.contains(&ep.id) || st.unreachable.contains(&ep.id) {
                return Err(AgentError::unreachable("card unreachable"));
            }
            let card = st.cards.get(&ep.id).cloned().unwrap_or_else(default_card);
            if let Some(offer) = st.redeploys.remove(&ep.id) {
                st.cards
                    .entry(ep.id.clone())
                    .or_insert_with(default_card)
                    .access_tier = TierListing::Offered(offer);
            }
            Ok((card, st.held_card_reads.remove(&ep.id)))
        })?;
        if held {
            self.shared.card_gate.notified().await;
        }
        Ok(card)
    }

    async fn send_stream(&self, req: SendRequest) -> Result<AgentStream, AgentError> {
        let (text, action, action_at) = match &req.content {
            SendContent::Text(t) => (t.clone(), None, None),
            // scripted by the text it carries (a start's prompt, `close` for a close)
            SendContent::SessionStart { .. } | SendContent::SessionClose { .. } => (
                req.content.text().unwrap_or_default().to_owned(),
                None,
                None,
            ),
            SendContent::UiAction { action, at } => (
                format!("ui-action {}", action.name),
                Some(Box::new(action.clone())),
                Some(*at),
            ),
        };
        let script = text.split_whitespace().next().unwrap_or("").to_owned();
        // every file gets its link before anything is recorded: all of them or nothing is sent
        let mut files = Vec::with_capacity(req.attachments.len());
        if !req.attachments.is_empty() {
            if !matches!(req.content, SendContent::Text(_)) {
                return Err(AgentError::Unsupported(
                    "only a text message can carry attachments".to_owned(),
                ));
            }
            let links = self.shared.state.with(|state| {
                state.attachment_links.clone().ok_or_else(|| {
                    AgentError::not_sent("this deployment cannot make a link for an attachment")
                })
            })?;
            for file in &req.attachments {
                let signed = links.link(&file.key).await.map_err(|_| {
                    AgentError::not_sent("the artifact store cannot make a link for an attachment")
                })?;
                files.push(ReceivedFile {
                    url: signed.url,
                    media_type: Some(file.media_type.clone()),
                    filename: file.filename.clone(),
                });
            }
        }
        let step = self.shared.state.with(|st| -> Result<_, AgentError> {
            st.calls.push(Call::Send(Box::new(SendCall {
                agent: req.endpoint.id.clone(),
                message_id: req.message_id.clone(),
                context_id: req.context_id.clone(),
                task_id: req.task_id.clone(),
                reference_task_ids: req.reference_task_ids.clone(),
                text: text.clone(),
                action,
                action_at,
                attachments: req.attachments.clone(),
                release: req.release.clone(),
                ui_catalog: req.ui_catalog.clone().map(Box::new),
                thread_tools: req.thread_tools.clone().map(Box::new),
                history: req.history.clone().map(Box::new),
                steer: req.steer,
                mentions: req.mentions.clone().into_boxed_slice(),
                tier: req.tier,
                locale: req.locale.clone(),
                pick: req.pick.clone(),
                signed_prompt: req.signed_prompt.clone(),
                prompt: req.prompt.clone(),
            })));
            if let Some(hook) = st.on_send.take() {
                hook();
            }
            if st.unreachable.contains(&req.endpoint.id) {
                return Err(AgentError::unreachable("agent unreachable"));
            }
            if let Some(err) = st.fail_sends.pop_front() {
                return Err(err);
            }
            if !files.is_empty() {
                st.files_received.insert(req.message_id.clone(), files);
            }
            // a tier is never dropped (ADR 0061): an adapter sends nothing to a card that does not
            // honour it
            if let Some(tier) = req.tier
                && !st
                    .cards
                    .get(&req.endpoint.id)
                    .and_then(|card| card.access_tier.offer())
                    .is_some_and(|offer| offer.honours(tier))
            {
                return Err(AgentError::Unsupported(format!(
                    "the agent no longer takes the access tier '{tier}'"
                )));
            }
            // a pick is never dropped either (ADR 0086): nothing is sent to a card that does not
            // offer it
            if let Some(pick) = &req.pick {
                let listings = st
                    .cards
                    .get(&req.endpoint.id)
                    .map(|card| card.pick.clone())
                    .unwrap_or_default();
                if let Err(refusal) = listings.check(pick) {
                    return Err(AgentError::Unsupported(refusal.to_string()));
                }
            }
            // a message the sender sent plain under a cap, because the card it read listed no tier,
            // is not sent to an agent that lists the extension by the time of this read (the
            // adapter's own: `SendRequest::tier_cap`); the sender decides again
            if req.tier.is_none()
                && req.tier_cap.is_some()
                && st
                    .cards
                    .get(&req.endpoint.id)
                    .is_some_and(|card| card.access_tier != TierListing::Absent)
            {
                return Err(AgentError::protocol(
                    "the agent's access tiers changed while the message was being sent; it is decided again",
                ));
            }
            if req.steer {
                let (envelope, fresh) = steer_into(st, &req)?;
                let sessions = st.steer_lists_sessions.then(|| AgentEnvelope {
                    task_state: None,
                    key: IdemKey::Turn(format!("{}:sessions:1", envelope.task_id)),
                    update: Some(AgentUpdate::ChildSessions(orch_core::SessionNews::Listed(
                        Vec::new(),
                    ))),
                    ..envelope.clone()
                });
                return Ok(Err((envelope, fresh, sessions)));
            }
            match script.as_str() {
                "fail" => return Err(AgentError::Rejected("scripted failure".to_owned())),
                "down" => return Err(AgentError::unreachable("scripted outage")),
                _ => {}
            }
            let snapshot_on_continue = st.snapshot_on_continue;
            let existing = req
                .task_id
                .as_ref()
                .filter(|id| st.tasks.get(*id).is_some_and(|t| !t.state.is_terminal()))
                .cloned();
            if let Some(id) = existing {
                let rec = st
                    .tasks
                    .get_mut(&id)
                    .ok_or_else(|| AgentError::TaskNotFound(id.clone()))?;
                rec.message_ids.push(req.message_id.clone());
                let from = rec.log.len();
                let stale = snapshot_on_continue.then(|| AgentEnvelope {
                    task_id: id.clone(),
                    context_id: rec.context_id.clone(),
                    task_state: Some(rec.state),
                    revision: rec.revision.clone(),
                    key: IdemKey::Turn(format!("{id}:snapshot:{}", req.message_id)),
                    update: Some(AgentUpdate::Status {
                        state: rec.state,
                        detail: rec.detail.clone(),
                        tier: None,
                    }),
                    live: None,
                });
                Ok(Ok((id, true, from, stale, None)))
            } else {
                let context = match req.context_id.clone() {
                    Some(named) => {
                        if st.strict_contexts && !st.contexts.contains(&named) {
                            return Err(AgentError::Rejected(format!(
                                "context {named} was not created by this agent"
                            )));
                        }
                        named
                    }
                    None => {
                        st.next_context += 1;
                        format!("ctx-{}", st.next_context)
                    }
                };
                // a start opens the session's own context, and its round 1 is a task of it
                let parent_context = context.clone();
                let context = match &req.content {
                    SendContent::SessionStart { .. }
                        if st.answer_fault != Some(AnswerFault::ParentsOwnContext) =>
                    {
                        format!("{context}/s/s-{}", req.message_id)
                    }
                    _ => context,
                };
                let context = if st.foreign_context && req.context_id.is_some() {
                    "ctx-foreign".to_owned()
                } else {
                    context
                };
                st.contexts.insert(context.clone());
                st.next_task += 1;
                let id = format!("task-{}", st.next_task);
                let revision = st.cards.get(&req.endpoint.id).and_then(|c| {
                    c.releases.as_ref().and_then(|r| {
                        let selector = req.release.as_deref().unwrap_or(&r.default_channel);
                        r.resolve(selector)
                    })
                });
                st.tasks.insert(
                    id.clone(),
                    TaskRec {
                        context_id: context,
                        state: AgentTaskState::Submitted,
                        detail: None,
                        revision,
                        tier: req.tier,
                        log: Vec::new(),
                        message_ids: vec![req.message_id.clone()],
                        of_session: false,
                    },
                );
                let news = session_round(st, &req, &id, &parent_context);
                Ok(Ok((id, false, 0, None, news)))
            }
        })?;
        let (task, resumed, from, stale, session_news) = match step {
            Ok(started) => started,
            Err((envelope, fresh, sessions)) => {
                // The task reads it at its next step: here, at once, as a reply of its own, which
                // the stream that started the task reports (a steer opens no stream of results).
                if fresh {
                    self.shared.push(
                        &envelope.task_id,
                        None,
                        None,
                        IdemKey::Task(format!("a2a:msg:steered-{}", req.message_id)),
                        Some(AgentUpdate::Message {
                            message_id: format!("steered-{}", req.message_id),
                            text: format!("steered: {text}"),
                            is_final: false,
                            purpose: None,
                        }),
                    );
                }
                return Ok(futures::stream::iter(
                    sessions
                        .into_iter()
                        .chain([envelope])
                        .map(Ok)
                        .collect::<Vec<_>>(),
                )
                .boxed());
            }
        };
        // a round of a session says its session first, as the first event of an agent's task does
        if let Some(report) = session_news {
            self.shared.push(
                &task,
                None,
                None,
                IdemKey::Turn(format!("{task}:session:1")),
                Some(AgentUpdate::ChildSessions(orch_core::SessionNews::OfRound(
                    report,
                ))),
            );
        }
        // `instant` says nothing before the end: its stream begins with it.
        if !resumed && script != "instant" {
            self.shared
                .push_status(&task, AgentTaskState::Submitted, None);
        }
        // Execution continues even if the client goes away (like a real agent host).
        let verifier = self
            .shared
            .state
            .with(|state| state.verifiers.get(&req.endpoint.id).cloned());
        match verifier {
            Some(script) => {
                tokio::spawn(verify(Arc::clone(&self.shared), task.clone(), script));
            }
            None => {
                // a question with choices is a form for an agent that was told of a screen
                let text = match text.trim_start().strip_prefix("choices") {
                    Some(rest) if script == "choices" => {
                        let script = if req.ui_catalog.is_some() {
                            "ui"
                        } else {
                            "ask"
                        };
                        format!("{script}{rest}")
                    }
                    _ => text,
                };
                tokio::spawn(drive(Arc::clone(&self.shared), task.clone(), text, resumed));
            }
        }
        let limit = (script == "drop").then_some(2);
        let live = self.shared.follow(task, from, limit);
        Ok(match stale {
            Some(snapshot) => futures::stream::once(async move { Ok(snapshot) })
                .chain(live)
                .boxed(),
            None => live,
        })
    }

    async fn resubscribe(&self, task: &TaskHandle) -> Result<AgentStream, AgentError> {
        let from = self.shared.state.with(|st| -> Result<_, AgentError> {
            st.calls.push(Call::Resubscribe {
                task_id: task.task_id.clone(),
            });
            if st.unreachable.contains(&task.endpoint.id) {
                return Err(AgentError::unreachable("agent unreachable"));
            }
            if st.no_resubscribe {
                return Err(AgentError::Unsupported("resubscribe".to_owned()));
            }
            let rec = st
                .tasks
                .get(&task.task_id)
                .ok_or_else(|| AgentError::TaskNotFound(task.task_id.clone()))?;
            if rec.state.ends_turn() {
                return Err(AgentError::TaskNotFound(task.task_id.clone()));
            }
            Ok(rec.log.len())
        })?;
        // Like the real protocol: a snapshot of the current state first, then live updates.
        let snapshot = self.shared.state.with(|st| -> Result<_, AgentError> {
            let rec = st
                .tasks
                .get(&task.task_id)
                .ok_or_else(|| AgentError::TaskNotFound(task.task_id.clone()))?;
            Ok(AgentEnvelope {
                task_id: task.task_id.clone(),
                context_id: rec.context_id.clone(),
                task_state: Some(rec.state),
                revision: rec.revision.clone(),
                key: status_key(&task.task_id, rec.state),
                update: Some(AgentUpdate::Status {
                    state: rec.state,
                    detail: rec.detail.clone(),
                    tier: None,
                }),
                live: None,
            })
        })?;
        let live = self.shared.follow(task.task_id.clone(), from, None);
        Ok(futures::stream::once(async move { Ok(snapshot) })
            .chain(live)
            .boxed())
    }

    async fn get_task(&self, task: &TaskHandle) -> Result<TaskSnapshot, AgentError> {
        self.shared.state.with(|st| {
            st.calls.push(Call::GetTask {
                task_id: task.task_id.clone(),
            });
            if st.unreachable.contains(&task.endpoint.id) {
                return Err(AgentError::unreachable("agent unreachable"));
            }
            snapshot(st, &task.task_id)
        })
    }

    async fn cancel(&self, task: &TaskHandle) -> Result<TaskSnapshot, AgentError> {
        self.shared.state.with(|st| -> Result<(), AgentError> {
            st.calls.push(Call::Cancel {
                task_id: task.task_id.clone(),
            });
            if st.unreachable.contains(&task.endpoint.id) {
                return Err(AgentError::unreachable("agent unreachable"));
            }
            if let Some(err) = st.fail_cancels.pop_front() {
                return Err(err);
            }
            let rec = st
                .tasks
                .get(&task.task_id)
                .ok_or_else(|| AgentError::TaskNotFound(task.task_id.clone()))?;
            if rec.state.is_terminal() {
                return Err(AgentError::NotCancelable(format!(
                    "task is {:?}",
                    rec.state
                )));
            }
            Ok(())
        })?;
        self.shared
            .push_status(&task.task_id, AgentTaskState::Canceled, None);
        self.shared.state.with(|st| snapshot(st, &task.task_id))
    }

    async fn find_task_by_message(
        &self,
        ep: &AgentEndpoint,
        context_id: Option<&str>,
        message_id: &str,
    ) -> Result<Option<String>, AgentError> {
        self.shared.state.with(|st| {
            st.calls.push(Call::Find {
                message_id: message_id.to_owned(),
            });
            if st.unreachable.contains(&ep.id) {
                return Err(AgentError::unreachable("agent unreachable"));
            }
            if st.find_failures > 0 {
                if st.find_failures != usize::MAX {
                    st.find_failures -= 1;
                }
                return Err(AgentError::unreachable("lookup unavailable"));
            }
            Ok(st
                .tasks
                .iter()
                .find(|(_, t)| {
                    context_id.is_none_or(|c| t.context_id == c)
                        && t.message_ids.iter().any(|m| m == message_id)
                })
                .map(|(id, _)| id.clone()))
        })
    }
}

/// A steer into a running task (`steer/v1`): the first event the agent answers with, and whether
/// the message is new (a repeat of a `messageId` is answered as the first time and read once).
/// Refused as the real agent refuses: not listed on the card, an unknown task or another
/// context, a task that ended.
/// What the round a new task is says of its session (`child-sessions/v1`, ADR 0072), when it is
/// one: the task of a person's start (round 1 of a session of its own), of a close (the closing
/// round, the session `closed`) or of a message to a session's context (round `n + 1`, working).
/// A context is a session's when the agent opened it for a start or its name has the `/s/` of a
/// session. Marks the task as a session's, so that a poll carries it.
fn session_round(
    st: &mut State,
    req: &SendRequest,
    task: &str,
    parent_context: &str,
) -> Option<orch_core::SessionReport> {
    use orch_core::{RoundReport, SessionBy, SessionReport, SessionState};
    let context = st.tasks.get(task)?.context_id.clone();
    let rec = match &req.content {
        SendContent::SessionStart {
            agent,
            description,
            keep_open,
            ..
        } => {
            let rec = SessionRec {
                session: format!("s-{}", req.message_id),
                agent: agent.clone(),
                description: description.clone(),
                keep_open: *keep_open,
            };
            st.sessions.insert(context.clone(), rec.clone());
            rec
        }
        _ => st.sessions.get(&context).cloned().or_else(|| {
            let (_, session) = context.rsplit_once("/s/")?;
            Some(SessionRec {
                session: session.to_owned(),
                agent: "planner".to_owned(),
                description: String::new(),
                keep_open: true,
            })
        })?,
    };
    let number = 1 + u32::try_from(
        st.tasks
            .iter()
            .filter(|(id, t)| id.as_str() != task && t.context_id == context && t.of_session)
            .count(),
    )
    .unwrap_or(u32::MAX);
    let closing = matches!(req.content, SendContent::SessionClose { .. });
    st.tasks.get_mut(task)?.of_session = true;
    let fault = st.answer_fault;
    let mut report = SessionReport {
        session: rec.session,
        context_id: context,
        agent: rec.agent,
        description: rec.description,
        keep_open: rec.keep_open,
        by: Some(SessionBy::Person),
        state: if closing {
            SessionState::Closed
        } else {
            SessionState::Working
        },
        closing: false,
        round: Some(RoundReport {
            number,
            task_id: Some(task.to_owned()),
            state: Some(if closing {
                AgentTaskState::Completed
            } else {
                AgentTaskState::Working
            }),
        }),
        // only a round that opened the session names its parent's context
        parent_context_id: (number == 1 && matches!(req.content, SendContent::SessionStart { .. }))
            .then(|| parent_context.to_owned()),
    };
    match fault {
        Some(AnswerFault::ReportContext) => report.context_id = "ctx-elsewhere".to_owned(),
        Some(AnswerFault::ParentContext) => {
            report.parent_context_id = Some("ctx-elsewhere".to_owned());
        }
        Some(AnswerFault::LaterRound) => {
            if let Some(round) = report.round.as_mut() {
                round.number = 2;
            }
        }
        Some(AnswerFault::OtherTask) => {
            if let Some(round) = report.round.as_mut() {
                round.task_id = Some("task-elsewhere".to_owned());
            }
        }
        Some(AnswerFault::OtherSession) => report.session = "s-elsewhere".to_owned(),
        Some(AnswerFault::ByAgent) => report.by = Some(SessionBy::Agent),
        Some(AnswerFault::ParentsOwnContext) | None => {}
    }
    Some(report)
}

fn steer_into(st: &mut State, req: &SendRequest) -> Result<(AgentEnvelope, bool), AgentError> {
    let listed = st
        .cards
        .get(&req.endpoint.id)
        .is_some_and(|card| card.extensions.contains(&KnownExtension::Steer));
    if !listed {
        return Err(AgentError::Unsupported(
            "the agent does not list steer/v1".to_owned(),
        ));
    }
    let id = req
        .task_id
        .clone()
        .ok_or_else(|| AgentError::Rejected("a steer names its task".to_owned()))?;
    let rec = st
        .tasks
        .get_mut(&id)
        .filter(|rec| req.context_id.as_deref() == Some(rec.context_id.as_str()))
        .ok_or_else(|| AgentError::TaskNotFound(id.clone()))?;
    if rec.state.is_terminal() {
        return Err(AgentError::Unsupported(format!(
            "task {id} is {:?}",
            rec.state
        )));
    }
    let fresh = !rec.message_ids.contains(&req.message_id);
    if fresh {
        rec.message_ids.push(req.message_id.clone());
    }
    Ok((
        AgentEnvelope {
            task_id: id.clone(),
            context_id: rec.context_id.clone(),
            task_state: Some(rec.state),
            revision: rec.revision.clone(),
            key: IdemKey::Turn(format!("{id}:steer:{}", req.message_id)),
            update: Some(AgentUpdate::Status {
                state: rec.state,
                detail: None,
                tier: None,
            }),
            live: None,
        },
        fresh,
    ))
}

fn snapshot(st: &State, task: &str) -> Result<TaskSnapshot, AgentError> {
    let rec = st
        .tasks
        .get(task)
        .ok_or_else(|| AgentError::TaskNotFound(task.to_owned()))?;
    let mut envelopes: Vec<AgentEnvelope> = rec
        .log
        .iter()
        // what a real agent's task holds: its artifacts and its current status. Not the surfaces it
        // drew, which only a stream carries. A round of a child session also says its session
        // and its totals (`child-sessions/v1`, `usage/v1`).
        .filter(|e| match &e.update {
            Some(AgentUpdate::Artifact { .. }) => true,
            Some(
                AgentUpdate::ChildSessions(_)
                | AgentUpdate::Usage(orch_core::UsageUpdate::Total(_)),
            ) => rec.of_session,
            _ => false,
        })
        .cloned()
        .collect();
    envelopes.push(AgentEnvelope {
        task_id: task.to_owned(),
        context_id: rec.context_id.clone(),
        task_state: Some(rec.state),
        revision: rec.revision.clone(),
        key: status_key(task, rec.state),
        update: Some(AgentUpdate::Status {
            state: rec.state,
            detail: rec.detail.clone(),
            tier: None,
        }),
        live: None,
    });
    Ok(TaskSnapshot {
        task_id: task.to_owned(),
        context_id: rec.context_id.clone(),
        state: rec.state,
        revision: rec.revision.clone(),
        envelopes,
    })
}
