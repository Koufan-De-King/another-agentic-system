//! `prompt-statement/v1` (ADR 0087, the cloud path; adam-rs ADR 0077): the statement is built and
//! signed at send time, from the parts the adapter sends, and only when the live card lists the
//! exact URI. A deployment with no signer signs nothing and every message is today's.
#![allow(clippy::unwrap_used, clippy::expect_used, missing_docs)]

use orch_cell::Cell;
use std::future::Future;
use std::sync::Arc;

use futures::StreamExt;
use orch_agent_a2a::{A2aAgentClient, A2aConfig};
use orch_core::{Classify, PROMPT_STATEMENT_EXTENSION, STEER_EXTENSION};
use orch_ports::{
    AgentClient, AgentEndpoint, AttestedPayload, PromptRequest, PromptSigner, PromptSource,
    SendContent, SendRequest, SignedStatement, SignerError, SignerState,
};
use orch_prompt_statement::hash_of;
use orch_testsupport::{FakeAgent, FakeAgentOptions};
use serde_json::Value;

/// The payloads a [`RecordingSigner`] was given.
type Payloads = Arc<Cell<Vec<Vec<u8>>>>;

/// A signer that records each payload it is given and answers a fixed, well-formed compact JWS.
/// The payload names the person, so it is kept only for the test to read.
struct RecordingSigner {
    payloads: Payloads,
}

impl RecordingSigner {
    fn new() -> (Arc<Self>, Payloads) {
        let payloads = Arc::new(Cell::new(Vec::new()));
        (
            Arc::new(RecordingSigner {
                payloads: Arc::clone(&payloads),
            }),
            payloads,
        )
    }
}

impl PromptSigner for RecordingSigner {
    fn sign(
        &self,
        payload: &AttestedPayload,
    ) -> impl Future<Output = Result<SignedStatement, SignerError>> + Send {
        let payload = payload.as_bytes().to_vec();
        let log = Arc::clone(&self.payloads);
        async move {
            log.with(|state| state.push(payload));
            Ok(SignedStatement::new("aGVhZA.cGF5bG9hZA.c2ln".to_owned()))
        }
    }

    fn state(&self) -> SignerState {
        SignerState::Ready
    }

    fn not_after(&self) -> Option<orch_core::Timestamp> {
        orch_core::Timestamp::from_second(orch_core::Timestamp::now().as_second() + 3600).ok()
    }
}

fn client() -> A2aAgentClient {
    A2aAgentClient::new(A2aConfig {
        use_system_proxy: false,
        ..A2aConfig::default()
    })
    .unwrap()
}

fn signed<S: PromptSigner>(signer: Arc<S>, aud: &str) -> A2aAgentClient {
    client()
        .with_prompt_signer(Some(signer))
        .with_statement_aud(aud.to_owned())
}

/// A fake agent whose card lists `prompt-statement/v1` when `offered`.
async fn agent(offered: bool) -> FakeAgent {
    FakeAgent::spawn(FakeAgentOptions {
        card_extensions: if offered {
            vec![(PROMPT_STATEMENT_EXTENSION.to_owned(), Value::Null)]
        } else {
            Vec::new()
        },
        ..FakeAgentOptions::default()
    })
    .await
}

fn prompt() -> PromptRequest {
    PromptRequest {
        thread: "thread-1".to_owned(),
        sub: "alice@example.com".to_owned(),
        azp: "another-direct".to_owned(),
        src: PromptSource::Chat,
    }
}

fn request(ep: &AgentEndpoint, envelope: Option<&str>) -> SendRequest {
    SendRequest {
        endpoint: ep.clone(),
        message_id: "msg-1".to_owned(),
        context_id: Some("ctx-1".to_owned()),
        task_id: None,
        reference_task_ids: Vec::new(),
        content: SendContent::Text("echo hi".to_owned()),
        attachments: Vec::new(),
        release: None,
        ui_catalog: None,
        thread_tools: None,
        history: None,
        steer: false,
        mentions: Vec::new(),
        tier: None,
        tier_cap: None,
        locale: None,
        pick: None,
        signed_prompt: envelope.map(|e| orch_core::SignedPrompt::envelope_only(e.to_owned())),
        prompt: Some(prompt()),
    }
}

