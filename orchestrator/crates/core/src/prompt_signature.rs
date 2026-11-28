//! The person's prompt signature (ADR 0087) as the core carries it: [`SignedPrompt`], the one type
//! of the whole path from intake to the agent's request, made of the envelope
//! ([`PromptSignature`]), the claims the intake computed ([`StoredClaims`]) and what started the run
//! ([`Source`]).

use std::fmt;

use serde::{Deserialize, Serialize};

pub use orch_prompt_statement::{Source, StoredClaims};

/// The person's prompt signature (ADR 0087, decision 2): the compact JWS their app sent, kept
/// **byte for byte** and never decoded here. It is a credential-shaped string, so `Debug` shows its
/// **length** and never its value: every type that carries it ([`Input`](crate::Input),
/// [`Command`](crate::Command), [`Job`](crate::Job), an outbox row) derives `Debug`, and none of
/// them may put it in a log line. There is no `Display`.
///
/// It serialises as the plain string. Serialising is not redaction: whoever hands a job to a person
/// takes the [`SignedPrompt`] out first.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct PromptSignature(String);

impl PromptSignature {
    /// The bytes as they were received.
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The bytes as they were received, owned.
    pub fn into_string(self) -> String {
        self.0
    }
}

impl From<String> for PromptSignature {
    fn from(received: String) -> Self {
        Self(received)
    }
}

impl fmt::Debug for PromptSignature {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(&Length(&self.0), f)
    }
}

/// A string as `Debug` shows it here: how long it is, never what it says.
struct Length<'a>(&'a str);

impl fmt::Debug for Length<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "<{} bytes>", self.0.len())
    }
}

/// A person's signed prompt (ADR 0087): the envelope their app sent, the claims the intake computed
/// beside it and what started the run. **One value** goes from intake through the input, the command,
/// the outbox row, the job ledger of a Stop & send and the agent's request, so that a member added
/// later is one change.
///
/// It is not conversation content: no event, frame, step or export holds it. `Debug` shows lengths
/// and never a value.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SignedPrompt {
    /// The compact JWS, byte for byte.
    pub envelope: PromptSignature,
    /// What a verifier needs beside the envelope to rebuild what was signed, computed **at intake**
    /// ([`StoredClaims::from_request`]). **Optional as a whole.** A run (a message or a resumed
    /// answer, a fork made by one included) fills it. A helper-session start and a REST fork or edit
    /// have none, because the contract does not yet say what they sign, so they are signed and
    /// **not verifiable** (ADR 0087). A deployment that configures no public origin keeps none
    /// either.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub claims: Option<StoredClaims>,
    /// What started the run the statement is for (ADR 0087's `src`), as the route that took the
    /// message knows it: `chat` and `resume` today — `chat` also for the API's fork, edit and
    /// helper-session start, which the contract does not yet give a source of their own — and `mcp`,
    /// `schedule` or `webhook` when a route starts to name them. It is an **input to the statement**,
    /// not something the person signed, and it is kept with the prompt so the send path never has to
    /// guess it.
    ///
    /// `None` for a prompt stored before the member existed: no statement can be built for it, which
    /// fails closed rather than guessing a source.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub src: Option<Source>,
}

impl SignedPrompt {
    /// An envelope with no claims, and the source the route knows: all that a route which cannot say
    /// what was signed may hold.
    pub fn envelope_only(received: impl Into<PromptSignature>, src: Source) -> Self {
        Self {
            envelope: received.into(),
            claims: None,
            src: Some(src),
        }
    }
}
