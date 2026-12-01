//! An in-process A2A 1.0 agent for tests, built on `a2a-server-lf`'s `DefaultRequestHandler`.
//!
//! It serves a card at `/.well-known/agent-card.json` (public) and JSON-RPC at `/a2a`
//! (optionally behind a bearer check that answers 401 without a JSON-RPC body, like a real
//! proxy). Like the SDK's handler, task execution continues when the client disconnects, and
//! `SubscribeToTask` works only while a task executes.
//!
//! Behaviour is chosen by the first word of the user's message:
//!
//! | word | behaviour |
//! |---|---|
//! | `echo` (or anything else) | `working`, artifact `echo: <text>` with a PR URL, `completed` |
//! | `ask` | `working`, `input-required("Which branch?")`; the follow-up on the same task: `working`, artifact `answered: <text>`, `completed` |
//! | `artifact-answer` | `working`, then what kagent's Go runtime streams (v0.10.3, `go/adk/pkg/a2a/executor.go`): the reply as `working` statuses whose agent message carries it, two deltas marked `adk_partial` and then the whole `<answer>` (the message text after the word), then the **same text as ONE unnamed artifact** (a fresh id, no name, no append, `lastChunk`), then `completed` with no message. Nothing is streamed under `text-stream/v1` and no `Message` is sent: the answer is only in the artifact (and in the working statuses' words) |
//! | `gate` | `working`, then waits for [`FakeAgent::release_gate`], then artifact and `completed` |
//! | `slow` | `working`, then runs until cancelled |
//! | `steerable` | `working`, then waits for [`FakeAgent::release_gate`] and, meanwhile, reads every message that is sent into the running task (`steer/v1`, ADR 0036, see below): each is answered at its next step with an agent `Message` `steered: <text>` (ids `steered-<n>`, `n` from 1); then artifact `echo: <text>` and `completed` |
//! | `chunks` | `working`, one artifact sent as three appended chunks, `completed` |
//! | `fail` | `working`, `failed("scripted failure")` |
//! | `talk` | `working`, `working("Reading the repository")`, an agent `Message` "Plan: add a test", artifact `echo: <text>`, `completed` |
//! | `messages` | `working`, two agent `Message` frames (`message one`, `message two`, ids `<task>-msg-<n>`), artifact `echo: <text>`, `completed`; when the text also contains the word `gate`, it waits for [`FakeAgent::release_gate`] after the messages |
//! | `steps` | `working`, then the work as nested steps (`steps/v1`, ADR 0025, reported the way a card that lists the extension asks for): a sub-agent step `OpenCode` (`tool:c2`), a command `npm test` under it (`acp:c2:1`, called with `{command, cwd, env}`, whose `NPM_TOKEN` the core redacts, and that fails with the detail `1 failed` and the error text as its `output`), the sub-agent's end, the agent `Message` "Done.", `completed("Done.")`. The fake reports them whether or not the request activated the extension: the orchestrator reads the response as data ([`Call::activates_steps`] says whether it was asked) |
//! | `steps-io-bad` | `working`, one tool step whose `input` is a string and whose `output` has no text: the step is kept, the members are dropped (ADR 0030), `completed("Done.")` |
//! | `steps-io-big` | `working`, one tool step with a 5000-character argument and a 20 000-character result: both are cut by the core (ADR 0030), `completed("Done.")` |
//! | `steps-ask` | `working`, the sub-agent step and a command `rm -rf build` under it that is `waiting`, then `input-required("Allow rm -rf build?")`; the follow-up on the same task: `working`, the command and the sub-agent end, `completed("Done.")` |
//! | `steps-chatty` | `working`, one step that reports `running` twenty times, then ends, `completed`: what the log's bound is tested with |
//! | `usage` | `working`, then the tokens of its model calls (`usage/v1`, ADR 0056) as call reports in the **event's** metadata of `working` updates with no message: `c1` (the agent's own, [`USAGE_CALL_C1`]), a sub-agent step `Researcher` (`tool:c2`), `c2` under it (`stepId` `tool:c2`, [`USAGE_CALL_C2`]), the step's end, `c3` (the agent's own, written with doubles as an A2A server may hand back numbers: [`USAGE_CALL_C3`]); a `Task` frame (still `working`) whose metadata holds the totals ([`usage_totals_entry`]) as adam keeps them on the task, then the agent `Message` "Done." and `completed("Done.")` with **no** totals in the event: a client that streams reads them from the task (`GetTask`). The fake reports whether or not the request activated the extension |
//! | `usage-inline` | as `usage`, but the `completed` update also carries a totals entry of its own (one model, not the task's two): the contract keeps the totals on the task, so this one is not read and the task is |
//! | `usage-sandbox` | as `usage`, but the totals on the task also carry a `sandbox` ([`usage_totals_entry_with_sandbox`]: a pod, one entry, adam-rs ADR 0043); no golden uses it, because a change to a golden's frames raises the projection version |
//! | `usage-sandbox-bad` | `working`, the call `c1`, a `Task` frame whose totals are one model and a `sandbox` whose `commands` has a fraction ([`usage_totals_entry_bad_sandbox`]), the agent `Message` "Done.", `completed("Done.")`: the totals are logged without the sandbox and the drop is counted, never a failure |
//! | `usage-bad` | `working`, a call report whose `totalTokens` is not the sum, then `completed("Done.")`: dropped and counted, never a failure |
//! | `stream` | `working`, then a reply streamed as it is written (`text-stream/v1`, ADR 0027): [`STREAM_PIECES`] as seven chunks about 150 ms apart (the stream id is `<task>-reply`, [`stream_id`]), the last one `lastChunk`, then `completed` whose message states the whole text ([`stream_text`]) under that id. The fake sends the chunks whether or not the request activated the extension: the orchestrator reads the response as data ([`Call::activates_text_stream`] says whether it was asked) |
//! | `reasoning` | `working`, then what the model thought, streamed before the reply (`text-stream/v1` with `kind: "reasoning"`, ADR 0044): [`REASONING_PIECES`] as three chunks about 150 ms apart, the last one `lastChunk`, in the stream `<task>-thinking` ([`reasoning_id`]); then the reply as the `stream` script sends it (`<task>-reply`), and `completed` whose message states the reply's whole text. **Nothing states the reasoning whole**: the orchestrator collects the chunks |
//! | `reasoning-abandon` | `working`, two chunks of reasoning, then the last chunk marked `abandoned`, then the reply as `stream` sends it: the log holds the reasoning as far as it went, marked truncated |
//! | `stream-abandon` | `working`, two chunks of a reply, then the last chunk marked `abandoned` (the generation failed), then `failed("the model failed")`: nothing states the text |
//! | `stream-words` | `working`, words before a tool call streamed and stated on a `working` status (stream `<task>-words`), a tool step, then the answer streamed (`<task>-reply`) and stated on `completed`: two messages for the log |
//! | `turn-output` | `working`, words before a tool call stated on a `working` status (stream `<task>-words`), a tool step, the agent announces its answer with the `turn_output` thread tool ([`announce`](crate::announce), with the grant of its message; `turn-output-twice` says a draft first and then the answer, which replaces it) and finishes with a short line stated on `completed` (stream `<task>-reply`): for the log, a `working` message, the announced answer (`purpose: answer`, `via: turn_output`), the closing line as a `working` message (the core's rule once an answer is announced) and the status that keeps it as its `detail`. With no usable grant the task fails and says why |
//! | `stream-marker` | `working`, then `completed` whose message states the whole text under `<task>-reply` and no chunk was ever sent: an agent that cannot stream, or a client that missed the chunks |
//! | `auth` | `working`, `auth-required("github")`; the follow-up on the same task behaves like the one of `ask` |
//! | `ui` | `working`, two artifacts that are only A2UI parts (surface `s1`: a `createSurface`, then an `updateComponents` with a button), `input-required("Pick one")`; the follow-up (an A2UI action, or text) answers like `ask` |
//! | `choices` | as `ui`, but the surface is one `Choices` of three questions under the web's own catalog ([`UI_CATALOG_ID`]) and the question is "Three questions"; the follow-up (the person's answers, an action named `answer`) is answered `answered: ui-action answer db=pg auth=none deploy=k8s,compose` (what was chosen, in question order) |
//! | `thread-tools` | `working`, then calls back the thread's MCP endpoint with the grant of its message (`thread-tools/v1`: [`call_back`](crate::call_back)), lists the tools and calls `get_ui_catalog` twice (the second time with the digest it was given), and ends with the artifact `thread-tools: tools=get_ui_catalog,turn_output; catalog=<id> v<version> <digest>; again unchanged=true` (or `no catalog: …`, `no grant`, `refused: …`) |
//! | `tool <name> <json>` | `working`, then calls the thread's MCP endpoint with the grant of its message ([`call_tool`](crate::call_tool)): lists the tools, and calls `<name>` (a relayed tool, `<server>__<tool>`) with the JSON object as its arguments and `_meta` `callId` `<task id>:call-1`; ends with the artifact `tool <name>: <the result's text>` (or `failed: …` for a result that says `isError`, `refused: …` for a protocol error, `not offered; offered=…` for a name the endpoint does not list, `tool: no grant`) |
//! | `coordinate <chain>… [-- …]` | `working`, then asks the agents the person mentioned with the thread's `ask_agent` tool, one chain at a time and waiting for each answer ([`coordinate`](crate::coordinate); the words after `--` are ignored, a leading `@` of an agent is dropped, a chain is `agent[!script][>chain]`: the asked agent is sent `coordinate <chain>` when the chain goes on, so it asks the next one in its turn, else `<script> work` for a `!script`, else `echo <agent>`), with `_meta` `callId` `<task id>:ask-<position>`; ends with the artifact `coordinate: <agent>: <state> <its words> \| …` (`refused <the refusal>` for a call the endpoint refused, `ask_agent is not offered; offered=…` when the list lacks the tool, `no grant`) |
//! | `upload [declared\|other\|nothing\|big]` | `working`, then asks the thread's `request_upload` tool for a slot for [`upload_content`] (`report.txt`, `text/plain`) with the grant of its message ([`upload_file`](crate::upload_file), ADR 0058), sends the bytes to the URL it gets (`declared`, the default), other bytes of the same size (`other`) or none (`nothing`), and ends with the artifact `upload`: a text part that says what happened (`upload: slot for report.txt (14336 bytes); put 200`, `…; nothing put`, `upload: refused: too_large: …`, `upload: request_upload is not offered; offered=…`, `upload: no grant`) and, when it got a slot, a `data` part whose metadata under the `uploads/v1` URI names the upload. `big` asks for a slot for a file of 64 GiB, which the tool refuses |
//! | `ui-msg` | `working`, an agent `Message` with text and an A2UI part, artifact, `completed` |
//! | `ui-status` | `working`, then `input-required` whose message holds text and an A2UI part (a form in the question) |
//! | `ui-bad` | `working`, an artifact whose A2UI part is an object, not an array, then `completed` |
//! | `ui-big` | `working`, an artifact whose A2UI part is larger than the cap, then `completed` |
//! | `ui-again` | `working`, five A2UI parts for the plan `plan-1`, each its own artifact: a `createSurface` with an `updateComponents` (`First`), the same again with other content (`Second`, a surface sent again whole), an `updateComponents` (`Second, edited`), a `deleteSurface`, then a `createSurface` with an `updateComponents` (`Third`), `completed` |
//! | `ui-delete` | `working`, an A2UI part that creates surface `s2`, then one that deletes it, `completed` |
//! | `file` | `working`, one artifact `chart` whose only part is a file (ADR 0032, an A2A `raw` part: [`PNG`], `image/png`, `chart.png`), `completed` |
//! | `file-svg` | as `file`, an SVG ([`SVG_WITH_SCRIPT`], `image/svg+xml`, `drawing.svg`) that carries a script and an `onload`: the sanitizer's |
//! | `file-lie` | as `file`, HTML bytes that are declared `image/png`: the sniff's |
//! | `file-text` | as `file`, `hello from a file`, `text/plain`, `notes.txt` |
//! | `file-big` | as `file`, 64 KiB of zeros as `application/octet-stream` (`dump.bin`): a test sets a lower cap |
//! | `file-twice` | `working`, the `file` artifact sent twice as two artifacts, `completed`: one stored object |
//! | `file-many` | `working`, one artifact of 52 text files `f0.txt` to `f51.txt` of distinct content, `completed`: the cap of 50 files per job |
//! | `file-url` | as `file`, but the part is a `url` to this agent's own `/files/chart.png` ([`FakeAgent::base_url`]), which serves [`PNG`] as `image/png` |
//! | `file-url-other` | as `file-url`, the `url` is `https://other.example.com/chart.png`: never on a list |
//! | `file-url-redirect` | as `file-url`, the `url` is this agent's `/redirect`, which answers 302 to `/files/chart.png`: a redirect is never followed |
//! | `recall` | `working`, artifact `recalled: <the first line of the conversation the message was told>` (or `recalled: nothing`), `completed`: what the first task of a **fork** carries (ADR 0029) |
//! | `tiered` | the agent's side of `access-tier/v1` (ADR 0061, `docs/api/access-tier-v1.md`): `working`, then the artifact `tiered: <tier>` (the tier the message named, or `tiered: none`), `completed`. When the request **activated** the extension (the URI in the `A2A-Extensions` header and in the message's `extensions`) and the message's metadata names a `tier` the card's `tiers` hold, the task starts with a `Task` frame that is `working` and every event of the task echoes `{tier}` in its metadata under the URI; a `tier` that is missing, is not one of the four or is not in the card's `tiers` fails the task (`refused: …`) with no echo. A message that did not activate it names no tier, whatever its metadata says. The card lists the extension when [`FakeAgentOptions::access_tier`] holds its `params`, as plain JSON so that a test can list them badly, and [`FakeAgent::set_access_tier`] changes them while the agent runs |
//! | `child-sessions <helper> [keep] [gate] [hold] [close]` | the agent's side of `child-sessions/v1` (ADR 0072, `docs/api/child-sessions-v1.md`): `working`, then its model starts the session `S = <task>-s1` of the helper in the parent's context `C`, whose context is `K = <C>/s/<S>` and whose round 1 is the task `R1 = S` (by the agent; `keep` keeps it open, else it closes when the round ends; `close` has the model close it while its round is open, so the round object says `closing: true` until the round ends). **Only when the request activated the extension** (the URI in the `A2A-Extensions` header and in the message's `extensions`; or always with [`FakeAgentOptions::child_sessions_leak`], an agent that breaks the contract) the session is started in the first place, the stream starts with a `Task` frame whose metadata lists the sessions of `C`, and every `GetTask` of a task of `C` (activated too) carries the same listing; with [`FakeAgentOptions::child_session_events`] the `opened`, `reported` and `closed` events ride on `working` updates with no message. The parent then reports a sub-agent step `Helper`, a call under it (`tool:helper`: model `fake-model`, 10 tokens in, 5 out) and the task's totals including them, ends the round (so the session is `idle` or `closed`), says "parent: done" and completes. `gate` leaves the round working until [`FakeAgent::release_gate`] (the parent completes without it, as an agent whose helper runs in the background does; its `reported` and `closed` events are lost); `hold` makes the parent wait for the round to end, and then for another 250 ms, before it completes (an agent still writing its answer: time for a poll to see the session idle). The round task `R1` is served by `SubscribeToTask` and `GetTask` **only to a request that activated the extension** (`InvalidParams` otherwise): a `Task` frame (working) carrying the round's object `{session, parentContextId, agent, description, keepOpen, round, by, state, closing}`, a step `helper:work`, the message "`<helper>: done`" and the status `completed` once the round ends; its `GetTask` holds the totals (`fake-model`, 10 in, 5 out) when it has ended |
//! | `child-sessions-send <session>` | in a later task of the same parent context: the model sends the session another message: round 2, `R2 = <session>-r2`, by the agent, which ends at once (an `idle` session stays open, a closed one, or one that was never started because the request did not activate the extension, fails the task "no such open session"); the stream lists the sessions and, with events, says `round` and `reported`, then "parent: sent" and completes |
//! | `child-sessions-bad` | `working`, then, when the request activated the extension, a `Task` frame whose `sessions` object is malformed (an empty session id), which every `GetTask` of the context says too, then `completed("Done.")`: the adapter rejects it (`ChildSessionsRejected`); nothing counts it until the application acts on the news (S2d) |
//! | (messages to a child context) | not served: a message, a close or a person's `start` is for S3; the fake serves a child context's rounds by `GetTask`, `SubscribeToTask`, `CancelTask` and `ListTasks` only |
//! | `verify-pass` | `working`, artifacts `branch` (a commit) and `checks` (`passed: true`), `completed` |
//! | `verify-red-once` | as `verify-pass`, but `checks` fails (with a finding) until the message is the rework prompt of attempt 2 or later; then it passes |
//! | `verify-red` | as `verify-pass`, but `checks` always fails |
//! | `verify-ci` | `working`, only the `branch` artifact (a commit named by [`verify_commit`] in [`VERIFY_REPOSITORY`]), `completed`: an agent that pushed and leaves the checking to CI |
//! | `verify-reviewed` | as `verify-ci`, and an agent `Message` ([`VERIFY_SUMMARY`]) before the artifact: an agent that pushed, says what it did and leaves the checking to a verifier |
//!
//! The first task of a fork carries the conversation it continues in front of the message, in the
//! same text part (ADR 0029): [`Call::text`] holds all of it, and the scripts choose by the first
//! word of the message **after** it, as if it were not there.
//!
//! An agent that plays the **verifier** ([`FakeAgentOptions::verifier`], a [`VerifierScript`]) does
//! not read the first word: every message it gets is a request to review a commit (the prompt of
//! ADR 0018, which names the commit), and it answers with a `verdict` artifact `{passed, findings}`
//! as the script says (or with none, or never). [`Call::text`] holds the prompt and
//! [`Call::context_id`] the verifier's context.
//!
//! A rework prompt (the message the gate sends an agent whose work failed, ADR 0018: it starts
//! with "Your work did not pass verification" and says "this is attempt N") is answered as the
//! script the context started with, at attempt N, and is a **new task** of the same context: the
//! commit is `<N as 40 hex digits>`, so each attempt pushes its own.
//!
//! **`steer/v1`.** A message that names a task which is `submitted` or `working` is a steer. The fake
//! takes it into the task only when the request **activated** the extension (the URI in the
//! `A2A-Extensions` header), and only a `steerable` task has an inbox for it; it answers with the
//! task, still `working`, as its first event, and reads a `messageId` it holds once. Without the
//! activation it answers `INVALID_PARAMS`, for a task that cannot take another step (any other
//! script) or one that ended `UNSUPPORTED_OPERATION`, and for an unknown task or another context
//! `TASK_NOT_FOUND`. The card lists the extension when [`FakeAgentOptions::extensions`] does
//! ([`STEER_EXTENSION`](orch_core::STEER_EXTENSION)). Each steer is recorded as a [`Call`] of kind
//! [`CallKind::Steer`].
//!
//! An action arrives as a data part of `application/a2ui+json`; its name becomes the text the
//! script sees (`ui-action <name>`), and [`Call::actions`] records the messages.
//!
//! With [`FakeAgentOptions::ui_extensions`] the card lists the A2UI extension under those URIs,
//! and [`FakeAgent::set_ui_extensions`] changes them while the agent runs (the card is produced
//! on every request). Each call records the renderer capabilities the message carried
//! (`a2uiRendererCapabilities`, `"1.0"`).
//!
//! With [`FakeAgentOptions::extensions`] the card lists extensions of the orchestrator's own by
//! URI (`ui-catalog/v2`, `thread-tools/v1`, …), and [`FakeAgent::set_extensions`] changes them while
//! the agent runs; [`FakeAgentOptions::accepts_inline_catalogs`] makes its A2UI entries say
//! `acceptsInlineCatalogs: true`. Each call records the message's `ui-catalog/v2` metadata and the
//! catalogs it carried inline ([`Call::ui_catalog`], [`Call::inline_catalogs`]).
//!
//! With [`FakeAgentOptions::releases`] the card declares the release-channels extension, a new
//! task starts with a `Task` frame whose metadata records `{requested, revision}`, every event
//! echoes that metadata, and an unknown release fails the task (never the default).