/// Sends `req` and drains the stream, so that the agent's journal is complete.
async fn send(client: &A2aAgentClient, req: SendRequest) {
    let mut stream = client.send_stream(req).await.unwrap();
    while let Some(item) = stream.next().await {
        item.unwrap();
    }
}

#[tokio::test]
async fn a_signing_client_gets_a_statement_of_the_requests_parts() {
    let (signer, payloads) = RecordingSigner::new();
    let fake = agent(true).await;
    let ep = fake.endpoint("coder", None);
    send(
        &signed(signer, "https://models.test.invalid"),
        request(&ep, Some("eyJhbGciOiJFZERTQSJ9..c2ln")),
    )
    .await;

    // `sign` was called exactly once, with the statement's canonical payload.
    payloads.with(|payloads| {
        assert_eq!(payloads.len(), 1, "one message, one statement");
        let statement: Value = serde_json::from_slice(&payloads[0]).unwrap();

        let calls = fake.calls();
        let [call] = calls.as_slice() else {
            panic!("{calls:?}")
        };
        // The statement names the person, the token's client, the run's thread and agent, and what
        // started the run; `aud` is the deployment's gateway origin.
        assert_eq!(statement["typ"], "prompt-statement/v1");
        assert_eq!(statement["aud"], "https://models.test.invalid");
        assert_eq!(statement["sub"], "alice@example.com");
        assert_eq!(statement["azp"], "another-direct");
        assert_eq!(statement["thread"], "thread-1");
        assert_eq!(statement["agent"], "coder");
        assert_eq!(statement["src"], "chat");
        // The A2A ids of the message it was sent with.
        assert_eq!(statement["a2a"]["contextId"], "ctx-1");
        assert_eq!(statement["a2a"]["messageId"], "msg-1");
        // `content_sha256` is the hash of the parts exactly as the agent received them.
        assert_eq!(
            statement["content_sha256"].as_str(),
            Some(hash_of(&Value::Array(call.parts.clone())).as_str()),
        );
        // The person's claims are not carried to the send path yet: the statement does not claim them.
        assert_eq!(statement["user"], Value::Null);
        // It lives at most a day.
        let iat = statement["iat"].as_u64().unwrap();
        let exp = statement["exp"].as_u64().unwrap();
        assert!(exp > iat && exp - iat <= 86_400, "{iat}..{exp}");

        // The metadata holds the statement and the person's envelope, byte for byte, and the URI is
        // activated on the request and in the message's own extensions.
        let metadata = call.message_metadata.as_ref().expect("metadata");
        let entry = &metadata[PROMPT_STATEMENT_EXTENSION];
        assert_eq!(entry["statement"], "aGVhZA.cGF5bG9hZA.c2ln");
        assert_eq!(entry["user"], "eyJhbGciOiJFZERTQSJ9..c2ln");
        assert!(call.activates(PROMPT_STATEMENT_EXTENSION));
        assert!(
            call.message_extensions
                .iter()
                .any(|e| e == PROMPT_STATEMENT_EXTENSION)
        );
    })
}

#[tokio::test]
async fn without_a_signer_no_statement_and_no_extension() {
    let fake = agent(true).await;
    let ep = fake.endpoint("coder", None);
    send(&client(), request(&ep, None)).await;

    let calls = fake.calls();
    let [call] = calls.as_slice() else {
        panic!("{calls:?}")
    };
    let metadata = call.message_metadata.as_ref().unwrap_or(&Value::Null);
    assert!(
        metadata.get(PROMPT_STATEMENT_EXTENSION).is_none(),
        "{metadata}"
    );
    assert!(!call.activates(PROMPT_STATEMENT_EXTENSION));
    assert!(
        !call
            .message_extensions
            .iter()
            .any(|e| e == PROMPT_STATEMENT_EXTENSION)
    );
}

