//! The providers a person may paste a key for, the shape of a key of each, and the port that proves
//! one **once** against its provider before the vault keeps it (ADR 0083, decision row 114 of
//! 2026-11-22: *a pasted key gets a format check and a test call before it is saved*, and an agent
//! gets only a reference; ANR-644).
//!
//! Two checks stand between a pasted string and a version in the vault, in this order, and both must
//! pass before [`VaultStore::put`](crate::VaultStore::put) is called:
//!
//! 1. **The shape**, here, in one place for every caller ([`check_format`]): no network, no store,
//!    nothing written. It refuses a value that is not shaped like a key of the provider it is
//!    offered for — a paste cut short, a whole document, a key of another provider.
//! 2. **The proof**, through [`KeyProver`]: one call to the provider, with the key, whose answer is
//!    the provider's own. A key the provider refuses is never saved.
//!
//! # What the shape check is, and is not
//!
//! It is a **cheap refusal of the obvious mistake**, not a proof: the prefixes and lengths below are
//! what each provider's keys look like today, and a key that passes is still only a candidate until
//! [`KeyProver::prove`] says otherwise. A provider that changes its key format makes the check
//! refuse a good key — an annoyance its person can work around by naming a provider whose shape it
//! has — and never the other way round: a shape check that passes a bad key is caught by the proof.
//!
//! Nothing here quotes the value it refused: a reason names the shape, never the bytes, so a
//! refusal is safe in a response, a step and a log line.

use std::future::Future;

use orch_core::{BoxError, Classify, ErrorClass};

use crate::secrets::SecretMaterial;

/// The most bytes of a pasted key: 4096, far more than any provider issues and little enough that a
/// person who pastes a file by mistake is told so before anything is asked or written.
pub const MAX_KEY_BYTES: usize = 4096;

/// A provider a person may paste a key for. A closed set: adding one is a change here, its shape
/// below, and the contract of the tool that takes it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[non_exhaustive]
pub enum KeyProvider {
    /// An Anthropic API key (`sk-ant-…`).
    Anthropic,
    /// A GitHub token: a personal one (`ghp_…`), one for an OAuth app (`gho_…`), a user-to-server
    /// one (`ghu_…`), a server-to-server one (`ghs_…`), a refresh one (`ghr_…`) or a fine-grained
    /// personal access token (`github_pat_…`).
    GitHub,
    /// An OpenAI API key, project and organisation keys included (`sk-…`, `sk-proj-…`, `sk-org-…`).
    OpenAi,
}

/// The shape of a key of one provider: the prefixes it starts with, its length and the characters
/// after the prefix.
struct Shape {
    prefixes: &'static [&'static str],
    min: usize,
    max: usize,
    /// What the characters after the prefix may be.
    after: fn(char) -> bool,
}

/// The characters of an OpenAI or an Anthropic key after its prefix.
fn base64urlish(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '-' || c == '_'
}

/// The characters of a GitHub token after its prefix.
fn github_chars(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

impl KeyProvider {
    /// Every provider, in a fixed order (the order a listing or a message names them in).
    pub const ALL: [KeyProvider; 3] = [
        KeyProvider::Anthropic,
        KeyProvider::GitHub,
        KeyProvider::OpenAi,
    ];

    /// The provider's id in the contract, its configuration and a tool's argument.
    pub const fn id(self) -> &'static str {
        match self {
            KeyProvider::Anthropic => "anthropic",
            KeyProvider::GitHub => "github",
            KeyProvider::OpenAi => "openai",
        }
    }

    /// Reads an id. Exact, lower case: an id is a token of the contract, not a name a person typed.
    pub fn parse(text: &str) -> Option<Self> {
        KeyProvider::ALL.into_iter().find(|p| p.id() == text)
    }

    /// The ids of every provider, as one sentence a refusal can name.
    pub fn ids() -> String {
        KeyProvider::ALL
            .iter()
            .map(|p| p.id())
            .collect::<Vec<_>>()
            .join(", ")
    }

    fn shape(self) -> Shape {
        match self {
            KeyProvider::Anthropic => Shape {
                prefixes: &["sk-ant-"],
                min: 20,
                max: 200,
                after: base64urlish,
            },
            KeyProvider::GitHub => Shape {
                prefixes: &["ghp_", "gho_", "ghu_", "ghs_", "ghr_", "github_pat_"],
                min: 20,
                max: 255,
                after: github_chars,
            },
            KeyProvider::OpenAi => Shape {
                prefixes: &["sk-"],
                min: 20,
                max: 200,
                after: base64urlish,
            },
        }
    }
}

impl std::fmt::Display for KeyProvider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.id())
    }
}

/// Why a value is not shaped like a key of the provider it was offered for.
///
/// It names the provider and what is wrong with the shape — never the value, not a prefix of it and
/// not its length. The sender's mistake: the same value never becomes a key of that provider.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("not shaped like a key {provider} issues: {reason}")]
pub struct KeyFormatError {
    /// The provider the value was offered for.
    pub provider: KeyProvider,
    /// What is wrong with the shape: a sentence that quotes no part of the value.
    pub reason: &'static str,
}

