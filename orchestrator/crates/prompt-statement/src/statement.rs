//! The statement's members, the integrity rule, and the payload that may be signed.

use std::fmt;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde_json::{Value, json};

use crate::jcs::{canonical, hash_of, props_hash, sha256_b64u};
use crate::presence::MAX_ENVELOPE_LEN;

/// The statement's `typ`, in its payload and in its protected header. *Proposed* by the contract's cloud section until
/// the signature contract fixes it.
pub const STATEMENT_TYP: &str = "prompt-statement/v1";

/// The `typ` of the person's envelope (ADR 0087, decision 2): what a signing app signs, and what this crate never
/// verifies.
pub const PERSON_TYP: &str = "prompt/v1";

/// The longest a statement lives: 24 hours, adam's park limit, so that a certificate renewed with 24 hours left covers
/// every statement it signed.
pub const MAX_LIFETIME_SECS: u64 = 24 * 3600;

/// The length of a `jti`: 16 random bytes.
pub const JTI_LEN: usize = 16;

/// The statement's `exp`: `min(iat + 24 h, the leaf's notAfter)`. Times are whole seconds since the Unix epoch.
pub fn statement_exp(iat: u64, leaf_not_after: u64) -> u64 {
    iat.saturating_add(MAX_LIFETIME_SECS).min(leaf_not_after)
}

/// [`statement_exp`] from the signer's `notAfter`, which a signer may not have.
///
/// A signer that reports no `notAfter` (the port's `PromptSigner::not_after`) cannot bound `exp`, and `exp` is
/// **refused rather than guessed**: [`StatementError::NoExpiry`]. The orchestrator's own mistake, never the person's.
///
/// # Errors
/// [`StatementError::NoExpiry`] when `leaf_not_after` is `None`.
pub fn statement_exp_of(iat: u64, leaf_not_after: Option<u64>) -> Result<u64, StatementError> {
    leaf_not_after
        .map(|not_after| statement_exp(iat, not_after))
        .ok_or(StatementError::NoExpiry)
}

/// What started the run the statement is for: the contract's `src`. Closed on purpose.
///
/// **Only [`Chat`](Source::Chat) and [`Resume`](Source::Resume) are produced by a route today**: the
/// AG-UI translation says `chat` for a new message and `resume` for an answer, and the API's fork,
/// edit and `startChildSession` say `chat`. [`Schedule`](Source::Schedule),
/// [`Webhook`](Source::Webhook) and [`Mcp`](Source::Mcp) are the contract's other members and **no
/// route sets one**: a caller must not invent one, because no request's envelope would be behind it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Source {
    /// A person's message on the run route, and — because the contract does not yet say what they
    /// sign — the API's fork, edit and `startChildSession`.
    Chat,
    /// A person's answer that resumes a run (ADR 0087, decision 3).
    Resume,
    /// A schedule's firing: no person's envelope. **No route produces it yet.**
    Schedule,
    /// A webhook: no person's envelope. **No route produces it yet.**
    Webhook,
    /// The orchestrator's MCP surface. **No route produces it yet** (the MCP surface's static token
    /// is not a person's credential and attests nothing).
    Mcp,
}

impl Source {
    /// The name the payload carries.
    pub const fn as_str(self) -> &'static str {
        match self {
            Source::Chat => "chat",
            Source::Resume => "resume",
            Source::Schedule => "schedule",
            Source::Webhook => "webhook",
            Source::Mcp => "mcp",
        }
    }
}

/// The A2A ids of the message the statement goes with: the payload's `a2a`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct A2aIds {
    /// `contextId`.
    pub context_id: String,
    /// `messageId`.
    pub message_id: String,
}

/// The person's message as the AG-UI run route received it: what the integrity rule compares `user` with.
#[derive(Debug, Clone, Copy)]
pub struct Received<'a> {
    /// The thread id.
    pub thread: &'a str,
    /// The `agentId` path segment as sent, percent-decoded once (not the agent an alias resolves to).
    pub agent: &'a str,
    /// The AG-UI message id.
    pub msg: &'a str,
    /// The message's `content` member exactly as received: a string or an array, every part included.
    pub content: &'a Value,
    /// The run's `forwardedProps`; `None` or JSON `null` when it has none.
    pub forwarded_props: Option<&'a Value>,
}

