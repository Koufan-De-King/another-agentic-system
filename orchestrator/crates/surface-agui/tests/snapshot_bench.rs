//! A benchmark, not a test (ANR-1701): what **one send** and **one connect** cost on a thread with
//! a long log, with the projection cache **cold** (every event of the log folded) and **warm** (the
//! events after the cached `seq` folded).
//!
//! `#[ignore]`d: it is slow, it is a measurement rather than an assertion, and its numbers belong
//! to the machine it runs on. CI never runs it. Run it by hand:
//!
//! ```sh
//! cargo test -p orch-surface-agui --release --test snapshot_bench -- --ignored --nocapture
//! ```
//!
//! # What it measures, and how
//!
//! A thread of [`CYCLES`] turns, each turn six events (`user_message`, `agent_status`,
//! `agent_step` start, `agent_step` end, `agent_message`, `thread_state`), written straight into
//! the store: [`CYCLES`] × 6 events, about what a long working conversation holds.
//!
//! - **A send** is `POST /agui/agents/coder` with one new message, read to the terminal event of
//!   the run it opens: the whole round trip, the fold included.
//! - **A connect** is `GET /agui/threads/{id}/connect?mode=run` with `Last-Event-ID` at the
//!   thread's head, read to the end of the stream. Nothing is replayed (the cursor is the head), so
//!   the body is empty and the time is the fold the stream does before it can end.
//! - **Cold** is the first request for that thread in this process: the cache holds nothing, so
//!   the whole log is read and folded — what the surface did for every request before the cache.
//! - **Warm** is the requests after it, which read the cache.
//!
//! Each thread is measured on its own: an entry for one thread never serves another, so the cold
//! measurement of the second thread is not warmed by the first.
//!
//! The two requests are measured on two threads of the same log length, and each is repeated
//! [`RUNS`] times: the report is the median, so one slow iteration (a scheduler hiccup) does not
//! become the number.
//!
//! A run writes to the log, so the thread of the sends grows by a few events per iteration: they
//! are in the numbers, as they are in production.

#![allow(clippy::unwrap_used, clippy::expect_used)]
mod support;

use std::time::{Duration, Instant};

use orch_core::{
    Actor, AgentId, AgentMessageData, AgentStatus, AgentStatusData, AgentStepData, EventBody,
    Origin, StepKind, StepPhase, StepState, ThreadId, ThreadState, ThreadStateData, Timestamp,
    UserId, UserMessageData,
};
use orch_ports::{Commit, NewEvent, NewThreadRecord, ThreadStore};
use serde_json::json;
use support::{ALICE, Harness};

/// Turns of the long thread: 6 events each.
const CYCLES: i64 = 500;

/// How many times each request is measured (the median is reported).
const RUNS: usize = 7;

/// The agent and the thread the benchmark uses.
const AGENT: &str = "coder";

/// One turn of a working conversation, oldest first.
fn turn(i: i64) -> Vec<NewEvent> {
    let at = Timestamp::from_second(1_800_000_000 + i).expect("a time");
    let user = Actor::user(&UserId::new(ALICE));
    let agent = Actor::agent(&AgentId::new(AGENT), None);
    let system = Actor::system();
    let event = |actor: Actor, body: EventBody| NewEvent {
        at,
        actor,
        body,
        idempotency_key: None,
    };
    vec![
        event(
            user,
            EventBody::UserMessage(UserMessageData {
                tier_cap: None,
                text: format!("turn {i}"),
                message_id: Some(format!("m-{i}")),
                run_id: Some(format!("r-{i}")),
                origin: Origin::Agui,
                delivery: None,
                mentions: Vec::new(),
                tier: None,
                locale: None,
                pick: None,
            }),
        ),
        event(
            agent.clone(),
            EventBody::AgentStatus(AgentStatusData {
                status: AgentStatus::Working,
                detail: None,
                tier: None,
            }),
        ),
        event(
            agent.clone(),
            EventBody::AgentStep(AgentStepData {
                id: format!("s-{i}"),
                path: Vec::new(),
                kind: StepKind::Tool,
                label: "read a file".to_owned(),
                state: StepState::Running,
                phase: StepPhase::Start,
                icon: None,
                detail: None,
                input: None,
                output: None,
                io_dropped: false,
            }),
        ),
        event(
            agent.clone(),
            EventBody::AgentStep(AgentStepData {
                id: format!("s-{i}"),
                path: Vec::new(),
                kind: StepKind::Tool,
                label: "read a file".to_owned(),
                state: StepState::Completed,
                phase: StepPhase::End,
                icon: None,
                detail: None,
                input: None,
                output: None,
                io_dropped: false,
            }),
        ),
        event(
            agent,
            EventBody::AgentMessage(AgentMessageData::plain(
                format!("a-{i}"),
                format!("answer {i}"),
            )),
        ),
        event(
            system,
            EventBody::ThreadState(ThreadStateData {
                state: ThreadState::Done,
            }),
        ),
    ]
}

