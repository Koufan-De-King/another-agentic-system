//! Ports of the orchestrator (ADR 0009): one trait per infrastructure boundary.
//!
//! - [`ThreadStore`]: threads, per-thread events with a strictly increasing `seq`, an outbox;
//! - the inbox (unsolicited webhook reports and timers) is part of [`ThreadStore`]: a thread commit
//!   must be atomic with the inbox row it applies;
//! - [`UsageLedger`]: what each person used, per task and UTC month, outliving the threads it came from
//!   (ADR 0065); written by the `ThreadStore` in the transaction that appends the usage event, read here;
//! - [`ThreadSearch`]: the index of the words of a person's threads (ADR 0068), a function of the log
//!   that the `ThreadStore` writes with the event, erases with the thread and answers searches from;
//! - [`Wakeup`]: notify/listen hints, and the live text of a reply being written (never stored,
//!   ADR 0027);
//! - [`AgentClient`]: talking to a delegated agent (send, stream, resubscribe, poll, cancel, card),
//!   and [`ByTransport`], which serves one endpoint set from two clients (remote A2A, in-process);
//! - [`Authenticator`]: who is calling, from the credentials a request carried (a bearer token or
//!   the identity header of a proxy), failing closed (ADR 0033);
//! - [`ChatModel`]: one question to a language model and its answer (the orchestrator's titles);
//! - [`AgentRegistry`]: which agents exist right now, read live and failing closed (ADR 0022), with
//!   [`FixedRegistry`] (the static list) and [`CompositeRegistry`] (two registries as one); each
//!   entry says whom it is for ([`AgentAudience`], ADR 0045);
//! - [`EntitlementSource`]: whether a person's plan covers them right now, read on a sweep and
//!   failing closed, so a lapse suspends their own agents;
//! - [`ArtifactStore`]: where the files agents hand over are kept, by the hash of their content;
//!   the log keeps only the reference (ADR 0032); [`NoArtifacts`] is a deployment without one;
//! - [`ToolServerClient`]: the orchestrator as a client of an MCP server, to list its tools and call
//!   one (ADR 0024); what a server answers is untrusted text, and its credentials are
//!   [`ToolSecret`]s that never print;
//! - [`CredentialBroker`]: the credentials of a person's MCP servers: store a key, run an OAuth
//!   authorization, lend a fresh [`CredentialLease`] for one call, revoke (ADR 0046); the port only,
//!   `orch-credential-broker` implements it;
//! - [`SecretStore`]: where the opaque, sealed material of a person's credentials is kept, by
//!   `(owner, server)`, with a compare-and-swap `rotate` (ADR 0046); [`SecretMaterial`] never prints;
//! - [`VaultStore`]: a person's **named** secrets, a new version for every write and the versions a
//!   rotation superseded readable for [`SUPERSEDED_GRACE`] (24 hours), which a configuration names
//!   as `vault:<name>#v<n>` ([`VaultRef`]) and never holds (ADR 0083, amended 2026-11-21);
//! - [`KeyProver`]: proves a pasted key **once** against the provider it is for, after the shape
//!   check of [`check_format`] and before anything is kept (decision row 114 of 2026-11-22);
//!   [`KeyProvider`] is the closed set of providers and their shapes, and [`NoKeyProver`] refuses;
//! - [`UserToolServerStore`]: the definitions of a person's own MCP servers, by `(owner, id)`, at most
//!   eight per person; a definition holds no secret and a URL the guard accepted, and every write of
//!   an existing one is a compare and swap on a [`ServerRevision`] (ADR 0046);
//! - [`UserToolPorts`] (with [`UserTools`], [`UserToolsMode`] and the refusing [`NoUserTools`]): the
//!   definitions store and the broker held together as the bundle holds the others, with the mode a
//!   deployment chose (fixed by the constructor, never set beside the ports) and its egress policy,
//!   and no secret store; [`NoUserToolServers`], [`NoSecrets`] and [`NoBroker`] refuse every call, and
//!   [`KeepsCredentials`] marks the brokers that do not (ADR 0046);
//! - [`PendingAuthorizations`]: the OAuth authorizations that have begun and whose callback has not
//!   come, `state → (owner, server, until)`, used at most once, kept by the state's digest (ADR 0046,
//!   slice 4c); [`NoPendingAuthorizations`] refuses every call;
//! - [`TeamPresetStore`]: a person's saved teams (a lead, up to eight members, a charter, the cap of
//!   hand-offs, the approval mode, the checkpoint rules), kept beside the log with a revision per
//!   write (ADR 0074); a supertrait of [`ThreadStore`], as the prompt library is;
//! - [`EgressPolicy`]: whether a URL a person typed may be fetched and whether a connection may be
//!   made to the addresses its host resolved to (ADR 0046, decision 5); pure, so the broker and the
//!   relay apply one function;
//! - [`PromptSigner`]: who signs the orchestrator's prompt statement on the cloud path, with a certified key; it
//!   takes only an [`AttestedPayload`], a statement the integrity rule of `orch-prompt-statement` passed (ADR 0087,
//!   the note of 2026-11-25);
//! - [`AccountErase`]: deleting an account erases what a person owns, in one decision, refused while a job runs,
//!   and keeps only counts under a pseudonym for a set time (ADR 0098);
//! - [`Clock`], [`IdGen`]: time and identifiers.
//!
//! No implementation type appears in any signature. Implementations live in separate crates;
//! this crate ships in-memory ones behind the `testkit` feature together with a conformance
//! testkit every `ThreadStore` / `Wakeup` / `AgentClient` / `AgentRegistry` / `ChatModel` / `ArtifactStore` /
//! `ToolServerClient` implementation must pass.

