//! A person's jobs before they start (ADR 0081, decisions 1 to 4): the role's `runs_at_once`, the
//! wait for a slot and the park. A job that finds no room waits for a slot, writes nothing and
//! never fails; past the role's `admission_wait` it parks with `RateLimited` and a `Retry-After`,
//! and the same message resumes it at the same step once a slot frees. A person under the limit
//! sees no change, and a role that sets no limits admits everything as before.
#![allow(clippy::unwrap_used, clippy::expect_used, missing_docs)]

mod support;

use std::sync::Arc;
use std::time::Duration;

use orch_app::{
    AdmissionLimit, AppConfig, AppError, ApplyOutcome, Inbound, NewThread, Policy, built_in_roles,
};
use orch_core::{Classify, ErrorClass, Input, Origin, ThreadId, ThreadRecord, ThreadState, UserId};
use orch_ports::memory::Call;
use orch_ports::{ClaimOrder, Clock, OutboxFinal, Role, SystemClock, ThreadStore as _};
use support::*;

/// The default roles (a person without a role is a `user`), with `runs_at_once` jobs and `wait`
/// for a slot.
fn admission(runs_at_once: u32, wait: Duration) -> Policy {
    Policy::new(built_in_roles(), Some(Role::new("user")))
        .unwrap()
        .with_admission("user", AdmissionLimit { runs_at_once, wait })
}

fn app_with_admission(w: &World, runs_at_once: u32, wait: Duration) -> Arc<TestApp> {
    w.app_with(AppConfig {
        stream_poll: Duration::from_millis(100),
        policy: admission(runs_at_once, wait),
        ..AppConfig::default()
    })
}

fn message(user: &UserId, text: &str, id: &str) -> Input {
    Input::UserMessage {
        user: user.clone(),
        text: text.to_owned(),
        message_id: Some(id.to_owned()),
        run_id: None,
        origin: Origin::default(),
        catalog: None,
        mentions: Vec::new(),
        tier: None,
        tier_cap: None,
        locale: None,
        pick: None,
        signed_prompt: None,
        client: None,
        subject: None,
    }
}

/// A thread of alice's whose first job has finished, through a dispatcher that is then stopped, so
/// the thread is `Done` and holds no unfinished job.
async fn a_finished_thread(app: &Arc<TestApp>) -> ThreadRecord {
    let run = spawn_dispatcher(app, fast(), "d1");
    let thread = create(app, &alice(), "plain", "instant first").await;
    let done = wait_state(app, &alice(), thread.id, ThreadState::Done).await;
    run.shutdown().await;
    done
}

/// Ends every due outbox row as `Delivered`: every slot frees.
async fn free_the_slots(w: &World) {
    let now = SystemClock.now();
    let rows = w
        .store
        .claim_outbox("test", now, Duration::from_secs(30), 10, ClaimOrder::Fair)
        .await
        .unwrap();
    for row in rows {
        w.store
            .complete_outbox(&row.lease().unwrap(), OutboxFinal::Delivered, now)
            .await
            .unwrap();
    }
}

/// A job of alice's holds the only slot, and no dispatcher takes it: her delegation is `pending`.
async fn one_slot_is_taken(app: &Arc<TestApp>, w: &World) {
    let busy = create(app, &alice(), "plain", "gate hold").await;
    assert_eq!(state_of(w, busy.id).await, ThreadState::Queued);
}

