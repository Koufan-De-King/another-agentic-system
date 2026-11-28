//! Pure core of the orchestrator.
//!
//! This crate holds the types of the chat API contract (`docs/api/chat-api.yaml`)
//! and the one function that decides what happens next: [`transition`]. It has no
//! async runtime, no I/O and no protocol dependencies, so the compiler enforces
//! that it stays pure (ADR 0001, ADR 0004).

mod access_tier;
mod agent;
mod answer;
mod ask;
mod build;
mod child_sessions;
pub mod client_version;
mod commands;
mod delete;
mod description;
mod error;
mod event;
mod extension;
mod fork;
mod gate;
mod ids;
mod language;
mod live;
mod locale;
mod memory;
mod mention;
mod mission;
mod notify;
mod pick;
mod pricing;
pub mod prompt;
mod prompt_signature;
mod rank;
mod reasoning;
mod redact;
pub mod search;
mod share;
mod step;
mod task;
mod team;
mod thread;
mod thread_tools;
mod title;
mod tools;
mod transition;
mod trusted;
mod ui;
mod ui_catalog;
mod usage;
mod usage_record;
mod verify;

/// The metadata member that holds a person's prompt signature (ADR 0087, decision 2): a compact JWS
/// with a detached payload. One name for every route that carries a person's words: the AG-UI new
/// message or `resume` entry, and the body of `startChildSession`.
pub const PROMPT_SIGNATURE_KEY: &str = "vymalo.promptSignature";

