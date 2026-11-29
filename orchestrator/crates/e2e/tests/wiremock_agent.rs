//! The real AG-UI run route, dispatcher and A2A adapter against the WireMock stand-in agents of
//! `compose.yaml` (`dev/wiremock/agent*`), to keep the mocks honest.
//!
//! Gated: each test skips, printing a notice, unless its environment variable holds the
//! mock's base URL, for example after `docker compose up -d --wait mock-agent mock-agent-releases`:
//!
//! ```sh
//! ORCH_TEST_MOCK_AGENT_URL=http://127.0.0.1:8081 \
//! ORCH_TEST_MOCK_AGENT_RELEASES_URL=http://127.0.0.1:8082 \
//! ORCH_TEST_MOCK_VERIFIER_URL=http://127.0.0.1:8083 \
//!   cargo test -p orch-e2e --test wiremock_agent
//! ```
//!
//! (`mock-verifier` too, for the tests of the verifier agent of the gate, `mock-usage`,
//! `ORCH_TEST_MOCK_USAGE_URL=http://127.0.0.1:8088`, for token usage, and `mock-tiered`,
//! `ORCH_TEST_MOCK_TIERED_URL=http://127.0.0.1:8089`, for the access tier, and `mock-sessions`,
//! `ORCH_TEST_MOCK_SESSIONS_URL=http://127.0.0.1:8102`, for child sessions.)
//!
//! The store is the in-memory one: the mocks, not persistence, are under test.
#![allow(clippy::unwrap_used, clippy::expect_used, missing_docs)]

use std::sync::Arc;
use std::time::Duration;

use orch_agent_a2a::{A2aAgentClient, A2aConfig};
use orch_api::ApiConfig;
use orch_app::{AgentDirectory, AgentEntry, App, AppConfig, GateLayer};
use orch_core::{ACCESS_TIER_EXTENSION, AgentId, CHILD_SESSIONS_EXTENSION};
use orch_ports::memory::{MemoryStore, MemoryWakeup};
use orch_ports::{AgentEndpoint, NoAccountErase, PortSet, SystemClock, UuidV7Ids};
use orch_testsupport::{Chat, TestInstance, fast_dispatcher, shape};

const MOCK_URL: &str = "ORCH_TEST_MOCK_AGENT_URL";
const RELEASES_URL: &str = "ORCH_TEST_MOCK_AGENT_RELEASES_URL";
const VERIFIER_URL: &str = "ORCH_TEST_MOCK_VERIFIER_URL";
const USAGE_URL: &str = "ORCH_TEST_MOCK_USAGE_URL";
const USAGE_URI: &str = "https://agents.vymalo.com/a2a/extensions/usage/v1";
const TIERED_URL: &str = "ORCH_TEST_MOCK_TIERED_URL";
const SESSIONS_URL: &str = "ORCH_TEST_MOCK_SESSIONS_URL";
/// Any non-empty bearer token is accepted by the mocks; this one is what `dev/agents.yaml` uses.
const DUMMY_TOKEN: &str = "dev-mock-token";
const PR_URL: &str = "https://github.com/example/sandbox/pull/1";

/// An orchestrator serving one agent per configured mock, plus a chat client for it.
struct Rig {
    chat: Chat,
    /// What this process did not apply of the news about sessions.
    child_session_drops: Box<dyn Fn() -> orch_app::ChildSessionStats>,
    _instance: TestInstance,
}

/// The base URL in `var`, or `None` (with a notice) when the test is not enabled.
fn mock(var: &str) -> Option<String> {
    let url = std::env::var(var).ok().filter(|u| !u.trim().is_empty());
    if url.is_none() {
        eprintln!("skipping: {var} is not set (see the header of this file)");
    }
    url
}

async fn rig(agents: &[(&str, &str)]) -> Rig {
    rig_polling(agents, A2aConfig::default().child_sessions_poll).await
}

/// A rig whose A2A client reads the parent task for its sessions every `poll` while it streams.
async fn rig_polling(agents: &[(&str, &str)], poll: Duration) -> Rig {
    let entries = agents
        .iter()
        .map(|(id, base)| AgentEntry {
            name: (*id).to_owned(),
            endpoint: AgentEndpoint::a2a(
                AgentId::new(*id),
                format!("{}/.well-known/agent-card.json", base.trim_end_matches('/')),
                Some(DUMMY_TOKEN.to_owned()),
            ),
        })
        .collect();
    let client = A2aAgentClient::new(A2aConfig {
        use_system_proxy: false,
        child_sessions_poll: poll,
        ..A2aConfig::default()
    })
    .unwrap();
    let directory = AgentDirectory::new(entries);
    let app = Arc::new(
        App::new(
            PortSet {
                prompt_signer: orch_ports::NoPromptSigner,
                account_erase: NoAccountErase,
                artifacts: orch_ports::NoArtifacts,
                store: MemoryStore::new(),
                wakeup: MemoryWakeup::new(),
                agents: client,
                clock: SystemClock,
                ids: UuidV7Ids,
                model: orch_ports::NoModel,
                auth: orch_auth_header::HeaderAuth::new(),
                registry: directory.fixed_registry(),
                user_tools: orch_ports::NoUserTools::off(),
            },
            directory,
            AppConfig {
                stream_poll: Duration::from_millis(100),
                // `dev/agents.yaml` gates `mock-coder-gated` (its own checks must pass) and
                // `mock-coder-verified` (the agent `verifier` must pass its commit).
                target_gates: [
                    (
                        AgentId::new("mock-coder-gated"),
                        GateLayer::from_json(&serde_json::json!({"require": ["agent-checks"]}))
                            .unwrap()
                            .unwrap(),
                    ),
                    (
                        AgentId::new("mock-coder-verified"),
                        GateLayer::from_json(
                            &serde_json::json!({"require": ["verifier"], "verifier": "verifier"}),
                        )
                        .unwrap()
                        .unwrap(),
                    ),
                ]
                .into(),
                ..AppConfig::default()
            },
        )
        .expect("a valid gate"),
    );
    let api = ApiConfig {
        sse_keepalive: Duration::from_millis(150),
        ..ApiConfig::default()
    };
    let stats = Arc::clone(&app);
    let instance = TestInstance::spawn(app, api, fast_dispatcher(), "orch-mock").await;
    Rig {
        chat: instance.chat("dev@example.com"),
        child_session_drops: Box::new(move || stats.child_session_stats()),
        _instance: instance,
    }
}

