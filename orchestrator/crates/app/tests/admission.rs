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
    AdmissionLimit, AppConfig, AppError, ApplyOutcome, Creation, FirstMessage, Inbound, NewThread,
    Policy, built_in_roles,
};
use orch_core::{Classify, ErrorClass, Input, Origin, ThreadId, ThreadRecord, ThreadState, UserId};
use orch_ports::memory::Call;
use orch_ports::{
    ClaimOrder, Clock, OutboxFinal, Role, SystemClock, ThreadListing, ThreadStore as _,
};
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

/// A thread id this test chose, so it can look for it afterwards.
fn chosen_id(n: u128) -> ThreadId {
    ThreadId(uuid::Uuid::from_u128(
        0x0190_0000_0000_7000_8000_0000_0000_0000 + n,
    ))
}

fn new_thread(text: &str) -> NewThread {
    NewThread {
        title: None,
        target: target("plain"),
        text: text.to_owned(),
    }
}

fn first(text: &str) -> FirstMessage {
    FirstMessage {
        text: text.to_owned(),
        message_id: Some("m-first".to_owned()),
        run_id: Some("run-1".to_owned()),
        origin: Origin::Agui,
        ui_catalog: None,
        mentions: Vec::new(),
        tier: None,
        locale: None,
        pick: None,
        signed_prompt: None,
    }
}

/// A brand-new thread's first message is admitted too (ADR 0081, decision 3; ANR-1650): with no
/// room **the thread is not made at all**, and the same request goes through once a slot frees.
#[tokio::test]
async fn a_new_threads_first_message_is_admitted() {
    const WAIT: Duration = Duration::from_millis(200);
    let w = World::new();
    let app = app_with_admission(&w, 1, WAIT);
    let alice = alice();
    one_slot_is_taken(&app, &w).await;
    let id = chosen_id(9);

    let err = app
        .create_thread_as(&alice, id, new_thread("hello"), Inbound::default())
        .await
        .unwrap_err();
    assert_eq!(err.class(), ErrorClass::RateLimited);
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
    assert!(
        w.store.get_thread(None, id).await.unwrap().is_none(),
        "the refused first message made no thread"
    );
    assert!(
        w.store.list_events(id, 0, 10).await.unwrap().is_empty(),
        "and wrote no event"
    );

    // a slot frees: the same request makes the thread with its message
    free_the_slots(&w).await;
    let Creation::Created { thread, events } = app
        .create_thread_as(&alice, id, new_thread("hello"), Inbound::default())
        .await
        .unwrap()
    else {
        panic!("with room the thread is made");
    };
    assert_eq!(thread.id, id);
    assert_eq!(thread.state, ThreadState::Queued);
    assert!(!events.is_empty(), "the first message is in it");
}

/// Two first messages at once from a person with one place make one thread, and the other request
/// is told there is no room with nothing written (ADR 0081, decision 3; ANR-1650).
#[tokio::test]
async fn two_first_messages_at_once_make_one_thread() {
    const WAIT: Duration = Duration::from_millis(300);
    let w = World::new();
    let app = app_with_admission(&w, 1, WAIT);
    let alice = alice();
    let (a, b) = (chosen_id(11), chosen_id(12));
    let ask = |id: ThreadId| {
        let app = Arc::clone(&app);
        let alice = alice.clone();
        async move {
            app.create_thread_as(&alice, id, new_thread("at once"), Inbound::default())
                .await
        }
    };
    let (x, y) = tokio::join!(ask(a), ask(b));
    let made = [&x, &y]
        .iter()
        .filter(|r| matches!(r, Ok(Creation::Created { .. })))
        .count();
    assert_eq!(made, 1, "{x:?} {y:?}");
    let refused = [&x, &y]
        .iter()
        .find_map(|r| r.as_ref().err())
        .expect("the other request is refused");
    assert_eq!(refused.class(), ErrorClass::RateLimited);
    // one thread of the two, with one message and one delegation
    let threads = app
        .list_threads(&alice, ThreadListing::recent(None, 10, false))
        .await
        .unwrap();
    assert_eq!(threads.len(), 1, "one thread of the two");
    let kept = threads[0].id;
    assert!(
        [a, b].contains(&kept),
        "the thread is one of the two asked for"
    );
    let gone = if kept == a { b } else { a };
    assert!(
        w.store.get_thread(None, gone).await.unwrap().is_none(),
        "the refused first message made no thread"
    );
    assert!(w.store.list_events(gone, 0, 10).await.unwrap().is_empty());
    assert!(w.store.list_open_outbox(gone).await.unwrap().is_empty());
    assert_eq!(w.store.list_open_outbox(kept).await.unwrap().len(), 1);
}

/// A fork's first message is admitted as a new thread's is: with no room no fork is made, and the
/// same request forks once a slot frees (ADR 0081, decision 3; ANR-1650).
#[tokio::test]
async fn a_forks_first_message_is_admitted() {
    const WAIT: Duration = Duration::from_millis(200);
    let w = World::new();
    let app = app_with_admission(&w, 1, WAIT);
    let alice = alice();
    let parent = a_finished_thread(&app).await;
    one_slot_is_taken(&app, &w).await;
    let fork = chosen_id(21);

    let err = app
        .fork_and_send(
            &alice,
            parent.id,
            fork,
            parent.last_seq,
            None,
            first("carry on"),
        )
        .await
        .unwrap_err();
    assert_eq!(err.class(), ErrorClass::RateLimited);
    assert!(
        w.store.get_thread(None, fork).await.unwrap().is_none(),
        "the refused fork made no thread"
    );

    free_the_slots(&w).await;
    let forked = app
        .fork_and_send(
            &alice,
            parent.id,
            fork,
            parent.last_seq,
            None,
            first("carry on"),
        )
        .await
        .unwrap();
    assert!(forked.created, "with room the fork is made");
    assert_eq!(forked.thread.id, fork);
    assert_eq!(forked.thread.state, ThreadState::Queued);
}