/// The payload's `user`: the hash of the person's envelope and the members of the person's payload that only the chat
/// request holds, so that the verifier behind the gateway can rebuild what the person signed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UserClaims {
    /// `base64url(SHA-256)` of the envelope's exact bytes.
    pub env_sha256: String,
    /// The app-facing origin the person signed for.
    pub aud: String,
    /// The thread id.
    pub thread: String,
    /// The agent as sent.
    pub agent: String,
    /// The AG-UI message id.
    pub msg: String,
    /// `base64url(SHA-256(JCS(content)))`.
    pub content_sha256: String,
    /// `base64url(SHA-256(JCS(forwardedProps or {})))`.
    pub props_sha256: String,
}

impl UserClaims {
    /// The `user` of a request: every member taken from it, `aud` from the deployment's configuration and `env_sha256`
    /// from the envelope's exact bytes (the value of `vymalo.promptSignature`). It reads the envelope as bytes and
    /// nothing more.
    pub fn from_request(aud: &str, received: &Received<'_>, envelope: &str) -> Self {
        UserClaims {
            env_sha256: sha256_b64u(envelope.as_bytes()),
            aud: aud.to_owned(),
            thread: received.thread.to_owned(),
            agent: received.agent.to_owned(),
            msg: received.msg.to_owned(),
            content_sha256: hash_of(received.content),
            props_sha256: props_hash(received.forwarded_props),
        }
    }

    /// The integrity rule: `thread`, `agent`, `msg`, `content_sha256` and `props_sha256` are what the request holds,
    /// the two hashes recomputed from it.
    ///
    /// # Errors
    /// [`StatementError::Mismatch`] naming the first member that differs.
    pub fn check_against(&self, received: &Received<'_>) -> Result<(), StatementError> {
        let checks = [
            (Field::Thread, self.thread == received.thread),
            (Field::Agent, self.agent == received.agent),
            (Field::Msg, self.msg == received.msg),
            (
                Field::ContentSha256,
                self.content_sha256 == hash_of(received.content),
            ),
            (
                Field::PropsSha256,
                self.props_sha256 == props_hash(received.forwarded_props),
            ),
        ];
        match checks.into_iter().find(|(_, same)| !same) {
            Some((field, _)) => Err(StatementError::Mismatch(field)),
            None => Ok(()),
        }
    }

    fn to_value(&self) -> Value {
        json!({
            "env_sha256": self.env_sha256,
            "aud": self.aud,
            "thread": self.thread,
            "agent": self.agent,
            "msg": self.msg,
            "content_sha256": self.content_sha256,
            "props_sha256": self.props_sha256,
        })
    }
}

/// The claims the intake path computed and stored with a person's envelope (ADR 0087, the note of 2026-11-28,
/// ANR-1429): what the send path needs to attest a message whose original `content` and `forwardedProps` are gone.
///
/// **The one constructor is [`from_request`](Self::from_request)**, and it takes the request as it arrived
/// ([`Received`]) and the envelope's bytes, which only an intake has. The send path has the stored value, never
/// the request, so it cannot make a claim up.
///
/// `Deserialize` exists so a store can read a row back; it is not a check, and it is not a door into the statement
/// path. **The property that matters is that no request body is ever deserialised into a `SignedPrompt`**
/// (the core type that carries this): the AG-UI body, the fork and edit bodies and `startChildSession`'s body are
/// read as the shapes the API defines, and the envelope is taken from one `metadata` member as a string; the MCP
/// surface's principal carries no prompt; `Input` and `Command` are not `Deserialize` at all, no `EventBody`
/// variant holds a signed prompt, and the outbox row and the job ledger are written only by the orchestrator. **A
/// route that accepted a `SignedPrompt`-shaped body would break this**: it would let a caller name the hashes the
/// send path trusts.
///
/// `Debug` shows lengths and never a value: a hash of a short prompt can be guessed.
#[derive(Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct StoredClaims {
    /// `base64url(SHA-256)` of the envelope's exact bytes: what binds these claims to the one envelope they were
    /// computed for.
    env_sha256: String,
    aud: String,
    thread: String,
    agent: String,
    msg: String,
    content_sha256: String,
    props_sha256: String,
    /// The credential's `sub` (an opaque id, never the e-mail): `None` for a credential that has none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    sub: Option<String>,
    /// The credential's `azp` (or `client_id`): `None` for a credential that names no client, `Some("")` for the
    /// token-with-no-client sentinel the authentication port documents.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    azp: Option<String>,
}