#[tokio::test]
async fn the_default_script_completes_with_the_pull_request_artifact() {
    let Some(url) = mock(MOCK_URL) else { return };
    let rig = rig(&[("mock-coder", &url)]).await;
    let id = rig
        .chat
        .create_thread("mock-coder", "add a health endpoint", None)
        .await;
    rig.chat.wait_state(&id, "done").await;
    let events = rig.chat.events(&id).await;
    assert_eq!(
        shape(&events),
        [
            "user_message",
            "agent_status:working",
            "artifact",
            "agent_status:completed",
            "thread_state:done"
        ]
    );
    assert_eq!(events[2]["data"]["uri"], PR_URL);
    assert_eq!(events[2]["data"]["name"], "Pull request");
}

#[tokio::test]
async fn the_stream_keyword_streams_a_reply_that_a_viewer_reads_grow_and_the_log_holds_once() {
    // text-stream/v1 (ADR 0027): the card lists it, the six chunks of the reply are relayed and
    // never logged, and the log holds the whole text once, from the status that ends the turn
    let Some(url) = mock(MOCK_URL) else { return };
    let rig = rig(&[("mock-coder", &url)]).await;
    let id = rig
        .chat
        .create_thread("mock-coder", "stream tell me", None)
        .await;
    let mut viewer = rig.chat.agui_connect(&id, None, false).await;
    let frames = viewer
        .frames_until(Duration::from_secs(60), |f| {
            f.event["type"] == "RUN_FINISHED"
        })
        .await;
    rig.chat.wait_state(&id, "done").await;
    let events = rig.chat.events(&id).await;
    assert_eq!(
        shape(&events),
        [
            "user_message",
            "agent_status:working",
            "agent_message",
            "agent_status:completed",
            "thread_state:done"
        ]
    );
    let whole = "Streaming a reply, word by word, so the chat can show it grow.";
    assert_eq!(events[2]["data"]["text"], whole);
    assert_eq!(events[2]["data"]["final"], true);
    let reply = events[2]["data"]["messageId"].as_str().unwrap();
    assert!(reply.ends_with("-reply"), "{reply}");

    // the dribbled reply reached the viewer in pieces before the log's message completed it
    let live = |f: &&orch_testsupport::Frame| {
        f.event["messageId"] == reply
            && f.event["type"] == "TEXT_MESSAGE_CONTENT"
            && f.event["metadata"]["vymalo.live"].is_object()
            && f.event["metadata"]["vymalo.live"]["final"].is_null()
    };
    let grown = frames.iter().filter(live).count();
    assert!(grown >= 3, "{grown} live deltas: {frames:?}");
    let delta_of = |f: &orch_testsupport::Frame| f.event["delta"].as_str().unwrap().to_owned();
    let text: String = frames
        .iter()
        .filter(|f| f.event["messageId"] == reply && f.event["type"] == "TEXT_MESSAGE_CONTENT")
        .map(delta_of)
        .collect();
    assert_eq!(text, whole);
}

#[tokio::test]
async fn the_steps_keyword_reports_a_sub_agent_with_a_command_that_fails_under_it() {
    // steps/v1 (ADR 0025): the card lists it, and the metadata of each `working` status message
    // is a step, which the adapter reads and the core logs with its path
    let Some(url) = mock(MOCK_URL) else { return };
    let rig = rig(&[("mock-coder", &url)]).await;
    let id = rig
        .chat
        .create_thread("mock-coder", "steps run the tests", None)
        .await;
    rig.chat.wait_state(&id, "done").await;
    let events = rig.chat.events(&id).await;
    assert_eq!(
        shape(&events),
        [
            "user_message",
            "agent_status:working",
            "agent_step",
            "agent_step",
            "agent_step",
            "agent_step",
            "agent_status:completed",
            "thread_state:done"
        ]
    );
    let task = events[2]["data"]["id"]
        .as_str()
        .and_then(|id| id.split_once('/'))
        .map(|(task, _)| task.to_owned())
        .expect("a step id is `<task>/<the agent's id>`");
    let story: Vec<(String, Vec<String>, &str, &str)> = events[2..6]
        .iter()
        .map(|e| {
            let d = &e["data"];
            (
                d["id"].as_str().unwrap().to_owned(),
                d["path"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|p| p.as_str().unwrap().to_owned())
                    .collect(),
                d["state"].as_str().unwrap(),
                d["phase"].as_str().unwrap(),
            )
        })
        .collect();
    let (o, c) = (format!("{task}/tool:c2"), format!("{task}/acp:c2:1"));
    assert_eq!(
        story,
        [
            (o.clone(), vec![], "running", "start"),
            (c.clone(), vec![o.clone()], "running", "start"),
            (c, vec![o.clone()], "failed", "end"),
            (o, vec![], "completed", "end"),
        ]
    );
    assert_eq!(events[4]["data"]["detail"], "1 failed");
    assert_eq!(events[5]["data"]["label"], "OpenCode");
}

