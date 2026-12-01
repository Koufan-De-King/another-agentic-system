//! The prompt statement reaches the agent's message and no log line (`docs/api/prompt-statement-v1.md`):
//! everything the adapter, the A2A SDK, the HTTP stack and the in-process agent log while a signed
//! message is sent, at the most verbose level, is kept and searched for the statement and for the
//! person's members; and so is the request's own `Debug`.
//!
//! One test in a file of its own, for the reason `thread_tools_logs.rs` gives.
#![allow(clippy::unwrap_used, clippy::expect_used, missing_docs)]

use orch_cell::Cell;
use std::io;
use std::sync::Arc;
use std::time::Duration;

use futures::StreamExt;
use orch_agent_a2a::{A2aAgentClient, A2aConfig};
use orch_core::PROMPT_STATEMENT_EXTENSION;
use orch_ports::{
    AgentClient, AttestedPayload, PromptRequest, PromptSigner, PromptSource, SendContent,
    SendRequest, SignedStatement, SignerError, SignerState,
};
use orch_testsupport::{FakeAgent, FakeAgentOptions};
use serde_json::Value;
use tracing_subscriber::fmt::MakeWriter;

/// The compact JWS every signed message of this test carries.
const STATEMENT: &str = "aGVhZA.cGF5bG9hZA.c2ln";
const SUB: &str = "alice@example.com";
const AZP: &str = "another-direct";
const ENVELOPE: &str = "eyJhbGciOiJFZERTQSJ9..c2ln";

/// A signer that answers the fixed JWS above: the payload names the person, so nothing of it may be
/// logged either.
struct FixedSigner;

impl PromptSigner for FixedSigner {
    async fn sign(&self, _payload: &AttestedPayload) -> Result<SignedStatement, SignerError> {
        Ok(SignedStatement::new(STATEMENT.to_owned()))
    }

    fn state(&self) -> SignerState {
        SignerState::Ready
    }

    fn not_after(&self) -> Option<orch_core::Timestamp> {
        orch_core::Timestamp::from_second(orch_core::Timestamp::now().as_second() + 3600).ok()
    }
}

/// A `tracing` writer that keeps what it is given.
#[derive(Clone, Default)]
struct Captured(Arc<Cell<Vec<u8>>>);

impl io::Write for Captured {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0.with(|state| state.extend_from_slice(buf));
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl<'a> MakeWriter<'a> for Captured {
    type Writer = Captured;

    fn make_writer(&'a self) -> Captured {
        self.clone()
    }
}

#[tokio::test]
async fn the_statement_is_in_the_message_and_in_no_log_line() {
    // the runtime is single-threaded, so this thread-local subscriber hears every task
    let captured = Captured::default();
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::TRACE)
        .with_ansi(false)
        .with_writer(captured.clone())
        .finish();
    let guard = tracing::subscriber::set_default(subscriber);

    let fake = FakeAgent::spawn(FakeAgentOptions {
        card_extensions: vec![(PROMPT_STATEMENT_EXTENSION.to_owned(), Value::Null)],
        ..FakeAgentOptions::default()
    })
    .await;
    let client = A2aAgentClient::new(A2aConfig {
        use_system_proxy: false,
        ..A2aConfig::default()
    })
    .unwrap()
    .with_prompt_signer(Some(Arc::new(FixedSigner)))
    .with_statement_aud("https://models.test.invalid".to_owned());
    let req = SendRequest {
        endpoint: fake.endpoint("coder", None),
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
        signed_prompt: Some(orch_core::SignedPrompt::envelope_only(ENVELOPE.to_owned())),
        prompt: Some(PromptRequest {
            thread: "thread-1".to_owned(),
            sub: SUB.to_owned(),
            azp: AZP.to_owned(),
            src: PromptSource::Chat,
        }),
    };
    let shown = format!("{req:?}");
    // the request as a log line would have it
    tracing::debug!(request = ?req, "canary-request");
    let mut stream = client.send_stream(req).await.unwrap();
    while let Some(item) = tokio::time::timeout(Duration::from_secs(20), stream.next())
        .await
        .unwrap()
    {
        item.unwrap();
    }
    drop(guard);

    // the agent did get the statement, so there was something to leak
    let call = fake.calls().pop().unwrap();
    let metadata = call.message_metadata.as_ref().expect("metadata");
    assert_eq!(metadata[PROMPT_STATEMENT_EXTENSION]["statement"], STATEMENT);

    let logs = String::from_utf8(captured.0.with(|state| state.clone())).unwrap();
    // and the capture did hear this thread
    assert!(logs.contains("canary-request"), "{logs}");
    for text in [&logs, &shown] {
        for secret in [STATEMENT, SUB, AZP, ENVELOPE] {
            assert!(!text.contains(secret), "{secret} leaked: {text}");
        }
    }
}

/// `PromptRequest` is the one type of the path that holds the person's members in the clear: its
/// `Debug` must redact them, or every `?req` of the adapter's own log lines would print them.
#[test]
fn the_requests_debug_redacts_the_persons_members() {
    let req = PromptRequest {
        thread: "thread-1".to_owned(),
        sub: SUB.to_owned(),
        azp: AZP.to_owned(),
        src: PromptSource::Chat,
    };
    let shown = format!("{req:?}");
    assert!(shown.contains("thread-1"), "{shown}");
    for secret in [SUB, AZP] {
        assert!(!shown.contains(secret), "{secret} leaked: {shown}");
    }
}