impl Classify for KeyFormatError {
    fn class(&self) -> ErrorClass {
        ErrorClass::Invalid
    }
}

/// Whether `key` is shaped like a key of `provider`. Pure, cheap, and **not** a proof: see the
/// module's docs.
///
/// The value is taken as it is (the caller trims the white space a paste carries); nothing is
/// written, nothing is asked.
///
/// # Errors
/// [`KeyFormatError`] for a value of another provider, a paste cut short, a value over
/// [`MAX_KEY_BYTES`] or one that is not text.
pub fn check_format(provider: KeyProvider, key: &str) -> Result<(), KeyFormatError> {
    let shape = provider.shape();
    let refuse = |reason: &'static str| Err(KeyFormatError { provider, reason });
    if key.len() > MAX_KEY_BYTES {
        return refuse("it is longer than 4096 bytes");
    }
    if key.is_empty() {
        return refuse("it is empty");
    }
    if key.chars().any(char::is_whitespace) {
        return refuse("it holds white space");
    }
    // A key of another provider is not this provider's, and the **longest** matching prefix
    // decides: `sk-ant-…` is Anthropic's even though OpenAI's `sk-` also matches it (ANR-644's
    // first done-when, found by running the test rather than by reading the rule).
    let longest = KeyProvider::ALL
        .iter()
        .flat_map(|p| p.shape().prefixes.iter().map(move |prefix| (*p, *prefix)))
        .filter(|(_, prefix)| key.starts_with(*prefix))
        .max_by_key(|(_, prefix)| prefix.len());
    if let Some((owner, _)) = longest {
        if owner != provider {
            return refuse("it is shaped like a key of another provider");
        }
    }
    let Some(rest) = shape
        .prefixes
        .iter()
        .find_map(|prefix| key.strip_prefix(*prefix))
    else {
        return refuse("it does not start with the prefix this provider issues");
    };
    if key.len() < shape.min {
        return refuse("it is shorter than a key of this provider");
    }
    if key.len() > shape.max {
        return refuse("it is longer than a key of this provider");
    }
    if !rest.chars().all(shape.after) {
        return refuse("it holds a character a key of this provider does not");
    }
    Ok(())
}

/// Why a key was not proved against its provider.
///
/// Neither variant holds the key, and a `detail` is plain text about what was attempted.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum KeyProofError {
    /// The provider answered that the key is not one of its own, or is no longer valid (an HTTP
    /// 401 or 403). The person's mistake: nothing is saved and the same key never works.
    #[error("the provider did not accept the key")]
    Rejected,
    /// The provider could not be asked, or answered something that is not a verdict about the key
    /// (a 5xx, a timeout, a redirect, a body that is not the provider's). Nothing is saved; asking
    /// again can help.
    #[error("the provider could not be asked: {detail}")]
    Unavailable {
        /// What was attempted, without the key, a URL or a body.
        detail: String,
        /// The lower error.
        #[source]
        source: Option<BoxError>,
    },
}

impl KeyProofError {
    /// The provider could not be asked.
    pub fn unavailable(detail: impl Into<String>) -> Self {
        KeyProofError::Unavailable {
            detail: detail.into(),
            source: None,
        }
    }
}

impl Classify for KeyProofError {
    fn class(&self) -> ErrorClass {
        match self {
            KeyProofError::Rejected => ErrorClass::Invalid,
            KeyProofError::Unavailable { .. } => ErrorClass::Transient,
        }
    }
}

/// Proves a key **once** against the provider it is for, before the vault keeps it.
///
/// An implementation makes one call to the provider, with the key and nothing of the orchestrator's
/// own, and answers what the provider said: [`KeyProofError::Rejected`] when the provider refused
/// the key, [`KeyProofError::Unavailable`] when it could not be asked. It reads the material only to
/// make that call: it keeps no copy, writes nothing, and puts neither the key nor a prefix of it in
/// an error, a log line or a `Debug`.
///
/// The call is the *only* thing between a shape check and a write, so it must be cheap for the
/// provider (a read that names the key's owner: `GET /v1/models` for an OpenAI-compatible server,
/// `GET /user` for GitHub) and it must not create anything.
pub trait KeyProver: Send + Sync + 'static {
    /// Asks `provider` whether `key` is one of its own.
    ///
    /// # Errors
    /// [`KeyProofError`]; its class says whether asking again can help.
    fn prove(
        &self,
        provider: KeyProvider,
        key: &SecretMaterial,
    ) -> impl Future<Output = Result<(), KeyProofError>> + Send;
}

/// The prover of a deployment that proves nothing: every call is [`KeyProofError::Unavailable`]
/// with a sentence that says why and holds no key. Fail closed: a tool over it refuses every key
/// rather than saving one unproved. The model is [`NoSecrets`](crate::NoSecrets).
#[derive(Debug, Clone, Copy, Default)]
pub struct NoKeyProver;