#[tokio::test]
async fn ask_blocks_the_thread_and_the_answer_completes_the_same_task() {
    let Some(url) = mock(MOCK_URL) else { return };
    let rig = rig(&[("mock-coder", &url)]).await;
    let id = rig
        .chat
        .create_thread("mock-coder", "ask me about the branch", None)
        .await;
    rig.chat.wait_state(&id, "blocked").await;
    let events = rig.chat.events(&id).await;
    assert_eq!(
        shape(&events),
        [
            "user_message",
            "agent_status:working",
            "agent_status:input_required",
            "thread_state:blocked"
        ]
    );
    assert_eq!(
        events[2]["data"]["detail"],
        "Which branch should I base the change on?"
    );

    let run = rig.chat.follow_up(&id, "mock-coder", "main").await;
    assert_eq!(run.status, 200);
    rig.chat.wait_state(&id, "done").await;
    let events = rig.chat.events(&id).await;
    assert_eq!(
        shape(&events)[4..],
        [
            "user_message",
            "agent_status:working",
            "artifact",
            "agent_status:completed",
            "thread_state:done"
        ]
    );
    assert_eq!(events[6]["data"]["uri"], PR_URL);
}

#[tokio::test]
async fn fail_fails_the_thread_with_the_agents_message() {
    let Some(url) = mock(MOCK_URL) else { return };
    let rig = rig(&[("mock-coder", &url)]).await;
    let id = rig
        .chat
        .create_thread("mock-coder", "fail please", None)
        .await;
    rig.chat.wait_state(&id, "failed").await;
    let events = rig.chat.events(&id).await;
    assert_eq!(
        shape(&events),
        [
            "user_message",
            "agent_status:working",
            "agent_status:failed",
            "thread_state:failed"
        ]
    );
    assert!(
        events[2]["data"]["detail"]
            .as_str()
            .is_some_and(|d| d.contains("on purpose")),
        "{}",
        events[2]
    );
}

#[tokio::test]
async fn a_jsonrpc_error_is_a_permanent_rejection_and_reject_is_a_failed_task() {
    let Some(url) = mock(MOCK_URL) else { return };
    let rig = rig(&[("mock-coder", &url)]).await;

    let id = rig
        .chat
        .create_thread("mock-coder", "error out", None)
        .await;
    rig.chat.wait_state(&id, "failed").await;
    let events = rig.chat.events(&id).await;
    assert_eq!(
        shape(&events),
        ["user_message", "error", "thread_state:failed"]
    );
    assert_eq!(events[1]["data"]["retryable"], false);

    let id = rig
        .chat
        .create_thread("mock-coder", "reject it", None)
        .await;
    rig.chat.wait_state(&id, "failed").await;
    let last = rig.chat.events(&id).await;
    assert_eq!(shape(&last).last().unwrap(), "thread_state:failed");
}

#[tokio::test]
async fn a_thread_can_be_cancelled_while_blocked() {
    let Some(url) = mock(MOCK_URL) else { return };
    let rig = rig(&[("mock-coder", &url)]).await;
    let id = rig
        .chat
        .create_thread("mock-coder", "ask first", None)
        .await;
    rig.chat.wait_state(&id, "blocked").await;
    assert_eq!(rig.chat.cancel(&id).await, 202);
    rig.chat.wait_state(&id, "cancelled").await;
}

#[tokio::test]
async fn the_release_mock_offers_channels_and_echoes_the_resolved_revision() {
    let Some(url) = mock(RELEASES_URL) else {
        return;
    };
    let rig = rig(&[("mock-coder-releases", &url)]).await;

    let (status, agents) = rig.chat.get("/api/agents").await;
    assert_eq!(status, 200, "{agents}");
    let releases = &agents[0]["releases"];
    assert_eq!(releases["defaultChannel"], "production");
    assert_eq!(releases["channels"]["staging"], "coder-r51");
    assert_eq!(
        releases["revisions"],
        serde_json::json!(["coder-r53", "coder-r51", "coder-r47"])
    );

    for (release, revision) in [
        (Some("staging"), "coder-r51"),
        (Some("coder-r53"), "coder-r53"),
        (None, "coder-r47"),
    ] {
        let id = rig
            .chat
            .create_thread("mock-coder-releases", "ship it", release)
            .await;
        rig.chat.wait_state(&id, "done").await;
        let events = rig.chat.events(&id).await;
        assert_eq!(events[1]["actor"]["revision"], revision, "{release:?}");
    }

    // The orchestrator refuses an unknown release before it reaches the agent.
    let (status, _) = rig
        .chat
        .try_create_thread("mock-coder-releases", "ship it", Some("nope"))
        .await;
    assert_eq!(status, 400);
}

#[tokio::test]
async fn red_once_is_sent_back_with_its_findings_and_passes_the_second_attempt() {
    let Some(url) = mock(MOCK_URL) else { return };
    let rig = rig(&[("mock-coder-gated", &url)]).await;
    let id = rig
        .chat
        .create_thread("mock-coder-gated", "red-once fix the login", None)
        .await;
    rig.chat.wait_state(&id, "done").await;
    let events = rig.chat.events(&id).await;
    let kinds = shape(&events);
    assert_eq!(
        kinds.iter().filter(|k| *k == "rework").count(),
        1,
        "{kinds:?}"
    );
    let checks: Vec<&str> = events
        .iter()
        .filter(|e| e["kind"] == "check_result")
        .map(|e| e["data"]["status"].as_str().unwrap())
        .collect();
    assert_eq!(checks, ["failed", "passed"], "{kinds:?}");
    let rework = events.iter().find(|e| e["kind"] == "rework").unwrap();
    assert_eq!(rework["data"]["attempt"], 2);
    assert!(
        rework["data"]["findings"][0]["findings"][0]
            .as_str()
            .is_some_and(|f| f.starts_with("red-once:")),
        "{rework}"
    );
    assert_eq!(rig.chat.thread(&id).await["job"]["attempt"], 2);
}

