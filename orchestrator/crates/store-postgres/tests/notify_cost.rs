//! What one publish and one commit cost in round trips (ANR-1703): the measurement the ticket asks
//! for, kept so that the numbers can be taken again on either side of the change.
//!
//! `#[ignore]`d: it is a measurement, not a check. Run it against `ORCH_TEST_DATABASE_URL`, one test
//! at a time, and read the numbers on stderr:
//!
//! ```sh
//! ORCH_TEST_DATABASE_URL=postgres://… cargo test -p orch-store-postgres --test notify_cost \
//!   -- --ignored --nocapture --test-threads 1
//! ```
//!
//! **The count of statements is the server's, not this test's.** With
//! `ALTER DATABASE <db> SET log_statement = 'all'`, every statement is logged and `pg_notify`
//! appears once per notification statement, so counting those lines over a run counts the round
//! trips the adapter spends on notifications. The test prints what it sends: the notifications one
//! publish takes (plain text, and text a JSON codec has to escape), and the wall clock of a loop of
//! publishes and of a loop of commits (a thread and its outbox row, i.e. the two hints a commit
//! sends). The wall clock is the second metric: it moves with the machine, so the count is the one
//! to trust.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    missing_docs,
    clippy::print_stderr
)]

mod support;

use std::time::{Duration, Instant};

use futures::StreamExt;
use jiff::Timestamp;
use orch_core::{
    Actor, AgentId, AgentTarget, EventBody, LiveChunk, LiveEnd, LiveText, ThreadId, ThreadState,
    UserId, UserMessageData,
};
use orch_ports::{
    Commit, NewEvent, NewOutbox, NewThreadRecord, OutboxId, OutboxPayload, ThreadStore, Wakeup,
};
use orch_store_postgres::PgStore;
use support::TestDb;
use uuid::Uuid;

/// How many of each are sent.
const ROUNDS: u32 = 300;
/// What is sent before the clock starts, so that the first round is not the cold one.
const WARM_UP: u32 = 50;

/// A piece of plain text: its JSON is the text, so one payload carries it.
const PLAIN_BYTES: usize = 6 * 1024;
/// A piece a JSON codec has to escape: a control character costs six bytes of JSON, so this text
/// takes five notifications (one payload carries 7 900 bytes of JSON).
const ESCAPED_BYTES: usize = 6_000;

fn t0() -> Timestamp {
    "2026-01-01T00:00:00Z".parse().unwrap()
}

fn user() -> UserId {
    UserId::new("alice@example.com")
}

fn live(thread: ThreadId, offset: u64, text: &str, end: LiveEnd) -> LiveText {
    LiveText {
        thread,
        agent: AgentId::new("coder"),
        chunk: LiveChunk {
            message_id: "S".into(),
            offset,
            text: text.into(),
            end,
            kind: orch_core::LiveKind::Reply,
        },
    }
}

fn delegate() -> NewOutbox {
    NewOutbox {
        id: OutboxId(Uuid::now_v7()),
        payload: OutboxPayload::Delegate {
            tier_cap: None,
            locale: None,
            pick: None,
            signed_prompt: None,
            client: None,
            subject: None,
            text: "go".into(),
            release: None,
            new_job: false,
            ui_catalog: None,
            mentions: Vec::new(),
            tier: None,
        },
    }
}

/// A thread with an event and an outbox row: the commit that sends two hints (its thread and the
/// outbox).
async fn create(store: &PgStore) -> ThreadId {
    let id = ThreadId(Uuid::now_v7());
    store
        .create_thread(
            NewThreadRecord {
                id,
                owner: user(),
                title: "t".into(),
                description: None,
                target: AgentTarget {
                    agent_id: AgentId::new("coder"),
                    release: Some("stable".into()),
                },
                context_id: Some(format!("ctx-{id}")),
                rail_parent: None,
                child_of: None,
                now: t0(),
            },
            Commit {
                new_state: ThreadState::Queued,
                job: None,
                events: vec![NewEvent {
                    at: t0(),
                    actor: Actor::user(&user()),
                    body: EventBody::UserMessage(UserMessageData::new("hi")),
                    idempotency_key: None,
                }],
                outbox: vec![delegate()],
                binding: None,
                now: t0(),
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
        .expect("create a thread");
    id
}

/// How many notifications one publish of `text` takes: published once and read back.
async fn notifications_of(
    wakeup: &impl Wakeup,
    sub: &mut (impl futures::Stream<Item = LiveText> + Unpin),
    text: &str,
) -> usize {
    let thread = ThreadId(Uuid::now_v7());
    wakeup
        .publish_live(live(thread, 0, text, LiveEnd::Last))
        .await
        .expect("publish");
    let (mut pieces, mut got) = (0, 0);
    while got < text.len() {
        let piece = tokio::time::timeout(Duration::from_secs(5), sub.next())
            .await
            .expect("a piece")
            .expect("a subscription");
        if piece.thread == thread {
            got += piece.chunk.text.len();
            pieces += 1;
        }
    }
    pieces
}

/// `ROUNDS` publishes of `text`, after a warm-up, with the listener not read: what a relay spends
/// on the notifications themselves.
async fn publish_rounds(wakeup: &impl Wakeup, thread: ThreadId, text: &str) -> Duration {
    for _ in 0..WARM_UP {
        wakeup
            .publish_live(live(thread, 0, text, LiveEnd::Last))
            .await
            .expect("publish");
    }
    let started = Instant::now();
    for _ in 0..ROUNDS {
        wakeup
            .publish_live(live(thread, 0, text, LiveEnd::Last))
            .await
            .expect("publish");
    }
    started.elapsed()
}

#[tokio::test]
#[ignore = "a measurement, run with --nocapture against ORCH_TEST_DATABASE_URL"]
async fn what_a_publish_and_a_commit_cost_in_round_trips() {
    let Some(db) = TestDb::new().await else {
        eprintln!("skipped: ORCH_TEST_DATABASE_URL unset");
        return;
    };
    let store = db.store().await;
    let wakeup = db.wakeup("orch-test-cost", 4).await;
    assert!(wakeup.wait_listening(Duration::from_secs(10)).await);
    let mut sub = wakeup.subscribe_live();

    let plain = "x".repeat(PLAIN_BYTES);
    let escaped = "\u{0}".repeat(ESCAPED_BYTES);
    let thread = ThreadId(Uuid::now_v7());
    for (what, text) in [("plain", &plain), ("escaped", &escaped)] {
        let notifications = notifications_of(&wakeup, &mut sub, text).await;
        eprintln!(
            "one publish, {what} text of {} bytes: {notifications} notifications",
            text.len()
        );
        let elapsed = publish_rounds(&wakeup, thread, text).await;
        eprintln!(
            "  {ROUNDS} publishes: {elapsed:?} ({:?} each)",
            elapsed / ROUNDS
        );
        // Let the listener drain before the next phase, so its work is not timed in it.
        tokio::time::sleep(Duration::from_millis(500)).await;
    }

    for _ in 0..WARM_UP {
        create(&store).await;
    }
    let started = Instant::now();
    for _ in 0..ROUNDS {
        create(&store).await;
    }
    let commits = started.elapsed();
    eprintln!(
        "{ROUNDS} commits of a thread and its outbox row: {commits:?} ({:?} each)",
        commits / ROUNDS
    );
}