impl KeyProver for NoKeyProver {
    async fn prove(
        &self,
        _provider: KeyProvider,
        _key: &SecretMaterial,
    ) -> Result<(), KeyProofError> {
        Err(KeyProofError::unavailable(
            "no provider proof is configured for this deployment",
        ))
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    /// A well-shaped key of each provider, made up.
    const ANTHROPIC: &str = "sk-ant-api03-AbCdEfGhIjKlMnOpQrStUvWxYz0123456789";
    const GITHUB: &str = "ghp_AbCdEfGhIjKlMnOpQrStUvWxYz0123456789";
    const GITHUB_PAT: &str = "github_pat_11ABCDEFG0123456789_abcdefghijklmnopqrstuvwxyz";
    const OPENAI: &str = "sk-AbCdEfGhIjKlMnOpQrStUvWxYz0123456789";
    const OPENAI_PROJECT: &str = "sk-proj-AbCdEfGhIjKlMnOpQrStUvWxYz0123456789";

    #[test]
    fn every_provider_reads_back_from_its_id_and_no_other_spelling() {
        for provider in KeyProvider::ALL {
            assert_eq!(KeyProvider::parse(provider.id()), Some(provider));
            assert_eq!(provider.to_string(), provider.id());
        }
        for bad in ["", "OpenAI", "open-ai", "openai ", "github ", "anthropic\n"] {
            assert_eq!(KeyProvider::parse(bad), None, "{bad:?}");
        }
        assert_eq!(KeyProvider::ids(), "anthropic, github, openai");
    }

    #[test]
    fn the_shape_of_each_provider_is_accepted() {
        for (provider, key) in [
            (KeyProvider::Anthropic, ANTHROPIC),
            (KeyProvider::GitHub, GITHUB),
            (KeyProvider::GitHub, GITHUB_PAT),
            (KeyProvider::OpenAi, OPENAI),
            (KeyProvider::OpenAi, OPENAI_PROJECT),
        ] {
            assert_eq!(check_format(provider, key), Ok(()), "{provider} {key}");
        }
    }

    #[test]
    fn another_providers_key_cut_short_white_space_and_non_text_are_refused() {
        for (provider, key) in [
            // another provider's key
            (KeyProvider::OpenAi, ANTHROPIC),
            (KeyProvider::Anthropic, OPENAI),
            (KeyProvider::GitHub, OPENAI),
            (KeyProvider::OpenAi, GITHUB),
            // a paste cut short, and a bare prefix
            (KeyProvider::OpenAi, "sk-"),
            (KeyProvider::OpenAi, "sk-AbCdEf"),
            (KeyProvider::GitHub, "ghp_short"),
            // a whole document, and a value with white space in it
            (KeyProvider::OpenAi, "sk-AbCd EfGhIjKlMnOpQrStUvWxYz0123"),
            (KeyProvider::OpenAi, "sk-AbCdEfGhIjKlMnOpQrStUvWxYz0123\n"),
            // a character the provider does not issue
            (KeyProvider::OpenAi, "sk-AbCdEfGhIjKlMnOpQrStUvWxYz.012345"),
            (KeyProvider::GitHub, "ghp_AbCdEfGhIjKlMnOpQrStUvWxYz-012345"),
            // empty
            (KeyProvider::OpenAi, ""),
        ] {
            let error = check_format(provider, key).expect_err(key);
            assert_eq!(error.provider, provider);
            assert!(!error.reason.is_empty());
            // the reason quotes no part of the value
            assert!(!error.reason.contains("sk-"), "{}", error.reason);
            assert!(!error.reason.contains("ghp_"), "{}", error.reason);
        }
    }

    #[test]
    fn a_value_over_the_bound_is_refused_before_it_is_looked_at() {
        let long = format!("sk-{}", "a".repeat(MAX_KEY_BYTES));
        assert_eq!(
            check_format(KeyProvider::OpenAi, &long).unwrap_err().reason,
            "it is longer than 4096 bytes"
        );
        let github = format!("ghp_{}", "a".repeat(260));
        assert!(check_format(KeyProvider::GitHub, &github).is_err());
    }

    #[test]
    fn a_refused_shape_is_the_senders_mistake_and_an_unasked_provider_is_transient() {
        let error = check_format(KeyProvider::OpenAi, "nope").unwrap_err();
        assert_eq!(error.class(), ErrorClass::Invalid);
        assert_eq!(KeyProofError::Rejected.class(), ErrorClass::Invalid);
        assert_eq!(
            KeyProofError::unavailable("down").class(),
            ErrorClass::Transient
        );
    }

    #[test]
    fn no_prover_refuses_and_holds_no_key() {
        let key = SecretMaterial::new(b"sk-AbCdEfGhIjKlMnOpQrStUvWxYz0123456789").unwrap();
        let error = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap()
            .block_on(NoKeyProver.prove(KeyProvider::OpenAi, &key))
            .unwrap_err();
        assert_eq!(error.class(), ErrorClass::Transient);
        assert!(!error.to_string().contains("sk-"), "{error}");
    }
}