pub use access_tier::{ACCESS_TIER_EXTENSION, AccessTier, CapRefusal, TierListing, TierOffer};
pub use agent::{AgentTaskState, AgentUpdate, FileRefusal};
pub use answer::{AnswerError, AnswerLedger, MAX_ANSWER_BYTES, check_answer};
pub use ask::{
    Ask, AskArtifact, AskFinishedData, AskLimits, AskOutcome, AskRefusal, AskResult,
    AskStartedData, DEFAULT_ASK_DEPTH, DEFAULT_ASK_TIMEOUT_SECS, DEFAULT_MAX_ASKS_PER_JOB,
    DEFAULT_MAX_RUNNING_ASKS, MAX_ASK_ANSWER_BYTES, MAX_ASK_ARTIFACTS, MAX_ASK_NOTE_BYTES,
    MAX_ASK_REFERENCES, MAX_ASK_TEXT_BYTES, MAX_CALL_KEY_BYTES, ask_context, ask_step_id,
    fingerprint,
};
pub use build::{
    AgentBuild, MAX_BUILD_KEY_BYTES, MAX_BUILD_PARAMS, MAX_BUILD_TEXT_BYTES, MAX_BUILD_VALUE_BYTES,
    MAX_BUILDS,
};
pub use child_sessions::{
    CHILD_SESSIONS_EXTENSION, ChildAgent, ChildLedger, ChildOf, ChildSessionCloseAskedData,
    ChildSessionClosedData, ChildSessionOpenedData, ChildSessionReportedData,
    ChildSessionStartAskedData, ChildSessionStartEndedData, ChildSessionStateData,
    ChildSessionsOffer, MAX_CHILD_SESSIONS, MAX_PENDING_STARTS, MAX_REQUEST_BYTES,
    MAX_SESSION_AGENT_BYTES, MAX_SESSION_CONTEXT_BYTES, MAX_SESSION_DESCRIPTION_CHARS,
    MAX_SESSION_ID_BYTES, MAX_SESSION_TASK_BYTES, MAX_SESSIONS_LISTED, MAX_START_DESCRIPTION_CHARS,
    MAX_START_REASON_BYTES, ObservedRound, PendingStart, PersonPrompt, RoundReport, RoundTrack,
    SessionBy, SessionEvent, SessionInvalid, SessionLedger, SessionNews, SessionNote,
    SessionOutcome, SessionRefusal, SessionReport, SessionStartOutcome, SessionState,
    StartOutcomeKind, child_title, report_of, start_child, start_child_for,
};
pub use commands::{COMMANDS_EXTENSION, CommandSpec, CommandsListing, CommandsOffer};
pub use delete::{NotDeletable, deletable};
pub use description::{
    DEFAULT_DESCRIPTION_CHARS, DEFAULT_MIN_NEW_MESSAGES, DescribedBy, DescriptionError,
    DescriptionLedger, DescriptionSource, MAX_DESCRIPTION_CHARS, ThreadDescribedData,
    check_description, clean_description, messages_since_description,
};
pub use error::{BoxError, Classify, ErrorClass, report};
pub use event::{
    Actor, ActorType, AgentMessageData, AgentStatus, AgentStatusData, AnswerVia, ArtifactData,
    Delivery, ErrorData, Event, EventBody, EventKind, FileRef, JobRound, JobStartedData,
    MessagePurpose, Origin, Preview, ThreadStateData, UserMessageData,
};
pub use extension::{
    KnownExtension, MENTIONS_EXTENSION, STEER_EXTENSION, STEPS_EXTENSION, TEXT_STREAM_EXTENSION,
    THREAD_TOOLS_EXTENSION, UI_CATALOG_EXTENSION, UPLOADS_EXTENSION, USAGE_EXTENSION,
};
pub use fork::{
    BranchPoint, EditLink, ForkError, ForkHistory, ForkKind, ForkNode, ForkPoint, ForkSource,
    ForkedFrom, HistoryEntry, HistoryRole, MAX_FORK_FAMILY, MAX_HISTORY_BYTES,
    MAX_HISTORY_ENTRY_BYTES, Replacement, Sibling, ThreadForkedData, branch_points, copied,
    family_root, file_refs, fork_commit, fork_cut, fork_history, fork_message, forked_snapshot,
    history_preamble, is_fork_at, rail_parent_of_fork,
};
pub use gate::{
    CheckResult, CheckSource, CheckStatus, ChecksReport, CiConclusion, CiPolicy, CiProvider,
    CiReport, DEFAULT_CI_TIMEOUT_SECS, DEFAULT_MAX_ATTEMPTS, DEFAULT_VERIFIER_TIMEOUT_SECS,
    GatePolicy, Hold, Job, JobView, KnownArtifact, MAX_AFTER_STOP_BYTES, MAX_FINDINGS,
    MAX_FINDINGS_BYTES, MAX_SUMMARY_BYTES, MAX_TASK_BYTES, MAX_URL_BYTES, PullRequestRef,
    PushedRef, Recognised, ReworkData, Snapshot, SourceFindings, Timer, Verdict, WatchKey,
    cap_findings, is_answer, is_branch_name, is_commit_hash, parse_verdict, pull_request_url,
    recognise_artifact, repo_key, verifier_context,
};
pub use ids::{
    AccountId, AccountIdError, AgentId, MAX_ACCOUNT_ID_LEN, MAX_AGENT_ID_LEN, ThreadId, UserId,
    is_valid_agent_id,
};
pub use language::{
    INSTRUCTION_UNKNOWN, Lang, Script, ScriptMismatch, detect, instruction_unknown_for,
    script_mismatch, script_mismatch_fixed, scripts_of,
};
pub use live::{LiveChunk, LiveEnd, LiveKind, LiveText, MAX_LIVE_PIECE_BYTES};
pub use locale::{
    LOCALE_EXTENSION, LocaleError, LocaleHint, LocaleListing, LocaleOffer, MAX_LOCALE_LEN,
};
pub use memory::{
    ForgetInput, Grant, InvalidSettings, MAX_NOTE_BYTES, MAX_NOTES, MAX_QUERY_BYTES,
    MAX_READ_NOTES, Memory, MemoryError, MemorySettings, MemoryTool, Note, ReadInput, ReadResult,
    Refusal, SaveInput, ThreadSwitch, check_call, listed,
};
pub use mention::{MAX_MENTION_LABEL_UNITS, MAX_MENTIONS, Mention, utf16_len};
pub use mission::{
    DoneCheck, DraftError, MAX_DONE_CHECKS, MAX_MISSION_GOAL_BYTES, MAX_MISSION_MEMBERS,
    MAX_MISSION_ROLE_CHARS, MIN_MISSION_MEMBERS, Mission, MissionActor, MissionEvent, MissionLimit,
    MissionMember, MissionRefusal, MissionState, MissionTeam, StopReason, WaitReason,
};
pub use notify::{
    Notify, NotifyClass, NotifyIntent, NotifyKind, NotifyTtl, ThreadRole,
    collapse as collapse_notifications, fold as fold_notifications,
};
pub use pick::{
    AgentModelChoice, AgentPick, EffortOffer, Listing, MAX_MODEL_ID_LEN, MODEL_PICK_EXTENSION,
    ModelChoice, ModelId, ModelPick, ModelPickOffer, PickError, PickListings, PickRefusal,
    REASONING_EXTENSION, ReasoningEffort,
};
pub use pricing::{
    Currency, CurrencyError, LinePrice, MAX_PRICE_MICROS, MAX_PRICED_MODELS, MICROS_PER_UNIT,
    Micros, ModelKey, ModelPrice, PriceTable, PriceTableError, PriceTableId, PricedModel,
    PricedMonth, PricedSandbox, PricedTotal, SandboxPrice, Unpriced, UnpricedSummary, price_month,
};
pub use prompt_signature::{PromptSignature, SignedPrompt, Source, StoredClaims};
pub use rank::{MAX_RANK_LEN, RankError, between, is_valid_rank, spread};
pub use reasoning::{AgentReasoningData, MAX_REASONING_BYTES, bound_reasoning};
pub use redact::{REDACTED, is_secret_key, redact_text, redact_value};
pub use share::{
    NONCE_LEN, ShareLevel, ShareNonce, ThreadShare, ThreadSharedData, ThreadUnsharedData,
    Visibility,
};
pub use step::{
    AgentStepData, MAX_OPEN_STEPS, MAX_STEP_DEPTH, MAX_STEP_DETAIL_CHARS, MAX_STEP_ID_BYTES,
    MAX_STEP_IO_BYTES_PER_JOB, MAX_STEP_LABEL_CHARS, MAX_STEP_UPDATES, MAX_STEPS_PER_JOB,
    MCP_SERVER_ICON_PREFIX, STEP_ICONS, STEP_INPUT_MAX_BYTES, STEP_INPUT_STRING_MAX_CHARS,
    STEP_OUTPUT_MAX_BYTES, StepKind, StepLedger, StepOutput, StepPhase, StepReport, StepSource,
    StepState, record_step,
};
pub use task::{
    DESCRIPTION_MESSAGES, LanguageRule, MAX_GUIDANCE_BYTES, TaskKind, TaskLanguageError,
    TaskPrompt, check_task_language, conversation_language, task_prompt,
};
pub use team::{
    BadTeamPresetId, CheckpointRules, DEFAULT_APPROVAL_EXPIRY_SECONDS, DEFAULT_MAX_HANDOFFS,
    DEFAULT_PUSH_TOKENS, FanIn, Floor, HandOff, HandOffRefusal, HandoffApproval, HandoffDecision,
    MAX_APPROVAL_SECONDS, MAX_CHARTER_BYTES, MAX_HANDOFFS_CEILING, MAX_MEMBERS, MAX_NAME_CHARS,
    MAX_PUSH_TOKENS, MAX_RESULT_BYTES, MAX_ROLE_CHARS, MAX_TEAM_PRESETS, MAX_TEAM_TITLE_CHARS,
    MIN_APPROVAL_SECONDS, MIN_MAX_HANDOFFS, MIN_MEMBERS, MIN_PUSH_TOKENS, Member, MemberHistory,
    MemberName, MemberResult, PAGE as TEAM_PRESET_PAGE, Pending, TeamCommand, TeamEvent,
    TeamLedger, TeamMember, TeamMemberInput, TeamPreset, TeamPresetError, TeamPresetId,
    TeamPresetInput, TeamRefusal, TeamState, TurnOutcome, fan_in_results, fan_out_branches,
    member_branch, trailing_handoff, turn_handoff, validate as validate_team_preset,
};
pub use thread::{AgentInfo, AgentSource, AgentTarget, Releases, ThreadRecord, ThreadState};
pub use thread_tools::{
    Caller, CallerError, MAX_PERSON_SAID_BYTES, MAX_PERSON_SAID_ENTRY_BYTES, PersonSaid,
    PersonSaidBuilder, ToolsGrant, UploadOffer,
};
pub use title::{
    MAX_MODEL_TITLE_CHARS, MAX_TITLE_ASKS, MAX_TITLE_CHARS, ThreadTitledData, TitleError,
    TitleLanguageError, TitleLedger, TitleSource, TitledBy, check_title, check_title_language,
    clean_title, title_prompt, title_retry_prompt,
};
pub use tools::{
    AttachedServer, MAX_ATTACHED_SERVERS, MAX_SERVER_ID_BYTES, ToolsData, ToolsError, attached_by,
    check_servers, is_valid_server_id,
};
pub use transition::{Command, EventDraft, Input, TransitionError, start_thread, transition};
pub use trusted::{
    MAX_TRUSTED_EXPIRES_IN_DAYS, MAX_TRUSTED_NAME_CHARS, MAX_TRUSTED_SCOPE_BYTES,
    MAX_TRUSTED_SCOPES, TRUSTED_COMPONENTS_EXTENSION, TrustedComponent, TrustedComponentsOffer,
    TrustedHints, TrustedHintsInvalid, TrustedRequestData,
};
pub use ui::{
    A2UI_EXTENSION_V1_0, A2UI_MEDIA_TYPE, MAX_ACTION_CONTEXT_BYTES, MAX_ID_BYTES, MAX_OPERATIONS,
    MAX_OPERATIONS_BYTES, MAX_SURFACE_BYTES, OperationError, OperationInfo, SurfaceOp,
    UiActionData, UiActionError, UiRejection, UiSurfaceData, UiVersion, check_operation_list,
    check_operations, inspect, serialized_len,
};
pub use ui_catalog::{
    Accepted, CatalogError, FORMS_CATALOG_SUFFIX, MAX_CATALOG_BYTES, MAX_CATALOG_COMPONENTS,
    MAX_CATALOG_DEPTH, MAX_CATALOG_ID_BYTES, MAX_CATALOG_VERSION, MAX_SEEN_CATALOGS, Observed,
    PROTOCOL_VERSION, UiCatalogData, UiCatalogLedger, UiCatalogRef, UiDelivery, canonical_json,
    catalog_digest,
};
pub use usage::{
    MAX_SANDBOX_ENTRIES, MAX_TOKEN_COUNT, MAX_USAGE_CALLS_PER_JOB, MAX_USAGE_LABEL_BYTES,
    MAX_USAGE_TASK_BYTES, MAX_USAGE_TOTALS, ModelTokens, ModelUsageData, ModelUsageTotalData,
    SandboxEntry, SandboxEnvironment, SandboxUsage, TokenCounts, UsageCall, UsageInvalid,
    UsageLedger, UsageTotals, UsageUpdate,
};
pub use usage_record::{
    MAX_LEDGER_COUNT, SandboxShape, UnmeasuredSandbox, UsageChange, UsageMonth, UsageMonthError,
    UsageMonthTotals, UsageRow, UsageSource, UsageTaskKey, UsageWhat, usage_change,
    usage_counted_through,
};

/// Timestamps are `jiff` instants everywhere (no `f64` time).
pub use jiff::Timestamp;
