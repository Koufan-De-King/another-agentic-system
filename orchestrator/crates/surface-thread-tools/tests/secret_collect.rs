//! `secret_collect` through the endpoint (ANR-644, the owner's ruling of 2026-11-22, row 114: *a
//! pasted key gets a format check and a test call before it is saved*, and agents get only a
//! reference): over real HTTP with the token the adapter mints, on the in-memory vault and a prover
//! the test drives.
//!
//! The three tests the card names are the first three, in the order the contract runs them, and each
//! one asserts the store **after** the refusal — never "the call said no" alone:
//!
//! * a malformed key is refused with the provider never asked and the vault untouched;
//! * a well-formed key the provider rejects is refused, with the provider asked exactly once and
//!   the vault untouched (the control: the next good key is version 1, so nothing was written);
//! * a good key is saved once, answers the reference, and the bytes are in no response and in no
//!   event.
#![allow(clippy::unwrap_used, clippy::expect_used, missing_docs)]

mod support;

use std::sync::Arc;

use jiff::Timestamp;
use orch_app::AskCall;
use orch_core::{AgentId, Caller, ThreadId, UserId};
use orch_ports::memory::{FixedClock, MemoryVault};
use orch_ports::testkit::key_prover::FakeKeyProver;
use orch_ports::{KeyProofError, SecretMaterial, SecretVersion, VaultName, VaultRef, VaultStore};
use orch_surface_thread_tools::{SECRET_COLLECT, SecretCollect, ThreadToolsConfig};
use serde_json::json;
use support::{ALICE, Harness, ask_token, call, connect, grant_token, keys, tool_names};

/// A key shaped like an OpenAI one, made up, and a sentinel: it must be in no answer and no event.
const OPENAI_KEY: &str = "sk-SENTINEL0f3a9c2e7b1d4f68a05c9e3b7d2f1a64";
/// Another provider's key, made up.
const ANTHROPIC_KEY: &str = "sk-ant-SENTINEL1b7e4c8d2a5f9036e1c7b4d8a2f50639";

fn clock() -> FixedClock {
    FixedClock::new(Timestamp::from_second(1_700_000_000).unwrap())
}

async fn harness(vault: &MemoryVault, prover: Arc<FakeKeyProver>) -> Harness {
    let vault = vault.clone();
    Harness::start_with(keys(), move |config: ThreadToolsConfig| {
        config.with_provider(SecretCollect::new(Arc::new(vault), prover))
    })
    .await
}

fn owner() -> UserId {
    UserId::new(ALICE)
}

/// The material the vault holds under `name` at `version`, or why it holds none.
async fn kept(
    vault: &MemoryVault,
    name: &str,
    version: u64,
) -> Result<SecretMaterial, orch_ports::VaultError> {
    let name = VaultName::parse(name).unwrap();
    let reference = VaultRef::new(name, SecretVersion::new(version));
    vault.get(&owner(), &reference).await
}