use orch_cell::Cell;
use std::collections::{HashMap, HashSet};
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};

use a2a::{
    A2AError, AgentCapabilities, AgentCard, AgentExtension, AgentInterface, Artifact,
    CancelTaskRequest, DeleteTaskPushNotificationConfigRequest, GetExtendedAgentCardRequest,
    GetTaskPushNotificationConfigRequest, GetTaskRequest, ListTaskPushNotificationConfigsRequest,
    ListTaskPushNotificationConfigsResponse, ListTasksRequest, ListTasksResponse, Message, Part,
    Role, SendMessageRequest, SendMessageResponse, StreamResponse, SubscribeToTaskRequest,
    TRANSPORT_PROTOCOL_JSONRPC, Task, TaskArtifactUpdateEvent, TaskPushNotificationConfig,
    TaskState, TaskStatus, TaskStatusUpdateEvent,
};
use a2a_server::{
    AgentExecutor, DefaultRequestHandler, ExecutorContext, InMemoryTaskStore, RequestHandler,
    ServiceParams,
};
use axum::extract::{Request, State};
use axum::http::{StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use futures::stream::BoxStream;
use orch_core::AgentId;
use orch_ports::AgentEndpoint;
use serde_json::{Map, Value, json};
use tokio::sync::{Notify, mpsc};
use tokio::task::JoinHandle;
use tokio_stream::wrappers::ReceiverStream;

/// A valid 1 x 1 PNG: what the `file` scripts send and `/files/chart.png` serves.
pub const PNG: [u8; 70] = [
    0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44, 0x52,
    0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1f, 0x15, 0xc4,
    0x89, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9c, 0x63, 0xf8, 0xcf, 0xc0, 0xf0,
    0x1f, 0x00, 0x05, 0x00, 0x01, 0xff, 0x89, 0x99, 0x3d, 0x1d, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45,
    0x4e, 0x44, 0xae, 0x42, 0x60, 0x82,
];

/// What `file-svg` sends: a drawing with a script and an event handler, which a sanitizer removes.
pub const SVG_WITH_SCRIPT: &str = "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"20\" height=\"20\" \
onload=\"alert(1)\"><script>alert(2)</script><circle cx=\"10\" cy=\"10\" r=\"8\" fill=\"teal\"/></svg>";

/// The release-channels extension URI (kept literal: test support must not depend on the adapter).
pub const EXTENSION_URI: &str = "https://agents.vymalo.com/a2a/extensions/release-channels/v1";

/// The media type of an A2UI part (kept literal: test support must not depend on the adapter).
pub const A2UI_MEDIA_TYPE: &str = "application/a2ui+json";

/// The pieces the `stream` script sends, in order; their concatenation is [`stream_text`].
pub const STREAM_PIECES: [&str; 7] = [
    "Streaming ",
    "a ",
    "reply, ",
    "word ",
    "by ",
    "word, ",
    "as it is written.",
];

/// The call report `c1` of the `usage` scripts: the agent's own call.
pub const USAGE_CALL_C1: &str = r#"{"call":"c1","provider":"openai","model":"glm-5.3","inputTokens":1200,"outputTokens":80,"totalTokens":1280,"cachedInputTokens":1000,"contextWindow":131072}"#;
/// The call report `c2` of the `usage` scripts: a call under the sub-agent step `tool:c2`.
pub const USAGE_CALL_C2: &str = r#"{"call":"c2","stepId":"tool:c2","provider":"openai","model":"glm-5.3-mini","inputTokens":600,"outputTokens":40,"totalTokens":640,"contextWindow":65536}"#;
/// The call report `c3` of the `usage` scripts: the agent's own again, its numbers written as doubles.
pub const USAGE_CALL_C3: &str = r#"{"call":"c3","provider":"openai","model":"glm-5.3","inputTokens":2400.0,"outputTokens":120.0,"totalTokens":2520.0,"reasoningTokens":20.0,"contextWindow":131072.0}"#;

/// The name of the file the `upload` script sends (ADR 0058).
pub const UPLOAD_FILENAME: &str = "report.txt";
/// The media type of the file the `upload` script sends.
pub const UPLOAD_MEDIA_TYPE: &str = "text/plain";

/// The bytes the `upload` script sends: 256 lines of text, about 14 KiB, the same on every call (an
/// upload of it twice is one object).
pub fn upload_content() -> Vec<u8> {
    (0..256)
        .map(|n| format!("line {n:04} of the report, too long for a message to carry\n"))
        .collect::<String>()
        .into_bytes()
}

/// The totals the `usage` scripts keep on the task: every call above, by provider and model.
pub fn usage_totals_entry() -> Value {
    json!({"totals": [
        {"provider": "openai", "model": "glm-5.3", "inputTokens": 3600, "outputTokens": 200,
         "totalTokens": 3800, "reasoningTokens": 20, "cachedInputTokens": 1000},
        {"provider": "openai", "model": "glm-5.3-mini", "inputTokens": 600, "outputTokens": 40,
         "totalTokens": 640}
    ]})
}

/// The totals the `usage-sandbox` script keeps on the task: [`usage_totals_entry`] and, beside the
/// totals, the time the run's commands used in a pod (`sandbox`, adam-rs ADR 0043).
pub fn usage_totals_entry_with_sandbox() -> Value {
    let mut entry = usage_totals_entry();
    entry["sandbox"] = json!({"environment": "kubernetes", "usage": [
        {"cpuMillis": 250, "memoryBytes": 536_870_912_u64, "commands": 12, "milliseconds": 81_234}
    ]});
    entry
}

/// The totals the `usage-sandbox-bad` script keeps on the task: one model, and a `sandbox` whose
/// `commands` has a fraction, which the contract refuses without taking the tokens with it.
pub fn usage_totals_entry_bad_sandbox() -> Value {
    json!({"totals": [
        {"provider": "openai", "model": "glm-5.3", "inputTokens": 3600, "outputTokens": 200,
         "totalTokens": 3800}
    ], "sandbox": {"environment": "kubernetes", "usage": [
        {"cpuMillis": 250, "commands": 1.5, "milliseconds": 81_234}
    ]}})
}

/// The whole text of the reply the `stream` scripts send.
pub fn stream_text() -> String {
    STREAM_PIECES.concat()
}

/// The pieces the `reasoning` script sends before the reply, in order; their concatenation is [`reasoning_text`].
pub const REASONING_PIECES: [&str; 3] = [
    "The user wants a reply ",
    "streamed as it is written, ",
    "so I should answer in pieces.",
];

/// The whole reasoning the `reasoning` script sends.
pub fn reasoning_text() -> String {
    REASONING_PIECES.concat()
}

/// The id of the stream the `reasoning` scripts send the reasoning as, for the task `task_id`.
pub fn reasoning_id(task_id: &str) -> String {
    format!("{task_id}-thinking")
}

/// The id of the stream `stream` and its variants send the reply as, for the task `task_id`.
pub fn stream_id(task_id: &str) -> String {
    format!("{task_id}-reply")
}

/// How long the `stream` scripts wait between two chunks.
const STREAM_PAUSE: std::time::Duration = std::time::Duration::from_millis(150);

/// How long the `turn-output` and `tool` scripts wait before they call the tool: time for the orchestrator to
/// log what the agent said before, which arrives by another road.
const ANNOUNCE_PAUSE: std::time::Duration = std::time::Duration::from_millis(500);

/// The URL every finished script reports as its artifact.
pub const PR_URL: &str = "https://github.com/acme/demo/pull/1";

/// The repository the `verify-*` scripts report in their `branch` artifact.
pub const VERIFY_REPOSITORY: &str = "https://github.com/acme/demo.git";

/// What the `verify-reviewed` script says about its work.
pub const VERIFY_SUMMARY: &str = "I pushed the fix: the empty password is rejected now.";

/// The commit the `verify-*` scripts report at `attempt` (1 for the first delegation).
pub fn verify_commit(attempt: u32) -> String {
    format!("{attempt:040x}")
}

/// How a fake agent that plays the verifier answers a request to review a commit.
///
/// The commit the prompt names decides where a script depends on it: the `verify-*` scripts of
/// the worker push [`verify_commit`]`(attempt)`, so the first attempt is the commit `1`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VerifierScript {
    /// Rejects the first attempt's commit with one finding and passes any other: a verifier that
    /// finds something, and is satisfied by the rework.
    FindingsThenPass,
    /// Rejects every commit, with one finding.
    AlwaysFail,
    /// Passes every commit.
    AlwaysPass,
    /// `working`, `completed`, and no `verdict` artifact.
    NoVerdict,
    /// A `verdict` artifact whose `passed` is not a boolean, then `completed`.
    Garbled,
    /// A `verdict` with more findings than the core keeps, each one long.
    Flood,
    /// `working`, then nothing until the task is cancelled.
    Hang,
    /// `working`, then waits for [`FakeAgent::release_gate`], then passes.
    GatedPass,
    /// `failed("scripted failure")`: a verifier that cannot do its job.
    Broken,
}

/// The finding of [`VerifierScript::FindingsThenPass`] and [`VerifierScript::AlwaysFail`].
pub const VERIFIER_FINDING: &str = "src/login.rs: the empty password is accepted";

/// Release channels the fake card declares.
#[derive(Debug, Clone)]
pub struct FakeReleases {
    /// Channel used when the message names none.
    pub default_channel: String,
    /// Channel name to revision name.
    pub channels: Vec<(String, String)>,
    /// Invocable revisions, newest first.
    pub revisions: Vec<String>,
}

impl FakeReleases {
    /// The example of the release-channels v1 spec.
    pub fn sample() -> Self {
        FakeReleases {
            default_channel: "production".to_owned(),
            channels: vec![
                ("production".to_owned(), "coder-r47".to_owned()),
                ("staging".to_owned(), "coder-r51".to_owned()),
                ("latest".to_owned(), "coder-r53".to_owned()),
            ],
            revisions: vec![
                "coder-r53".to_owned(),
                "coder-r51".to_owned(),
                "coder-r47".to_owned(),
            ],
        }
    }

    fn resolve(&self, selector: &str) -> Option<String> {
        self.channels
            .iter()
            .find(|(name, _)| name == selector)
            .map(|(_, rev)| rev.clone())
            .or_else(|| self.revisions.iter().find(|r| *r == selector).cloned())
    }

    fn params(&self) -> HashMap<String, Value> {
        let channels: Map<String, Value> = self
            .channels
            .iter()
            .map(|(k, v)| (k.clone(), json!(v)))
            .collect();
        let revisions: Vec<Value> = self
            .revisions
            .iter()
            .map(|r| json!({ "name": r, "createdAt": "2026-09-28T09:10:00Z" }))
            .collect();
        HashMap::from([
            ("service".to_owned(), json!("coder")),
            ("defaultChannel".to_owned(), json!(self.default_channel)),
            ("channels".to_owned(), Value::Object(channels)),
            ("revisions".to_owned(), Value::Array(revisions)),
        ])
    }
}

/// How to start a [`FakeAgent`].
#[derive(Debug, Clone)]
pub struct FakeAgentOptions {
    /// Require `Authorization: Bearer <token>` on the RPC endpoint (the card stays public).
    pub bearer: Option<String>,
    /// Declare the release-channels extension in the card.
    pub releases: Option<FakeReleases>,
    /// `false` makes `SubscribeToTask` answer `UNSUPPORTED_OPERATION`, forcing `GetTask` polling.
    pub resubscribe: bool,
    /// Where to listen. `None` (the default) binds `127.0.0.1:0`, a free port.
    pub bind: Option<SocketAddr>,
    /// URIs the card lists as A2UI extensions (empty: the card does not mention A2UI).
    pub ui_extensions: Vec<String>,
    /// URIs the card lists as extensions of the orchestrator's own (`ui-catalog/v2`,
    /// `thread-tools/v1`, …; empty: none). Plain strings, so that a test can list a near miss.
    pub extensions: Vec<String>,
    /// The A2UI entries of the card say `acceptsInlineCatalogs: true` (A2UI: the agent takes a
    /// catalog in `inlineCatalogs`).
    pub accepts_inline_catalogs: bool,
    /// Play the verifier: every message is answered as this script says (see the module
    /// documentation). `None` (the default): the scripts chosen by the first word.
    pub verifier: Option<VerifierScript>,
    /// Refuse a message that names a context no task of this agent has (`INVALID_PARAMS`), as
    /// kagent 1.x refuses a `contextId` that is no Session of its own (ADR 0055). A message that
    /// names none starts a conversation, whose context the agent assigns, strict or not. `false`
    /// (the default): a named context is taken as it is.
    pub strict_contexts: bool,
    /// The `params` of the card's `access-tier/v1` entry (`{tiers, default}`, ADR 0061), as plain
    /// JSON so that a test can list them badly; `None` (the default): the card does not list the
    /// extension.
    pub access_tier: Option<Value>,
    /// Further extensions the card lists, each `(uri, params)` with the params as plain JSON so that
    /// a test can list them badly: how a test makes an agent list `model-pick/v1` and `reasoning/v1`
    /// (ADR 0086), which this fake plays no script for. Empty (the default): none.
    pub card_extensions: Vec<(String, Value)>,
    /// The `params` of the card's `child-sessions/v1` entry (`{agents, maxOpen}`, ADR 0072), as
    /// plain JSON so that a test can list them badly; `None` (the default): the card does not list
    /// the extension. The scripts `child-sessions*` serve sessions.
    pub child_sessions: Option<Value>,
    /// Say the `child-sessions/v1` events (`opened`, `round`, `reported`, `closed`) on the parent's
    /// stream, as an agent does that has them (ADR 0072, the contract's section 3); `false` (the
    /// default): the sessions are in the parent task's `sessions` object only, which the adapter
    /// reads by polling.
    pub child_session_events: bool,
    /// Say the sessions (the first frame, the events, the `sessions` object of every `GetTask` and
    /// `CancelTask` of the context) to a request that did **not** activate `child-sessions/v1`: an
    /// agent that breaks the contract, so a test can prove the orchestrator drops what nobody asked
    /// for. `false` (the default): a request that did not activate it is told nothing.
    pub child_sessions_leak: bool,
}

impl Default for FakeAgentOptions {
    fn default() -> Self {
        FakeAgentOptions {
            bearer: None,
            releases: None,
            resubscribe: true,
            bind: None,
            ui_extensions: Vec::new(),
            extensions: Vec::new(),
            accepts_inline_catalogs: false,
            verifier: None,
            strict_contexts: false,
            access_tier: None,
            card_extensions: Vec::new(),
            child_sessions: None,
            child_session_events: false,
            child_sessions_leak: false,
        }
    }
}

/// Which executor entry point ran.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CallKind {
    /// A message was executed.
    Execute,
    /// A `CancelTask` was executed.
    Cancel,
    /// A message was sent into a running task (`steer/v1`), whether or not it was taken.
    Steer,
}

/// What the fake agent's executor observed.
#[derive(Debug, Clone)]
pub struct Call {
    /// Entry point.
    pub kind: CallKind,
    /// A2A task id.
    pub task_id: String,
    /// A2A context id the task runs in: the message's, or the one this agent assigned when the
    /// message named none (ADR 0055).
    pub context_id: String,
    /// The `contextId` the message **carried**: `None` for the first message of a conversation,
    /// which names none and lets the agent assign it (ADR 0055).
    pub requested_context: Option<String>,
    /// The user message's id (`Execute` only).
    pub message_id: Option<String>,
    /// The user message's text.
    pub text: String,
    /// Every part of the message as it came over the wire (its JSON), in order: how a test sees the
    /// URL parts of a message's files, and that no bytes came with them.
    pub parts: Vec<Value>,
    /// `referenceTaskIds` of the message: the earlier tasks it says it is about (ADR 0021).
    pub reference_task_ids: Vec<String>,
    /// The task was waiting for input and this message continues it.
    pub resuming: bool,
    /// Values of the `A2A-Extensions` request header.
    pub extensions_header: Vec<String>,
    /// The URIs the message lists in its own `extensions` (`Execute` only).
    pub message_extensions: Vec<String>,
    /// `metadata[<extension URI>].release` of the message.
    pub release: Option<String>,
    /// The `Authorization` request header.
    pub authorization: Option<String>,
    /// The renderer capabilities of the message: the value of `a2uiRendererCapabilities` (keyed
    /// `"1.0"`) in its metadata, when it carried one. `a2uiClientCapabilities`, the key of the
    /// retired `v0.9.1`, is read too, so that a test can prove it is never sent.
    pub a2ui_capabilities: Option<Value>,
    /// The A2UI action messages the message carried (the array elements of its A2UI data parts).
    pub actions: Vec<Value>,
    /// `metadata[<ui-catalog/v2 URI>]` of the message: `{catalogId, version, digest, inline}`, when
    /// it carried one (ADR 0023, ADR 0075).
    pub ui_catalog: Option<Value>,
    /// The catalogs the message carried inline: the `inlineCatalogs` of its renderer capabilities.
    pub inline_catalogs: Vec<Value>,
    /// `metadata[<thread-tools/v1 URI>]` of the message: `{url, token, expiresAt, attached?,
    /// person?}`, the grant of the thread's MCP endpoint, when it carried one (ADR 0023), `attached`
    /// (`[{server, name, description?}]`) when MCP servers are attached to the thread that the
    /// agent may use (ADR 0024), and, on an asked agent's message, `person` (`{said, omitted?}`),
    /// what the person said in the thread (ADR 0026, amended 2026-10-17). Recorded as received, so
    /// a test can assert what an agent is told.
    pub thread_tools: Option<Value>,
    /// `metadata[<mentions/v1 URI>]` of the message: `{mentions: [{agentId, name?, label, start,
    /// end, cardUrl?}], coordinate?}`, the agents the person mentioned, when it carried one (ADR
    /// 0026). Recorded as received, so a test can assert what an agent is told, and that an agent
    /// whose card does not list the extension is told nothing.
    pub mentions: Option<Value>,
    /// `metadata[<access-tier/v1 URI>]` of the message: `{tier}`, the access tier the person picked,
    /// when it carried one (ADR 0061). Recorded as received, so a test can assert what an agent is
    /// told, and that an agent whose card does not list the extension is told nothing.
    pub access_tier: Option<Value>,
    /// The whole `metadata` of the message, as received: how a test reads the members of an extension
    /// this fake has no field for (`model-pick/v1`, `reasoning/v1`, ADR 0086). `None` when the
    /// message carried none.
    pub message_metadata: Option<Value>,
    /// `metadata[<uploads/v1 URI>]` of the message: `{maxBytes, ttlSecs}`, what the deployment
    /// offers for large files, when the message activated the extension (ADR 0058). Recorded as
    /// received, so a test can assert what an agent is told, and that an agent whose card does not
    /// list the extension (or the thread tools it rides on) is told nothing.
    pub uploads: Option<Value>,
    /// `metadata[<child-sessions/v1 URI>]` of the message: `{start: {agent, description, keepOpen}}`
    /// or `{close: {cancel}}`, a person's request about a session, when it carried one (ADR 0072).
    /// Recorded as received.
    pub child_sessions: Option<Value>,
    /// The `taskId` the message **carried**: `None` for a message that continues no task (a start,
    /// a close and the first message of a conversation carry none).
    pub requested_task: Option<String>,
}