#[tokio::test]
async fn a_card_without_the_extension_gets_no_statement() {
    let (signer, payloads) = RecordingSigner::new();
    let fake = agent(false).await;
    let ep = fake.endpoint("coder", None);
    send(
        &signed(signer, "https://models.test.invalid"),
        request(&ep, Some("eyJhbGciOiJFZERTQSJ9..c2ln")),
    )
    .await;

    assert!(payloads.with(|state| state.is_empty()), "nothing is signed");
    let calls = fake.calls();
    let [call] = calls.as_slice() else {
        panic!("{calls:?}")
    };
    let metadata = call.message_metadata.as_ref().unwrap_or(&Value::Null);
    assert!(
        metadata.get(PROMPT_STATEMENT_EXTENSION).is_none(),
        "{metadata}"
    );
    assert!(!call.activates(PROMPT_STATEMENT_EXTENSION));
}

#[tokio::test]
async fn a_message_with_no_client_is_signed_for_nobody() {
    let (signer, payloads) = RecordingSigner::new();
    let fake = agent(true).await;
    let ep = fake.endpoint("coder", None);
    let mut req = request(&ep, None);
    // no token named a client (the proxy header, an MCP static token): there is no statement
    req.prompt = None;
    send(&signed(signer, "https://models.test.invalid"), req).await;

    assert!(payloads.with(|state| state.is_empty()), "nothing is signed");
    let calls = fake.calls();
    let [call] = calls.as_slice() else {
        panic!("{calls:?}")
    };
    let metadata = call.message_metadata.as_ref().unwrap_or(&Value::Null);
    assert!(
        metadata.get(PROMPT_STATEMENT_EXTENSION).is_none(),
        "{metadata}"
    );
    assert!(!call.activates(PROMPT_STATEMENT_EXTENSION));
}

/// A signer that has no certificate it may sign with: it is renewing one (ADR 0087).
struct RenewingSigner;

impl PromptSigner for RenewingSigner {
    async fn sign(&self, _payload: &AttestedPayload) -> Result<SignedStatement, SignerError> {
        Err(SignerError::Unavailable { detail: "renewing" })
    }

    fn state(&self) -> SignerState {
        SignerState::Unavailable
    }

    fn not_after(&self) -> Option<orch_core::Timestamp> {
        None
    }
}

/// A signer that failed for good: never a retry.
struct BrokenSigner;

impl PromptSigner for BrokenSigner {
    async fn sign(&self, _payload: &AttestedPayload) -> Result<SignedStatement, SignerError> {
        Err(SignerError::Failed {
            detail: "the key is gone",
        })
    }

    fn state(&self) -> SignerState {
        SignerState::Ready
    }

    fn not_after(&self) -> Option<orch_core::Timestamp> {
        orch_core::Timestamp::from_second(orch_core::Timestamp::now().as_second() + 3600).ok()
    }
}

#[tokio::test]
async fn a_renewing_signer_waits_and_a_failed_one_drops_the_message() {
    let fake = agent(true).await;
    let ep = fake.endpoint("coder", None);
    // A certificate renewal is not a refusal: the message waits, and the dispatcher retries it.
    let err = signed(Arc::new(RenewingSigner), "https://models.test.invalid")
        .send_stream(request(&ep, None))
        .await
        .err()
        .expect("no statement, no message");
    assert!(
        matches!(err, orch_ports::AgentError::Unavailable { .. }),
        "{err:?}"
    );
    assert!(err.is_retryable(), "a renewal is cured by waiting");
    // A signer that failed is a bug or a lost key: never retried, and the person is told.
    let err = signed(Arc::new(BrokenSigner), "https://models.test.invalid")
        .send_stream(request(&ep, None))
        .await
        .err()
        .expect("no statement, no message");
    assert!(
        matches!(err, orch_ports::AgentError::NotSent { .. }),
        "{err:?}"
    );
    assert!(!err.is_retryable());
    // Nothing reached the agent in either case.
    assert!(fake.calls().is_empty(), "{:?}", fake.calls());
}