impl StoredClaims {
    /// The claims of a request, computed from it **at intake**: the only way to make one.
    ///
    /// `aud` is the deployment's configured origin (never the request); `envelope` is the one the request carried,
    /// and only its exact bytes are read; `sub` and `azp` are the credential's, as the authentication port read
    /// them, and are **never** the owner key or an e-mail address derived from it.
    pub fn from_request(
        aud: &str,
        received: &Received<'_>,
        envelope: &str,
        sub: Option<&str>,
        azp: Option<&str>,
    ) -> Self {
        StoredClaims {
            env_sha256: sha256_b64u(envelope.as_bytes()),
            aud: aud.to_owned(),
            thread: received.thread.to_owned(),
            agent: received.agent.to_owned(),
            msg: received.msg.to_owned(),
            content_sha256: hash_of(received.content),
            props_sha256: props_hash(received.forwarded_props),
            sub: sub.map(str::to_owned),
            azp: azp.map(str::to_owned),
        }
    }

    /// `base64url(SHA-256)` of the envelope's exact bytes.
    pub fn env_sha256(&self) -> &str {
        &self.env_sha256
    }

    /// The origin the person signed for.
    pub fn aud(&self) -> &str {
        &self.aud
    }

    /// The thread id as the request wrote it: a run's `threadId`; for a helper start, the parent
    /// thread of its path, printed in its normal form.
    pub fn thread(&self) -> &str {
        &self.thread
    }

    /// The agent as sent: a run's `agentId` path segment, percent-decoded once, before an alias is
    /// resolved; for a helper start, the body's `agent` — the helper's name exactly as the card
    /// lists it.
    pub fn agent(&self) -> &str {
        &self.agent
    }

    /// The message id: a run's AG-UI message id (for a resumed answer, the interrupt id); for a
    /// helper start, the body's `id` in its normal form.
    pub fn msg(&self) -> &str {
        &self.msg
    }

    /// `base64url(SHA-256(JCS(content)))` of a run's `content` as received (for a resumed answer,
    /// of the whole `payload`); for a helper start, of the body's `text` as one JSON string.
    pub fn content_sha256(&self) -> &str {
        &self.content_sha256
    }

    /// `base64url(SHA-256(JCS(forwardedProps)))` as received, or of `{}`.
    pub fn props_sha256(&self) -> &str {
        &self.props_sha256
    }

    /// The credential's `sub`: an opaque id, never the e-mail.
    pub fn sub(&self) -> Option<&str> {
        self.sub.as_deref()
    }

    /// The credential's `azp` (or `client_id`), the token-with-no-client sentinel included.
    pub fn azp(&self) -> Option<&str> {
        self.azp.as_deref()
    }

    /// The `user` member these claims make, with the `env_sha256` kept beside them: [`Statement::attest_from_stored`]
    /// has already refused an envelope that is not the one they were computed for.
    pub fn user(&self) -> UserClaims {
        UserClaims {
            env_sha256: self.env_sha256.clone(),
            aud: self.aud.clone(),
            thread: self.thread.clone(),
            agent: self.agent.clone(),
            msg: self.msg.clone(),
            content_sha256: self.content_sha256.clone(),
            props_sha256: self.props_sha256.clone(),
        }
    }
}

impl fmt::Debug for StoredClaims {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StoredClaims")
            .field("env_sha256", &Length(&self.env_sha256))
            .field("aud", &Length(&self.aud))
            .field("thread", &Length(&self.thread))
            .field("agent", &Length(&self.agent))
            .field("msg", &Length(&self.msg))
            .field("content_sha256", &Length(&self.content_sha256))
            .field("props_sha256", &Length(&self.props_sha256))
            .field("sub", &self.sub.as_deref().map(Length))
            .field("azp", &self.azp.as_deref().map(Length))
            .finish()
    }
}

/// A string as `Debug` shows it here: how long it is, never what it says.
struct Length<'a>(&'a str);

impl fmt::Debug for Length<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "<{} bytes>", self.0.len())
    }
}