impl Call {
    /// The `attached` member of the message's thread-tools metadata: the servers the agent was
    /// told are attached to the thread (empty when the message carried no grant, or no `attached`).
    pub fn attached(&self) -> Vec<Value> {
        self.thread_tools
            .as_ref()
            .and_then(|grant| grant.get("attached"))
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default()
    }

    /// The request activated the A2UI extension under `uri`.
    pub fn activates(&self, uri: &str) -> bool {
        self.extensions_header
            .iter()
            .any(|h| h.split(',').any(|e| e.trim() == uri))
    }

    /// The request activated `steps/v1`: its URI is in the `A2A-Extensions` header **and** in the
    /// message's own `extensions`.
    pub fn activates_steps(&self) -> bool {
        self.activates(orch_core::STEPS_EXTENSION)
            && self
                .message_extensions
                .iter()
                .any(|e| e == orch_core::STEPS_EXTENSION)
    }

    /// The request activated `text-stream/v1`: its URI is in the `A2A-Extensions` header **and** in
    /// the message's own `extensions`.
    pub fn activates_text_stream(&self) -> bool {
        self.activates(orch_core::TEXT_STREAM_EXTENSION)
            && self
                .message_extensions
                .iter()
                .any(|e| e == orch_core::TEXT_STREAM_EXTENSION)
    }

    /// The request activated `usage/v1`: its URI is in the `A2A-Extensions` header **and** in the
    /// message's own `extensions`.
    pub fn activates_usage(&self) -> bool {
        self.activates(orch_core::USAGE_EXTENSION)
            && self
                .message_extensions
                .iter()
                .any(|e| e == orch_core::USAGE_EXTENSION)
    }

    /// The request activated `child-sessions/v1`: its URI is in the `A2A-Extensions` header **and** in
    /// the message's own `extensions`.
    pub fn activates_child_sessions(&self) -> bool {
        self.activates(orch_core::CHILD_SESSIONS_EXTENSION)
            && self
                .message_extensions
                .iter()
                .any(|e| e == orch_core::CHILD_SESSIONS_EXTENSION)
    }

    /// The request activated `access-tier/v1`: its URI is in the `A2A-Extensions` header **and** in
    /// the message's own `extensions`.
    pub fn activates_access_tier(&self) -> bool {
        self.activates(orch_core::ACCESS_TIER_EXTENSION)
            && self
                .message_extensions
                .iter()
                .any(|e| e == orch_core::ACCESS_TIER_EXTENSION)
    }

    /// The request activated the release-channels extension.
    pub fn activates_release_channels(&self) -> bool {
        self.extensions_header
            .iter()
            .any(|h| h.split(',').any(|e| e.trim() == EXTENSION_URI))
    }
}

struct Shared {
    calls: Cell<Vec<Call>>,
    gate: Notify,
    cancels: Cell<HashMap<String, Arc<Notify>>>,
    revisions: Cell<HashMap<String, String>>,
    /// Tasks waiting for the answer to an `ask`.
    asking: Cell<HashSet<String>>,
    /// The tasks of `asking` that are waiting on a `steps-ask` (their answer ends its steps).
    steps_asked: Cell<HashSet<String>>,
    artifact_seq: AtomicU64,
    unauthorized: AtomicUsize,
    rpcs: Cell<HashMap<String, usize>>,
    /// The `A2A-Extensions` header values of each `SubscribeToTask` received, in order.
    subscriptions: Cell<Vec<Vec<String>>>,
    releases: Option<FakeReleases>,
    /// The A2UI extension URIs the card lists right now.
    ui_extensions: Cell<Vec<String>>,
    /// The URIs of the orchestrator's own extensions the card lists right now.
    extensions: Cell<Vec<String>>,
    /// The inbox of each `steerable` task (`steer/v1`), from its start.
    steering: Cell<HashMap<String, SteerInbox>>,
    /// Whether the A2UI entries of the card say `acceptsInlineCatalogs: true` right now.
    accepts_inline_catalogs: AtomicBool,
    /// The `verify-*` script each context started with, so that its rework prompts (which do
    /// not repeat the word) run the same one.
    verifying: Cell<HashMap<String, String>>,
    /// The verifier script, when this agent plays the verifier.
    verifier: Option<VerifierScript>,
    /// `http://127.0.0.1:<port>`: what the `file-url` scripts point at.
    base_url: String,
    /// Every context a task of this agent has, assigned or named: what a strict agent
    /// ([`FakeAgentOptions::strict_contexts`]) knows.
    contexts: Cell<HashSet<String>>,
    /// Refuse a message that names a context no task of this agent has.
    strict_contexts: bool,
    /// The `params` of the card's `access-tier/v1` entry right now.
    access_tier: Cell<Option<Value>>,
    /// Further extensions the card lists ([`FakeAgentOptions::card_extensions`]).
    card_extensions: Vec<(String, Value)>,
    /// The `params` of the card's `child-sessions/v1` entry right now.
    child_sessions: Cell<Option<Value>>,
    /// The parent says the events of its sessions.
    child_session_events: bool,
    /// Tell sessions to a request that did not activate the extension.
    child_sessions_leak: bool,
    /// The helper sessions the agent runs, in the order they were started.
    sessions: Cell<Vec<HelperSession>>,
    /// The parent contexts whose `sessions` object is malformed (`child-sessions-bad`).
    malformed: Cell<HashSet<String>>,
    /// Counts every change of a round, so that what waits for one ending wakes.
    rounds: tokio::sync::watch::Sender<u64>,
    /// The `A2A-Extensions` header values of each RPC received, by method, in order.
    rpc_extensions: Cell<HashMap<String, Vec<Vec<String>>>>,
}

/// A helper the parent's model started (`child-sessions` scripts).
#[derive(Clone)]
struct HelperSession {
    session: String,
    context_id: String,
    parent_context: String,
    agent: String,
    description: String,
    keep_open: bool,
    /// The session is over: its round ended and it is not kept open, or it was closed.
    closed: bool,
    /// A close waits for the open round to end.
    closing: bool,
    rounds: Vec<HelperRound>,
}

#[derive(Clone)]
struct HelperRound {
    number: u32,
    task_id: String,
    state: TaskState,
}

/// The tokens the helper's rounds report: one call of the model `fake-model`.
const HELPER_CALL: &str = r#"{"call":"c1","stepId":"tool:helper","provider":"fake","model":"fake-model","inputTokens":10,"outputTokens":5,"totalTokens":15}"#;

/// The totals of a round, and of the parent's task with it.
fn helper_totals() -> Value {
    json!({"totals": [
        {"provider": "fake", "model": "fake-model", "inputTokens": 10, "outputTokens": 5,
         "totalTokens": 15}
    ]})
}

/// A task state as the A2A JSON spells it, which is how adam writes `round.state`.
fn state_word(state: &TaskState) -> &'static str {
    match state {
        TaskState::Unspecified => "TASK_STATE_UNSPECIFIED",
        TaskState::Submitted => "TASK_STATE_SUBMITTED",
        TaskState::Working => "TASK_STATE_WORKING",
        TaskState::Completed => "TASK_STATE_COMPLETED",
        TaskState::Failed => "TASK_STATE_FAILED",
        TaskState::Canceled => "TASK_STATE_CANCELED",
        TaskState::InputRequired => "TASK_STATE_INPUT_REQUIRED",
        TaskState::Rejected => "TASK_STATE_REJECTED",
        TaskState::AuthRequired => "TASK_STATE_AUTH_REQUIRED",
    }
}

impl HelperSession {
    /// `working`, `idle` or `closed`, as the contract says it.
    fn state(&self) -> &'static str {
        if self.rounds.iter().any(|r| r.state == TaskState::Working) {
            "working"
        } else if self.closed || !self.keep_open {
            "closed"
        } else {
            "idle"
        }
    }

    fn round_json(round: &HelperRound) -> Value {
        json!({"number": round.number, "taskId": round.task_id, "state": state_word(&round.state)})
    }

    /// The session as the `sessions` object of the parent task lists it.
    fn listed(&self) -> Value {
        let mut entry = json!({
            "session": self.session, "contextId": self.context_id, "agent": self.agent,
            "description": self.description, "keepOpen": self.keep_open, "by": "agent",
            "state": self.state(),
        });
        if let Some(round) = self.rounds.last() {
            entry["round"] = Self::round_json(round);
        }
        entry
    }

    /// An event of the parent's status update about the session and its newest round.
    fn event(&self, event: &str) -> Value {
        let mut entry = self.listed();
        entry["event"] = json!(event);
        if let Some(object) = entry.as_object_mut() {
            object.remove("state");
        }
        entry
    }

    /// What a round task says about the session it belongs to.
    fn round_object(&self, round: &HelperRound) -> Value {
        json!({
            "session": self.session, "parentContextId": self.parent_context, "agent": self.agent,
            "description": self.description, "keepOpen": self.keep_open, "round": round.number,
            "by": "agent", "state": self.state(), "closing": self.closing,
        })
    }
}

/// `{"sessions": [...]}` of the parent context `context`, or a malformed one.
fn sessions_object(shared: &Shared, context: &str) -> Option<Value> {
    if shared.malformed.with(|state| state.contains(context)) {
        return Some(json!({"sessions": [{"session": "", "contextId": "k"}]}));
    }
    let listed: Vec<Value> = shared.sessions.with(|state| {
        state
            .iter()
            .filter(|s| s.parent_context == context)
            .map(HelperSession::listed)
            .collect()
    });
    (!listed.is_empty()).then(|| json!({ "sessions": listed }))
}

/// A round task as `GetTask` and `SubscribeToTask` serve it, to a request that activated the
/// extension: its own object, and its totals once it has ended.
fn round_task(shared: &Shared, task_id: &str) -> Option<Task> {
    shared.sessions.with(|sessions| {
        let (session, round) = sessions.iter().find_map(|s| {
            s.rounds
                .iter()
                .find(|r| r.task_id == task_id)
                .map(|r| (s, r))
        })?;
        let mut metadata = HashMap::from([(
            orch_core::CHILD_SESSIONS_EXTENSION.to_owned(),
            session.round_object(round),
        )]);
        if round.state != TaskState::Working {
            metadata.insert(orch_core::USAGE_EXTENSION.to_owned(), helper_totals());
        }
        Some(Task {
            id: round.task_id.clone(),
            context_id: session.context_id.clone(),
            status: TaskStatus {
                state: round.state.clone(),
                message: None,
                timestamp: None,
            },
            artifacts: None,
            history: None,
            metadata: Some(metadata),
        })
    })
}

/// A round of a session ended in `state`: a session that is not kept open closes with it.
fn end_round(shared: &Shared, task_id: &str, state: TaskState) {
    shared.sessions.with(|guard| {
        for session in guard.iter_mut() {
            let mut ended = false;
            for round in session.rounds.iter_mut().filter(|r| r.task_id == task_id) {
                round.state = state.clone();
                ended = true;
            }
            // a session that is not kept open, or whose close was waiting, closes with its round
            if ended && (!session.keep_open || session.closing) {
                session.closed = true;
                session.closing = false;
            }
        }
    });
    shared.rounds.send_modify(|n| *n += 1);
}

/// Waits until the round `task_id` is no longer working.
async fn round_ended(shared: &Shared, task_id: &str) -> TaskState {
    let mut changes = shared.rounds.subscribe();
    loop {
        let now = shared.sessions.with(|guard| {
            guard
                .iter()
                .flat_map(|s| s.rounds.iter())
                .find(|r| r.task_id == task_id)
                .map(|r| r.state.clone())
        });
        match now {
            Some(TaskState::Working) => {}
            Some(state) => return state,
            None => return TaskState::Canceled,
        }
        if changes.changed().await.is_err() {
            return TaskState::Canceled;
        }
    }
}

/// What a `steerable` task reads its steers from: the texts, in the order received, and the message
/// ids it holds already (a repeat is answered and read once).
struct SteerInbox {
    tx: mpsc::UnboundedSender<String>,
    rx: Option<mpsc::UnboundedReceiver<String>>,
    seen: HashSet<String>,
}

/// A running fake agent. Dropping it stops the server.
pub struct FakeAgent {
    base_url: String,
    shared: Arc<Shared>,
    server: JoinHandle<()>,
    stopped: Arc<AtomicBool>,
}

impl Drop for FakeAgent {
    fn drop(&mut self) {
        self.stop();
    }
}

/// The agent's listener: every connection it accepted fails once the agent is stopped. Aborting the
/// accept loop alone leaves the connections it already accepted serving in their own tasks, so a
/// keep-alive connection a client pooled before the stop would still reach the agent.
struct StoppableListener {
    inner: tokio::net::TcpListener,
    stopped: Arc<AtomicBool>,
}

impl axum::serve::Listener for StoppableListener {
    type Io = StoppableIo;
    type Addr = SocketAddr;

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        let (io, addr) = axum::serve::Listener::accept(&mut self.inner).await;
        let stopped = Arc::clone(&self.stopped);
        (StoppableIo { io, stopped }, addr)
    }

    fn local_addr(&self) -> std::io::Result<Self::Addr> {
        self.inner.local_addr()
    }
}

/// A connection of [`StoppableListener`]: reads and writes fail once the agent is stopped.
struct StoppableIo {
    io: tokio::net::TcpStream,
    stopped: Arc<AtomicBool>,
}

impl StoppableIo {
    fn check(&self) -> std::io::Result<()> {
        if self.stopped.load(Ordering::SeqCst) {
            Err(std::io::Error::from(std::io::ErrorKind::ConnectionReset))
        } else {
            Ok(())
        }
    }
}

impl tokio::io::AsyncRead for StoppableIo {
    fn poll_read(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &mut tokio::io::ReadBuf<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        if let Err(e) = self.check() {
            return std::task::Poll::Ready(Err(e));
        }
        std::pin::Pin::new(&mut self.io).poll_read(cx, buf)
    }
}

impl tokio::io::AsyncWrite for StoppableIo {
    fn poll_write(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &[u8],
    ) -> std::task::Poll<std::io::Result<usize>> {
        if let Err(e) = self.check() {
            return std::task::Poll::Ready(Err(e));
        }
        std::pin::Pin::new(&mut self.io).poll_write(cx, buf)
    }

    fn poll_flush(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::pin::Pin::new(&mut self.io).poll_flush(cx)
    }

    fn poll_shutdown(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::pin::Pin::new(&mut self.io).poll_shutdown(cx)
    }
}

impl FakeAgent {
    /// Starts an agent on [`FakeAgentOptions::bind`] (default `127.0.0.1:0`).
    pub async fn spawn(opts: FakeAgentOptions) -> Self {
        let bind = opts
            .bind
            .unwrap_or_else(|| SocketAddr::from(([127, 0, 0, 1], 0)));
        let listener = tokio::net::TcpListener::bind(bind).await.unwrap();
        let base_url = format!("http://{}", listener.local_addr().unwrap());
        let shared = Arc::new(Shared {
            calls: Cell::new(Vec::new()),
            gate: Notify::new(),
            cancels: Cell::new(HashMap::new()),
            revisions: Cell::new(HashMap::new()),
            asking: Cell::new(HashSet::new()),
            steps_asked: Cell::new(HashSet::new()),
            artifact_seq: AtomicU64::new(0),
            unauthorized: AtomicUsize::new(0),
            rpcs: Cell::new(HashMap::new()),
            subscriptions: Cell::new(Vec::new()),
            releases: opts.releases.clone(),
            ui_extensions: Cell::new(opts.ui_extensions.clone()),
            extensions: Cell::new(opts.extensions.clone()),
            steering: Cell::new(HashMap::new()),
            accepts_inline_catalogs: AtomicBool::new(opts.accepts_inline_catalogs),
            verifying: Cell::new(HashMap::new()),
            verifier: opts.verifier,
            base_url: base_url.clone(),
            contexts: Cell::new(HashSet::new()),
            strict_contexts: opts.strict_contexts,
            access_tier: Cell::new(opts.access_tier.clone()),
            card_extensions: opts.card_extensions.clone(),
            child_sessions: Cell::new(opts.child_sessions.clone()),
            child_session_events: opts.child_session_events,
            child_sessions_leak: opts.child_sessions_leak,
            sessions: Cell::new(Vec::new()),
            malformed: Cell::new(HashSet::new()),
            rounds: tokio::sync::watch::channel(0).0,
            rpc_extensions: Cell::new(HashMap::new()),
        });
        let capabilities = AgentCapabilities {
            streaming: Some(true),
            ..AgentCapabilities::default()
        };
        let handler =
            DefaultRequestHandler::new(Executor(Arc::clone(&shared)), InMemoryTaskStore::new())
                .with_capabilities(capabilities.clone());
        let rpc = a2a_server::jsonrpc::jsonrpc_router(Arc::new(Front {
            inner: handler,
            resubscribe: opts.resubscribe,
            shared: Arc::clone(&shared),
        }));
        let rpc = match opts.bearer.clone() {
            Some(token) => rpc.layer(axum::middleware::from_fn_with_state(
                Arc::new(Guard {
                    header: format!("Bearer {token}"),
                    shared: Arc::clone(&shared),
                }),
                require_bearer,
            )),
            None => rpc,
        };
        let card = card(&base_url, capabilities, opts.releases.as_ref());
        let app = axum::Router::new()
            .route("/files/chart.png", axum::routing::get(serve_png))
            .route("/redirect", axum::routing::get(serve_redirect))
            .nest("/a2a", rpc)
            .merge(a2a_server::agent_card::agent_card_router(Arc::new(
                LiveCard {
                    base: card,
                    shared: Arc::clone(&shared),
                },
            )));
        let stopped = Arc::new(AtomicBool::new(false));
        let listener = StoppableListener {
            inner: listener,
            stopped: Arc::clone(&stopped),
        };
        let server = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        FakeAgent {
            base_url,
            shared,
            server,
            stopped,
        }
    }

    /// `http://127.0.0.1:<port>`.
    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    /// The card document URL.
    pub fn card_url(&self) -> String {
        format!("{}/.well-known/agent-card.json", self.base_url)
    }

    /// An orchestrator endpoint pointing at this agent.
    pub fn endpoint(&self, id: &str, bearer: Option<&str>) -> AgentEndpoint {
        AgentEndpoint::a2a(AgentId::new(id), self.card_url(), bearer.map(str::to_owned))
    }

    /// Everything the executor saw, in order.
    pub fn calls(&self) -> Vec<Call> {
        self.shared.calls.with(|state| state.clone())
    }