#[tokio::test]
async fn a_resumed_answer_attests_resume() {
    let (signer, payloads) = RecordingSigner::new();
    let fake = agent(true).await;
    let ep = fake.endpoint("coder", None);
    let mut req = request(&ep, None);
    req.prompt = Some(PromptRequest {
        thread: "thread-1".to_owned(),
        sub: "alice@example.com".to_owned(),
        azp: "another-direct".to_owned(),
        src: PromptSource::Resume,
    });
    send(&signed(signer, "https://models.test.invalid"), req).await;
    payloads.with(|payloads| {
        let statement: Value = serde_json::from_slice(&payloads[0]).unwrap();
        assert_eq!(statement["src"], "resume");
    })
}

/// The configured signer signs the statement: a real `StaticPromptSigner` over the test-only key,
/// the way the binary hands its `ConfiguredSigner` to the client (ANR-1425).
/// The static signer, with a leaf that ends in an hour whatever the vector's certificate says.
struct LeafEndsLater(orch_prompt_signer_static::StaticPromptSigner);

impl PromptSigner for LeafEndsLater {
    fn sign(
        &self,
        payload: &AttestedPayload,
    ) -> impl Future<Output = Result<SignedStatement, SignerError>> + Send {
        PromptSigner::sign(&self.0, payload)
    }

    fn state(&self) -> SignerState {
        PromptSigner::state(&self.0)
    }

    fn not_after(&self) -> Option<orch_core::Timestamp> {
        orch_core::Timestamp::from_second(orch_core::Timestamp::now().as_second() + 3600).ok()
    }
}

#[tokio::test]
async fn the_configured_key_signs_the_statement() {
    use base64::Engine as _;

    // the test-only key and chain the static signer's own vector uses
    let vectors = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../prompt-signer-static/tests/vectors");
    let key = std::fs::read_to_string(vectors.join("orchestrator.test-only.key.pem")).unwrap();
    let chain = std::fs::read_to_string(vectors.join("chain.test-only.pem")).unwrap();
    let signer = orch_prompt_signer_static::StaticPromptSigner::from_pem(&key, &chain).unwrap();
    // The vector's leaf is a test certificate with a fixed, short validity that has ended: the
    // statement's exp is bounded by the leaf's end, so the test lends it an end of its own.
    let signer = LeafEndsLater(signer);
    let fake = agent(true).await;
    let ep = fake.endpoint("coder", None);
    send(
        &signed(Arc::new(signer), "https://models.test.invalid"),
        request(&ep, None),
    )
    .await;

    let calls = fake.calls();
    let [call] = calls.as_slice() else {
        panic!("{calls:?}")
    };
    let metadata = call.message_metadata.as_ref().expect("metadata");
    let statement = metadata[PROMPT_STATEMENT_EXTENSION]["statement"]
        .as_str()
        .expect("a statement");
    let parts: Vec<&str> = statement.split('.').collect();
    let [header, payload, signature] = parts.as_slice() else {
        panic!("not a compact JWS: {statement}");
    };
    let decode = |part: &str| {
        base64::engine::general_purpose::URL_SAFE_NO_PAD
            .decode(part)
            .unwrap()
    };
    let header: Value = serde_json::from_slice(&decode(header)).unwrap();
    assert_eq!(header["alg"], "EdDSA");
    // the certificate chain the deployment configured rides in the header
    assert!(header["x5c"].as_array().is_some_and(|c| !c.is_empty()));
    assert!(!decode(signature).is_empty());
    // and the payload is the statement's own members
    let payload: Value = serde_json::from_slice(&decode(payload)).unwrap();
    assert_eq!(payload["sub"], "alice@example.com");
    assert_eq!(payload["thread"], "thread-1");
}