/// What the send path still knows of the message being sent, for [`Statement::attest_from_stored`] to recheck against
/// the claims kept at intake. The thread and the agent as resolved are the [`Statement`]'s own members.
#[derive(Debug, Clone, Copy)]
pub struct Sending<'a> {
    /// Every **other** name the agent the message goes to answers to: the stored `agent` may be any of them, because
    /// the intake kept the name as the person wrote it and an alias resolves to the same agent (ADR 0049).
    ///
    /// **An empty list is the safe default**, and the list must be **the resolved agent's own aliases**. A wider list
    /// — another agent's, or every alias of the deployment — turns the recheck below into "the stored name is some
    /// agent", which is what a row moved to another thread's agent would pass.
    pub agent_aliases: &'a [&'a str],
    /// The AG-UI message id, when the send still knows it; `None` where it does not (the outbox row's id is the A2A
    /// message's, never the AG-UI one, so a delegation cannot check it).
    pub msg: Option<&'a str>,
}

/// The member a rule found different.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Field {
    /// `thread`.
    Thread,
    /// `agent`.
    Agent,
    /// `msg`.
    Msg,
    /// `content_sha256`.
    ContentSha256,
    /// `props_sha256`.
    PropsSha256,
    /// The statement's `sub`, against the credential's at intake.
    Sub,
    /// The statement's `azp`, against the credential's at intake.
    Azp,
    /// `env_sha256`: the envelope sent is not the one the claims were computed for.
    Envelope,
    /// The `user` member as a whole: a statement for the stored path carries none of its own.
    User,
}

impl Field {
    /// The member's name in the payload.
    pub const fn as_str(self) -> &'static str {
        match self {
            Field::Thread => "thread",
            Field::Agent => "agent",
            Field::Msg => "msg",
            Field::ContentSha256 => "content_sha256",
            Field::PropsSha256 => "props_sha256",
            Field::Sub => "sub",
            Field::Azp => "azp",
            Field::Envelope => "env_sha256",
            Field::User => "user",
        }
    }
}

/// Why a statement was not attested. Nothing is signed then. No variant holds a value of the request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum StatementError {
    /// What would go into `user` is not what the request held: ADR 0087's `403 prompt_signature_invalid`, reason
    /// `invalid`.
    #[error("the person's prompt does not match the request it came with ({})", .0.as_str())]
    Mismatch(Field),
    /// `user` was given with no request to compare it with: refused the same way.
    #[error("the person's prompt was given without the request it came with")]
    Unbound,
    /// `exp` is not after `iat`, or more than [`MAX_LIFETIME_SECS`] after it: the orchestrator's own mistake, not the
    /// person's.
    #[error("a statement lives more than zero seconds and at most a day")]
    Lifetime,
    /// The statement disagrees with the claims kept at intake ([`Statement::attest_from_stored`]): the orchestrator
    /// built it from something other than what the intake stored. **The orchestrator's own mistake**, never the
    /// person's, and never a `403` to them.
    #[error("the statement disagrees with the claims kept at intake ({})", .0.as_str())]
    Stored(Field),
    /// The envelope is empty or longer than a compact JWS may be ([`MAX_ENVELOPE_LEN`](crate::MAX_ENVELOPE_LEN)):
    /// nothing can be attested from it, because no verifier could accept what it hashed. The intake refuses both
    /// before this ([`check_presence`](crate::check_presence)), so a statement built from one is the orchestrator's
    /// own mistake, never the person's.
    #[error("the envelope is empty or longer than a compact JWS may be")]
    Envelope,
    /// The signer reports no `notAfter` ([`statement_exp_of`]): there is no end to bound `exp` with, and it is refused
    /// rather than guessed. The orchestrator's own mistake.
    #[error("the signer's certificate has no end to bound the statement's exp with")]
    NoExpiry,
}

impl StatementError {
    /// Whether the person's request is refused with ADR 0087's `403 prompt_signature_invalid`.
    pub const fn is_prompt_signature_invalid(&self) -> bool {
        matches!(self, StatementError::Mismatch(_) | StatementError::Unbound)
    }

    /// The problem's `code` for the client, when the request is refused: `prompt_signature_invalid`.
    pub const fn code(&self) -> Option<&'static str> {
        if self.is_prompt_signature_invalid() {
            Some("prompt_signature_invalid")
        } else {
            None
        }
    }

    /// The `reason` the client sees, when the request is refused: `invalid` (ADR 0087, decision 7).
    pub const fn client_reason(&self) -> Option<&'static str> {
        if self.is_prompt_signature_invalid() {
            Some("invalid")
        } else {
            None
        }
    }

    /// The finer reason, for the orchestrator's log and never the response.
    pub const fn log_reason(&self) -> &'static str {
        match self {
            StatementError::Mismatch(_) | StatementError::Unbound => "mismatch",
            StatementError::Lifetime => "lifetime",
            StatementError::Stored(_) => "stored",
            StatementError::Envelope => "envelope",
            StatementError::NoExpiry => "no_expiry",
        }
    }
}

