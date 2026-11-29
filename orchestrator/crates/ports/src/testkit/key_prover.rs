//! A [`KeyProver`] a test drives: it answers a verdict the test chose and **records every call** it
//! was given, so a test can show that a refusal happened before the provider was asked, and that a
//! good key was proved exactly once.
//!
//! It keeps the provider and the **length** of the key, never the bytes: a test asserts that the
//! material reached the vault, not that the double held it.

use std::sync::{Mutex, MutexGuard, PoisonError};

use crate::{KeyProofError, KeyProver, KeyProvider, SecretMaterial};

/// One call the fake was given.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProvedCall {
    /// The provider it was for.
    pub provider: KeyProvider,
    /// How many bytes the key had (never the bytes).
    pub len: usize,
}

/// What the fake answers, for every key it is asked about.
type Verdict = Box<dyn Fn(KeyProvider, &SecretMaterial) -> Result<(), KeyProofError> + Send + Sync>;

/// A [`KeyProver`] whose verdict the test chose.
pub struct FakeKeyProver {
    calls: Mutex<Vec<ProvedCall>>,
    verdict: Verdict,
}

impl std::fmt::Debug for FakeKeyProver {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FakeKeyProver")
            .field("calls", &self.calls().len())
            .finish_non_exhaustive()
    }
}

impl FakeKeyProver {
    /// A prover that answers whatever `verdict` says, for every key.
    pub fn new(
        verdict: impl Fn(KeyProvider, &SecretMaterial) -> Result<(), KeyProofError>
        + Send
        + Sync
        + 'static,
    ) -> Self {
        FakeKeyProver {
            calls: Mutex::new(Vec::new()),
            verdict: Box::new(verdict),
        }
    }

    /// A prover that accepts every key it is asked about.
    pub fn accepting() -> Self {
        FakeKeyProver::new(|_, _| Ok(()))
    }

    /// A prover whose provider refuses every key ([`KeyProofError::Rejected`]).
    pub fn rejecting() -> Self {
        FakeKeyProver::new(|_, _| Err(KeyProofError::Rejected))
    }

    /// A prover whose provider cannot be reached ([`KeyProofError::Unavailable`]).
    pub fn unavailable() -> Self {
        FakeKeyProver::new(|_, _| Err(KeyProofError::unavailable("the provider is down")))
    }

    /// Every call it was given, oldest first.
    pub fn calls(&self) -> Vec<ProvedCall> {
        self.recorded().clone()
    }

    /// How many calls it was given.
    pub fn count(&self) -> usize {
        self.recorded().len()
    }

    fn recorded(&self) -> MutexGuard<'_, Vec<ProvedCall>> {
        self.calls.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl KeyProver for FakeKeyProver {
    async fn prove(
        &self,
        provider: KeyProvider,
        key: &SecretMaterial,
    ) -> Result<(), KeyProofError> {
        self.recorded().push(ProvedCall {
            provider,
            len: key.len(),
        });
        (self.verdict)(provider, key)
    }
}