    /// The executed messages.
    pub fn executions(&self) -> Vec<Call> {
        self.calls()
            .into_iter()
            .filter(|c| c.kind == CallKind::Execute)
            .collect()
    }

    /// The executed cancels.
    pub fn cancels(&self) -> Vec<Call> {
        self.calls()
            .into_iter()
            .filter(|c| c.kind == CallKind::Cancel)
            .collect()
    }

    /// Changes which A2UI extension URIs the card lists, from the next card request on.
    pub fn set_ui_extensions(&self, uris: &[&str]) {
        self.shared
            .ui_extensions
            .with(|state| *state = uris.iter().map(|u| (*u).to_owned()).collect());
    }

    /// Changes which extensions of the orchestrator's own the card lists, from the next card
    /// request on.
    pub fn set_extensions(&self, uris: &[&str]) {
        self.shared
            .extensions
            .with(|state| *state = uris.iter().map(|u| (*u).to_owned()).collect());
    }

    /// Changes the `params` of the card's `access-tier/v1` entry (`None` removes the entry), from the
    /// next card request on.
    pub fn set_access_tier(&self, params: Option<Value>) {
        self.shared.access_tier.with(|state| *state = params);
    }

    /// Changes the `params` of the card's `child-sessions/v1` entry (`None` removes the entry),
    /// from the next card request on.
    pub fn set_child_sessions(&self, params: Option<Value>) {
        self.shared.child_sessions.with(|state| *state = params);
    }

    /// Changes whether the A2UI entries of the card say `acceptsInlineCatalogs: true`, from the
    /// next card request on.
    pub fn set_accepts_inline_catalogs(&self, accepts: bool) {
        self.shared
            .accepts_inline_catalogs
            .store(accepts, Ordering::SeqCst);
    }

    /// Lets one waiting `gate` task continue (a permit is kept if none waits yet).
    pub fn release_gate(&self) {
        self.shared.gate.notify_one();
    }

    /// How often the RPC `method` (`send_streaming_message`, `subscribe_to_task`, `get_task`,
    /// `list_tasks`, `cancel_task`) was received (also when it was refused).
    pub fn rpc_count(&self, method: &str) -> usize {
        self.shared
            .rpcs
            .with(|state| state.get(method).copied().unwrap_or(0))
    }

    /// The `A2A-Extensions` header values of every `SubscribeToTask` received (a resubscribe), in
    /// order, one entry per call: what the orchestrator activated when it picked a task up again.
    pub fn subscription_extensions(&self) -> Vec<Vec<String>> {
        self.shared.subscriptions.with(|state| state.clone())
    }

    /// The `A2A-Extensions` header values of every `method` received (`send_streaming_message`,
    /// `subscribe_to_task`, `get_task`, `list_tasks`, `cancel_task`), in order, one entry per call:
    /// what the orchestrator activated on each.
    pub fn rpc_extensions(&self, method: &str) -> Vec<Vec<String>> {
        self.shared
            .rpc_extensions
            .with(|state| state.get(method).cloned().unwrap_or_default())
    }

    /// RPC requests refused by the bearer check.
    pub fn unauthorized_requests(&self) -> usize {
        self.shared.unauthorized.load(Ordering::SeqCst)
    }

    /// Stops the server: the agent becomes unreachable, also over a connection a client opened
    /// before (it fails at its next read or write).
    pub fn stop(&self) {
        self.stopped.store(true, Ordering::SeqCst);
        self.server.abort();
    }
}

/// The card, with the A2UI extensions the agent lists at the moment of the request.
struct LiveCard {
    base: AgentCard,
    shared: Arc<Shared>,
}

impl a2a_server::agent_card::AgentCardProducer for LiveCard {
    fn card(&self) -> AgentCard {
        let mut card = self.base.clone();
        let uris = self.shared.ui_extensions.with(|state| state.clone());
        let own = self.shared.extensions.with(|state| state.clone());
        let accepts_inline = self.shared.accepts_inline_catalogs.load(Ordering::SeqCst);
        let extensions = card.capabilities.extensions.get_or_insert_with(Vec::new);
        extensions.extend(uris.into_iter().map(|uri| {
            let mut params = HashMap::from([(
                "supportedCatalogIds".to_owned(),
                json!(["https://a2ui.org/specification/v1_0/catalogs/basic/catalog.json"]),
            )]);
            if accepts_inline {
                params.insert("acceptsInlineCatalogs".to_owned(), json!(true));
            }
            AgentExtension {
                uri,
                description: Some("Ability to render A2UI".to_owned()),
                required: Some(false),
                params: Some(params),
            }
        }));
        extensions.extend(own.into_iter().map(|uri| AgentExtension {
            uri,
            description: Some("An extension of the orchestrator's own".to_owned()),
            required: Some(false),
            params: None,
        }));
        self.shared.access_tier.with(|state| {
            if let Some(params) = state.clone() {
                extensions.push(AgentExtension {
                    uri: orch_core::ACCESS_TIER_EXTENSION.to_owned(),
                    description: Some(
                        "Works under the access tier the person picks for each message.".to_owned(),
                    ),
                    required: Some(false),
                    params: match params {
                        Value::Object(map) => Some(map.into_iter().collect()),
                        _ => None,
                    },
                });
            }
        });
        for (uri, params) in &self.shared.card_extensions {
            extensions.push(AgentExtension {
                uri: uri.clone(),
                description: None,
                required: Some(false),
                params: match params {
                    Value::Object(map) => Some(map.clone().into_iter().collect()),
                    _ => None,
                },
            });
        }
        self.shared.child_sessions.with(|state| {
            if let Some(params) = state.clone() {
                extensions.push(AgentExtension {
                    uri: orch_core::CHILD_SESSIONS_EXTENSION.to_owned(),
                    description: Some("Runs its helpers as sessions a client can open.".to_owned()),
                    required: Some(false),
                    params: match params {
                        Value::Object(map) => Some(map.into_iter().collect()),
                        _ => None,
                    },
                });
            }
        });
        if card
            .capabilities
            .extensions
            .as_ref()
            .is_some_and(Vec::is_empty)
        {
            card.capabilities.extensions = None;
        }
        card
    }
}

fn card(base: &str, capabilities: AgentCapabilities, releases: Option<&FakeReleases>) -> AgentCard {
    let extensions = releases.map(|r| {
        vec![AgentExtension {
            uri: EXTENSION_URI.to_owned(),
            description: Some("Select a release channel or an exact revision.".to_owned()),
            required: Some(false),
            params: Some(r.params()),
        }]
    });
    AgentCard {
        name: "fake-agent".to_owned(),
        description: "in-process fake A2A agent".to_owned(),
        version: "1.0.0".to_owned(),
        supported_interfaces: vec![AgentInterface::new(
            format!("{base}/a2a"),
            TRANSPORT_PROTOCOL_JSONRPC,
        )],
        capabilities: AgentCapabilities {
            extensions,
            ..capabilities
        },
        default_input_modes: vec!["text/plain".to_owned()],
        default_output_modes: vec!["text/plain".to_owned()],
        skills: vec![],
        provider: None,
        documentation_url: None,
        icon_url: None,
        security_schemes: None,
        security_requirements: None,
        signatures: None,
    }
}

struct Guard {
    header: String,
    shared: Arc<Shared>,
}

async fn require_bearer(State(guard): State<Arc<Guard>>, req: Request, next: Next) -> Response {
    let ok = req
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v == guard.header);
    if ok {
        next.run(req).await
    } else {
        guard.shared.unauthorized.fetch_add(1, Ordering::SeqCst);
        StatusCode::UNAUTHORIZED.into_response()
    }
}

/// Wraps the default handler: counts RPCs, and can refuse `SubscribeToTask`.
struct Front {
    inner: DefaultRequestHandler,
    resubscribe: bool,
    shared: Arc<Shared>,
}

impl Front {
    /// A message that names a task that is running, or one that ended, is a steer (`steer/v1`, see
    /// the module documentation); `None` for any other message, which the handler serves (a message
    /// that continues a task that waits for input, or starts one).
    async fn steer(
        &self,
        params: &ServiceParams,
        req: &SendMessageRequest,
    ) -> Option<Result<BoxStream<'static, Result<StreamResponse, A2AError>>, A2AError>> {
        let message = &req.message;
        let task_id = message.task_id.clone().filter(|id| !id.is_empty())?;
        let activated = params
            .get("a2a-extensions")
            .into_iter()
            .flatten()
            .any(|h| h.split(',').any(|e| e.trim() == orch_core::STEER_EXTENSION));
        let stored = self
            .inner
            .get_task(
                params,
                GetTaskRequest {
                    id: task_id.clone(),
                    history_length: Some(0),
                    tenant: None,
                },
            )
            .await;
        let stored = match stored {
            Ok(stored) => stored,
            // a steer to a task the agent does not know; any other message is the handler's
            Err(_) if activated => return Some(Err(A2AError::task_not_found(&task_id))),
            Err(_) => return None,
        };
        if !matches!(
            stored.status.state,
            TaskState::Submitted
                | TaskState::Working
                | TaskState::Completed
                | TaskState::Failed
                | TaskState::Canceled
                | TaskState::Rejected
        ) {
            return None;
        }
        self.shared.calls.with(|state| {
            state.push(Call {
                kind: CallKind::Steer,
                task_id: task_id.clone(),
                context_id: message.context_id.clone().unwrap_or_default(),
                requested_context: message.context_id.clone().filter(|c| !c.is_empty()),
                message_id: Some(message.message_id.clone()),
                text: text_of(Some(message)),
                parts: parts_of(Some(message)),
                reference_task_ids: message.reference_task_ids.clone().unwrap_or_default(),
                resuming: false,
                extensions_header: params.get("a2a-extensions").cloned().unwrap_or_default(),
                message_extensions: message.extensions.clone().unwrap_or_default(),
                release: requested_release(Some(message)),
                authorization: params.get("authorization").and_then(|v| v.first()).cloned(),
                a2ui_capabilities: capabilities_of(Some(message)),
                actions: a2ui_messages(Some(message)),
                ui_catalog: ui_catalog_of(Some(message)),
                inline_catalogs: inline_catalogs_of(Some(message)),
                thread_tools: thread_tools_of(Some(message)),
                mentions: mentions_of(Some(message)),
                access_tier: access_tier_of(Some(message)),
                message_metadata: metadata_of(Some(message)),
                uploads: uploads_of(Some(message)),
                child_sessions: child_sessions_of(Some(message)),
                requested_task: message.task_id.clone().filter(|t| !t.is_empty()),
            })
        });
        if message.context_id.as_deref() != Some(stored.context_id.as_str()) {
            return Some(Err(A2AError::task_not_found(&task_id)));
        }
        if matches!(
            stored.status.state,
            TaskState::Completed | TaskState::Failed | TaskState::Canceled | TaskState::Rejected
        ) {
            return Some(Err(A2AError::unsupported_operation(format!(
                "task {task_id} is in a terminal state"
            ))));
        }
        if !activated {
            return Some(Err(A2AError::invalid_params(
                "a message to a running task needs the steer/v1 extension",
            )));
        }
        let taken = self.shared.steering.with(|inboxes| {
            let Some(inbox) = inboxes.get_mut(&task_id) else {
                return false;
            };
            // a repeat of a messageId is answered as the first time and read once
            if inbox.seen.insert(message.message_id.clone()) {
                let _ = inbox.tx.send(text_of(Some(message)));
            }
            true
        });
        if !taken {
            return Some(Err(A2AError::unsupported_operation(
                "this task cannot take another step",
            )));
        }
        let mut task = stored;
        task.status.state = TaskState::Working;
        Some(Ok(Box::pin(futures::stream::once(async move {
            Ok(StreamResponse::Task(task))
        }))))
    }

    /// A strict agent ([`FakeAgentOptions::strict_contexts`]) refuses a context it did not assign.
    fn refuse_unknown_context(&self, req: &SendMessageRequest) -> Result<(), A2AError> {
        if !self.shared.strict_contexts {
            return Ok(());
        }
        match req.message.context_id.as_deref().filter(|c| !c.is_empty()) {
            Some(context) if !self.shared.contexts.with(|state| state.contains(context)) => {
                Err(A2AError::invalid_params(format!(
                    "context {context} was not created by this agent"
                )))
            }
            _ => Ok(()),
        }
    }

    fn seen(&self, method: &str, params: &ServiceParams) {
        self.shared
            .rpcs
            .with(|state| *state.entry(method.to_owned()).or_insert(0) += 1);
        self.shared.rpc_extensions.with(|state| {
            state
                .entry(method.to_owned())
                .or_default()
                .push(params.get("a2a-extensions").cloned().unwrap_or_default())
        });
    }

    /// Puts the `sessions` object of the task's context on the task for a request that activated
    /// `child-sessions/v1`, and takes any other off it: what an agent that has not been asked says
    /// nothing of.
    fn with_sessions(&self, mut task: Task, activated: bool) -> Task {
        let metadata = task.metadata.get_or_insert_with(HashMap::new);
        metadata.remove(orch_core::CHILD_SESSIONS_EXTENSION);
        if activated && let Some(sessions) = sessions_object(&self.shared, &task.context_id) {
            metadata.insert(orch_core::CHILD_SESSIONS_EXTENSION.to_owned(), sessions);
        }
        if metadata.is_empty() {
            task.metadata = None;
        }
        task
    }
}

/// The request names `child-sessions/v1` in its `A2A-Extensions` header.
fn activates_sessions(params: &ServiceParams) -> bool {
    params.get("a2a-extensions").into_iter().flatten().any(|h| {
        h.split(',')
            .any(|e| e.trim() == orch_core::CHILD_SESSIONS_EXTENSION)
    })
}

/// What a round task's `SubscribeToTask` says: the task as it stands, its step, its message and the
/// status that ends it, once its round has ended.
fn round_stream(
    shared: Arc<Shared>,
    task_id: String,
) -> BoxStream<'static, Result<StreamResponse, A2AError>> {
    let (tx, rx) = mpsc::channel(16);
    tokio::spawn(async move {
        let first = round_task(&shared, &task_id)?;
        let mut ctx = TaskCtx {
            task_id: task_id.clone(),
            context_id: first.context_id.clone(),
            metadata: None,
            sessions: true,
        };
        let over = first.status.state != TaskState::Working;
        emit(&tx, StreamResponse::Task(first)).await?;
        if over {
            return Some(());
        }
        let work = |state| StepSay {
            id: "helper:work",
            parent: None,
            kind: "tool",
            label: "work",
            state,
            icon: None,
            detail: None,
            input: None,
            output: None,
        };
        emit(&tx, ctx.step(&work("running"))).await?;
        let state = round_ended(&shared, &task_id).await;
        emit(&tx, ctx.step(&work("completed"))).await?;
        let ended = round_task(&shared, &task_id)?;
        let agent = shared.sessions.with(|state| {
            state
                .iter()
                .find(|s| s.context_id == ctx.context_id)
                .map(|s| s.agent.clone())
                .unwrap_or_default()
        });
        emit(
            &tx,
            ctx.message_named(&format!("{task_id}-said"), &format!("{agent}: done")),
        )
        .await?;
        // the update that ends the round says its session again
        ctx.metadata = ended.metadata.map(|mut m| {
            m.remove(orch_core::USAGE_EXTENSION);
            m
        });
        emit(&tx, ctx.status(state, None)).await
    });
    Box::pin(ReceiverStream::new(rx))
}

#[async_trait::async_trait]
impl RequestHandler for Front {
    async fn send_message(
        &self,
        params: &ServiceParams,
        req: SendMessageRequest,
    ) -> Result<SendMessageResponse, A2AError> {
        {
            self.seen("send_message", params);
            self.refuse_unknown_context(&req)?;
            self.inner.send_message(params, req).await
        }
    }

    async fn send_streaming_message(
        &self,
        params: &ServiceParams,
        req: SendMessageRequest,
    ) -> Result<BoxStream<'static, Result<StreamResponse, A2AError>>, A2AError> {
        {
            self.seen("send_streaming_message", params);
            refuse_person_start(params, &req.message)?;
            if let Some(steer) = self.steer(params, &req).await {
                return steer;
            }
            self.refuse_unknown_context(&req)?;
            self.inner.send_streaming_message(params, req).await
        }
    }

    async fn get_task(
        &self,
        params: &ServiceParams,
        req: GetTaskRequest,
    ) -> Result<Task, A2AError> {
        {
            self.seen("get_task", params);
            let activated = activates_sessions(params);
            if let Some(round) = round_task(&self.shared, &req.id) {
                return if activated {
                    Ok(round)
                } else {
                    Err(A2AError::invalid_params(
                        "a child context needs the child-sessions/v1 extension",
                    ))
                };
            }
            let task = self.inner.get_task(params, req).await?;
            Ok(self.with_sessions(task, activated || self.shared.child_sessions_leak))
        }
    }

    async fn list_tasks(
        &self,
        params: &ServiceParams,
        req: ListTasksRequest,
    ) -> Result<ListTasksResponse, A2AError> {
        {
            self.seen("list_tasks", params);
            let child = req.context_id.as_deref().is_some_and(|context| {
                self.shared
                    .sessions
                    .with(|state| state.iter().any(|s| s.context_id == context))
            });
            if child && !activates_sessions(params) {
                return Err(A2AError::invalid_params(
                    "a child context needs the child-sessions/v1 extension",
                ));
            }
            self.inner.list_tasks(params, req).await
        }
    }

    async fn cancel_task(
        &self,
        params: &ServiceParams,
        req: CancelTaskRequest,
    ) -> Result<Task, A2AError> {
        {
            self.seen("cancel_task", params);
            let activated = activates_sessions(params);
            if round_task(&self.shared, &req.id).is_some() {
                if !activated {
                    return Err(A2AError::invalid_params(
                        "a child context needs the child-sessions/v1 extension",
                    ));
                }
                // stops the round: a kept-open session goes idle, another closes
                end_round(&self.shared, &req.id, TaskState::Canceled);
                return round_task(&self.shared, &req.id)
                    .ok_or_else(|| A2AError::task_not_found(&req.id));
            }
            let task = self.inner.cancel_task(params, req).await?;
            Ok(self.with_sessions(task, activated || self.shared.child_sessions_leak))
        }
    }

    async fn subscribe_to_task(
        &self,
        params: &ServiceParams,
        req: SubscribeToTaskRequest,
    ) -> Result<BoxStream<'static, Result<StreamResponse, A2AError>>, A2AError> {
        self.seen("subscribe_to_task", params);
        self.shared
            .subscriptions
            .with(|state| state.push(params.get("a2a-extensions").cloned().unwrap_or_default()));
        if !self.resubscribe {
            return Err(A2AError::unsupported_operation(
                "this agent does not support resubscription",
            ));
        }
        if round_task(&self.shared, &req.id).is_some() {
            return if activates_sessions(params) {
                Ok(round_stream(Arc::clone(&self.shared), req.id))
            } else {
                Err(A2AError::invalid_params(
                    "a child context needs the child-sessions/v1 extension",
                ))
            };
        }
        self.inner.subscribe_to_task(params, req).await
    }

    async fn create_push_config(
        &self,
        params: &ServiceParams,
        req: TaskPushNotificationConfig,
    ) -> Result<TaskPushNotificationConfig, A2AError> {
        self.inner.create_push_config(params, req).await
    }

    async fn get_push_config(
        &self,
        params: &ServiceParams,
        req: GetTaskPushNotificationConfigRequest,
    ) -> Result<TaskPushNotificationConfig, A2AError> {
        self.inner.get_push_config(params, req).await
    }

    async fn list_push_configs(
        &self,
        params: &ServiceParams,
        req: ListTaskPushNotificationConfigsRequest,
    ) -> Result<ListTaskPushNotificationConfigsResponse, A2AError> {
        self.inner.list_push_configs(params, req).await
    }

    async fn delete_push_config(
        &self,
        params: &ServiceParams,
        req: DeleteTaskPushNotificationConfigRequest,
    ) -> Result<(), A2AError> {
        self.inner.delete_push_config(params, req).await
    }

    async fn get_extended_agent_card(
        &self,
        params: &ServiceParams,
        req: GetExtendedAgentCardRequest,
    ) -> Result<AgentCard, A2AError> {
        self.inner.get_extended_agent_card(params, req).await
    }
}