/// A leaf that has ended bounds the statement to nothing: the message is not sent at all, rather
/// than signed with an `exp` no verifier would accept (ANR-1429). The contract vectors' chain
/// ended on 2026-11-21, so it is the expired leaf here — the other test lends that signer an end to
/// exercise the signing path; this one asks what happens when nobody does.
#[tokio::test]
async fn a_leaf_that_ended_before_now_sends_no_statement() {
    let vectors = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../prompt-signer-static/tests/vectors");
    let key = std::fs::read_to_string(vectors.join("orchestrator.test-only.key.pem")).unwrap();
    let chain = std::fs::read_to_string(vectors.join("chain.test-only.pem")).unwrap();
    let signer = orch_prompt_signer_static::StaticPromptSigner::from_pem(&key, &chain).unwrap();
    assert!(
        signer.not_after().is_some(),
        "the vector leaf names an end, and it is in the past"
    );
    let fake = agent(true).await;
    let ep = fake.endpoint("coder", None);
    let err = match signed(Arc::new(signer), "https://models.test.invalid")
        .send_stream(request(&ep, None))
        .await
    {
        Ok(_) => panic!("an expired leaf sends no statement"),
        Err(err) => err,
    };
    assert!(
        matches!(err, orch_ports::AgentError::NotSent { .. }),
        "{err:?}"
    );
    assert!(fake.calls().is_empty(), "the agent saw nothing");
}

/// A steer is a message like any other: it carries a statement of its own, not the one the run's
/// first message was sent under. adam keeps a run's earlier values when a later message brings none
/// (adam-rs ADR 0077 decision 2), so an unsigned steer would be read under the previous statement.
#[tokio::test]
async fn a_steer_carries_its_own_statement() {
    let (signer, payloads) = RecordingSigner::new();
    // a steer needs the card to list `steer/v1` as well
    let fake = FakeAgent::spawn(FakeAgentOptions {
        card_extensions: vec![
            (PROMPT_STATEMENT_EXTENSION.to_owned(), Value::Null),
            (STEER_EXTENSION.to_owned(), Value::Null),
        ],
        ..FakeAgentOptions::default()
    })
    .await;
    let ep = fake.endpoint("coder", None);
    let client = signed(signer, "https://models.test.invalid");
    send(&client, request(&ep, Some("eyJhbGciOiJFZERTQSJ9..c2ln"))).await;

    let mut steer = request(&ep, Some("eyJhbGciOiJFZERTQSJ9..c2ln"));
    steer.message_id = "msg-2".to_owned();
    steer.content = SendContent::Text("actually, the other file".to_owned());
    steer.steer = true;
    send(&client, steer).await;

    // one statement per message: the steer is not left under the first one's
    payloads.with(|payloads| {
        assert_eq!(payloads.len(), 2, "a steer is signed too");
        let statement: Value = serde_json::from_slice(&payloads[1]).unwrap();
        assert_eq!(statement["a2a"]["messageId"], "msg-2");

        let calls = fake.calls();
        assert_eq!(calls.len(), 2, "{calls:?}");
        let steer = calls.last().expect("the steer");
        // its hash is the steer's own parts, and its metadata holds its own statement
        assert_eq!(
            statement["content_sha256"].as_str(),
            Some(hash_of(&Value::Array(steer.parts.clone())).as_str()),
        );
        let metadata = steer.message_metadata.as_ref().expect("metadata");
        assert_eq!(
            metadata[PROMPT_STATEMENT_EXTENSION]["statement"],
            "aGVhZA.cGF5bG9hZA.c2ln"
        );
        assert!(steer.activates(PROMPT_STATEMENT_EXTENSION));
    })
}