/// A job past the role's `admission_wait` parks with `RateLimited` and a `Retry-After`, and the
/// job never fails: nothing was written, the thread is as it was, and the message is not in it.
#[tokio::test]
async fn a_job_past_the_admission_wait_parks_with_retry_after_and_never_fails() {
    const WAIT: Duration = Duration::from_millis(300);
    let w = World::new();
    let app = app_with_admission(&w, 1, WAIT);
    let alice = alice();
    let thread = a_finished_thread(&app).await;
    one_slot_is_taken(&app, &w).await;
    let before = events(&app, &alice, thread.id).await;

    let started = std::time::Instant::now();
    let err = app
        .submit(
            &alice,
            thread.id,
            message(&alice, "second", "m2"),
            Some("m2".into()),
        )
        .await
        .unwrap_err();
    assert!(
        started.elapsed() >= WAIT,
        "it waited the role's admission_wait before it parked"
    );

    assert_eq!(err.class(), ErrorClass::RateLimited);
    assert_eq!(err.retry_after(), Some(WAIT));
    match &err {
        AppError::LimitReached {
            limit, in_use, max, ..
        } => {
            assert_eq!(*limit, "runs_at_once");
            assert_eq!(*in_use, 1, "one unfinished job");
            assert_eq!(*max, 1);
        }
        other => panic!("not a limit: {other:?}"),
    }

    // It never fails: the thread is where it was, the log is unchanged and no row was written.
    assert_eq!(state_of(&w, thread.id).await, ThreadState::Done);
    let after = events(&app, &alice, thread.id).await;
    assert_eq!(
        shape(&after),
        shape(&before),
        "the refused message wrote nothing"
    );
    assert!(
        w.store
            .list_open_outbox(thread.id)
            .await
            .unwrap()
            .is_empty(),
        "no delegation was written"
    );
}

/// A **brand-new thread's first message** is a job like any other (ADR 0081, decision 3): with no
/// room it waits, then parks with the same `over_limit` and the same `Retry-After`, and the thread
/// is never created. Nothing is written by the wait.
#[tokio::test]
async fn a_new_threads_first_message_waits_and_parks_without_creating_the_thread() {
    const WAIT: Duration = Duration::from_millis(300);
    let w = World::new();
    let app = app_with_admission(&w, 1, WAIT);
    let alice = alice();
    one_slot_is_taken(&app, &w).await;
    let id = ThreadId(uuid::Uuid::now_v7());

    let started = std::time::Instant::now();
    let err = app
        .create_thread_as(
            &alice,
            id,
            NewThread {
                title: None,
                target: target("plain"),
                text: "a first message".to_owned(),
            },
            Inbound::default(),
        )
        .await
        .unwrap_err();
    assert!(
        started.elapsed() >= WAIT,
        "it waited the role's admission_wait before it parked"
    );
    assert_eq!(err.class(), ErrorClass::RateLimited);
    assert_eq!(err.retry_after(), Some(WAIT));
    match &err {
        AppError::LimitReached {
            limit, in_use, max, ..
        } => {
            assert_eq!(*limit, "runs_at_once");
            assert_eq!(*in_use, 1, "one unfinished job");
            assert_eq!(*max, 1);
        }
        other => panic!("not a limit: {other:?}"),
    }
    // the thread was never created, and no row was written for it
    assert_eq!(
        w.store.get_thread(Some(&alice), id).await.unwrap(),
        None,
        "a refused first message writes no thread"
    );
}

/// A person under the limit creates a thread with its first message as before: the admitted create
/// is the same create, and the limit is the only difference.
#[tokio::test]
async fn a_new_thread_is_created_when_the_person_has_room() {
    const WAIT: Duration = Duration::from_millis(200);
    let w = World::new();
    let app = app_with_admission(&w, 2, WAIT);
    one_slot_is_taken(&app, &w).await;
    let thread = create(&app, &alice(), "plain", "room for this one").await;
    assert_eq!(thread.version, 1);
    assert_eq!(thread.state, ThreadState::Queued);
    assert_eq!(
        w.store.list_open_outbox(thread.id).await.unwrap().len(),
        1,
        "the first message's delegation is written with the thread"
    );
}