// ------------------------------------------------------------------ executor

type Metadata = Option<HashMap<String, Value>>;

struct Executor(Arc<Shared>);

/// What a task's events carry: the ids and the release echo.
#[derive(Clone)]
struct TaskCtx {
    task_id: String,
    context_id: String,
    metadata: Metadata,
    /// The request that started the task activated `child-sessions/v1`.
    sessions: bool,
}

impl TaskCtx {
    fn status(&self, state: TaskState, text: Option<&str>) -> StreamResponse {
        StreamResponse::StatusUpdate(TaskStatusUpdateEvent {
            task_id: self.task_id.clone(),
            context_id: self.context_id.clone(),
            status: TaskStatus {
                state,
                message: text.map(|t| {
                    let mut m = Message::new(Role::Agent, vec![Part::text(t)]);
                    m.task_id = Some(self.task_id.clone());
                    m.context_id = Some(self.context_id.clone());
                    m
                }),
                timestamp: None,
            },
            metadata: self.metadata.clone(),
        })
    }

    /// A `working` status that reports one step (`steps/v1`): the message's text is the label (what
    /// a client that ignores the extension shows) and its metadata, under the extension's URI, is
    /// the step. The ids are the agent's own; the orchestrator prefixes the task id.
    fn step(&self, step: &StepSay<'_>) -> StreamResponse {
        let mut entry = json!({
            "id": step.id,
            "kind": step.kind,
            "label": step.label,
            "state": step.state,
        });
        if let Some(parent) = step.parent {
            entry["parentId"] = json!(parent);
        }
        if let Some(icon) = step.icon {
            entry["icon"] = json!(icon);
        }
        if let Some(detail) = step.detail {
            entry["detail"] = json!(detail);
        }
        if let Some(input) = &step.input {
            entry["input"] = input.clone();
        }
        if let Some(output) = &step.output {
            entry["output"] = output.clone();
        }
        let mut m = Message::new(Role::Agent, vec![Part::text(step.label)]);
        m.task_id = Some(self.task_id.clone());
        m.context_id = Some(self.context_id.clone());
        m.metadata = Some(HashMap::from([(
            orch_core::STEPS_EXTENSION.to_owned(),
            entry,
        )]));
        StreamResponse::StatusUpdate(TaskStatusUpdateEvent {
            task_id: self.task_id.clone(),
            context_id: self.context_id.clone(),
            status: TaskStatus {
                state: TaskState::Working,
                message: Some(m),
                timestamp: None,
            },
            metadata: self.metadata.clone(),
        })
    }

    /// A `working` update with no message whose **event** metadata holds the call report `report`
    /// (`usage/v1`, ADR 0056) beside the release echo.
    fn usage_call(&self, report: &str) -> StreamResponse {
        let mut metadata = self.metadata.clone().unwrap_or_default();
        metadata.insert(
            orch_core::USAGE_EXTENSION.to_owned(),
            serde_json::from_str(report).unwrap_or(Value::Null),
        );
        StreamResponse::StatusUpdate(TaskStatusUpdateEvent {
            task_id: self.task_id.clone(),
            context_id: self.context_id.clone(),
            status: TaskStatus {
                state: TaskState::Working,
                message: None,
                timestamp: None,
            },
            metadata: Some(metadata),
        })
    }

    /// The task as it stands while it works, its metadata holding the usage totals beside the release
    /// echo: what a server that keeps the totals on the task (adam does) has stored, and a `GetTask`
    /// reads back.
    fn task_with_totals(&self, entry: Value) -> StreamResponse {
        let mut metadata = self.metadata.clone().unwrap_or_default();
        metadata.insert(orch_core::USAGE_EXTENSION.to_owned(), entry);
        StreamResponse::Task(Task {
            id: self.task_id.clone(),
            context_id: self.context_id.clone(),
            status: TaskStatus {
                state: TaskState::Working,
                message: None,
                timestamp: None,
            },
            artifacts: None,
            history: None,
            metadata: Some(metadata),
        })
    }

    /// The task as it stands while it works, its metadata holding the `sessions` object of its
    /// context (`child-sessions/v1`): the first frame of an activated stream.
    fn sessions_frame(&self, sessions: Value) -> StreamResponse {
        let mut metadata = self.metadata.clone().unwrap_or_default();
        metadata.insert(orch_core::CHILD_SESSIONS_EXTENSION.to_owned(), sessions);
        StreamResponse::Task(Task {
            id: self.task_id.clone(),
            context_id: self.context_id.clone(),
            status: TaskStatus {
                state: TaskState::Working,
                message: None,
                timestamp: None,
            },
            artifacts: None,
            history: None,
            metadata: Some(metadata),
        })
    }

    /// A `working` update with no message whose **event** metadata holds the session event `entry`.
    fn session_event(&self, entry: Value) -> StreamResponse {
        let mut metadata = self.metadata.clone().unwrap_or_default();
        metadata.insert(orch_core::CHILD_SESSIONS_EXTENSION.to_owned(), entry);
        StreamResponse::StatusUpdate(TaskStatusUpdateEvent {
            task_id: self.task_id.clone(),
            context_id: self.context_id.clone(),
            status: TaskStatus {
                state: TaskState::Working,
                message: None,
                timestamp: None,
            },
            metadata: Some(metadata),
        })
    }

    /// A chunk of the stream `stream` (`text-stream/v1`): one text part, the byte `offset` of the piece
    /// under the extension's URI, and `append` after the first. `end` is `None` for a chunk with more to
    /// come, `Some(false)` for the last, `Some(true)` for one that gives up.
    fn chunk(&self, stream: &str, offset: usize, text: &str, end: Option<bool>) -> StreamResponse {
        let mut entry = json!({"offset": offset});
        if end == Some(true) {
            entry["abandoned"] = json!(true);
        }
        StreamResponse::ArtifactUpdate(TaskArtifactUpdateEvent {
            task_id: self.task_id.clone(),
            context_id: self.context_id.clone(),
            artifact: Artifact {
                artifact_id: stream.to_owned(),
                name: Some("reply".to_owned()),
                description: None,
                parts: vec![Part::text(text)],
                metadata: Some(HashMap::from([(
                    orch_core::TEXT_STREAM_EXTENSION.to_owned(),
                    entry,
                )])),
                extensions: Some(vec![orch_core::TEXT_STREAM_EXTENSION.to_owned()]),
            },
            append: (offset > 0).then_some(true),
            last_chunk: Some(end.is_some()),
            metadata: self.metadata.clone(),
        })
    }

    /// A chunk of a **reasoning** stream: [`chunk`](Self::chunk) with `"kind": "reasoning"` beside the
    /// offset and the artifact named `reasoning`.
    fn reasoning_chunk(
        &self,
        stream: &str,
        offset: usize,
        text: &str,
        end: Option<bool>,
    ) -> StreamResponse {
        let StreamResponse::ArtifactUpdate(mut update) = self.chunk(stream, offset, text, end)
        else {
            unreachable!("a chunk is an artifact update");
        };
        update.artifact.name = Some("reasoning".to_owned());
        if let Some(entry) = update
            .artifact
            .metadata
            .as_mut()
            .and_then(|m| m.get_mut(orch_core::TEXT_STREAM_EXTENSION))
        {
            entry["kind"] = json!("reasoning");
        }
        StreamResponse::ArtifactUpdate(update)
    }

    /// A status in `state` whose message states the whole text `text` of the stream `stream`.
    fn stating(&self, state: TaskState, stream: &str, text: &str) -> StreamResponse {
        let mut m = Message::new(Role::Agent, vec![Part::text(text)]);
        m.task_id = Some(self.task_id.clone());
        m.context_id = Some(self.context_id.clone());
        m.metadata = Some(HashMap::from([(
            orch_core::TEXT_STREAM_EXTENSION.to_owned(),
            json!({"streamId": stream}),
        )]));
        StreamResponse::StatusUpdate(TaskStatusUpdateEvent {
            task_id: self.task_id.clone(),
            context_id: self.context_id.clone(),
            status: TaskStatus {
                state,
                message: Some(m),
                timestamp: None,
            },
            metadata: self.metadata.clone(),
        })
    }

    /// A status whose message holds `text` and an A2UI part.
    fn status_with_ui(&self, state: TaskState, text: &str, ops: Value) -> StreamResponse {
        StreamResponse::StatusUpdate(TaskStatusUpdateEvent {
            task_id: self.task_id.clone(),
            context_id: self.context_id.clone(),
            status: TaskStatus {
                state,
                message: Some({
                    let mut m = Message::new(Role::Agent, vec![Part::text(text), ui_part(ops)]);
                    m.task_id = Some(self.task_id.clone());
                    m.context_id = Some(self.context_id.clone());
                    m
                }),
                timestamp: None,
            },
            metadata: self.metadata.clone(),
        })
    }

    /// A standalone agent `Message` frame (not a status message).
    fn agent_message(&self, text: &str) -> StreamResponse {
        let mut m = Message::new(Role::Agent, vec![Part::text(text)]);
        m.task_id = Some(self.task_id.clone());
        m.context_id = Some(self.context_id.clone());
        m.metadata = self.metadata.clone();
        StreamResponse::Message(m)
    }

    /// An agent `Message` frame of the task, with a fixed id (a replay carries the same one).
    fn message(&self, n: u32, text: &str) -> StreamResponse {
        self.message_named(&format!("{}-msg-{n}", self.task_id), text)
    }

    /// An agent `Message` frame of the task with the id `id`, for a script whose transcript is a
    /// golden: a task id is random, so an id built from it would differ on every run.
    fn message_named(&self, id: &str, text: &str) -> StreamResponse {
        let mut m = Message::new(Role::Agent, vec![Part::text(text)]);
        m.message_id = id.to_owned();
        m.task_id = Some(self.task_id.clone());
        m.context_id = Some(self.context_id.clone());
        m.metadata = self.metadata.clone();
        StreamResponse::Message(m)
    }

    /// An artifact with **no name** of one whole text part, `lastChunk`, as kagent sends its answer.
    fn unnamed_text_artifact(&self, artifact_id: &str, text: &str) -> StreamResponse {
        let StreamResponse::ArtifactUpdate(mut update) =
            self.artifact(artifact_id, "", vec![Part::text(text)], false, Some(true))
        else {
            unreachable!("an artifact is an artifact update");
        };
        update.artifact.name = None;
        StreamResponse::ArtifactUpdate(update)
    }

    /// A `working` status whose agent message says `text`, marked as the ADK marks a streamed
    /// delta (`adk_partial`) when `partial`.
    fn working_words(&self, text: &str, partial: bool) -> StreamResponse {
        let StreamResponse::StatusUpdate(mut update) = self.status(TaskState::Working, Some(text))
        else {
            unreachable!("a status is a status update");
        };
        if partial && let Some(m) = update.status.message.as_mut() {
            m.metadata = Some(HashMap::from([("adk_partial".to_owned(), json!(true))]));
        }
        StreamResponse::StatusUpdate(update)
    }

    fn artifact(
        &self,
        artifact_id: &str,
        name: &str,
        parts: Vec<Part>,
        append: bool,
        last_chunk: Option<bool>,
    ) -> StreamResponse {
        StreamResponse::ArtifactUpdate(TaskArtifactUpdateEvent {
            task_id: self.task_id.clone(),
            context_id: self.context_id.clone(),
            artifact: Artifact {
                artifact_id: artifact_id.to_owned(),
                name: Some(name.to_owned()),
                description: None,
                parts,
                metadata: None,
                extensions: None,
            },
            append: append.then_some(true),
            last_chunk,
            metadata: self.metadata.clone(),
        })
    }
}

/// One report of a step of the `steps` scripts (see [`TaskCtx::step`]).
struct StepSay<'a> {
    id: &'a str,
    parent: Option<&'a str>,
    kind: &'a str,
    label: &'a str,
    state: &'a str,
    icon: Option<&'a str>,
    detail: Option<&'a str>,
    /// What the tool was called with (`input` of the report), as the agent sends it.
    input: Option<Value>,
    /// What the tool returned (`output` of the report), as the agent sends it.
    output: Option<Value>,
}

fn is_a2ui(part: &Part) -> bool {
    part.media_type.as_deref() == Some(A2UI_MEDIA_TYPE)
        || part
            .metadata
            .as_ref()
            .and_then(|m| m.get("mimeType"))
            .and_then(Value::as_str)
            == Some(A2UI_MEDIA_TYPE)
}

/// The messages of the A2UI data parts of `message` (the array elements).
fn a2ui_messages(message: Option<&Message>) -> Vec<Value> {
    message
        .into_iter()
        .flat_map(|m| m.parts.iter())
        .filter(|p| is_a2ui(p))
        .filter_map(|p| match &p.content {
            a2a::PartContent::Data(Value::Array(items)) => Some(items.clone()),
            _ => None,
        })
        .flatten()
        .collect()
}

/// The parts of `message`, each as its JSON.
/// The user's text; for a message that is an A2UI action, `ui-action <name>`, so scripts can
/// tell what was done.
fn text_of(message: Option<&Message>) -> String {
    let text = message
        .map(|m| {
            m.parts
                .iter()
                .filter_map(Part::as_text)
                .collect::<Vec<_>>()
                .join("\n")
        })
        .unwrap_or_default();
    if !text.is_empty() {
        return text;
    }
    a2ui_messages(message)
        .iter()
        .find_map(|m| {
            let action = m.get("action")?;
            let name = action.get("name")?.as_str()?;
            let answers = action.get("context").map(chosen).unwrap_or_default();
            Some(format!("ui-action {name}{answers}"))
        })
        .unwrap_or_default()
}

/// What the answers of a `Choices` chose, for the script's echo: ` db=pg auth=none
/// deploy=k8s,compose` (each question's chosen values, then `other:<text>`, in question order);
/// nothing for any other action.
fn chosen(context: &Value) -> String {
    let Some(answers) = context.get("answers").and_then(Value::as_array) else {
        return String::new();
    };
    answers
        .iter()
        .filter(|a| a.is_object())
        .map(|a| {
            let values = a["values"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|v| v.as_str().map_or_else(|| v.to_string(), str::to_owned));
            let other = a["other"].as_str().map(|text| format!("other:{text}"));
            let chosen: Vec<String> = values.chain(other).collect();
            let id = a["id"]
                .as_str()
                .map_or_else(|| a["id"].to_string(), str::to_owned);
            format!(" {id}={}", chosen.join(","))
        })
        .collect()
}

fn capabilities_of(message: Option<&Message>) -> Option<Value> {
    let metadata = message?.metadata.as_ref()?;
    metadata
        .get("a2uiClientCapabilities")
        .or_else(|| metadata.get("a2uiRendererCapabilities"))
        .cloned()
}

/// `metadata[ui-catalog/v2]` of the message (ADR 0023, ADR 0075).
fn ui_catalog_of(message: Option<&Message>) -> Option<Value> {
    message?
        .metadata
        .as_ref()?
        .get(orch_core::UI_CATALOG_EXTENSION)
        .cloned()
}

/// `metadata[thread-tools/v1]` of the message (ADR 0023): the grant of the thread's endpoint.
fn thread_tools_of(message: Option<&Message>) -> Option<Value> {
    message?
        .metadata
        .as_ref()?
        .get(orch_core::THREAD_TOOLS_EXTENSION)
        .cloned()
}

/// `metadata[mentions/v1]` of the message (ADR 0026): the agents the person mentioned.
fn mentions_of(message: Option<&Message>) -> Option<Value> {
    message?
        .metadata
        .as_ref()?
        .get(orch_core::MENTIONS_EXTENSION)
        .cloned()
        .map(whole_numbers)
}

/// The whole `metadata` of the message, as an object.
fn metadata_of(message: Option<&Message>) -> Option<Value> {
    message?
        .metadata
        .as_ref()
        .map(|m| Value::Object(m.iter().map(|(k, v)| (k.clone(), v.clone())).collect()))
}

/// The message's `parts`, serialised as they were received.
fn parts_of(message: Option<&Message>) -> Vec<Value> {
    message
        .into_iter()
        .flat_map(|m| m.parts.iter())
        .map(|p| serde_json::to_value(p).unwrap_or(Value::Null))
        .collect()
}

/// `metadata[access-tier/v1]` of the message (ADR 0061): the tier the person picked.
fn access_tier_of(message: Option<&Message>) -> Option<Value> {
    message?
        .metadata
        .as_ref()?
        .get(orch_core::ACCESS_TIER_EXTENSION)
        .cloned()
}

/// `metadata[child-sessions/v1]` of the message (ADR 0072): a person's `start` or `close`.
fn child_sessions_of(message: Option<&Message>) -> Option<Value> {
    message?
        .metadata
        .as_ref()?
        .get(orch_core::CHILD_SESSIONS_EXTENSION)
        .cloned()
        .map(whole_numbers)
}

/// The refusals adam-rs gives a person's `start` that the fake can give by what the message says
/// (`docs/api/child-sessions-v1.md` section 7): no description is `InvalidParams`, and a message
/// whose text starts `[mock:refuse-working]` meets the agent's limit of working rounds
/// (`UnsupportedOperation`, with its words). Only a message that activated the extension and
/// carries a `start`.
fn refuse_person_start(params: &ServiceParams, message: &Message) -> Result<(), A2AError> {
    if !activates_sessions(params) {
        return Ok(());
    }
    let Some(start) = child_sessions_of(Some(message)).and_then(|v| v.get("start").cloned()) else {
        return Ok(());
    };
    let described = start
        .get("description")
        .and_then(Value::as_str)
        .is_some_and(|d| !d.trim().is_empty());
    if !described {
        return Err(A2AError::invalid_params(
            "`start.description` is missing: it is a string",
        ));
    }
    if text_of(Some(message)).starts_with("[mock:refuse-working]") {
        return Err(A2AError::unsupported_operation(
            "4 rounds are already working in this context; wait for one to finish",
        ));
    }
    Ok(())
}

/// `metadata[uploads/v1]` of the message (ADR 0058): what the deployment offers for large files.
fn uploads_of(message: Option<&Message>) -> Option<Value> {
    message?
        .metadata
        .as_ref()?
        .get(orch_core::UPLOADS_EXTENSION)
        .cloned()
        .map(whole_numbers)
}