#[tokio::test]
async fn red_always_runs_out_of_attempts_and_fails_the_thread() {
    let Some(url) = mock(MOCK_URL) else { return };
    let rig = rig(&[("mock-coder-gated", &url)]).await;
    let id = rig
        .chat
        .create_thread("mock-coder-gated", "red-always fix the login", None)
        .await;
    rig.chat.wait_state(&id, "failed").await;
    let events = rig.chat.events(&id).await;
    let kinds = shape(&events);
    assert_eq!(
        kinds.iter().filter(|k| *k == "rework").count(),
        2,
        "{kinds:?}"
    );
    assert_eq!(
        kinds.iter().filter(|k| *k == "check_result").count(),
        3,
        "{kinds:?}"
    );
    assert_eq!(kinds.last().unwrap(), "thread_state:failed");
    assert_eq!(rig.chat.thread(&id).await["job"]["attempt"], 3);
}

#[tokio::test]
async fn the_mock_verifier_finds_fault_once_and_passes_the_rework() {
    let (Some(agent), Some(verifier)) = (mock(MOCK_URL), mock(VERIFIER_URL)) else {
        return;
    };
    let rig = rig(&[("mock-coder-verified", &agent), ("verifier", &verifier)]).await;
    let id = rig
        .chat
        .create_thread("mock-coder-verified", "push-flawed fix the login", None)
        .await;
    rig.chat.wait_state(&id, "done").await;
    let events = rig.chat.events(&id).await;
    let kinds = shape(&events);
    assert_eq!(
        kinds.iter().filter(|k| *k == "rework").count(),
        1,
        "{kinds:?}"
    );
    let answers: Vec<(&str, &str)> = events
        .iter()
        .filter(|e| e["kind"] == "check_result" && e["data"]["status"] != "pending")
        .map(|e| {
            (
                e["data"]["source"].as_str().unwrap(),
                e["data"]["status"].as_str().unwrap(),
            )
        })
        .collect();
    assert_eq!(answers, [("verifier", "failed"), ("verifier", "passed")]);
    let rework = events.iter().find(|e| e["kind"] == "rework").unwrap();
    assert_eq!(
        rework["data"]["findings"][0]["findings"][0],
        "src/login.rs: the empty password is accepted; add a test that covers it"
    );
    let record = rig.chat.thread(&id).await;
    assert_eq!(record["job"]["attempt"], 2);
    assert_eq!(record["job"]["sha"], "b".repeat(40));
    assert!(
        events
            .iter()
            .all(|e| e["kind"] != "agent_status" || e["actor"]["name"] == "mock-coder-verified"),
        "nothing the verifier said became the coder's"
    );
}

#[tokio::test]
async fn a_clean_push_is_passed_by_the_mock_verifier_at_once() {
    let (Some(agent), Some(verifier)) = (mock(MOCK_URL), mock(VERIFIER_URL)) else {
        return;
    };
    let rig = rig(&[("mock-coder-verified", &agent), ("verifier", &verifier)]).await;
    let id = rig
        .chat
        .create_thread("mock-coder-verified", "push-clean fix the login", None)
        .await;
    rig.chat.wait_state(&id, "done").await;
    let events = rig.chat.events(&id).await;
    let kinds = shape(&events);
    assert!(!kinds.contains(&"rework".to_owned()), "{kinds:?}");
    assert_eq!(rig.chat.thread(&id).await["job"]["attempt"], 1);
}

/// The `A2A-Extensions` header and the message's own `extensions` of every `SendStreamingMessage`
/// the WireMock at `base` received, from its request journal.
async fn activations(base: &str) -> Vec<(String, Vec<String>)> {
    let journal: serde_json::Value =
        reqwest::get(format!("{}/__admin/requests", base.trim_end_matches('/')))
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
    journal["requests"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|r| {
            let body: serde_json::Value =
                serde_json::from_str(r["request"]["body"].as_str()?).ok()?;
            (body["method"] == "SendStreamingMessage").then_some(())?;
            let header = r["request"]["headers"]
                .as_object()?
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case("a2a-extensions"))
                .map(|(_, v)| match v {
                    serde_json::Value::Array(a) => a
                        .iter()
                        .filter_map(serde_json::Value::as_str)
                        .collect::<Vec<_>>()
                        .join(","),
                    other => other.as_str().unwrap_or_default().to_owned(),
                })
                .unwrap_or_default();
            let extensions = body["params"]["message"]["extensions"]
                .as_array()
                .map(|a| {
                    a.iter()
                        .filter_map(|e| e.as_str().map(str::to_owned))
                        .collect()
                })
                .unwrap_or_default();
            Some((header, extensions))
        })
        .collect()
}

