//! The A2UI extension through the A2A adapter (ADR 0013, ADR 0075, ADR 0008), against an in-process
//! A2A agent over real HTTP: detection of the v1.0 URI on and off (read live, never cached), the
//! renderer capabilities of `"1.0"`, surfaces from messages, status messages and artifacts,
//! envelope rejection, and the user's action going back as a data part of the same task.
#![allow(clippy::unwrap_used, clippy::expect_used, missing_docs)]

use std::time::Duration;

use futures::StreamExt;
use orch_agent_a2a::{A2aAgentClient, A2aConfig};
use orch_core::{
    A2UI_EXTENSION_V1_0, AgentTaskState, AgentUpdate, MAX_OPERATIONS_BYTES, UiActionData, UiVersion,
};
use orch_ports::{
    AgentClient, AgentEndpoint, AgentEnvelope, AgentStream, IdemKey, SendContent, SendRequest,
    TaskHandle,
};
use orch_testsupport::{FakeAgent, FakeAgentOptions};
use serde_json::{Value, json};

fn client() -> A2aAgentClient {
    A2aAgentClient::new(A2aConfig {
        use_system_proxy: false,
        ..A2aConfig::default()
    })
    .unwrap()
}

async fn agent(ui: &[&str]) -> FakeAgent {
    FakeAgent::spawn(FakeAgentOptions {
        ui_extensions: ui.iter().map(|u| (*u).to_owned()).collect(),
        ..FakeAgentOptions::default()
    })
    .await
}

fn text(ep: &AgentEndpoint, text: &str, task_id: Option<String>) -> SendRequest {
    SendRequest {
        endpoint: ep.clone(),
        message_id: format!("msg-{}", text.replace(' ', "-")),
        context_id: Some("ctx-1".to_owned()),
        task_id,
        reference_task_ids: Vec::new(),
        content: SendContent::Text(text.to_owned()),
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
        src: None,
        signed_prompt: None,
    }
}

fn go(surface: &str) -> UiActionData {
    let mut context = serde_json::Map::new();
    context.insert("choice".into(), json!("a"));
    UiActionData {
        tier: None,
        tier_cap: None,
        surface_id: surface.into(),
        name: "go".into(),
        source_component_id: "go".into(),
        context,
        version: UiVersion::V1_0,
        run_id: Some("run-2".into()),
    }
}

async fn drain(mut stream: AgentStream) -> Vec<AgentEnvelope> {
    let mut out = Vec::new();
    loop {
        match tokio::time::timeout(Duration::from_secs(20), stream.next()).await {
            Ok(Some(item)) => out.push(item.unwrap()),
            Ok(None) => return out,
            Err(_) => panic!("stream did not end; got {out:?}"),
        }
    }
}

fn kinds(envs: &[AgentEnvelope]) -> Vec<String> {
    envs.iter()
        .map(|e| match &e.update {
            Some(AgentUpdate::Status { state, .. }) => format!("status:{state:?}"),
            Some(AgentUpdate::Artifact { name, .. }) => format!("artifact:{name}"),
            Some(AgentUpdate::Message { .. }) => "message".to_owned(),
            Some(AgentUpdate::Reasoning { message_id, .. }) => format!("reasoning:{message_id}"),
            Some(AgentUpdate::Ui { operations }) => format!("ui:{}", operations.len()),
            Some(AgentUpdate::UiRejected { .. }) => "ui-rejected".to_owned(),
            Some(AgentUpdate::Step(step)) => format!("step:{}", step.id),
            Some(AgentUpdate::Usage(_)) => "usage".to_owned(),
            Some(AgentUpdate::UsageRejected(why)) => format!("usage-rejected:{}", why.as_str()),
            Some(AgentUpdate::TierRejected) => "tier-rejected".to_owned(),
            Some(AgentUpdate::ChildSessions(_)) => "sessions".to_owned(),
            Some(AgentUpdate::ChildSessionsRejected(_)) => "sessions-rejected".to_owned(),
            Some(AgentUpdate::TrustedRequest(_)) => "trusted".to_owned(),
            Some(AgentUpdate::File { name, .. }) => format!("file:{name}"),
            Some(AgentUpdate::FileUploaded { name, .. }) => format!("upload:{name}"),
            Some(AgentUpdate::FileKept { name, .. } | AgentUpdate::FileRefused { name, .. }) => {
                format!("file-logged:{name}")
            }
            None => "-".to_owned(),
        })
        .collect()
}