/// A receiver built on `a2a-server-lf` reads every number of a message's metadata as a double (`3`
/// arrives as `3.0`); the sender wrote integers, so a whole double is read back as the integer it
/// was, and a test compares the offsets it sent.
fn whole_numbers(value: Value) -> Value {
    match value {
        Value::Number(n) if n.is_f64() => match n.as_f64() {
            Some(f) if f.fract() == 0.0 && f.abs() < 9.0e15 => Value::from(f as i64),
            _ => Value::Number(n),
        },
        Value::Array(items) => Value::Array(items.into_iter().map(whole_numbers).collect()),
        Value::Object(map) => Value::Object(
            map.into_iter()
                .map(|(k, v)| (k, whole_numbers(v)))
                .collect(),
        ),
        other => other,
    }
}

/// The `inlineCatalogs` of the renderer capabilities of the message, whatever the dialect.
fn inline_catalogs_of(message: Option<&Message>) -> Vec<Value> {
    capabilities_of(message)
        .and_then(|capabilities| {
            capabilities
                .as_object()?
                .values()
                .find_map(|dialect| dialect.get("inlineCatalogs")?.as_array().cloned())
        })
        .unwrap_or_default()
}

fn requested_release(message: Option<&Message>) -> Option<String> {
    message?
        .metadata
        .as_ref()?
        .get(EXTENSION_URI)?
        .get("release")?
        .as_str()
        .map(str::to_owned)
}

async fn emit(
    tx: &mpsc::Sender<Result<StreamResponse, A2AError>>,
    ev: StreamResponse,
) -> Option<()> {
    tx.send(Ok(ev)).await.ok()
}

impl Shared {
    fn record(&self, ctx: &ExecutorContext, kind: CallKind, resuming: bool) {
        self.contexts
            .with(|state| state.insert(ctx.context_id.clone()));
        let header = |name: &str| ctx.service_params.get(name).cloned().unwrap_or_default();
        self.calls.with(|state| {
            state.push(Call {
                kind,
                task_id: ctx.task_id.clone(),
                context_id: ctx.context_id.clone(),
                requested_context: ctx
                    .message
                    .as_ref()
                    .and_then(|m| m.context_id.clone())
                    .filter(|c| !c.is_empty()),
                message_id: ctx.message.as_ref().map(|m| m.message_id.clone()),
                text: text_of(ctx.message.as_ref()),
                parts: parts_of(ctx.message.as_ref()),
                reference_task_ids: ctx
                    .message
                    .as_ref()
                    .and_then(|m| m.reference_task_ids.clone())
                    .unwrap_or_default(),
                resuming,
                extensions_header: header("a2a-extensions"),
                message_extensions: ctx
                    .message
                    .as_ref()
                    .and_then(|m| m.extensions.clone())
                    .unwrap_or_default(),
                release: requested_release(ctx.message.as_ref()),
                authorization: header("authorization").first().cloned(),
                a2ui_capabilities: capabilities_of(ctx.message.as_ref()),
                actions: a2ui_messages(ctx.message.as_ref()),
                ui_catalog: ui_catalog_of(ctx.message.as_ref()),
                inline_catalogs: inline_catalogs_of(ctx.message.as_ref()),
                thread_tools: thread_tools_of(ctx.message.as_ref()),
                mentions: mentions_of(ctx.message.as_ref()),
                access_tier: access_tier_of(ctx.message.as_ref()),
                message_metadata: metadata_of(ctx.message.as_ref()),
                uploads: uploads_of(ctx.message.as_ref()),
                child_sessions: child_sessions_of(ctx.message.as_ref()),
                requested_task: ctx
                    .message
                    .as_ref()
                    .and_then(|m| m.task_id.clone())
                    .filter(|t| !t.is_empty()),
            })
        });
    }

    /// The revision serving `task`: fixed when the task starts (resolved once, per the
    /// extension), `Err` for an unknown release.
    fn revision_for(&self, task: &str, release: Option<&str>) -> Result<Option<String>, String> {
        let Some(releases) = &self.releases else {
            return Ok(None);
        };
        self.revisions.with(|known| {
            if let Some(rev) = known.get(task) {
                return Ok(Some(rev.clone()));
            }
            let selector = release.unwrap_or(&releases.default_channel);
            let rev = releases
                .resolve(selector)
                .ok_or_else(|| format!("unknown release: {selector}"))?;
            known.insert(task.to_owned(), rev.clone());
            Ok(Some(rev))
        })
    }

    fn next_artifact_id(&self) -> String {
        format!(
            "artifact-{}",
            self.artifact_seq.fetch_add(1, Ordering::SeqCst) + 1
        )
    }
}

/// A data part of A2UI messages, spelled as the A2UI extension does (`metadata.mimeType`) and as
/// A2A 1.0 does (`mediaType`).
fn ui_part(ops: Value) -> Part {
    let mut part = Part::data(ops).with_media_type(A2UI_MEDIA_TYPE);
    part.metadata = Some(HashMap::from([(
        "mimeType".to_owned(),
        json!(A2UI_MEDIA_TYPE),
    )]));
    part
}

fn surface_ops(surface: &str) -> Value {
    json!([
        {"version": "1.0", "createSurface": {
            "surfaceId": surface,
            "catalogId": "https://a2ui.org/specification/v1_0/catalogs/basic/catalog.json"}},
        {"version": "1.0", "updateComponents": {"surfaceId": surface, "components": [
            {"id": "root", "component": "Column", "children": ["title", "go"]},
            {"id": "title", "component": "Text", "text": "Pick one"},
            {"id": "go_label", "component": "Text", "text": "Go"},
            {"id": "go", "component": "Button", "child": "go_label", "variant": "primary",
             "action": {"event": {"name": "go", "context": {"choice": "a"}}}}
        ]}}
    ])
}

/// The surface of the `choices` script: a title and one `Choices` of three questions under the
/// web's own catalog (the mock of the web plays the same words, `web/mock/scripts.ts`): a database
/// with an "Other", a login, and where it runs (several, optional, with an "Other").
fn choices_ops(surface: &str) -> Value {
    json!([
        {"version": "1.0", "createSurface": {"surfaceId": surface, "catalogId": crate::UI_CATALOG_ID}},
        {"version": "1.0", "updateComponents": {"surfaceId": surface, "components": [
            {"id": "root", "component": "Column", "children": ["intro", "pick"]},
            {"id": "intro", "component": "Text", "text": "A few quick choices", "variant": "h3"},
            {"id": "pick", "component": "Choices", "questions": [
                {"id": "db", "question": "Which database?", "allowOther": true, "options": [
                    {"value": "pg", "label": "Postgres", "description": "Relational, the default"},
                    {"value": "sqlite", "label": "SQLite"}]},
                {"id": "auth", "question": "Which login?", "options": [
                    {"value": "keycloak", "label": "Keycloak"},
                    {"value": "none", "label": "No login"}]},
                {"id": "deploy", "question": "Where does it run?", "multiple": true,
                 "required": false, "allowOther": true, "options": [
                    {"value": "k8s", "label": "Kubernetes"},
                    {"value": "compose", "label": "Docker Compose"}]}]}
        ]}}
    ])
}

/// How a rework prompt of the gate starts (`orch_core` writes it; kept literal like the rest of
/// this file, so test support does not depend on the wording being imported).
const REWORK_PREFIX: &str = "Your work did not pass verification";

/// The attempt a rework prompt says it is ("this is attempt 2"); 1 for any other message.
fn attempt_of(text: &str) -> u32 {
    text.split_once("this is attempt ")
        .and_then(|(_, rest)| {
            let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
            digits.parse().ok()
        })
        .unwrap_or(1)
}

fn echo_parts(text: &str) -> Vec<Part> {
    vec![Part::text(text), Part::url(PR_URL)]
}

/// The commit a review request names ("Check that commit <sha>, pushed as described below ...").
fn commit_in(prompt: &str) -> Option<&str> {
    let (_, rest) = prompt.split_once("commit ")?;
    let sha = rest
        .split_whitespace()
        .next()?
        .trim_end_matches(|c: char| !c.is_ascii_hexdigit());
    (sha.len() == 40 && sha.bytes().all(|b| b.is_ascii_hexdigit())).then_some(sha)
}

/// One `verdict` artifact.
async fn verdict(
    shared: &Shared,
    tx: &mpsc::Sender<Result<StreamResponse, A2AError>>,
    ctx: &TaskCtx,
    data: Value,
) -> Option<()> {
    let id = shared.next_artifact_id();
    emit(
        tx,
        ctx.artifact(&id, "verdict", vec![Part::data(data)], false, Some(true)),
    )
    .await
}

/// The script of an agent that plays the verifier. The task has said `working` already.
async fn verifier_script(
    shared: &Shared,
    tx: &mpsc::Sender<Result<StreamResponse, A2AError>>,
    ctx: &TaskCtx,
    script: VerifierScript,
    prompt: &str,
    cancel: Arc<Notify>,
) -> Option<()> {
    let first_attempt = commit_in(prompt) == Some(verify_commit(1).as_str());
    let pass = json!({"passed": true, "findings": []});
    let fail = json!({"passed": false, "findings": [VERIFIER_FINDING]});
    match script {
        VerifierScript::FindingsThenPass => {
            verdict(shared, tx, ctx, if first_attempt { fail } else { pass }).await?;
        }
        VerifierScript::AlwaysFail => verdict(shared, tx, ctx, fail).await?,
        VerifierScript::AlwaysPass => verdict(shared, tx, ctx, pass).await?,
        VerifierScript::NoVerdict => {}
        VerifierScript::Garbled => {
            verdict(shared, tx, ctx, json!({"passed": "yes", "findings": []})).await?;
        }
        VerifierScript::Flood => {
            let findings: Vec<String> = (0..60)
                .map(|n| format!("finding {n}: {}", "x".repeat(2000)))
                .collect();
            verdict(
                shared,
                tx,
                ctx,
                json!({"passed": false, "findings": findings}),
            )
            .await?;
        }
        VerifierScript::Hang => {
            // Runs until CancelTask; the handler publishes the Canceled status itself.
            cancel.notified().await;
            return Some(());
        }
        VerifierScript::GatedPass => {
            shared.gate.notified().await;
            verdict(shared, tx, ctx, pass).await?;
        }
        VerifierScript::Broken => {
            return emit(tx, ctx.status(TaskState::Failed, Some("scripted failure"))).await;
        }
    }
    emit(tx, ctx.status(TaskState::Completed, None)).await
}

/// `GET /files/chart.png`: the file the `file-url` scripts point at.
async fn serve_png() -> Response {
    ([(header::CONTENT_TYPE, "image/png")], PNG.to_vec()).into_response()
}

/// `GET /redirect`: a 302 to the file, which a fetch that follows redirects would read.
async fn serve_redirect() -> Response {
    (StatusCode::FOUND, [(header::LOCATION, "/files/chart.png")]).into_response()
}

/// What the first task of a fork is told in front of its message (the start of
/// `orch_core::history_preamble`).
const HISTORY_OPEN: &str = "[This chat continues an earlier conversation.";

/// The first line of the conversation a message was told, and the message without it. A message
/// that was told none is its own.
fn split_history(text: String) -> (Option<String>, String) {
    if !text.starts_with(HISTORY_OPEN) {
        return (None, text);
    }
    let Some((head, rest)) = text.split_once("\n>>>conversation\n") else {
        return (None, text);
    };
    let first = head
        .split_once("<<<conversation\n")
        .and_then(|(_, lines)| lines.lines().next())
        .map(str::to_owned);
    // `(n earlier messages left out)`, when there are, then the blank line that ends the preamble
    let rest = if rest.starts_with('(') {
        rest.split_once('\n').map_or("", |(_, after)| after)
    } else {
        rest
    };
    let message = rest.strip_prefix('\n').unwrap_or(rest).to_owned();
    (first, message)
}