#[tokio::test]
async fn the_usage_mock_reports_each_call_once_and_the_totals_are_read_from_the_task() {
    // usage/v1 (ADR 0056): the card lists it, so the request activates it; three call reports (one
    // under the sub-agent step, one written with doubles, the first said twice) and the totals,
    // which only the task holds: the adapter reads them with GetTask before the end
    let Some(url) = mock(USAGE_URL) else { return };
    let rig = rig(&[("mock-usage", &url)]).await;
    let id = rig
        .chat
        .create_thread("mock-usage", "summarize the notes", None)
        .await;
    rig.chat.wait_state(&id, "done").await;
    let events = rig.chat.events(&id).await;
    assert_eq!(
        shape(&events),
        [
            "user_message",
            "agent_status:working",
            "model_usage",
            "agent_step",
            "model_usage",
            "agent_step",
            "model_usage",
            "model_usage_total",
            "agent_status:completed",
            "thread_state:done"
        ]
    );
    let calls: Vec<&serde_json::Value> = events
        .iter()
        .filter(|e| e["kind"] == "model_usage")
        .map(|e| &e["data"])
        .collect();
    let task = calls[0]["task"].as_str().unwrap();
    assert_eq!(
        calls
            .iter()
            .map(|c| (c["call"].as_str().unwrap(), c["path"].clone()))
            .collect::<Vec<_>>(),
        [
            ("c1", serde_json::json!([])),
            ("c2", serde_json::json!([format!("{task}/tool:c2")])),
            ("c3", serde_json::json!([])),
        ]
    );
    assert_eq!(calls[1]["inputTokens"], 600, "a whole double is an integer");
    assert_eq!(calls[1]["contextWindow"], 65536);
    assert!(calls.iter().all(|c| c["agent"] == "mock-usage"));
    let total = &events[7]["data"];
    assert_eq!(total["task"], task);
    assert_eq!(total["totals"][0]["model"], "glm-5.3");
    assert_eq!(total["totals"][0]["totalTokens"], 3800);
    assert_eq!(total["totals"][1]["model"], "glm-5.3-mini");
    // the time the run's commands used in a pod (usage/v1 `sandbox`, adam-rs ADR 0043), logged beside the totals
    assert_eq!(
        total["sandbox"],
        serde_json::json!({"environment": "kubernetes", "usage": [
            {"cpuMillis": 250, "memoryBytes": 536_870_912_u64, "commands": 12, "milliseconds": 81_234}]})
    );

    // the viewer: a CUSTOM per call, the sub-agent's under its subagent, the totals, the run's usage
    let mut viewer = rig.chat.agui_connect(&id, None, false).await;
    let frames = viewer
        .frames_until(Duration::from_secs(30), |f| {
            f.event["type"] == "RUN_FINISHED"
        })
        .await;
    let usage: Vec<&serde_json::Value> = frames
        .iter()
        .filter(|f| f.event["type"] == "CUSTOM" && f.event["name"] == "vymalo.usage")
        .map(|f| &f.event)
        .collect();
    assert_eq!(usage.len(), 3, "{frames:?}");
    assert_eq!(usage[1]["value"]["by"]["kind"], "subagent");
    assert_eq!(usage[1]["value"]["by"]["name"], "Researcher");
    assert!(
        usage[1]["subagentRunId"]
            .as_str()
            .unwrap()
            .starts_with("sub-step-")
    );
    assert_eq!(usage[2]["value"]["by"]["kind"], "agent");
    assert_eq!(
        frames
            .iter()
            .filter(|f| f.event["type"] == "CUSTOM" && f.event["name"] == "vymalo.usage_total")
            .count(),
        1
    );
    // the sandbox rides the `CUSTOM`; the run's `usage` is the tokens alone
    let said = frames
        .iter()
        .find(|f| f.event["type"] == "CUSTOM" && f.event["name"] == "vymalo.usage_total")
        .unwrap();
    assert_eq!(said.event["value"]["sandbox"], total["sandbox"]);
    let finished = frames.last().unwrap();
    assert_eq!(finished.event["usage"], total["totals"]);

    // activated by the header and by the message
    let asked = activations(&url).await;
    assert!(
        asked
            .iter()
            .any(|(h, m)| h.contains(USAGE_URI) && m.iter().any(|e| e == USAGE_URI)),
        "{asked:?}"
    );
}

/// Every JSON-RPC call the WireMock at `base` got: its method, whether its `A2A-Extensions` header
/// names `child-sessions/v1`, and the id of the task it named.
async fn rpc_calls(base: &str) -> Vec<(String, bool, String)> {
    let journal: serde_json::Value =
        reqwest::get(format!("{}/__admin/requests", base.trim_end_matches('/')))
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
    journal["requests"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|r| {
            let body: serde_json::Value =
                serde_json::from_str(r["request"]["body"].as_str()?).ok()?;
            let method = body["method"].as_str()?.to_owned();
            let activated = r["request"]["headers"].as_object()?.iter().any(|(k, v)| {
                k.eq_ignore_ascii_case("a2a-extensions")
                    && v.to_string().contains(CHILD_SESSIONS_EXTENSION)
            });
            let task = body["params"]["id"].as_str().unwrap_or_default().to_owned();
            Some((method, activated, task))
        })
        .collect()
}

async fn reset_journal(base: &str) {
    reqwest::Client::new()
        .delete(format!("{}/__admin/requests", base.trim_end_matches('/')))
        .send()
        .await
        .unwrap();
}

/// One run of `mock-sessions` with `text`, to the end of the parent and of its child; returns the
/// rig, the parent's id and its log, the child's id and its log.
async fn run_sessions(
    url: &str,
    text: &str,
    poll: Duration,
) -> (
    Rig,
    String,
    Vec<serde_json::Value>,
    String,
    Vec<serde_json::Value>,
) {
    // only the tests of this mock talk to it, one at a time (see below): its journal is read whole
    reset_journal(url).await;
    let rig = rig_polling(&[("mock-sessions", url)], poll).await;
    let id = rig.chat.create_thread("mock-sessions", text, None).await;
    rig.chat.wait_state(&id, "done").await;
    // the helper works on after the parent ended (the mock holds its round for 2.5 s): the
    // parent's `reported` and `closed` come from the round's own object
    let parent = eventually_events(&rig, &id, |e| {
        e.iter().any(|x| x["kind"] == "child_session_closed")
    })
    .await;
    let child = parent
        .iter()
        .find(|e| e["kind"] == "child_session_opened")
        .map(|e| e["data"]["thread"].as_str().unwrap().to_owned())
        .expect("the parent opened a session");
    rig.chat.wait_state(&child, "done").await;
    let child_log = rig.chat.events(&child).await;
    (rig, id, parent, child, child_log)
}