/// Writes a thread of [`CYCLES`] turns straight into the store and returns its id and its length.
async fn long_thread(harness: &Harness, n: u128) -> (String, i64) {
    let id = format!("0190c0de-0000-7000-8000-{n:012x}");
    let thread: ThreadId = id.parse().expect("a UUID");
    let mut events = Vec::new();
    for i in 1..=CYCLES {
        events.extend(turn(i));
    }
    let count = i64::try_from(events.len()).expect("a length");
    let (record, written) = harness
        .store
        .create_thread(
            NewThreadRecord {
                id: thread,
                owner: UserId::new(ALICE),
                title: "a long thread".to_owned(),
                description: None,
                target: orch_core::AgentTarget {
                    agent_id: AgentId::new(AGENT),
                    release: None,
                },
                context_id: None,
                rail_parent: None,
                child_of: None,
                now: Timestamp::from_second(1_799_000_000).expect("a time"),
            },
            Commit {
                new_state: ThreadState::Done,
                job: None,
                events,
                outbox: Vec::new(),
                binding: None,
                now: Timestamp::from_second(1_799_000_000).expect("a time"),
                lease: None,
                watches: Vec::new(),
                timers: Vec::new(),
                inbox: None,
                finishes_outbox: None,
                title: None,
                description: None,
                sharing: None,
                skip_unsent_delegates: false,
            },
        )
        .await
        .expect("the thread is written");
    assert_eq!(record.last_seq, count);
    assert_eq!(written.len(), usize::try_from(count).expect("a length"));
    (id, count)
}

/// One send, to the end of the run it opens.
async fn one_send(harness: &Harness, thread: &str, n: usize) -> Duration {
    let body = support::input_with(
        thread,
        &format!("bench-run-{n}"),
        &[(&format!("bench-msg-{n}"), "one more thing")],
        json!({}),
    );
    let started = Instant::now();
    let mut stream = harness.run(AGENT, ALICE, &body).await;
    let _ = stream.through_run().await;
    started.elapsed()
}

/// One connect at the thread's head, to the end of the stream.
async fn one_connect(harness: &Harness, thread: &str) -> Duration {
    let record = harness
        .app
        .get_thread(&UserId::new(ALICE), thread.parse().expect("a UUID"))
        .await
        .expect("the thread is there");
    let head = record.last_seq;
    let started = Instant::now();
    let response = harness
        .connect_raw(
            thread,
            Some(ALICE),
            Some(&head.to_string()),
            Some("mode=run"),
        )
        .await;
    assert_eq!(response.status().as_u16(), 200);
    // The body is empty (nothing is replayed past the head): reading it to its end is the end of
    // the stream, and the fold is what stood between the request and it.
    let body = response.bytes().await.expect("the stream is read");
    assert!(body.is_empty(), "a connect at the head replays nothing");
    started.elapsed()
}

fn median(mut times: Vec<Duration>) -> Duration {
    times.sort_unstable();
    times[times.len() / 2]
}

fn ms(d: Duration) -> f64 {
    d.as_secs_f64() * 1_000.0
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "a benchmark: run it by hand, see the module docs"]
async fn a_send_and_a_connect_on_a_long_thread() {
    let harness = Harness::start().await;

    // The connects first, on a thread of their own: their first request is the cold one.
    let (connected, count) = long_thread(&harness, 1).await;
    let cold_connect = one_connect(&harness, &connected).await;
    let mut warm_connects = Vec::new();
    for _ in 0..RUNS {
        warm_connects.push(one_connect(&harness, &connected).await);
    }

    // Then the sends, on another thread of the same length: cold, then warm.
    let (sent, _) = long_thread(&harness, 2).await;
    let cold_send = one_send(&harness, &sent, 0).await;
    let mut warm_sends = Vec::new();
    for n in 1..=RUNS {
        warm_sends.push(one_send(&harness, &sent, n).await);
    }

    // What the two halves of a request cost on their own, for the report: the fold of the log, and
    // the clone of the projection a request hands the stream.
    let events = harness
        .store
        .list_events(connected.parse().expect("a UUID"), 0, u32::MAX)
        .await
        .expect("the log is read");
    assert_eq!(i64::try_from(events.len()).expect("a length"), count);
    let record = harness
        .app
        .get_thread(&UserId::new(ALICE), connected.parse().expect("a UUID"))
        .await
        .expect("the thread is there");
    let meta = |record: &orch_core::ThreadRecord| orch_agui_projection::ThreadMeta {
        thread_id: record.id,
        title: record.title.clone(),
        description: record.description.clone(),
        target: record.target.clone(),
        gate: record.job.gate.clone(),
        child: None,
    };
    let started = Instant::now();
    let mut projector = orch_agui_projection::Projector::new(meta(&record));
    for event in &events {
        let _ = projector.apply(event, orch_agui_projection::Audience::Viewer);
    }
    let fold = started.elapsed();
    let started = Instant::now();
    let _ = projector.clone();
    let clone = started.elapsed();

    println!("\nANR-1701 benchmark: {count} events, {} turns", count / 6);
    println!(
        "  send     cold {:>8.3} ms   warm {:>8.3} ms (median of {RUNS})",
        ms(cold_send),
        ms(median(warm_sends))
    );
    println!(
        "  connect  cold {:>8.3} ms   warm {:>8.3} ms (median of {RUNS})",
        ms(cold_connect),
        ms(median(warm_connects))
    );
    println!(
        "  a fold of the whole log {:>8.3} ms, a clone of the projection {:>8.3} ms",
        ms(fold),
        ms(clone)
    );
    println!();
}