async fn script(
    shared: Arc<Shared>,
    tx: mpsc::Sender<Result<StreamResponse, A2AError>>,
    ctx: TaskCtx,
    text: String,
    resuming: bool,
    cancel: Arc<Notify>,
    grant: Option<Value>,
) -> Option<()> {
    emit(&tx, ctx.status(TaskState::Working, None)).await?;
    if let Some(verifier) = shared.verifier {
        return verifier_script(&shared, &tx, &ctx, verifier, &text, cancel).await;
    }
    // The scripts read the message, not the conversation a fork's first task is told before it.
    let (recalled, text) = split_history(text);
    // The answer to an `ask` continues the `ask` script whatever it says.
    let answering = resuming && shared.asking.with(|state| state.remove(&ctx.task_id));
    let steps_answer = answering && shared.steps_asked.with(|state| state.remove(&ctx.task_id));
    let reworking = !answering && text.starts_with(REWORK_PREFIX);
    let word = if steps_answer {
        "steps-answer".to_owned()
    } else if answering {
        "ask".to_owned()
    } else if reworking {
        // The gate sent the agent back: run the script this context started with.
        shared
            .verifying
            .with(|state| state.get(&ctx.context_id).cloned().unwrap_or_default())
    } else {
        text.split_whitespace().next().unwrap_or("").to_owned()
    };
    let word = word.as_str();
    if word.starts_with("verify-") && !reworking {
        shared
            .verifying
            .with(|state| state.insert(ctx.context_id.clone(), word.to_owned()));
    }
    let finish = |id: String, body: String| {
        let artifact = ctx.artifact(&id, "result", echo_parts(&body), false, None);
        (artifact, ctx.status(TaskState::Completed, None))
    };
    match word {
        "fail" => emit(&tx, ctx.status(TaskState::Failed, Some("scripted failure"))).await?,
        "steerable" => {
            let inbox = shared.steering.with(|state| {
                state
                    .get_mut(&ctx.task_id)
                    .and_then(|inbox| inbox.rx.take())
            });
            let Some(mut inbox) = inbox else {
                return emit(&tx, ctx.status(TaskState::Failed, Some("no inbox"))).await;
            };
            let mut read = 0u32;
            loop {
                tokio::select! {
                    () = shared.gate.notified() => break,
                    () = cancel.notified() => return Some(()),
                    steered = inbox.recv() => {
                        let Some(steered) = steered else { break };
                        read += 1;
                        // the next step: the agent says what it read, under an id the golden holds
                        emit(&tx, ctx.message_named(&format!("steered-{read}"), &format!("steered: {steered}"))).await?;
                    }
                }
            }
            let (a, done) = finish(shared.next_artifact_id(), format!("echo: {text}"));
            emit(&tx, a).await?;
            emit(&tx, done).await?;
        }
        "verify-pass" | "verify-red-once" | "verify-red" | "verify-ci" | "verify-reviewed" => {
            let attempt = if reworking { attempt_of(&text) } else { 1 };
            let passes = match word {
                "verify-pass" => true,
                "verify-red-once" => attempt >= 2,
                _ => false,
            };
            let commit = verify_commit(attempt);
            let branch = json!({
                "repository": VERIFY_REPOSITORY,
                "branch": "agent/fix",
                "commit": commit,
            });
            let checks = if passes {
                json!({"passed": true, "commit": commit, "summary": "3 tests passed"})
            } else {
                json!({
                    "passed": false,
                    "commit": commit,
                    "summary": "1 test failed",
                    "findings": ["tests::login fails: expected 200, got 500"],
                })
            };
            let reported = if word == "verify-ci" || word == "verify-reviewed" {
                vec![("branch", branch)]
            } else {
                vec![("branch", branch), ("checks", checks)]
            };
            if word == "verify-reviewed" {
                // Named by the attempt, not by the task: the goldens hold this id.
                let said = format!("said-{attempt}");
                emit(&tx, ctx.message_named(&said, VERIFY_SUMMARY)).await?;
            }
            for (name, data) in reported {
                let id = shared.next_artifact_id();
                emit(
                    &tx,
                    ctx.artifact(&id, name, vec![Part::data(data)], false, Some(true)),
                )
                .await?;
            }
            emit(&tx, ctx.status(TaskState::Completed, None)).await?;
        }
        "auth" if !answering => {
            shared
                .asking
                .with(|state| state.insert(ctx.task_id.clone()));
            emit(&tx, ctx.status(TaskState::AuthRequired, Some("github"))).await?;
        }
        "messages" => {
            emit(&tx, ctx.message(1, "message one")).await?;
            emit(&tx, ctx.message(2, "message two")).await?;
            if text.split_whitespace().any(|w| w == "gate") {
                shared.gate.notified().await;
            }
            let (a, done) = finish(shared.next_artifact_id(), format!("echo: {text}"));
            emit(&tx, a).await?;
            emit(&tx, done).await?;
        }
        "ui" if !answering => {
            shared
                .asking
                .with(|state| state.insert(ctx.task_id.clone()));
            let ops = surface_ops("s1");
            let ops = ops.as_array().cloned().unwrap_or_default();
            for op in ops {
                let id = shared.next_artifact_id();
                emit(
                    &tx,
                    ctx.artifact(
                        &id,
                        "form",
                        vec![ui_part(Value::Array(vec![op]))],
                        false,
                        Some(true),
                    ),
                )
                .await?;
            }
            emit(&tx, ctx.status(TaskState::InputRequired, Some("Pick one"))).await?;
        }
        "choices" if !answering => {
            shared
                .asking
                .with(|state| state.insert(ctx.task_id.clone()));
            let ops = choices_ops("s1");
            let ops = ops.as_array().cloned().unwrap_or_default();
            for op in ops {
                let id = shared.next_artifact_id();
                emit(
                    &tx,
                    ctx.artifact(
                        &id,
                        "form",
                        vec![ui_part(Value::Array(vec![op]))],
                        false,
                        Some(true),
                    ),
                )
                .await?;
            }
            emit(
                &tx,
                ctx.status(TaskState::InputRequired, Some("Three questions")),
            )
            .await?;
        }
        "tiered" => {
            // The agent's side of `access-tier/v1`: what it works under is what its events echo.
            let said = ctx
                .metadata
                .as_ref()
                .and_then(|m| m.get(orch_core::ACCESS_TIER_EXTENSION))
                .and_then(|entry| entry.get("tier"))
                .and_then(Value::as_str)
                .unwrap_or("none")
                .to_owned();
            let (a, done) = finish(shared.next_artifact_id(), format!("tiered: {said}"));
            emit(&tx, a).await?;
            emit(&tx, done).await?;
        }
        "thread-tools" => {
            // The agent's side of `thread-tools/v1`: the endpoint and token in the message.
            let report = crate::call_back(grant).await;
            let (a, done) = finish(shared.next_artifact_id(), report);
            emit(&tx, a).await?;
            emit(&tx, done).await?;
        }
        "tool" => {
            // The agent's side of a relayed tool: `tool <name> <json arguments>`.
            let rest = text
                .trim_start()
                .strip_prefix("tool")
                .unwrap_or_default()
                .trim();
            let (name, arguments) = rest.split_once(char::is_whitespace).unwrap_or((rest, "{}"));
            let arguments = serde_json::from_str(arguments.trim()).unwrap_or(Value::Null);
            let call_id = format!("{}:call-1", ctx.task_id);
            // time for the orchestrator to log the `working` status, which arrives by another road
            tokio::time::sleep(ANNOUNCE_PAUSE).await;
            let report = crate::call_tool(grant, name, arguments, &call_id).await;
            let (a, done) = finish(shared.next_artifact_id(), report);
            emit(&tx, a).await?;
            emit(&tx, done).await?;
        }
        "coordinate" => {
            // The agent's side of `ask_agent`: `coordinate <chain> <chain>…`.
            // the words after `--` are the person's mentions in the message, not chains
            let chains: Vec<&str> = text
                .split_whitespace()
                .skip(1)
                .take_while(|w| *w != "--")
                .collect();
            // time for the orchestrator to log the `working` status, which arrives by another road
            tokio::time::sleep(ANNOUNCE_PAUSE).await;
            let report = crate::coordinate(grant, &chains, &ctx.task_id).await;
            // An agent does not finish at the instant its last tool returns (it writes its
            // answer), and a cancel that was on its way when the asks ended is heard.
            tokio::select! {
                () = cancel.notified() => return Some(()),
                () = tokio::time::sleep(ANNOUNCE_PAUSE) => {}
            }
            let (a, done) = finish(shared.next_artifact_id(), report);
            emit(&tx, a).await?;
            emit(&tx, done).await?;
        }
        "upload" => {
            // The agent's side of `uploads/v1` (ADR 0058): `upload [declared|other|nothing|big]`.
            // `declared` (the default) puts the bytes it declared, `other` other bytes of the same
            // size, `nothing` none, and `big` asks for a slot for a file over any limit.
            let mode = text.split_whitespace().nth(1).unwrap_or("declared");
            let (put, size) = match mode {
                "other" => (crate::Put::Other, None),
                "nothing" => (crate::Put::Nothing, None),
                "big" => (crate::Put::Nothing, Some(64 * 1024 * 1024 * 1024)),
                _ => (crate::Put::Declared, None),
            };
            // time for the orchestrator to log the `working` status, which arrives by another road
            tokio::time::sleep(ANNOUNCE_PAUSE).await;
            let attempt = crate::upload_file(
                grant,
                UPLOAD_FILENAME,
                UPLOAD_MEDIA_TYPE,
                &upload_content(),
                put,
                size,
            )
            .await;
            let mut parts = vec![Part::text(attempt.line)];
            if let Some(id) = attempt.upload_id {
                // a `data` part that names the upload in its metadata, with the file's name and type
                let mut part = Part::data(json!({}))
                    .with_media_type(UPLOAD_MEDIA_TYPE)
                    .with_filename(UPLOAD_FILENAME);
                part.metadata = Some(HashMap::from([(
                    orch_core::UPLOADS_EXTENSION.to_owned(),
                    json!({ "uploadId": id }),
                )]));
                parts.push(part);
            }
            let id = shared.next_artifact_id();
            emit(&tx, ctx.artifact(&id, "upload", parts, false, Some(true))).await?;
            emit(&tx, ctx.status(TaskState::Completed, None)).await?;
        }
        "ui-msg" => {
            let mut m = Message::new(
                Role::Agent,
                vec![Part::text("Here is a form"), ui_part(surface_ops("s1"))],
            );
            m.message_id = format!("{}-ui-msg", ctx.task_id);
            m.task_id = Some(ctx.task_id.clone());
            m.context_id = Some(ctx.context_id.clone());
            m.metadata = ctx.metadata.clone();
            emit(&tx, StreamResponse::Message(m)).await?;
            let (a, done) = finish(shared.next_artifact_id(), format!("echo: {text}"));
            emit(&tx, a).await?;
            emit(&tx, done).await?;
        }
        "ui-status" if !answering => {
            shared
                .asking
                .with(|state| state.insert(ctx.task_id.clone()));
            emit(
                &tx,
                ctx.status_with_ui(TaskState::InputRequired, "Which one?", surface_ops("s1")),
            )
            .await?;
        }
        "ui-bad" | "ui-big" => {
            let payload = if word == "ui-bad" {
                json!({"version": "1.0", "createSurface": {"surfaceId": "s1"}})
            } else {
                json!([{"version": "1.0", "updateDataModel": {
                    "surfaceId": "s1", "value": "x".repeat(70 * 1024)}}])
            };
            let id = shared.next_artifact_id();
            emit(
                &tx,
                ctx.artifact(&id, "form", vec![ui_part(payload)], false, Some(true)),
            )
            .await?;
            emit(&tx, ctx.status(TaskState::Completed, None)).await?;
        }
        "ui-again" => {
            let create = json!({"version": "1.0", "createSurface": {"surfaceId": "plan-1", "catalogId": "https://agents.vymalo.com/a2ui/catalogs/chat"}});
            let text = |t: &str| json!({"version": "1.0", "updateComponents": {"surfaceId": "plan-1", "components": [{"id": "root", "component": "Text", "text": t}]}});
            let delete = json!({"version": "1.0", "deleteSurface": {"surfaceId": "plan-1"}});
            for ops in [
                json!([create, text("First")]),
                json!([create, text("Second")]),
                json!([text("Second, edited")]),
                json!([delete]),
                json!([create, text("Third")]),
            ] {
                let id = shared.next_artifact_id();
                emit(
                    &tx,
                    ctx.artifact(&id, "plan", vec![ui_part(ops)], false, Some(true)),
                )
                .await?;
            }
            emit(&tx, ctx.status(TaskState::Completed, None)).await?;
        }
        "ui-delete" => {
            let create = json!([{"version": "1.0", "createSurface": {"surfaceId": "s2"}}]);
            let delete = json!([{"version": "1.0", "deleteSurface": {"surfaceId": "s2"}}]);
            for ops in [create, delete] {
                let id = shared.next_artifact_id();
                emit(
                    &tx,
                    ctx.artifact(&id, "form", vec![ui_part(ops)], false, Some(true)),
                )
                .await?;
            }
            emit(&tx, ctx.status(TaskState::Completed, None)).await?;
        }
        "steps" => {
            for report in [
                StepSay {
                    id: "tool:c2",
                    parent: None,
                    kind: "subagent",
                    label: "OpenCode",
                    state: "running",
                    icon: Some("agent"),
                    detail: None,
                    input: None,
                    output: None,
                },
                StepSay {
                    id: "acp:c2:1",
                    parent: Some("tool:c2"),
                    kind: "command",
                    label: "npm test",
                    state: "running",
                    icon: Some("execute"),
                    detail: None,
                    // the token under `NPM_TOKEN` is the core's to redact (ADR 0030)
                    input: Some(json!({
                        "command": "npm test",
                        "cwd": "web",
                        "env": {"CI": "1", "NPM_TOKEN": "npm_0123456789abcdef"},
                    })),
                    output: None,
                },
                StepSay {
                    id: "acp:c2:1",
                    parent: Some("tool:c2"),
                    kind: "command",
                    label: "npm test",
                    state: "failed",
                    icon: Some("execute"),
                    detail: Some("1 failed"),
                    input: None,
                    output: Some(json!({
                        "text": "FAIL src/sum.test.ts\n  adds two numbers\n1 failed, 12 passed",
                        "error": true,
                    })),
                },
                StepSay {
                    id: "tool:c2",
                    parent: None,
                    kind: "subagent",
                    label: "OpenCode",
                    state: "completed",
                    icon: Some("agent"),
                    detail: None,
                    input: None,
                    output: None,
                },
            ] {
                emit(&tx, ctx.step(&report)).await?;
            }
            // named by the task's script, not by the task: the golden holds the text, not the id
            emit(&tx, ctx.message_named("steps-said", "Done.")).await?;
            emit(&tx, ctx.status(TaskState::Completed, Some("Done."))).await?;
        }
        // usage/v1 (ADR 0056): the tokens of each call, one under a sub-agent step, and the totals
        "usage" | "usage-inline" | "usage-sandbox" => {
            emit(&tx, ctx.usage_call(USAGE_CALL_C1)).await?;
            let researcher = |state| StepSay {
                id: "tool:c2",
                parent: None,
                kind: "subagent",
                label: "Researcher",
                state,
                icon: Some("agent"),
                detail: None,
                input: None,
                output: None,
            };
            emit(&tx, ctx.step(&researcher("running"))).await?;
            emit(&tx, ctx.usage_call(USAGE_CALL_C2)).await?;
            emit(&tx, ctx.step(&researcher("completed"))).await?;
            emit(&tx, ctx.usage_call(USAGE_CALL_C3)).await?;
            let kept = if word == "usage-sandbox" {
                usage_totals_entry_with_sandbox()
            } else {
                usage_totals_entry()
            };
            emit(&tx, ctx.task_with_totals(kept)).await?;
            emit(&tx, ctx.message_named("usage-said", "Done.")).await?;
            let StreamResponse::StatusUpdate(mut done) =
                ctx.status(TaskState::Completed, Some("Done."))
            else {
                unreachable!("a status is a status update");
            };
            if word == "usage-inline" {
                let mut one = usage_totals_entry();
                if let Some(totals) = one.get_mut("totals").and_then(Value::as_array_mut) {
                    totals.truncate(1);
                }
                done.metadata
                    .get_or_insert_with(HashMap::new)
                    .insert(orch_core::USAGE_EXTENSION.to_owned(), one);
            }
            emit(&tx, StreamResponse::StatusUpdate(done)).await?;
        }
        "usage-sandbox-bad" => {
            emit(&tx, ctx.usage_call(USAGE_CALL_C1)).await?;
            emit(&tx, ctx.task_with_totals(usage_totals_entry_bad_sandbox())).await?;
            emit(&tx, ctx.message_named("usage-said", "Done.")).await?;
            emit(&tx, ctx.status(TaskState::Completed, Some("Done."))).await?;
        }
        "usage-bad" => {
            emit(
                &tx,
                ctx.usage_call(
                    r#"{"call":"c1","model":"m","inputTokens":1,"outputTokens":1,"totalTokens":3}"#,
                ),
            )
            .await?;
            emit(&tx, ctx.status(TaskState::Completed, Some("Done."))).await?;
        }
        // an agent that sends `input` and `output` badly: the steps are kept, the members dropped
        "steps-io-bad" => {
            for (state, input, output) in [
                ("running", Some(json!("npm test")), None),
                ("completed", None, Some(json!({"text": 5}))),
            ] {
                emit(
                    &tx,
                    ctx.step(&StepSay {
                        id: "tool:bad",
                        parent: None,
                        kind: "tool",
                        label: "badly said",
                        state,
                        icon: None,
                        detail: None,
                        input,
                        output,
                    }),
                )
                .await?;
            }
            emit(&tx, ctx.status(TaskState::Completed, Some("Done."))).await?;
        }
        // an agent that sends more than the log keeps: a long argument and a long result
        "steps-io-big" => {
            for (state, input, output) in [
                ("running", Some(json!({"query": "q".repeat(5000)})), None),
                (
                    "completed",
                    None,
                    Some(json!({"text": format!("{}{}", "a".repeat(20_000), "the end")})),
                ),
            ] {
                emit(
                    &tx,
                    ctx.step(&StepSay {
                        id: "tool:big",
                        parent: None,
                        kind: "tool",
                        label: "big",
                        state,
                        icon: None,
                        detail: None,
                        input,
                        output,
                    }),
                )
                .await?;
            }
            emit(&tx, ctx.status(TaskState::Completed, Some("Done."))).await?;
        }
        "steps-ask" => {
            shared
                .asking
                .with(|state| state.insert(ctx.task_id.clone()));
            shared
                .steps_asked
                .with(|state| state.insert(ctx.task_id.clone()));
            for report in [
                StepSay {
                    id: "tool:c2",
                    parent: None,
                    kind: "subagent",
                    label: "OpenCode",
                    state: "running",
                    icon: Some("agent"),
                    detail: None,
                    input: None,
                    output: None,
                },
                StepSay {
                    id: "acp:c2:1",
                    parent: Some("tool:c2"),
                    kind: "command",
                    label: "rm -rf build",
                    state: "waiting",
                    icon: Some("execute"),
                    detail: None,
                    input: None,
                    output: None,
                },
            ] {
                emit(&tx, ctx.step(&report)).await?;
            }
            emit(
                &tx,
                ctx.status(TaskState::InputRequired, Some("Allow rm -rf build?")),
            )
            .await?;
        }
        "steps-answer" => {
            for report in [
                StepSay {
                    id: "acp:c2:1",
                    parent: Some("tool:c2"),
                    kind: "command",
                    label: "rm -rf build",
                    state: "completed",
                    icon: Some("execute"),
                    detail: None,
                    input: None,
                    output: None,
                },
                StepSay {
                    id: "tool:c2",
                    parent: None,
                    kind: "subagent",
                    label: "OpenCode",
                    state: "completed",
                    icon: Some("agent"),
                    detail: None,
                    input: None,
                    output: None,
                },
            ] {
                emit(&tx, ctx.step(&report)).await?;
            }
            emit(&tx, ctx.status(TaskState::Completed, Some("Done."))).await?;
        }
        "stream" => {
            let id = stream_id(&ctx.task_id);
            let mut offset = 0;
            for (n, piece) in STREAM_PIECES.iter().enumerate() {
                if n > 0 {
                    tokio::time::sleep(STREAM_PAUSE).await;
                }
                let last = (n + 1 == STREAM_PIECES.len()).then_some(false);
                emit(&tx, ctx.chunk(&id, offset, piece, last)).await?;
                offset += piece.len();
            }
            emit(&tx, ctx.stating(TaskState::Completed, &id, &stream_text())).await?;
        }
        "reasoning" => {
            let thinking = reasoning_id(&ctx.task_id);
            let mut offset = 0;
            for (n, piece) in REASONING_PIECES.iter().enumerate() {
                if n > 0 {
                    tokio::time::sleep(STREAM_PAUSE).await;
                }
                let last = (n + 1 == REASONING_PIECES.len()).then_some(false);
                emit(&tx, ctx.reasoning_chunk(&thinking, offset, piece, last)).await?;
                offset += piece.len();
            }
            tokio::time::sleep(STREAM_PAUSE).await;
            let id = stream_id(&ctx.task_id);
            let mut offset = 0;
            for (n, piece) in STREAM_PIECES.iter().enumerate() {
                if n > 0 {
                    tokio::time::sleep(STREAM_PAUSE).await;
                }
                let last = (n + 1 == STREAM_PIECES.len()).then_some(false);
                emit(&tx, ctx.chunk(&id, offset, piece, last)).await?;
                offset += piece.len();
            }
            emit(&tx, ctx.stating(TaskState::Completed, &id, &stream_text())).await?;
        }
        "reasoning-abandon" => {
            let thinking = reasoning_id(&ctx.task_id);
            emit(
                &tx,
                ctx.reasoning_chunk(&thinking, 0, REASONING_PIECES[0], None),
            )
            .await?;
            tokio::time::sleep(STREAM_PAUSE).await;
            emit(
                &tx,
                ctx.reasoning_chunk(
                    &thinking,
                    REASONING_PIECES[0].len(),
                    REASONING_PIECES[1],
                    None,
                ),
            )
            .await?;
            tokio::time::sleep(STREAM_PAUSE).await;
            emit(
                &tx,
                ctx.reasoning_chunk(
                    &thinking,
                    REASONING_PIECES[0].len() + REASONING_PIECES[1].len(),
                    "",
                    Some(true),
                ),
            )
            .await?;
            let id = stream_id(&ctx.task_id);
            emit(&tx, ctx.chunk(&id, 0, &stream_text(), Some(false))).await?;
            emit(&tx, ctx.stating(TaskState::Completed, &id, &stream_text())).await?;
        }
        "stream-abandon" => {
            let id = stream_id(&ctx.task_id);
            emit(&tx, ctx.chunk(&id, 0, STREAM_PIECES[0], None)).await?;
            tokio::time::sleep(STREAM_PAUSE).await;
            emit(
                &tx,
                ctx.chunk(&id, STREAM_PIECES[0].len(), STREAM_PIECES[1], None),
            )
            .await?;
            tokio::time::sleep(STREAM_PAUSE).await;
            emit(
                &tx,
                ctx.chunk(
                    &id,
                    STREAM_PIECES[0].len() + STREAM_PIECES[1].len(),
                    "",
                    Some(true),
                ),
            )
            .await?;
            emit(&tx, ctx.status(TaskState::Failed, Some("the model failed"))).await?;
        }
        "stream-words" => {
            let words = format!("{}-words", ctx.task_id);
            let before = "Let me run the tests first.";
            let half = before.len() / 2;
            emit(&tx, ctx.chunk(&words, 0, &before[..half], None)).await?;
            tokio::time::sleep(STREAM_PAUSE).await;
            emit(&tx, ctx.chunk(&words, half, &before[half..], Some(false))).await?;
            emit(&tx, ctx.stating(TaskState::Working, &words, before)).await?;
            emit(
                &tx,
                ctx.step(&StepSay {
                    id: "tool:c1",
                    parent: None,
                    kind: "command",
                    label: "npm test",
                    state: "completed",
                    icon: Some("execute"),
                    detail: None,
                    input: None,
                    output: None,
                }),
            )
            .await?;
            let id = stream_id(&ctx.task_id);
            let mut offset = 0;
            for (n, piece) in STREAM_PIECES.iter().enumerate() {
                if n > 0 {
                    tokio::time::sleep(STREAM_PAUSE).await;
                }
                let last = (n + 1 == STREAM_PIECES.len()).then_some(false);
                emit(&tx, ctx.chunk(&id, offset, piece, last)).await?;
                offset += piece.len();
            }
            emit(&tx, ctx.stating(TaskState::Completed, &id, &stream_text())).await?;
        }
        "turn-output" | "turn-output-twice" => {
            let words = format!("{}-words", ctx.task_id);
            let before = "Let me run the tests first.";
            emit(&tx, ctx.stating(TaskState::Working, &words, before)).await?;
            emit(
                &tx,
                ctx.step(&StepSay {
                    id: "tool:c1",
                    parent: None,
                    kind: "command",
                    label: "npm test",
                    state: "completed",
                    icon: Some("execute"),
                    detail: None,
                    input: None,
                    output: None,
                }),
            )
            .await?;
            // The tool call travels beside the A2A stream, not in it: the orchestrator logs the
            // sentence and the step above in the order the stream is read, and an announcement
            // that overtook them would be logged first. An agent has no way to wait for that, so
            // the fake gives the orchestrator the time, which keeps the transcript the same on
            // every run (a sentence logged after the announcement is working text all the same).
            tokio::time::sleep(ANNOUNCE_PAUSE).await;
            let answer = "The tests pass: 12 of 12.";
            let announced: &[&str] = if word == "turn-output-twice" {
                &["A first try at the answer.", answer]
            } else {
                &[answer]
            };
            if let Err(line) = crate::announce(grant, announced).await {
                emit(&tx, ctx.status(TaskState::Failed, Some(&line))).await?;
                return Some(());
            }
            emit(
                &tx,
                ctx.stating(
                    TaskState::Completed,
                    &stream_id(&ctx.task_id),
                    "Done; the result is above.",
                ),
            )
            .await?;
        }
        "stream-marker" => {
            emit(
                &tx,
                ctx.stating(
                    TaskState::Completed,
                    &stream_id(&ctx.task_id),
                    &stream_text(),
                ),
            )
            .await?;
        }
        "steps-chatty" => {
            let step = |state: &'static str| StepSay {
                id: "tool:c3",
                parent: None,
                kind: "command",
                label: "cargo build",
                state,
                icon: Some("execute"),
                detail: None,
                input: None,
                output: None,
            };
            for _ in 0..21 {
                emit(&tx, ctx.step(&step("running"))).await?;
            }
            emit(&tx, ctx.step(&step("completed"))).await?;
            emit(&tx, ctx.status(TaskState::Completed, Some("Built."))).await?;
        }
        "ask" if !answering => {
            shared
                .asking
                .with(|state| state.insert(ctx.task_id.clone()));
            emit(
                &tx,
                ctx.status(TaskState::InputRequired, Some("Which branch?")),
            )
            .await?;
        }
        "ask" => {
            let (a, done) = finish(shared.next_artifact_id(), format!("answered: {text}"));
            emit(&tx, a).await?;
            emit(&tx, done).await?;
        }
        "artifact-answer" => {
            let answer = text
                .split_once(char::is_whitespace)
                .map_or("", |(_, rest)| rest.trim());
            let (head, tail) = answer.split_at(answer.len() / 2);
            // the split must not cut a character
            let (head, tail) = if answer.is_char_boundary(answer.len() / 2) {
                (head, tail)
            } else {
                (answer, "")
            };
            emit(&tx, ctx.working_words(head, true)).await?;
            emit(&tx, ctx.working_words(tail, true)).await?;
            emit(&tx, ctx.working_words(answer, false)).await?;
            let id = shared.next_artifact_id();
            emit(&tx, ctx.unnamed_text_artifact(&id, answer)).await?;
            emit(&tx, ctx.status(TaskState::Completed, None)).await?;
        }
        "talk" => {
            emit(
                &tx,
                ctx.status(TaskState::Working, Some("Reading the repository")),
            )
            .await?;
            emit(&tx, ctx.agent_message("Plan: add a test")).await?;
            let (a, done) = finish(shared.next_artifact_id(), format!("echo: {text}"));
            emit(&tx, a).await?;
            emit(&tx, done).await?;
        }
        "gate" => {
            shared.gate.notified().await;
            let (a, done) = finish(shared.next_artifact_id(), format!("echo: {text}"));
            emit(&tx, a).await?;
            emit(&tx, done).await?;
        }
        // What a fork's first task was told: the first line of the conversation.
        "recall" => {
            let said = recalled.as_deref().unwrap_or("nothing");
            let (a, done) = finish(shared.next_artifact_id(), format!("recalled: {said}"));
            emit(&tx, a).await?;
            emit(&tx, done).await?;
        }
        "slow" => {
            // Runs until CancelTask; the handler publishes the Canceled status itself.
            cancel.notified().await;
        }
        // Files (ADR 0032): what an agent hands over as a `raw` part, or points at with a `url`.
        "file" | "file-svg" | "file-lie" | "file-text" | "file-big" | "file-url"
        | "file-url-other" | "file-url-redirect" | "file-twice" | "file-many" => {
            let file = |part: Part| (shared.next_artifact_id(), vec![part]);
            let mut sends: Vec<(String, Vec<Part>)> = Vec::new();
            match word {
                "file" | "file-twice" => {
                    let part = Part::raw(PNG.to_vec())
                        .with_media_type("image/png")
                        .with_filename("chart.png");
                    sends.push(file(part.clone()));
                    if word == "file-twice" {
                        sends.push(file(part));
                    }
                }
                "file-svg" => sends.push(file(
                    Part::raw(SVG_WITH_SCRIPT.as_bytes().to_vec())
                        .with_media_type("image/svg+xml")
                        .with_filename("drawing.svg"),
                )),
                "file-lie" => sends.push(file(
                    Part::raw(b"<html><script>alert(1)</script></html>".to_vec())
                        .with_media_type("image/png")
                        .with_filename("photo.png"),
                )),
                "file-text" => sends.push(file(
                    Part::raw(b"hello from a file".to_vec())
                        .with_media_type("text/plain")
                        .with_filename("notes.txt"),
                )),
                "file-big" => sends.push(file(
                    Part::raw(vec![0; 64 * 1024])
                        .with_media_type("application/octet-stream")
                        .with_filename("dump.bin"),
                )),
                "file-many" => sends.push((
                    shared.next_artifact_id(),
                    (0..52)
                        .map(|n| {
                            Part::raw(format!("file number {n}").into_bytes())
                                .with_media_type("text/plain")
                                .with_filename(format!("f{n}.txt"))
                        })
                        .collect(),
                )),
                "file-url" => sends.push(file(Part::url(format!(
                    "{}/files/chart.png",
                    shared.base_url
                )))),
                "file-url-other" => {
                    sends.push(file(Part::url("https://other.example.com/chart.png")))
                }
                _ => sends.push(file(Part::url(format!("{}/redirect", shared.base_url)))),
            }
            for (id, parts) in sends {
                emit(&tx, ctx.artifact(&id, "chart", parts, false, Some(true))).await?;
            }
            emit(&tx, ctx.status(TaskState::Completed, None)).await?;
        }
        // child-sessions/v1 (ADR 0072): the parent's model starts a helper as a session
        "child-sessions" => {
            let mut words = text.split_whitespace().skip(1);
            let helper = words.next().unwrap_or("helper").to_owned();
            let options: Vec<&str> = words.collect();
            let (keep, gate, hold, close) = (
                options.contains(&"keep"),
                options.contains(&"gate"),
                options.contains(&"hold"),
                options.contains(&"close"),
            );
            let session = format!("{}-s1", ctx.task_id);
            // a session is started only for a request that activated the extension: an agent
            // without the client's help runs its helper as a step and nothing more
            if ctx.sessions {
                shared.sessions.with(|guard| {
                    guard.push(HelperSession {
                        session: session.clone(),
                        context_id: format!("{}/s/{session}", ctx.context_id),
                        parent_context: ctx.context_id.clone(),
                        agent: helper.clone(),
                        description: format!("{helper} for {}", ctx.task_id),
                        keep_open: keep,
                        closed: false,
                        closing: close,
                        rounds: vec![HelperRound {
                            number: 1,
                            task_id: session.clone(),
                            state: TaskState::Working,
                        }],
                    })
                });
                shared.rounds.send_modify(|n| *n += 1);
            }
            let event = |name: &str| {
                shared.sessions.with(|state| {
                    state
                        .iter()
                        .find(|s| s.session == session)
                        .map(|s| s.event(name))
                })
            };
            let events = ctx.sessions && shared.child_session_events;
            if ctx.sessions
                && let Some(listing) = sessions_object(&shared, &ctx.context_id)
            {
                emit(&tx, ctx.sessions_frame(listing)).await?;
            }
            if events && let Some(opened) = event("opened") {
                emit(&tx, ctx.session_event(opened)).await?;
            }
            let step = |state| StepSay {
                id: "tool:helper",
                parent: None,
                kind: "subagent",
                label: "Helper",
                state,
                icon: Some("agent"),
                detail: None,
                input: None,
                output: None,
            };
            emit(&tx, ctx.step(&step("running"))).await?;
            emit(&tx, ctx.usage_call(HELPER_CALL)).await?;
            emit(&tx, ctx.step(&step("completed"))).await?;
            if gate {
                // the helper runs in the background until the gate opens
                let shared = Arc::clone(&shared);
                let session = session.clone();
                tokio::spawn(async move {
                    shared.gate.notified().await;
                    end_round(&shared, &session, TaskState::Completed);
                });
            } else {
                end_round(&shared, &session, TaskState::Completed);
            }
            if hold {
                round_ended(&shared, &session).await;
                // the agent is still writing its answer
                tokio::time::sleep(std::time::Duration::from_millis(250)).await;
            }
            if events && (!gate || hold) {
                if let Some(reported) = event("reported") {
                    emit(&tx, ctx.session_event(reported)).await?;
                }
                if (!keep || close)
                    && let Some(closed) = event("closed")
                {
                    emit(&tx, ctx.session_event(closed)).await?;
                }
            }
            emit(&tx, ctx.task_with_totals(helper_totals())).await?;
            emit(
                &tx,
                ctx.message_named("child-sessions-said", "parent: done"),
            )
            .await?;
            emit(&tx, ctx.status(TaskState::Completed, None)).await?;
        }
        // a later task of the parent's context: the model sends a session another message
        "child-sessions-send" => {
            let target = text.split_whitespace().nth(1).unwrap_or("").to_owned();
            let round = if !ctx.sessions {
                None
            } else {
                shared.sessions.with(|sessions| {
                    sessions
                        .iter_mut()
                        .find(|s| {
                            s.session == target
                                && s.parent_context == ctx.context_id
                                && s.state() != "closed"
                        })
                        .map(|session| {
                            let number =
                                u32::try_from(session.rounds.len() + 1).unwrap_or(u32::MAX);
                            let task_id = format!("{}-r{number}", session.session);
                            session.rounds.push(HelperRound {
                                number,
                                task_id: task_id.clone(),
                                state: TaskState::Working,
                            });
                            task_id
                        })
                })
            };
            let Some(round) = round else {
                return emit(
                    &tx,
                    ctx.status(TaskState::Failed, Some("no such open session")),
                )
                .await;
            };
            shared.rounds.send_modify(|n| *n += 1);
            let event = |name: &str| {
                shared.sessions.with(|state| {
                    state
                        .iter()
                        .find(|s| s.session == target)
                        .map(|s| s.event(name))
                })
            };
            let events = ctx.sessions && shared.child_session_events;
            if ctx.sessions
                && let Some(listing) = sessions_object(&shared, &ctx.context_id)
            {
                emit(&tx, ctx.sessions_frame(listing)).await?;
            }
            if events && let Some(sent) = event("round") {
                emit(&tx, ctx.session_event(sent)).await?;
            }
            end_round(&shared, &round, TaskState::Completed);
            if events && let Some(reported) = event("reported") {
                emit(&tx, ctx.session_event(reported)).await?;
            }
            emit(
                &tx,
                ctx.message_named("child-sessions-sent", "parent: sent"),
            )
            .await?;
            emit(&tx, ctx.status(TaskState::Completed, None)).await?;
        }
        // a malformed `sessions` object: the orchestrator drops it and counts it
        "child-sessions-bad" => {
            shared
                .malformed
                .with(|state| state.insert(ctx.context_id.clone()));
            if ctx.sessions
                && let Some(listing) = sessions_object(&shared, &ctx.context_id)
            {
                emit(&tx, ctx.sessions_frame(listing)).await?;
            }
            emit(&tx, ctx.status(TaskState::Completed, Some("Done."))).await?;
        }
        "chunks" => {
            let id = shared.next_artifact_id();
            emit(
                &tx,
                ctx.artifact(&id, "log", vec![Part::text("one")], false, Some(false)),
            )
            .await?;
            emit(
                &tx,
                ctx.artifact(&id, "log", vec![Part::text("two")], true, Some(false)),
            )
            .await?;
            emit(
                &tx,
                ctx.artifact(&id, "log", vec![Part::text("three")], true, Some(true)),
            )
            .await?;
            emit(&tx, ctx.status(TaskState::Completed, None)).await?;
        }
        _ => {
            let (a, done) = finish(shared.next_artifact_id(), format!("echo: {text}"));
            emit(&tx, a).await?;
            emit(&tx, done).await?;
        }
    }
    Some(())
}

