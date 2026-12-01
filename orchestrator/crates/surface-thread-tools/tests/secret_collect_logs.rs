//! The key a person pasted is in the vault and **nowhere else** (ANR-644: "the key's bytes are in no
//! response, log or event"). A test of its own, in its own process: the logs are captured with a
//! subscriber set for the test, at every level, under the filter the binary builds for
//! `RUST_LOG=trace` (`orch_log_filter`), and a process that ran other tests at the same time would
//! give the callsites another interest. The runtime is the current-thread one, so the router, the
//! endpoint and the tool all log through the subscriber of the test.
//!
//! Three keys are sent: one the tool keeps, one that is malformed, one the provider refuses. A canary
//! shows that the capture would find a key if one were logged, and the vault is read to show that
//! the kept one really is held — a search of the outputs that finds nothing proves little unless the
//! key exists.
#![allow(clippy::unwrap_used, clippy::expect_used, missing_docs)]

mod support;

use orch_cell::Cell;
use std::sync::Arc;

use jiff::Timestamp;
use orch_core::UserId;
use orch_ports::memory::{FixedClock, MemoryVault};
use orch_ports::testkit::key_prover::FakeKeyProver;
use orch_ports::{KeyProofError, SecretVersion, VaultName, VaultRef, VaultStore};
use orch_surface_thread_tools::{SECRET_COLLECT, SecretCollect, ThreadToolsConfig};
use serde_json::json;
use support::{ALICE, Harness, call, connect, grant_token, keys};
use tracing_subscriber::fmt::format::FmtSpan;

/// Kept by the vault.
const KEPT: &str = "sk-SENTINEL-kept-5c0e91d7a2b4f68e";
/// Refused by the shape check.
const MALFORMED: &str = "SENTINEL-malformed-93b4f10c68";
/// Refused by the provider.
const REJECTED: &str = "sk-SENTINEL-rejected-e72a5d1b04";

#[derive(Clone, Default)]
struct Captured(Arc<Cell<Vec<u8>>>);

impl Captured {
    fn text(&self) -> String {
        String::from_utf8(self.0.with(|state| state.clone())).unwrap()
    }
}

impl std::io::Write for Captured {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.with(|state| state.extend_from_slice(buf));
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for Captured {
    type Writer = Captured;

    fn make_writer(&'a self) -> Self::Writer {
        self.clone()
    }
}

#[tokio::test]
async fn a_kept_key_is_in_the_vault_and_in_no_response_and_no_log() {
    let captured = Captured::default();
    let subscriber = tracing_subscriber::fmt()
        .with_env_filter(orch_log_filter::env_filter(Some("trace")))
        .with_span_events(FmtSpan::FULL)
        .with_writer(captured.clone())
        .with_ansi(false)
        .finish();
    let _guard = tracing::subscriber::set_default(subscriber);
    // a canary: the capture finds a key if one is logged
    tracing::info!(canary = KEPT, "the canary");

    let clock = FixedClock::new(Timestamp::from_second(1_700_000_000).unwrap());
    let vault = MemoryVault::new(clock);
    let prover = Arc::new(FakeKeyProver::new(|_, key| {
        if key.expose() == REJECTED.as_bytes() {
            Err(KeyProofError::Rejected)
        } else {
            Ok(())
        }
    }));
    let kept_vault = vault.clone();
    let h = Harness::start_with(keys(), move |config: ThreadToolsConfig| {
        config.with_provider(SecretCollect::new(
            Arc::new(kept_vault),
            Arc::clone(&prover),
        ))
    })
    .await;
    let thread = h.thread("plain").await;
    let client = connect(&h.url(thread), &grant_token(thread, "plain")).await;

    // what the agent saw
    let mut seen = String::new();
    for (name, provider, value) in [
        ("prod key", "openai", KEPT),
        ("bad paste", "openai", MALFORMED),
        ("revoked key", "openai", REJECTED),
    ] {
        let out = call(
            &client,
            SECRET_COLLECT,
            json!({"name": name, "provider": provider, "value": value}),
        )
        .await;
        seen.push_str(&format!("{out:?}\n"));
    }
    // the control: the first was really kept, so a search that finds nothing elsewhere means
    // something
    let owner = UserId::new(ALICE);
    let reference = VaultRef::new(VaultName::parse("prod key").unwrap(), SecretVersion::new(1));
    let material = vault
        .get(&owner, &reference)
        .await
        .expect("the key is kept");
    assert_eq!(material.expose(), KEPT.as_bytes());
    // and the two refused ones were not
    for name in ["bad paste", "revoked key"] {
        let reference = VaultRef::new(VaultName::parse(name).unwrap(), SecretVersion::new(1));
        assert!(
            vault.get(&owner, &reference).await.is_err(),
            "{name} was kept"
        );
    }

    // nothing the agent saw holds a key
    for key in [KEPT, MALFORMED, REJECTED] {
        assert!(!seen.contains(key), "{key} is in what the agent saw");
    }
    // the logs hold the canary, and no key at any level of any crate
    let logs = captured.text();
    assert!(
        logs.contains("the canary"),
        "the capture does not see what is logged"
    );
    for key in [KEPT, MALFORMED, REJECTED] {
        let occurrences = logs.matches(key).count();
        let expected = usize::from(key == KEPT); // the canary line
        assert_eq!(
            occurrences, expected,
            "{key} is in the logs {occurrences} times"
        );
    }
}