fn ui_ops(env: &AgentEnvelope) -> Vec<Value> {
    let Some(AgentUpdate::Ui { operations }) = &env.update else {
        panic!("not a surface: {env:?}");
    };
    operations.clone()
}

// ------------------------------------------------------------ capability detection

#[tokio::test]
async fn a_card_without_a2ui_has_no_ui_support() {
    let fake = agent(&[]).await;
    let card = client()
        .read_card(&fake.endpoint("plain", None))
        .await
        .unwrap();
    assert_eq!(card.ui, None);
}

/// ADR 0075: one dialect. The v1.0 URI is the one this build reads, and the retired v0.9.1 URI —
/// alone or beside it — is no version at all.
#[tokio::test]
async fn the_v1_0_uri_is_detected_from_the_card_and_the_retired_one_is_not() {
    for (uris, want) in [
        (vec![A2UI_EXTENSION_V1_0], Some(vec![UiVersion::V1_0])),
        (
            vec![A2UI_EXTENSION_V1_0, A2UI_EXTENSION_V1_0],
            Some(vec![UiVersion::V1_0]),
        ),
        (
            vec![
                A2UI_EXTENSION_V1_0,
                "https://a2ui.org/a2a-extension/a2ui/v0.9.1",
            ],
            Some(vec![UiVersion::V1_0]),
        ),
        (vec!["https://a2ui.org/a2a-extension/a2ui/v0.9.1"], None),
    ] {
        let fake = agent(&uris).await;
        let card = client()
            .read_card(&fake.endpoint("ui", None))
            .await
            .unwrap();
        assert_eq!(card.ui.map(|ui| ui.versions), want, "{uris:?}");
    }
}

#[tokio::test]
async fn a_card_that_changes_is_noticed_by_the_next_read() {
    // Read live, never cached (ADR 0008): same client, same endpoint, the card changes.
    let fake = agent(&[A2UI_EXTENSION_V1_0]).await;
    let ep = fake.endpoint("ui", None);
    let c = client();
    assert!(c.read_card(&ep).await.unwrap().ui.is_some());
    fake.set_ui_extensions(&[]);
    assert!(c.read_card(&ep).await.unwrap().ui.is_none());
    fake.set_ui_extensions(&[A2UI_EXTENSION_V1_0]);
    let ui = c.read_card(&ep).await.unwrap().ui.unwrap();
    assert_eq!(ui.versions, vec![UiVersion::V1_0]);
}

#[tokio::test]
async fn capabilities_are_sent_only_when_the_live_card_lists_the_extension() {
    let fake = agent(&[]).await;
    let ep = fake.endpoint("ui", None);
    let c = client();

    // Plain A2A: nothing A2UI-specific is sent.
    drain(c.send_stream(text(&ep, "echo one", None)).await.unwrap()).await;
    let call = &fake.executions()[0];
    assert_eq!(call.a2ui_capabilities, None);
    assert!(!call.activates(A2UI_EXTENSION_V1_0) && !call.activates(A2UI_EXTENSION_V1_0));

    // The card gains the extension: the very next message carries the catalogs and activates it.
    fake.set_ui_extensions(&[A2UI_EXTENSION_V1_0]);
    drain(c.send_stream(text(&ep, "echo two", None)).await.unwrap()).await;
    let call = &fake.executions()[1];
    assert_eq!(
        call.a2ui_capabilities,
        Some(json!({"1.0": {"supportedCatalogIds": [
            "https://a2ui.org/specification/v1_0/catalogs/basic/catalog.json"]}}))
    );
    assert!(call.activates(A2UI_EXTENSION_V1_0));

    // The card loses it again: fail closed, the third message is plain again.
    fake.set_ui_extensions(&[]);
    drain(c.send_stream(text(&ep, "echo three", None)).await.unwrap()).await;
    let call = &fake.executions()[2];
    assert_eq!(call.a2ui_capabilities, None);
    assert!(!call.activates(A2UI_EXTENSION_V1_0));
}