#[tokio::test]
async fn a_malformed_key_is_refused_before_the_provider_and_before_the_vault() {
    let vault = MemoryVault::new(clock());
    let prover = Arc::new(FakeKeyProver::accepting());
    let h = harness(&vault, Arc::clone(&prover)).await;
    let thread = h.thread("plain").await;
    let client = connect(&h.url(thread), &grant_token(thread, "plain")).await;

    for (provider, value) in [
        // not a key at all, and a bare prefix
        ("openai", "not-a-key"),
        ("openai", "sk-"),
        // a paste cut short, and a whole document
        ("github", "ghp_short"),
        ("openai", "sk-AbCdEf"),
        // another provider's key
        ("openai", ANTHROPIC_KEY),
        ("anthropic", OPENAI_KEY),
        ("github", OPENAI_KEY),
        // a value with white space in it, and nothing at all
        ("openai", "sk-AbCd EfGhIjKlMnOpQrStUvWxYz0123"),
        ("openai", ""),
    ] {
        let out = call(
            &client,
            SECRET_COLLECT,
            json!({"name": "prod key", "provider": provider, "value": value}),
        )
        .await;
        assert!(out.is_error, "{provider} {value:?}: {}", out.text);
        assert!(
            out.text.starts_with("key_malformed: "),
            "{provider} {value:?}: {}",
            out.text
        );
        // the refusal names the shape and never the value
        if value.len() > 3 {
            assert!(
                !out.text.contains(value),
                "the value is quoted back: {}",
                out.text
            );
        }
    }

    // a name the vault would refuse, and a provider that does not exist, are the arguments' fault
    for (tool_args, expected) in [
        (
            json!({"name": "a#b", "provider": "openai", "value": OPENAI_KEY}),
            "invalid: ",
        ),
        (
            json!({"name": "n", "provider": "open-ai", "value": OPENAI_KEY}),
            "invalid: ",
        ),
        (json!({"name": "n", "provider": "openai"}), "invalid: "),
        (
            json!({"name": "n", "provider": "openai", "value": OPENAI_KEY, "extra": true}),
            "invalid: ",
        ),
    ] {
        let out = call(&client, SECRET_COLLECT, tool_args).await;
        assert!(out.is_error, "{}", out.text);
        assert!(out.text.starts_with(expected), "{}", out.text);
        // the parser's own words are not passed on: they quote what could not be read
        assert!(!out.text.contains(OPENAI_KEY), "{}", out.text);
    }

    // the provider was never asked, and the vault holds nothing, at any version
    assert_eq!(prover.count(), 0, "a refused shape reached the provider");
    assert!(matches!(
        kept(&vault, "prod key", 1).await,
        Err(orch_ports::VaultError::UnknownName)
    ));
    assert!(kept(&vault, "n", 1).await.is_err(), "nothing was saved");
}

/// The decisive test of "a rejected key writes nothing": the provider refuses this one key, and the
/// **next** good key is version 1. Delete the `prove` call and let a rejected key reach the vault,
/// and the good key after it is version 2 — this fails.
#[tokio::test]
async fn a_well_formed_key_the_provider_rejects_is_refused_and_nothing_is_saved() {
    let vault = MemoryVault::new(clock());
    let prover = Arc::new(FakeKeyProver::new(|_, key| {
        if key.expose() == OPENAI_KEY.as_bytes() {
            Err(KeyProofError::Rejected)
        } else {
            Ok(())
        }
    }));
    let h = harness(&vault, Arc::clone(&prover)).await;
    let thread = h.thread("plain").await;
    let client = connect(&h.url(thread), &grant_token(thread, "plain")).await;

    let refused = call(
        &client,
        SECRET_COLLECT,
        json!({"name": "prod key", "provider": "openai", "value": OPENAI_KEY}),
    )
    .await;
    assert!(refused.is_error, "{}", refused.text);
    assert!(
        refused.text.starts_with("key_rejected: "),
        "{}",
        refused.text
    );
    assert!(
        refused.text.contains("Nothing was saved"),
        "{}",
        refused.text
    );
    assert!(!refused.text.contains(OPENAI_KEY), "the key is quoted back");
    // the provider was asked exactly once, with that key
    assert_eq!(prover.count(), 1);
    let calls = prover.calls();
    assert_eq!(calls[0].len, OPENAI_KEY.len());
    // and the vault is untouched: no version at all
    assert!(matches!(
        kept(&vault, "prod key", 1).await,
        Err(orch_ports::VaultError::UnknownName)
    ));

    // the control: the next key the provider accepts is version 1, so the rejected one wrote nothing
    let saved = call(
        &client,
        SECRET_COLLECT,
        json!({"name": "prod key", "provider": "anthropic", "value": ANTHROPIC_KEY}),
    )
    .await;
    assert!(!saved.is_error, "{}", saved.text);
    assert_eq!(saved.value["version"], json!(1));
}