/// The same message, sent again once a slot frees, resumes the job at the same step: the same
/// thread and conversation, one delegation, one dispatch. The wait wrote nothing, so nothing is
/// duplicated.
#[tokio::test]
async fn a_job_resumes_at_the_same_step_when_room_appears() {
    const WAIT: Duration = Duration::from_millis(200);
    let w = World::new();
    let app = app_with_admission(&w, 1, WAIT);
    let alice = alice();
    let thread = a_finished_thread(&app).await;
    one_slot_is_taken(&app, &w).await;
    let before = events(&app, &alice, thread.id).await;

    // No room: it parks, and writes nothing.
    let err = app
        .submit(
            &alice,
            thread.id,
            message(&alice, "second", "m2"),
            Some("m2".into()),
        )
        .await
        .unwrap_err();
    assert_eq!(err.class(), ErrorClass::RateLimited);
    assert!(
        w.store
            .list_open_outbox(thread.id)
            .await
            .unwrap()
            .is_empty()
    );

    // A slot frees: the same message goes through.
    free_the_slots(&w).await;
    let outcome = app
        .submit(
            &alice,
            thread.id,
            message(&alice, "second", "m2"),
            Some("m2".into()),
        )
        .await
        .unwrap();
    let ApplyOutcome::Applied {
        thread: record,
        events: written,
    } = outcome
    else {
        panic!("the message with room is applied: {outcome:?}");
    };
    assert_eq!(record.state, ThreadState::Queued);
    assert_eq!(record.job.number, 2, "the conversation continues, job 2");
    assert!(!written.is_empty(), "the message was written");

    // The first job's log is untouched, and the message is there once.
    let after = events(&app, &alice, thread.id).await;
    assert_eq!(
        &after[..before.len()],
        &before[..],
        "the job resumes at the same step, not from a restart"
    );
    let second = after
        .iter()
        .filter(|e| e.kind() == orch_core::EventKind::UserMessage)
        .count();
    assert_eq!(second, 2, "the first message and the second, once each");
    let rows = w.store.list_open_outbox(thread.id).await.unwrap();
    assert_eq!(rows.len(), 1, "one delegation, never a duplicate row");

    // One dispatch: the agent is sent the message once.
    let run = spawn_dispatcher(&app, fast(), "d2");
    wait_state(&app, &alice, thread.id, ThreadState::Done).await;
    run.shutdown().await;
    let sends = w
        .agent
        .sends()
        .into_iter()
        .filter(|call| match call {
            Call::Send(call) => call.text == "second",
            _ => false,
        })
        .count();
    assert_eq!(sends, 1, "one dispatch, never a second");
}

/// A person under the limit sees no change: the same commit outcome as with no limit at all, and
/// no wait.
#[tokio::test]
async fn a_person_under_the_limit_sees_no_change() {
    // The control: no limit is configured.
    let plain = World::new();
    let plain_app = plain.app();
    let plain_thread = a_finished_thread(&plain_app).await;
    let ApplyOutcome::Applied { events: want, .. } = plain_app
        .submit(
            &alice(),
            plain_thread.id,
            message(&alice(), "second", "m2"),
            Some("m2".into()),
        )
        .await
        .unwrap()
    else {
        panic!("the control message is applied");
    };

    // The same, under a limit of four: one unfinished job is under it.
    let w = World::new();
    let app = app_with_admission(&w, 4, Duration::from_secs(5));
    let thread = a_finished_thread(&app).await;
    let started = std::time::Instant::now();
    let outcome = app
        .submit(
            &alice(),
            thread.id,
            message(&alice(), "second", "m2"),
            Some("m2".into()),
        )
        .await
        .unwrap();
    assert!(
        started.elapsed() < Duration::from_secs(1),
        "under the limit it does not wait"
    );
    let ApplyOutcome::Applied {
        thread: record,
        events: got,
    } = outcome
    else {
        panic!("under the limit the message is applied");
    };
    assert_eq!(
        shape(&got),
        shape(&want),
        "the exact same outcome as with no limit"
    );
    assert_eq!(record.job.number, 2);
    assert_eq!(w.store.list_open_outbox(thread.id).await.unwrap().len(), 1);
}