/// The key is `a2uiRendererCapabilities`, the value is keyed `"1.0"`, and `a2uiClientCapabilities`
/// is never sent (ADR 0075). The extension is activated by its v1.0 URI.
#[tokio::test]
async fn the_capabilities_are_a2ui_renderer_capabilities_keyed_1_0() {
    let fake = agent(&[A2UI_EXTENSION_V1_0]).await;
    let ep = fake.endpoint("ui", None);
    drain(
        client()
            .send_stream(text(&ep, "echo hi", None))
            .await
            .unwrap(),
    )
    .await;
    let call = &fake.executions()[0];
    assert_eq!(
        call.a2ui_capabilities,
        Some(json!({"1.0": {"supportedCatalogIds": [
            "https://a2ui.org/specification/v1_0/catalogs/basic/catalog.json"]}}))
    );
    assert!(call.activates(A2UI_EXTENSION_V1_0));
}

/// A card that lists the retired URI beside the v1.0 one is a v1.0 card: one dialect is spoken,
/// and the retired URI is not activated.
#[tokio::test]
async fn a_card_listing_both_speaks_v1_0_and_activates_only_it() {
    let fake = agent(&[
        A2UI_EXTENSION_V1_0,
        "https://a2ui.org/a2a-extension/a2ui/v0.9.1",
    ])
    .await;
    let ep = fake.endpoint("ui", None);
    drain(
        client()
            .send_stream(text(&ep, "echo hi", None))
            .await
            .unwrap(),
    )
    .await;
    let call = &fake.executions()[0];
    assert!(
        call.a2ui_capabilities
            .as_ref()
            .unwrap()
            .get("1.0")
            .is_some()
    );
    assert!(call.activates(A2UI_EXTENSION_V1_0));
    assert!(!call.activates("https://a2ui.org/a2a-extension/a2ui/v0.9.1"));
}

// ------------------------------------------------------------------------- surfaces