/// What the `tiered` script does with the tier of a message (`access-tier/v1`, ADR 0061).
enum TierSay {
    /// The message did not activate the extension or names no tier: no echo, no tier.
    Unnamed,
    /// The tier it works under, echoed on every event.
    Echo(String),
    /// The message activated the extension and its tier cannot be honoured: the task fails.
    Refuse(String),
}

/// The agent's side of `access-tier/v1`: a tier is read only from a message that **activated** the
/// extension (header and `message.extensions`); one the card's `tiers` do not hold, or that is not
/// one of the four, or is missing, is refused.
fn tier_say(shared: &Shared, ctx: &ExecutorContext) -> TierSay {
    let uri = orch_core::ACCESS_TIER_EXTENSION;
    let header = ctx
        .service_params
        .get("a2a-extensions")
        .cloned()
        .unwrap_or_default();
    let in_header = header.iter().any(|h| h.split(',').any(|e| e.trim() == uri));
    let in_message = ctx
        .message
        .as_ref()
        .and_then(|m| m.extensions.as_ref())
        .is_some_and(|e| e.iter().any(|e| e == uri));
    if !(in_header && in_message) {
        return TierSay::Unnamed;
    }
    let named = access_tier_of(ctx.message.as_ref())
        .and_then(|entry| entry.get("tier").and_then(Value::as_str).map(str::to_owned));
    let Some(tier) = named else {
        return TierSay::Refuse("refused: the message names no tier".to_owned());
    };
    let honours = shared.access_tier.with(|state| {
        state
            .as_ref()
            .and_then(orch_core::TierOffer::from_params)
            .zip(orch_core::AccessTier::parse(&tier))
            .is_some_and(|(offer, tier)| offer.honours(tier))
    });
    if honours {
        TierSay::Echo(tier)
    } else {
        TierSay::Refuse(format!(
            "refused: the tier '{tier}' is not one this agent takes"
        ))
    }
}

impl AgentExecutor for Executor {
    fn execute(
        &self,
        ctx: ExecutorContext,
    ) -> BoxStream<'static, Result<StreamResponse, A2AError>> {
        let shared = Arc::clone(&self.0);
        let resuming = ctx.stored_task.as_ref().is_some_and(|t| {
            matches!(
                t.status.state,
                TaskState::InputRequired | TaskState::AuthRequired
            )
        });
        shared.record(&ctx, CallKind::Execute, resuming);

        let (task_id, context_id) = ctx.task_info();
        let text = text_of(ctx.message.as_ref());
        let release = requested_release(ctx.message.as_ref());
        let revision = shared.revision_for(&task_id, release.as_deref());
        let starts = !resuming
            && ctx
                .stored_task
                .as_ref()
                .is_none_or(|t| t.status.state == TaskState::Submitted);
        let cancel = Arc::new(Notify::new());
        shared
            .cancels
            .with(|state| state.insert(task_id.clone(), Arc::clone(&cancel)));
        // a steerable task has its inbox from the moment it exists, so a steer sent as soon as the
        // orchestrator sees the task working is read
        if starts && text.split_whitespace().next() == Some("steerable") {
            let (tx, rx) = mpsc::unbounded_channel();
            shared.steering.with(|state| {
                state.insert(
                    task_id.clone(),
                    SteerInbox {
                        tx,
                        rx: Some(rx),
                        seen: HashSet::new(),
                    },
                )
            });
        }
        let user_message = ctx.message.clone();
        let grant = thread_tools_of(ctx.message.as_ref());
        // the request activated `child-sessions/v1`: the header and the message's own extensions
        let sessions = shared.child_sessions_leak
            || (activates_sessions(&ctx.service_params)
                && ctx
                    .message
                    .as_ref()
                    .and_then(|m| m.extensions.as_ref())
                    .is_some_and(|e| e.iter().any(|e| e == orch_core::CHILD_SESSIONS_EXTENSION)));
        // the agent's side of `access-tier/v1`, for the `tiered` word
        let tier_say = if text.split_whitespace().next() == Some("tiered") {
            tier_say(&shared, &ctx)
        } else {
            TierSay::Unnamed
        };
        let (tx, rx) = mpsc::channel(16);
        tokio::spawn(async move {
            let mut meta = Map::new();
            if let Ok(Some(rev)) = &revision {
                if let Some(r) = &release {
                    meta.insert("requested".to_owned(), json!(r));
                }
                meta.insert("revision".to_owned(), json!(rev));
            }
            let mut metadata: Metadata = (!meta.is_empty())
                .then(|| HashMap::from([(EXTENSION_URI.to_owned(), Value::Object(meta))]));
            // every event of the task says the tier it works under (`access-tier/v1`)
            if let TierSay::Echo(tier) = &tier_say {
                metadata.get_or_insert_with(HashMap::new).insert(
                    orch_core::ACCESS_TIER_EXTENSION.to_owned(),
                    json!({ "tier": tier }),
                );
            }
            let task = TaskCtx {
                task_id: task_id.clone(),
                context_id: context_id.clone(),
                metadata: metadata.clone(),
                sessions,
            };
            let outcome = async {
                match revision {
                    Err(why) => emit(&tx, task.status(TaskState::Failed, Some(&why))).await,
                    Ok(_) if matches!(tier_say, TierSay::Refuse(_)) => {
                        let why = match &tier_say {
                            TierSay::Refuse(why) => why.as_str(),
                            TierSay::Unnamed | TierSay::Echo(_) => "refused",
                        };
                        emit(&tx, task.status(TaskState::Failed, Some(why))).await
                    }
                    Ok(rev) => {
                        if starts && rev.is_some() {
                            // The task's metadata records which revision ran (extension rule 3).
                            let snapshot = Task {
                                id: task_id.clone(),
                                context_id: context_id.clone(),
                                status: TaskStatus {
                                    state: TaskState::Submitted,
                                    message: None,
                                    timestamp: None,
                                },
                                artifacts: None,
                                history: user_message.map(|m| vec![m]),
                                metadata,
                            };
                            emit(&tx, StreamResponse::Task(snapshot)).await?;
                        }
                        // the first `Task` of the stream says the tier too (`access-tier/v1`)
                        if starts && matches!(tier_say, TierSay::Echo(_)) {
                            let snapshot = Task {
                                id: task_id.clone(),
                                context_id: context_id.clone(),
                                status: TaskStatus {
                                    state: TaskState::Working,
                                    message: None,
                                    timestamp: None,
                                },
                                artifacts: None,
                                history: None,
                                metadata: task.metadata.clone(),
                            };
                            emit(&tx, StreamResponse::Task(snapshot)).await?;
                        }
                        script(
                            Arc::clone(&shared),
                            tx.clone(),
                            task,
                            text,
                            resuming,
                            cancel,
                            grant,
                        )
                        .await
                    }
                }
            };
            let _ = outcome.await;
            shared.cancels.with(|state| state.remove(&task_id));
        });
        Box::pin(ReceiverStream::new(rx))
    }

    fn cancel(&self, ctx: ExecutorContext) -> BoxStream<'static, Result<StreamResponse, A2AError>> {
        self.0.record(&ctx, CallKind::Cancel, false);
        self.0.cancels.with(|state| {
            if let Some(n) = state.remove(&ctx.task_id) {
                n.notify_one();
            }
        });
        let (task_id, context_id) = ctx.task_info();
        let metadata = self
            .0
            .revision_for(&task_id, None)
            .ok()
            .flatten()
            .map(|rev| HashMap::from([(EXTENSION_URI.to_owned(), json!({ "revision": rev }))]));
        let task = TaskCtx {
            task_id,
            context_id,
            metadata,
            sessions: false,
        };
        Box::pin(futures::stream::once(async move {
            Ok(task.status(TaskState::Canceled, Some("canceled")))
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_task_state_has_its_protojson_word() {
        for (state, word) in [
            (TaskState::Unspecified, "TASK_STATE_UNSPECIFIED"),
            (TaskState::Submitted, "TASK_STATE_SUBMITTED"),
            (TaskState::Working, "TASK_STATE_WORKING"),
            (TaskState::Completed, "TASK_STATE_COMPLETED"),
            (TaskState::Failed, "TASK_STATE_FAILED"),
            (TaskState::Canceled, "TASK_STATE_CANCELED"),
            (TaskState::InputRequired, "TASK_STATE_INPUT_REQUIRED"),
            (TaskState::Rejected, "TASK_STATE_REJECTED"),
            (TaskState::AuthRequired, "TASK_STATE_AUTH_REQUIRED"),
        ] {
            assert_eq!(state_word(&state), word);
        }
    }
}