async fn eventually_events(
    rig: &Rig,
    id: &str,
    done: impl Fn(&[serde_json::Value]) -> bool,
) -> Vec<serde_json::Value> {
    for _ in 0..200 {
        let events = rig.chat.events(id).await;
        if done(&events) {
            return events;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("the log never had what the test waits for");
}

/// What both ways of learning a session end in (the events of the stream, or the reads of the task):
/// one child thread followed by task, the parent's three events once each, the usage counted once.
async fn assert_one_child_followed_by_task(
    url: &str,
    rig: &Rig,
    id: &str,
    parent: &[serde_json::Value],
    child: &str,
    log: &[serde_json::Value],
) {
    let of = |events: &[serde_json::Value], kind: &str| {
        events
            .iter()
            .filter(|e| e["kind"] == kind)
            .map(|e| e["data"].clone())
            .collect::<Vec<_>>()
    };
    // the parent: its own `completed` first (the helper works on in the background), then the
    // round's own object reports it
    assert_eq!(
        shape(parent)
            .into_iter()
            .filter(|k| k.starts_with("child_session") || k == "agent_status:completed")
            .collect::<Vec<_>>(),
        [
            "child_session_opened",
            "agent_status:completed",
            "child_session_reported",
            "child_session_closed"
        ]
    );
    let opened = of(parent, "child_session_opened");
    assert_eq!(opened[0]["agent"], "planner");
    assert_eq!(opened[0]["description"], "Plan the migration");
    assert_eq!(opened[0]["keepOpen"], false);
    assert_eq!(opened[0]["round"], 1);
    let reported = of(parent, "child_session_reported");
    assert_eq!(reported[0]["report"], "done");
    assert_eq!(reported[0]["round"], 1);
    assert_eq!(reported[0]["thread"], child);

    let thread = rig.chat.thread(child).await;
    assert_eq!(thread["childOf"]["threadId"], id);
    assert_eq!(thread["childOf"]["agent"], "planner");
    assert_eq!(thread["childOf"]["state"], "closed");
    assert_eq!(thread["nestedUnder"], id);
    assert_eq!(
        shape(log),
        [
            "job_started",
            "agent_step",
            "model_usage",
            "agent_step",
            // the one-shot session closes after its round: said() writes the state change once,
            // in the child's own log
            "child_session_state",
            "model_usage_total",
            "agent_status:completed",
            "thread_state:done"
        ]
    );
    assert_eq!(log[0]["data"]["round"]["number"], 1);
    assert_eq!(log[6]["data"]["detail"], "planner: done");
    // the helper's tokens are logged and not counted
    let uncounted: Vec<_> = log
        .iter()
        .filter(|e| e["kind"] == "model_usage" || e["kind"] == "model_usage_total")
        .collect();
    assert_eq!(uncounted.len(), 2);
    assert!(
        uncounted.iter().all(|e| e["data"]["counted"] == false),
        "{uncounted:?}"
    );
    // the month: the parent's totals, which hold the helper's tokens (adam counts a round its model
    // started in the parent's), once. A regression that also counts the helper's own `counted: false`
    // totals makes glm-5.3-mini 900.
    let (status, month) = rig.chat.get("/api/me/usage").await;
    assert_eq!(status, 200, "{month}");
    assert_eq!(month["tasks"], 1, "{month}");
    let models = month["models"].as_array().unwrap();
    assert_eq!(models.len(), 2, "{month}");
    let tokens = |name: &str| {
        models.iter().find(|m| m["model"] == name).map(|m| {
            (
                m["inputTokens"].clone(),
                m["outputTokens"].clone(),
                m["totalTokens"].clone(),
            )
        })
    };
    assert_eq!(
        tokens("glm-5.3"),
        Some((1000.into(), 100.into(), 1100.into())),
        "{month}"
    );
    assert_eq!(
        tokens("glm-5.3-mini"),
        Some((400.into(), 50.into(), 450.into())),
        "{month}"
    );

    // nothing was sent for the child: the agent got one message, the parent's, and was otherwise
    // only asked about tasks, every call activated
    let calls = rpc_calls(url).await;
    let methods: std::collections::BTreeSet<&str> = calls.iter().map(|c| c.0.as_str()).collect();
    assert_eq!(
        methods,
        ["GetTask", "SendStreamingMessage", "SubscribeToTask"].into(),
        "{calls:?}"
    );
    assert_eq!(
        calls
            .iter()
            .filter(|c| c.0 == "SendStreamingMessage")
            .count(),
        1
    );
    assert!(
        calls.iter().any(|c| c.0 == "GetTask"),
        "the parent task is read: {calls:?}"
    );
    assert!(
        calls
            .iter()
            .filter(|c| c.0 != "SendStreamingMessage")
            .all(|c| c.1),
        "every read of a task activated the extension: {calls:?}"
    );
    let subscribes: Vec<_> = calls.iter().filter(|c| c.0 == "SubscribeToTask").collect();
    assert!(
        !subscribes.is_empty() && subscribes.iter().all(|c| c.2.ends_with("-s1")),
        "{calls:?}"
    );
    // the parent's context is not the session's: the real values meet the adapter's check, so nothing
    // the agent said of sessions was dropped
    assert!(
        (rig.child_session_drops)()
            .dropped
            .iter()
            .all(|(_, n)| *n == 0),
        "{:?}",
        (rig.child_session_drops)().dropped
    );
}

// The mock's tests share its request journal and one task id space: they run one after the other.
static SESSIONS_MOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

#[tokio::test]
async fn the_sessions_mock_is_one_child_thread_followed_by_task_and_counted_once() {
    // child-sessions/v1 (ADR 0072), as adam serves it: the first task of the stream says its
    // sessions ([]), the session is opened by an event while the parent works, the parent ends with
    // the helper still running, and the round (held 2.5 s by the mock) reports and closes it
    let Some(url) = mock(SESSIONS_URL) else {
        return;
    };
    let _one = SESSIONS_MOCK.lock().await;
    // a poll shorter than the parent's stream (the mock dribbles it over 2 s), longer than the time
    // to the first event: a stream whose agent sends events is not polled, so the parent is read once
    let (rig, id, parent, child, log) =
        run_sessions(&url, "delegate the plan", Duration::from_millis(1000)).await;
    assert_one_child_followed_by_task(&url, &rig, &id, &parent, &child, &log).await;
    let reads = rpc_calls(&url)
        .await
        .into_iter()
        .filter(|c| c.0 == "GetTask" && !c.2.ends_with("-s1"))
        .count();
    assert_eq!(reads, 1, "the parent is read once, at its end, not polled");
    let sends = activations(&url).await;
    assert_eq!(sends.len(), 1, "{sends:?}");
    assert!(sends[0].0.contains(CHILD_SESSIONS_EXTENSION));
    assert!(sends[0].1.iter().any(|e| e == CHILD_SESSIONS_EXTENSION));
}

#[tokio::test]
async fn the_sessions_mock_with_no_events_is_followed_by_reading_the_parent_task() {
    // an agent that sends no events and no sessions object: the orchestrator reads the task, every
    // second while the stream is open and once more at its end; the result is the same
    let Some(url) = mock(SESSIONS_URL) else {
        return;
    };
    let _one = SESSIONS_MOCK.lock().await;
    let (rig, id, parent, child, log) = run_sessions(
        &url,
        "delegate the plan [mock:sessions-poll]",
        Duration::from_millis(1000),
    )
    .await;
    assert_one_child_followed_by_task(&url, &rig, &id, &parent, &child, &log).await;
    let reads = rpc_calls(&url)
        .await
        .into_iter()
        .filter(|c| c.0 == "GetTask" && !c.2.ends_with("-s1"))
        .count();
    assert!(
        reads > 1,
        "the parent task is polled while it streams: {reads}"
    );
}

#[tokio::test]
async fn the_sessions_mock_takes_a_persons_start_and_close_and_refuses_as_adam_does() {
    // a person starts a session from the parent (202, the outcome in the parent's log), the mock
    // refuses a start in adam's words, and a close ends the session
    let Some(url) = mock(SESSIONS_URL) else {
        return;
    };
    let _one = SESSIONS_MOCK.lock().await;
    let (rig, id, _parent, _child, _log) =
        run_sessions(&url, "delegate the plan", Duration::from_millis(1000)).await;
    reset_journal(&url).await;
    let start = |text: &str, request: &str| {
        serde_json::json!({
            "id": request, "agent": "planner", "description": "Find the writers",
            "text": text, "keepOpen": true,
        })
    };
    let (status, body) = rig
        .chat
        .post(
            &format!("/api/threads/{id}/sessions"),
            Some(start(
                "List every place the writers are named",
                "00000000-0000-7000-8000-0000000000b1",
            )),
        )
        .await;
    assert_eq!(status, 202, "{body}");
    let after = eventually_events(&rig, &id, |e| {
        e.iter().any(|x| x["kind"] == "child_session_start_ended")
    })
    .await;
    let ended = after
        .iter()
        .find(|e| e["kind"] == "child_session_start_ended")
        .unwrap();
    assert_eq!(ended["data"]["outcome"], "opened", "{ended}");
    let child = ended["data"]["thread"].as_str().unwrap().to_owned();
    assert!(
        ended["data"]["session"]
            .as_str()
            .unwrap()
            .contains(".keep-true."),
        "{ended}"
    );
    rig.chat.wait_state(&child, "done").await;
    let log = rig.chat.events(&child).await;
    assert_eq!(log[0]["kind"], "user_message");
    assert_eq!(
        log[0]["data"]["text"],
        "List every place the writers are named"
    );

    // the agent's own limit, in its words, reaches the person as the outcome's reason
    let (status, body) = rig
        .chat
        .post(
            &format!("/api/threads/{id}/sessions"),
            Some(start(
                "[mock:refuse-working] too many",
                "00000000-0000-7000-8000-0000000000b2",
            )),
        )
        .await;
    assert_eq!(status, 202, "{body}");
    let after = eventually_events(&rig, &id, |e| {
        e.iter()
            .filter(|x| x["kind"] == "child_session_start_ended")
            .count()
            >= 2
    })
    .await;
    let reason = after
        .iter()
        .filter(|e| e["kind"] == "child_session_start_ended")
        .find(|e| e["data"]["outcome"] == "failed")
        .map(|e| e["data"]["reason"].as_str().unwrap().to_owned())
        .expect("a failed outcome");
    assert!(
        reason.starts_with("4 rounds are already working in this context"),
        "{reason}"
    );

    // a close: 202, and the session ends closed
    let (status, body) = rig
        .chat
        .post(
            &format!("/api/threads/{child}/session/close"),
            Some(serde_json::json!({})),
        )
        .await;
    assert_eq!(status, 202, "{body}");
    for _ in 0..200 {
        if rig.chat.thread(&child).await["childOf"]["state"] == "closed" {
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("the session never closed");
}

#[tokio::test]
async fn an_agent_whose_card_does_not_list_usage_is_not_asked_for_it_and_logs_none() {
    let Some(url) = mock(MOCK_URL) else { return };
    let rig = rig(&[("mock-coder", &url)]).await;
    let id = rig
        .chat
        .create_thread("mock-coder", "add a usage endpoint", None)
        .await;
    rig.chat.wait_state(&id, "done").await;
    let events = rig.chat.events(&id).await;
    assert!(
        events
            .iter()
            .all(|e| e["kind"] != "model_usage" && e["kind"] != "model_usage_total")
    );
    let asked = activations(&url).await;
    assert!(!asked.is_empty());
    assert!(
        asked
            .iter()
            .all(|(h, m)| !h.contains(USAGE_URI) && !m.iter().any(|e| e == USAGE_URI)),
        "{asked:?}"
    );
}

/// The tier each `SendStreamingMessage` the WireMock at `base` received carried in its metadata
/// under the access-tier URI (`None` when it carried none), with the activation it came with.
async fn tiers_sent(base: &str) -> Vec<(Option<String>, bool, bool)> {
    let journal: serde_json::Value =
        reqwest::get(format!("{}/__admin/requests", base.trim_end_matches('/')))
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
    let asked = activations(base).await;
    let bodies: Vec<serde_json::Value> = journal["requests"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|r| serde_json::from_str(r["request"]["body"].as_str()?).ok())
        .filter(|b: &serde_json::Value| b["method"] == "SendStreamingMessage")
        .collect();
    assert_eq!(bodies.len(), asked.len());
    bodies
        .iter()
        .zip(asked)
        .map(|(body, (header, extensions))| {
            (
                body["params"]["message"]["metadata"][ACCESS_TIER_EXTENSION]["tier"]
                    .as_str()
                    .map(str::to_owned),
                header.contains(ACCESS_TIER_EXTENSION),
                extensions.iter().any(|e| e == ACCESS_TIER_EXTENSION),
            )
        })
        .collect()
}

/// A run on `agent` with `text`, naming `tier` when given: the status and, when it was accepted,
/// the thread.
async fn run_with_tier(
    chat: &Chat,
    agent: &str,
    text: &str,
    tier: Option<&str>,
) -> (u16, serde_json::Value, String) {
    let thread = uuid::Uuid::now_v7().to_string();
    let extra = match tier {
        Some(tier) => serde_json::json!({"forwardedProps": {"vymalo.tier": tier}}),
        None => serde_json::json!({}),
    };
    let body = Chat::agui_input(&thread, "run-1", &[("msg-1", text)], extra);
    let response = chat.agui_post(agent, &body).await;
    let status = response.status().as_u16();
    let problem = if status == 200 {
        serde_json::Value::Null
    } else {
        serde_json::from_slice(&response.bytes().await.unwrap()).unwrap_or_default()
    };
    (status, problem, thread)
}

#[tokio::test]
async fn the_tiered_mock_is_sent_the_tier_a_message_names_and_its_echo_is_logged() {
    // access-tier/v1 (ADR 0061): the card lists the extension, so a message that names a tier
    // activates it and carries the tier; the mock echoes it on its task and its working update, which
    // the adapter logs once on `agent_status`; a message that names none activates nothing
    let Some(url) = mock(TIERED_URL) else { return };
    let rig = rig(&[("mock-tiered", &url)]).await;
    let (status, _, plan) =
        run_with_tier(&rig.chat, "mock-tiered", "fix the test", Some("plan")).await;
    assert_eq!(status, 200);
    rig.chat.wait_state(&plan, "done").await;
    let events = rig.chat.events(&plan).await;
    assert_eq!(events[0]["kind"], "user_message");
    assert_eq!(events[0]["data"]["tier"], "plan");
    let echoed: Vec<&serde_json::Value> = events
        .iter()
        .filter(|e| e["kind"] == "agent_status" && e["data"].get("tier").is_some())
        .collect();
    assert_eq!(echoed.len(), 1, "{events:?}");
    assert_eq!(echoed[0]["data"]["tier"], "plan");
    assert!(
        events.iter().any(|e| e["data"]["detail"]
            .as_str()
            .is_some_and(|t| t.contains("Worked under the tier: plan."))),
        "{events:?}"
    );
    // the viewer's message carries it in its metadata
    let mut viewer = rig.chat.agui_connect(&plan, None, false).await;
    let frames = viewer
        .frames_until(Duration::from_secs(30), |f| {
            f.event["type"] == "RUN_FINISHED"
        })
        .await;
    let start = frames
        .iter()
        .find(|f| f.event["type"] == "TEXT_MESSAGE_START" && f.event["role"] == "user")
        .unwrap();
    assert_eq!(start.event["metadata"]["vymalo.tier"], "plan");

    let (status, _, none) = run_with_tier(&rig.chat, "mock-tiered", "and another", None).await;
    assert_eq!(status, 200);
    rig.chat.wait_state(&none, "done").await;
    let events = rig.chat.events(&none).await;
    assert!(events[0]["data"].get("tier").is_none());
    assert!(
        events
            .iter()
            .all(|e| e["kind"] != "agent_status" || e["data"].get("tier").is_none())
    );

    let sent = tiers_sent(&url).await;
    assert!(
        sent.contains(&(Some("plan".to_owned()), true, true)),
        "a named tier is in the metadata and activated twice: {sent:?}"
    );
    assert!(
        sent.contains(&(None, false, false)),
        "no tier names, nothing activates: {sent:?}"
    );
}

#[tokio::test]
async fn a_tier_the_plain_agent_does_not_list_is_refused_before_anything_is_written() {
    let Some(url) = mock(MOCK_URL) else { return };
    let rig = rig(&[("mock-coder", &url)]).await;
    let (status, problem, thread) =
        run_with_tier(&rig.chat, "mock-coder", "fix the test", Some("plan")).await;
    assert_eq!(status, 422, "{problem}");
    assert_eq!(
        problem["detail"],
        "this agent does not take the tier 'plan'"
    );
    assert_eq!(rig.chat.get(&format!("/api/threads/{thread}")).await.0, 404);
    let (status, problem, _) =
        run_with_tier(&rig.chat, "mock-coder", "fix the test", Some("yolo")).await;
    assert_eq!(status, 400, "{problem}");
}