/// The members of a prompt statement (the contract's cloud section, decision 2). Times are whole seconds since the Unix
/// epoch; the caller reads the clock.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Statement {
    /// The model gateway's canonical origin.
    pub aud: String,
    /// When the orchestrator signs.
    pub iat: u64,
    /// [`statement_exp_of`] of `iat` and the signer's `notAfter` — what a send path computes, because a signer that
    /// reports no end is refused rather than guessed. [`statement_exp`] is the same rule for a caller that already
    /// has an end.
    pub exp: u64,
    /// 16 random bytes; written base64url.
    pub jti: [u8; JTI_LEN],
    /// What started the run.
    pub src: Source,
    /// The person.
    pub sub: String,
    /// The token's client (`azp`, or `client_id` when there is none).
    pub azp: String,
    /// The thread id.
    pub thread: String,
    /// The agent as resolved.
    pub agent: String,
    /// The A2A ids of the message.
    pub a2a: A2aIds,
    /// `base64url(SHA-256(JCS(the A2A parts as sent)))`.
    pub content_sha256: String,
    /// The person's side, or `None` when there is no envelope (a web client, a schedule, a webhook).
    pub user: Option<UserClaims>,
}

impl Statement {
    /// The rule every statement obeys: `exp` after `iat`, and at most [`MAX_LIFETIME_SECS`] after it.
    fn lifetime(&self) -> Result<(), StatementError> {
        if self.exp <= self.iat || self.exp - self.iat > MAX_LIFETIME_SECS {
            Err(StatementError::Lifetime)
        } else {
            Ok(())
        }
    }

    /// The RFC 8785 bytes of this statement with `user`: **the one member list of the payload**, shared by both ways
    /// to attest.
    fn payload(&self, user: Value) -> AttestedPayload {
        AttestedPayload(canonical(&json!({
            "typ": STATEMENT_TYP,
            "aud": self.aud,
            "iat": self.iat,
            "exp": self.exp,
            "jti": URL_SAFE_NO_PAD.encode(self.jti),
            "src": self.src.as_str(),
            "sub": self.sub,
            "azp": self.azp,
            "thread": self.thread,
            "agent": self.agent,
            "a2a": { "contextId": self.a2a.context_id, "messageId": self.a2a.message_id },
            "content_sha256": self.content_sha256,
            "user": user,
        })))
    }

    /// Checks the statement and gives the payload that may be signed: the RFC 8785 JSON of its members with `typ`.
    ///
    /// With a `user`, the integrity rule runs against `received` ([`UserClaims::check_against`]), which must be
    /// there, and `envelope` — the bytes that `user` hashed — must be given and must be neither empty nor over
    /// [`MAX_ENVELOPE_LEN`](crate::MAX_ENVELOPE_LEN): a payload built from such a one is one no verifier could
    /// accept. Without a `user`, neither is looked at. **It never verifies the envelope's signature.**
    ///
    /// # Errors
    /// [`StatementError`]; nothing may be signed then.
    pub fn attest(
        &self,
        received: Option<&Received<'_>>,
        envelope: Option<&str>,
    ) -> Result<AttestedPayload, StatementError> {
        self.lifetime()?;
        if let Some(user) = &self.user {
            let received = received.ok_or(StatementError::Unbound)?;
            envelope_length(envelope.ok_or(StatementError::Envelope)?)?;
            user.check_against(received)?;
        }
        Ok(self.payload(self.user.as_ref().map_or(Value::Null, UserClaims::to_value)))
    }