#[tokio::test]
async fn a_good_key_is_saved_once_and_the_answer_is_a_reference() {
    let vault = MemoryVault::new(clock());
    let prover = Arc::new(FakeKeyProver::accepting());
    let h = harness(&vault, Arc::clone(&prover)).await;
    let thread = h.thread("plain").await;
    let client = connect(&h.url(thread), &grant_token(thread, "plain")).await;
    let events_before = h.events(thread).await.len();

    let saved = call(
        &client,
        SECRET_COLLECT,
        json!({"name": "prod key", "provider": "openai", "value": OPENAI_KEY}),
    )
    .await;
    assert!(!saved.is_error, "{}", saved.text);
    assert_eq!(
        saved.value,
        json!({"name": "prod key", "version": 1, "where": "vault:prod key#v1"})
    );
    // the same JSON as text, and no key in either
    assert_eq!(saved.text, saved.value.to_string());
    assert!(!saved.text.contains(OPENAI_KEY), "the key is in the answer");
    // proved once, and saved once
    assert_eq!(prover.count(), 1);
    let held = kept(&vault, "prod key", 1).await.expect("the key was kept");
    assert_eq!(held.expose(), OPENAI_KEY.as_bytes());

    // a second call is a second version: the first call wrote once
    let again = call(
        &client,
        SECRET_COLLECT,
        json!({"name": "prod key", "provider": "openai", "value": OPENAI_KEY}),
    )
    .await;
    assert!(!again.is_error, "{}", again.text);
    assert_eq!(again.value["version"], json!(2));
    assert_eq!(again.value["where"], json!("vault:prod key#v2"));

    // no event of the thread was written, and no event holds the key
    let events = h.events(thread).await;
    assert_eq!(events.len(), events_before, "a tool wrote an event");
    let log = serde_json::to_string(&events).unwrap();
    assert!(!log.contains(OPENAI_KEY), "the key is in the event log");
}

#[tokio::test]
async fn the_tool_is_listed_to_the_addressed_agent_only_and_refused_before_the_arguments() {
    let vault = MemoryVault::new(clock());
    let prover = Arc::new(FakeKeyProver::accepting());
    let h = harness(&vault, Arc::clone(&prover)).await;

    // the addressed agent: listed after the built-ins, with object schemas
    let thread = h.thread("plain").await;
    let client = connect(&h.url(thread), &grant_token(thread, "plain")).await;
    let names = tool_names(&client).await;
    assert_eq!(
        names,
        ["get_ui_catalog", "turn_output", SECRET_COLLECT],
        "{names:?}"
    );
    for tool in client.list_all_tools().await.unwrap() {
        if tool.name == SECRET_COLLECT {
            assert_eq!(tool.input_schema.get("type"), Some(&json!("object")));
            assert!(tool.output_schema.is_some());
        }
    }
    assert_eq!(prover.count(), 0, "listing never reaches the provider");

    // an asked agent: offered none, and a call by name is refused before the arguments are read
    let thread = h.asking_thread("plain", "slow", &["coder"]).await;
    h.app
        .ask(AskCall {
            thread,
            job: 1,
            caller: Caller::Main,
            asker: AgentId::new("plain"),
            agent: AgentId::new("coder"),
            text: "slow work".to_owned(),
            call_id: Some("c1".to_owned()),
            parent_step: None,
            timeout: None,
        })
        .await
        .unwrap();
    let asked: ThreadId = thread;
    let coder = connect(&h.url(asked), &ask_token(asked, 1, "coder", 1)).await;
    let names = tool_names(&coder).await;
    assert!(
        !names.iter().any(|n| n == SECRET_COLLECT),
        "an asked agent is offered the tool: {names:?}"
    );
    for args in [
        json!({"name": "prod key", "provider": "openai", "value": OPENAI_KEY}),
        // not even a malformed call: the caller is refused first
        json!({}),
    ] {
        let out = call(&coder, SECRET_COLLECT, args).await;
        assert!(out.is_error, "{}", out.text);
        assert!(out.text.starts_with("not_main_caller: "), "{}", out.text);
    }
    assert_eq!(prover.count(), 0, "an asked agent reached the provider");
    assert!(
        kept(&vault, "prod key", 1).await.is_err(),
        "nothing was saved"
    );
}