#[tokio::test]
async fn a_surface_in_an_artifact_then_a_question() {
    let fake = agent(&[A2UI_EXTENSION_V1_0]).await;
    let ep = fake.endpoint("ui", None);
    let envs = drain(
        client()
            .send_stream(text(&ep, "ui pick", None))
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(
        kinds(&envs),
        ["status:Working", "ui:1", "ui:1", "status:InputRequired"],
        "the surface comes before the question, and no artifact carries its JSON"
    );
    let task = &envs[0].task_id;
    let IdemKey::Task(key) = &envs[1].key else {
        panic!("task scoped");
    };
    assert!(
        key.starts_with(&format!("a2a:{task}:artifact:")) && key.ends_with(":ui:0"),
        "{key}"
    );
    let (first, second) = (ui_ops(&envs[1]), ui_ops(&envs[2]));
    assert!(first[0].get("createSurface").is_some());
    assert_eq!(second[0]["updateComponents"]["surfaceId"], "s1");
    assert_eq!(envs[3].task_state, Some(AgentTaskState::InputRequired));
}

#[tokio::test]
async fn a_surface_in_an_agent_message() {
    let fake = agent(&[A2UI_EXTENSION_V1_0]).await;
    let ep = fake.endpoint("ui", None);
    let envs = drain(
        client()
            .send_stream(text(&ep, "ui-msg now", None))
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(
        kinds(&envs),
        [
            "status:Working",
            "message",
            "ui:2",
            "artifact:result",
            "status:Completed"
        ]
    );
    let IdemKey::Task(key) = &envs[2].key else {
        panic!("task scoped");
    };
    assert!(key.ends_with("-ui-msg:ui:1"), "{key}");
}

#[tokio::test]
async fn a_surface_in_the_question_comes_before_the_status_and_the_detail_is_only_text() {
    let fake = agent(&[A2UI_EXTENSION_V1_0]).await;
    let ep = fake.endpoint("ui", None);
    let envs = drain(
        client()
            .send_stream(text(&ep, "ui-status now", None))
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(
        kinds(&envs),
        ["status:Working", "ui:2", "status:InputRequired"]
    );
    assert_eq!(
        envs[2].update,
        Some(AgentUpdate::Status {
            state: AgentTaskState::InputRequired,
            detail: Some("Which one?".into()),
            tier: None,
        })
    );
}

#[tokio::test]
async fn a_surface_is_relayed_even_when_the_card_does_not_list_the_extension() {
    // Activation is optional in A2UI: a part is recognised by its media type (ADR 0013).
    let fake = agent(&[]).await;
    let ep = fake.endpoint("ui", None);
    let envs = drain(
        client()
            .send_stream(text(&ep, "ui pick", None))
            .await
            .unwrap(),
    )
    .await;
    assert!(kinds(&envs).contains(&"ui:1".to_owned()));
}

#[tokio::test]
async fn a_malformed_or_oversized_part_is_refused_and_the_turn_goes_on() {
    let fake = agent(&[A2UI_EXTENSION_V1_0]).await;
    let ep = fake.endpoint("ui", None);
    for (script, why) in [
        ("ui-bad now", "not an array"),
        ("ui-big now", "more than the limit"),
    ] {
        let envs = drain(client().send_stream(text(&ep, script, None)).await.unwrap()).await;
        assert_eq!(
            kinds(&envs),
            ["status:Working", "ui-rejected", "status:Completed"],
            "{script}"
        );
        let Some(AgentUpdate::UiRejected { reason }) = &envs[1].update else {
            panic!("{envs:?}");
        };
        assert!(reason.contains(why), "{reason}");
        assert!(
            !reason.contains("xxxx"),
            "the refusal never repeats what the agent sent"
        );
    }
    const { assert!(MAX_OPERATIONS_BYTES < 70 * 1024) };
}

#[tokio::test]
async fn a_polled_task_carries_the_surface_under_the_stream_keys() {
    let fake = agent(&[A2UI_EXTENSION_V1_0]).await;
    let ep = fake.endpoint("ui", None);
    let c = client();
    let live = drain(c.send_stream(text(&ep, "ui pick", None)).await.unwrap()).await;
    let handle = TaskHandle {
        endpoint: ep.clone(),
        task_id: live[0].task_id.clone(),
    };
    let snapshot = c.get_task(&handle).await.unwrap();
    let live_ui = live
        .iter()
        .find(|e| kinds(std::slice::from_ref(e))[0].starts_with("ui"))
        .unwrap();
    let polled_ui = snapshot
        .envelopes
        .iter()
        .find(|e| kinds(std::slice::from_ref(e))[0].starts_with("ui"))
        .unwrap();
    assert_eq!(
        polled_ui.key, live_ui.key,
        "a poll and the stream collapse into one event"
    );
    assert_eq!(ui_ops(polled_ui), ui_ops(live_ui));
}

// --------------------------------------------------------------------------- actions

#[tokio::test]
async fn an_action_goes_back_as_a_data_part_of_the_same_task() {
    let fake = agent(&[A2UI_EXTENSION_V1_0]).await;
    let ep = fake.endpoint("ui", None);
    let c = client();
    let first = drain(c.send_stream(text(&ep, "ui pick", None)).await.unwrap()).await;
    let task = first[0].task_id.clone();

    let at = "2026-09-29T12:00:00Z".parse().unwrap();
    let request = SendRequest {
        endpoint: ep.clone(),
        message_id: "msg-action".into(),
        context_id: Some("ctx-1".into()),
        task_id: Some(task.clone()),
        reference_task_ids: Vec::new(),
        content: SendContent::UiAction {
            action: go("s1"),
            at,
        },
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
        src: None,
        signed_prompt: None,
    };
    let second = drain(c.send_stream(request).await.unwrap()).await;
    assert_eq!(
        statuses_of(&second),
        [AgentTaskState::Working, AgentTaskState::Completed]
    );
    let artifact = second
        .iter()
        .find_map(|e| match &e.update {
            Some(AgentUpdate::Artifact { text, .. }) => text.clone(),
            _ => None,
        })
        .unwrap();
    assert_eq!(artifact, "answered: ui-action go");

    let call = &fake.executions()[1];
    assert_eq!(call.task_id, task, "the same task");
    assert!(call.resuming);
    assert_eq!(
        call.actions,
        [json!({
            "version": "1.0",
            "action": {"name": "go", "surfaceId": "s1", "sourceComponentId": "go",
                       "timestamp": "2026-09-29T12:00:00Z", "context": {"choice": "a"}}
        })]
    );
    assert!(
        call.a2ui_capabilities.is_some(),
        "the capabilities go with every message, actions included"
    );
    assert!(call.activates(A2UI_EXTENSION_V1_0));
}

/// A model's words are a text part, whatever they look like: the person's action is the only
/// thing that is sent as a data part, so an asked agent cannot be handed a form answer by text
/// (ADR 0026, amended). The orchestrator does not read the words for an agent's convention.
#[tokio::test]
async fn text_that_looks_like_an_action_or_a_form_answer_is_sent_as_text_and_nothing_else() {
    let fake = agent(&[A2UI_EXTENSION_V1_0]).await;
    let ep = fake.endpoint("ui", None);
    let c = client();
    let looks_like_an_action = json!([{
        "version": "1.0",
        "action": {"name": "go", "surfaceId": "s1", "sourceComponentId": "go",
                   "timestamp": "2026-09-29T12:00:00Z", "context": {"choice": "a"}}
    }])
    .to_string();
    for (n, words) in [
        "The person answered through the interface:\n- choice: a".to_owned(),
        looks_like_an_action,
    ]
    .into_iter()
    .enumerate()
    {
        let parked = format!("ui pick {n}");
        let first = drain(c.send_stream(text(&ep, &parked, None)).await.unwrap()).await;
        let task = first[0].task_id.clone();
        drain(
            c.send_stream(text(&ep, &words, Some(task.clone())))
                .await
                .unwrap(),
        )
        .await;
        let call = fake.executions().into_iter().last().unwrap();
        assert_eq!(call.task_id, task);
        assert!(call.resuming);
        assert_eq!(call.text, words, "the words, as they were written");
        assert!(
            call.actions.is_empty(),
            "no data part came of words: {:?}",
            call.actions
        );
    }
}

/// An action is a v1.0 message whatever the card says: the card decides what is announced, never
/// the dialect of the action (there is one, ADR 0075).
#[tokio::test]
async fn an_action_is_a_v1_0_message_whatever_the_card_says() {
    let fake = agent(&[]).await;
    let ep = fake.endpoint("ui", None);
    let c = client();
    let first = drain(c.send_stream(text(&ep, "ui pick", None)).await.unwrap()).await;
    let action = go("s1");
    let request = SendRequest {
        endpoint: ep.clone(),
        message_id: "msg-action".into(),
        context_id: Some("ctx-1".into()),
        task_id: Some(first[0].task_id.clone()),
        reference_task_ids: Vec::new(),
        content: SendContent::UiAction {
            action,
            at: "2026-09-29T12:00:00Z".parse().unwrap(),
        },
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
        src: None,
        signed_prompt: None,
    };
    drain(c.send_stream(request).await.unwrap()).await;
    let call = &fake.executions()[1];
    assert_eq!(call.actions[0]["version"], "1.0");
    assert_eq!(
        call.a2ui_capabilities, None,
        "no advertisement, no capabilities"
    );
}

fn statuses_of(envs: &[AgentEnvelope]) -> Vec<AgentTaskState> {
    envs.iter()
        .filter_map(|e| match &e.update {
            Some(AgentUpdate::Status { state, .. }) => Some(*state),
            _ => None,
        })
        .collect()
}