    /// Attests a message whose original `content` and `forwardedProps` are **gone**, from the claims the intake
    /// computed and stored ([`StoredClaims`], ADR 0087's note of 2026-11-28, ANR-1429). The second way to attest, and
    /// the only one a send path has: the request the person's envelope covers is no longer in hand.
    ///
    /// # Why this is safe
    ///
    /// The hashes are not recomputed here — they cannot be — and they are trusted **from the database**, never from
    /// the request being sent. That trust rests on two things the intake did before the message was accepted:
    ///
    /// - it ran the presence check on a signing client's envelope ([`check_presence`](crate::check_presence)) and
    ///   refused the message with ADR 0087's `403` when it was missing or malformed; and
    /// - it computed every claim of `stored` from the request **as it arrived**, in the same call that read the
    ///   envelope ([`StoredClaims::from_request`]), so `content_sha256` and `props_sha256` are the person's message's
    ///   and nothing else.
    ///
    /// `stored` can be made no other way: its fields are private and its one constructor takes the request and the
    /// envelope. This method then **rechecks what the send path still knows** against it, so a stored claim that
    /// reached another thread, agent, message or envelope — a wrong row, a tampered database — is refused with
    /// [`StatementError::Stored`] rather than signed:
    ///
    /// - `thread`: the stored thread must be this statement's;
    /// - `agent`: the stored name as the person wrote it must be this statement's resolved agent, or one of **that
    ///   agent's** aliases (`sending.agent_aliases`, ADR 0049);
    /// - `msg`: when the send still knows the AG-UI message id (`sending.msg`), it must be the stored one;
    /// - `sub` and `azp`: the statement's must be the credential's kept at intake — a statement that falls back to
    ///   anything else (the owner key, an e-mail) is refused;
    /// - `env_sha256`: the `envelope` given here must hash to the one the claims were computed from, so a row that
    ///   reached another envelope is refused;
    /// - `user`: built here from `stored`, so `self.user` must be `None`.
    ///
    /// # What it does not recheck
    ///
    /// - **The envelope's signature.** It is never verified on this path: the verifier behind the gateway does that.
    /// - **`aud`.** It is the deployment's configured origin, kept at intake; this method does not know the
    ///   configuration.
    /// - **`content_sha256` and `props_sha256`.** They are trusted from storage, by construction.
    /// - **`msg` when `sending.msg` is `None`**, which is every delegation: the outbox row's id is the A2A message's,
    ///   never the AG-UI one.
    ///
    /// # Errors
    /// [`StatementError::Stored`] for a disagreement, [`StatementError::Envelope`] for an empty or over-long
    /// envelope, [`StatementError::Lifetime`] for an `exp` outside the rule. Nothing may be signed then.
    pub fn attest_from_stored(
        &self,
        stored: &StoredClaims,
        envelope: &str,
        sending: &Sending<'_>,
    ) -> Result<AttestedPayload, StatementError> {
        self.lifetime()?;
        if self.user.is_some() {
            return Err(StatementError::Stored(Field::User));
        }
        envelope_length(envelope)?;
        let same = |field: Field, same: bool| -> Result<(), StatementError> {
            if same {
                Ok(())
            } else {
                Err(StatementError::Stored(field))
            }
        };
        same(Field::Thread, stored.thread == self.thread)?;
        same(
            Field::Agent,
            stored.agent == self.agent || sending.agent_aliases.contains(&stored.agent.as_str()),
        )?;
        if let Some(msg) = sending.msg {
            same(Field::Msg, stored.msg == msg)?;
        }
        same(Field::Sub, stored.sub.as_deref() == Some(self.sub.as_str()))?;
        same(Field::Azp, stored.azp.as_deref() == Some(self.azp.as_str()))?;
        same(
            Field::Envelope,
            stored.env_sha256 == sha256_b64u(envelope.as_bytes()),
        )?;
        Ok(self.payload(stored.user().to_value()))
    }
}

/// Refuses an envelope no verifier could accept: empty, or longer than a compact JWS may be
/// ([`MAX_ENVELOPE_LEN`](crate::MAX_ENVELOPE_LEN)). The intake already refuses both
/// ([`check_presence`](crate::check_presence)); a statement built from one is the orchestrator's own mistake.
fn envelope_length(envelope: &str) -> Result<(), StatementError> {
    if envelope.is_empty() || envelope.len() > MAX_ENVELOPE_LEN {
        Err(StatementError::Envelope)
    } else {
        Ok(())
    }
}

/// A statement's payload that passed [`Statement::attest`]: the only thing a prompt signer signs. It cannot be made any
/// other way, so a statement the integrity rule refused cannot reach a signer.
///
/// `Debug` shows the length: the payload names the person.
#[derive(Clone, PartialEq, Eq)]
pub struct AttestedPayload(Vec<u8>);

impl AttestedPayload {
    /// The canonical JSON bytes.
    pub fn as_bytes(&self) -> &[u8] {
        &self.0
    }
}

impl fmt::Debug for AttestedPayload {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AttestedPayload")
            .field("len", &self.0.len())
            .finish()
    }
}