mod account_erase;
mod agent;
mod artifacts;
mod auth;
mod bundle;
mod clock;
mod credentials;
mod egress;
mod entitlement;
mod inbox;
mod key_provider;
mod lookup;
mod model;
mod notes;
mod pending;
mod platform_credentials;
mod prompt_signer;
mod prompts;
mod provisioner;
mod registry;
mod route;
mod search;
mod secrets;
mod store;
mod teams;
mod tools;
mod usage_ledger;
mod user_tools;
mod vault;
mod wakeup;

#[cfg(feature = "testkit")]
pub mod memory;
#[cfg(feature = "testkit")]
pub mod testkit;

pub use account_erase::{AccountErase, EraseError, EraseOutcome, NoAccountErase};
pub use agent::{
    AgentCardInfo, AgentClient, AgentEndpoint, AgentEnvelope, AgentError, AgentStream,
    AgentTransport, AttachmentLinks, IdemKey, MentionInfo, PresignedLinks, PromptRequest,
    SendAttachment, SendContent, SendRequest, TaskHandle, TaskSnapshot, UiSupport,
};
pub use artifacts::{
    ArtifactError, ArtifactHead, ArtifactKey, ArtifactMeta, ArtifactStore, ByteStream, CHUNK_BYTES,
    MAX_NAME_BYTES, MAX_OVERRIDE_BYTES, MAX_PRESIGN_TTL, NoArtifacts, PresignedGet, PresignedPut,
    ResponseOverrides, stream_of,
};
pub use auth::{
    AuthError, Authenticator, ByCredential, CredentialKind, Credentials, DpopCredentials,
    Principal, RefuseAll, Role,
};
pub use bundle::{NoUserTools, PortSet, Ports, UserToolPorts, UserTools, UserToolsMode};
pub use clock::{Clock, IdGen, SystemClock, UuidV7Ids};
pub use credentials::{
    ACCOUNT_TOMBSTONE, CredentialBroker, CredentialError, CredentialLease, CredentialRef,
    KeepsCredentials, MAX_CREDENTIAL_REF_BYTES, MAX_OAUTH_STATE_BYTES, MIN_OAUTH_STATE_BYTES,
    ModelCredentials, NoBroker, NoRunBindings, OAuthStart, OAuthState, OAuthStateError,
    RedirectUri, RedirectUriError, RunBinding, RunBindingError, RunBindingStore, RunBindings,
    RunCaller, RunId, RunLease, RunLeaseError, RunLeases, account_of,
};
pub use egress::{
    AddressClass, CheckedAddrs, EgressHost, EgressPolicy, EgressRefusal, EgressTarget, HostPattern,
    HostPatternError, MAX_URL_BYTES, classify_address, is_public_address,
};
pub use entitlement::{Entitlement, EntitlementError, EntitlementSource};
pub use inbox::{
    InboxFinal, InboxId, InboxItem, InboxLease, InboxPayload, InboxStatus, NewInbox, NewTimer,
    Parking, Received, TIMER_SOURCE, UndecodablePayload,
};
pub use key_provider::{
    KeyFormatError, KeyProofError, KeyProver, KeyProvider, MAX_KEY_BYTES, NoKeyProver, check_format,
};
pub use lookup::{HostLookup, LOOKUP_TIMEOUT, LookupFailure, LookupFuture, judge_lookup};
pub use model::{ChatModel, ChatRequest, ModelError, NoModel};
pub use notes::{MAX_NOTES, MAX_READ_NOTES, MemoryErased, MemoryNoteStore, MemoryNoteStoreError};
/// What started a run, for a prompt statement (the closed set of `orch-prompt-statement`).
pub use orch_prompt_statement::Source as PromptSource;
pub use pending::{
    NoPendingAuthorizations, PendingAuthorization, PendingAuthorizationError,
    PendingAuthorizations, StateDigest,
};
pub use platform_credentials::{
    PlatformCertificateFuture, PlatformClientCertificate, PlatformClientCertificates,
    PlatformCredentials, PlatformCredentialsError, PlatformToken, PlatformTokenFuture,
};
pub use prompt_signer::{
    AttestedPayload, NoPromptSigner, PromptSigner, SignedStatement, SignerError, SignerState,
};
pub use prompts::{
    MAX_PROMPTS, PROMPT_PAGE, PromptPage, PromptRevision, PromptScope, PromptStore,
    PromptStoreError, PromptSummary, PromptViewer, StoredPrompt,
};
pub use provisioner::{
    AgentKind, AgentOwner, AgentProvisioner, AgentState, BlockedReason, InvalidAgentOwner,
    MAX_OWNER_CHARS, ProvisionError, ProvisionedAgent,
};
pub use registry::{
    AUDIENCE_EVERYONE, AgentAudience, AgentListing, AgentRegistry, AudienceRoles,
    CompositeRegistry, FixedRegistry, MAX_AUDIENCE_VALUE_BYTES, MAX_AUDIENCE_VALUES, RegistryEntry,
    RegistryError, STATIC_SOURCE, SourceStatus,
};
pub use route::ByTransport;
pub use search::{
    MatchedMessage, SearchBackfill, SearchPosition, SearchRank, SearchRequest, SearchRow,
    SearchRows, ThreadSearch,
};
pub use secrets::{
    MAX_SECRET_BYTES, MaterialTooLarge, NoSecrets, SecretError, SecretMaterial, SecretServer,
    SecretStore, SecretVersion,
};
pub use store::{
    Admission, AgentBinding, ArchivedFilter, Arrangement, BindingUpdate, ChildThread, ClaimOrder,
    Commit, CommitOutcome, ForkOrigin, IdleThread, Lease, ListOrder, MAX_CHILD_SESSION_CHARS,
    NewEvent, NewOutbox, NewThreadRecord, OutboxFinal, OutboxId, OutboxItem, OutboxKind,
    OutboxPayload, OutboxStats, OutboxStatus, Place, SharingChange, StoreError, ThreadListing,
    ThreadStore,
};
pub use teams::{
    MAX_TEAM_PRESETS, StoredTeamPreset, TEAM_PRESET_PAGE, TeamPresetPage, TeamPresetRevision,
    TeamPresetStore, TeamPresetStoreError, TeamPresetSummary,
};
pub use tools::{
    ActingFor, MAX_REMOTE_MESSAGE_BYTES, MAX_RESULT_BYTES, MAX_USER_SERVER_TOOLS,
    MAX_USER_TOOL_SCHEMA_BYTES, MAX_USER_TOOL_TITLE_BYTES, MIN_SCRUBBABLE_SECRET_BYTES,
    RESERVED_HEADERS, ToolCall, ToolCallOutput, ToolDef, ToolProtocol, ToolSecret,
    ToolServerClient, ToolServerEndpoint, ToolServerError, ToolSigning, is_reserved_header,
};
pub use usage_ledger::{UsageBackfill, UsageLedger};
pub use user_tools::{
    DefinitionError, LAST4_CHARS, LAST4_MIN_SECRET_CHARS, MAX_CLIENT_ID_BYTES,
    MAX_HEADER_NAME_BYTES, MAX_NAME_CHARS, MAX_SCOPE_BYTES, MAX_SCOPES, MAX_USER_TOOL_SERVERS,
    NoUserToolServers, ServerRevision, StoredServer, ToolServerStatus, UnavailableReason, UserAuth,
    UserToolServer, UserToolServerId, UserToolServerState, UserToolServerStore,
    UserToolServerStoreError, last4_of,
};
pub use vault::{
    MAX_VAULT_NAME_CHARS, SUPERSEDED_GRACE, VAULT_PREFIX, VaultError, VaultName, VaultRef,
    VaultRefError, VaultStore,
};
pub use wakeup::{Topic, Wakeup, WakeupCapabilities, WakeupError};
