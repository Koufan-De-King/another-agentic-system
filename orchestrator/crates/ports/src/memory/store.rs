use orch_cell::Cell;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use jiff::{SignedDuration, Timestamp};
use orch_core::{
    EditLink, Event, EventBody, EventKind, ForkKind, ForkNode, ForkedFrom, Job, NONCE_LEN,
    RankError, ThreadId, ThreadRecord, ThreadShare, ThreadState, UsageChange, UsageMonth,
    UsageMonthTotals, UsageRow, UsageTaskKey, UserId, between, search, spread, usage_change,
    usage_counted_through,
};

use crate::{
    Admission, AgentBinding, ArchivedFilter, Arrangement, BindingUpdate, ChildThread, ClaimOrder,
    Commit, CommitOutcome, ForkOrigin, IdleThread, InboxFinal, InboxId, InboxItem, InboxLease,
    InboxStatus, Lease, ListOrder, NewInbox, NewThreadRecord, OutboxFinal, OutboxId, OutboxItem,
    OutboxKind, OutboxStats, OutboxStatus, Parking, Place, Received, SearchBackfill,
    SearchPosition, SearchRank, SearchRequest, SearchRow, SearchRows, SharingChange, StoreError,
    TIMER_SOURCE, ThreadListing, ThreadSearch, ThreadStore, UsageBackfill, UsageLedger,
};

struct StoredEvent {
    event: Event,
    key: Option<String>,
}

struct ThreadEntry {
    record: ThreadRecord,
    events: Vec<StoredEvent>,
    binding: AgentBinding,
    /// The usage ledger has folded every usage event of the log up to this `seq` (ADR 0065): the
    /// `usage_through` column of the Postgres store. A fork starts at its cut, because the events it
    /// copied were counted in its parent.
    usage_through: i64,
    /// The search index has been through every event of the log up to this `seq`, and the title and
    /// the description (ADR 0068): the `search_through` column of the Postgres store, where `0`
    /// means nothing of the thread is indexed.
    search_through: i64,
    /// The `search_fold` column: the [`search::FOLD_VERSION`] the thread was indexed under (`0`: none).
    /// A thread under another version is unindexed.
    search_fold: i32,
    /// Seqs above `search_through` that a commit indexed (its own events, while it caught the old log up
    /// only in part): the rows beyond the watermark of the Postgres store.
    search_ahead: std::collections::BTreeSet<i64>,
    /// The thread's default model and reasoning effort (ADR 0086): the `pick` column of the Postgres store.
    pick: orch_core::ModelPick,
}

impl ThreadEntry {
    /// The `seq` the ledger is through: the watermark, or the cut of a fork when that is later.
    fn counted_through(&self) -> i64 {
        usage_counted_through(self.usage_through, self.record.forked_from.map(|f| f.seq))
    }
}

#[derive(Default)]
struct Inner {
    threads: HashMap<ThreadId, ThreadEntry>,
    /// Insertion order is the `ord` of the Postgres outbox.
    outbox: Vec<OutboxItem>,
    /// Insertion order is the order the inbox is claimed in among rows due at the same time.
    inbox: Vec<InboxItem>,
    /// `watches.key` to the thread; the first thread to watch a key keeps it.
    watches: HashMap<String, ThreadId>,
    /// Failures the next `commit`s return instead of running (fault injection).
    commit_faults: std::collections::VecDeque<StoreError>,
    /// Commits that win the race against the next `commit`s, one each (fault injection).
    interlopers: std::collections::VecDeque<(ThreadId, Commit)>,
    /// Failures the next `create_thread`s return instead of running (fault injection).
    create_faults: std::collections::VecDeque<StoreError>,
    /// Commits refused because the outbox or inbox claim they carried was no longer held.
    fenced_commits: usize,
    /// The `thread_purges` table: threads deleted whose files are still to be erased.
    purges: Vec<Purge>,
    /// The usage ledger (ADR 0065), written with the events and kept when a thread is erased.
    ledger: Ledger,
}

/// The `usage_tasks` table of the Postgres store: the rows of the threads that exist, by task, and
/// the rows of threads that were erased, which name no thread any more.
#[derive(Default)]
struct Ledger {
    rows: HashMap<UsageTaskKey, UsageRow>,
    erased: Vec<UsageRow>,
}

impl Ledger {
    /// Applies one change to the row of its task.
    fn apply(&mut self, change: &UsageChange) {
        if let Some(row) = UsageRow::fold(self.rows.get(&change.key), change) {
            self.rows.insert(change.key.clone(), row);
        }
    }

    /// Folds the usage events among `events` that are above `after`, in the order given.
    fn fold<'a>(
        &mut self,
        owner: &UserId,
        events: impl IntoIterator<Item = &'a Event>,
        after: i64,
    ) {
        for event in events.into_iter().filter(|e| e.seq > after) {
            if let Some(change) = usage_change(owner, event) {
                self.apply(&change);
            }
        }
    }

    /// The rows of `owner` in `month`, whether their thread exists or not.
    fn month_of<'a>(
        &'a self,
        owner: &'a UserId,
        month: UsageMonth,
    ) -> impl Iterator<Item = &'a UsageRow> {
        self.rows
            .values()
            .chain(&self.erased)
            .filter(move |r| &r.owner == owner && r.month == month)
    }
}

/// A row of `thread_purges` (ADR 0043).
struct Purge {
    thread: ThreadId,
    deleted_at: Timestamp,
    attempts: u32,
    lease_owner: Option<String>,
    lease_until: Option<Timestamp>,
}

/// A [`ThreadStore`] in process memory. Clones share the data, which lets tests run two
/// application instances "on the same database".
#[derive(Clone, Default)]
pub struct MemoryStore {
    inner: Arc<Cell<Inner>>,
    /// Serialises [`ThreadStore::admit_commit`]: the count and the commit are one step.
    admission: Arc<tokio::sync::Mutex<()>>,
    search_control: Arc<SearchControl>,
    /// The prompt library (ADR 0070): every person's prompts and what is shared with whom.
    pub(super) prompts: Arc<Cell<super::prompts::PromptShelf>>,
    /// The team presets (ADR 0074): every person's saved teams.
    pub(super) team_presets: Arc<Cell<super::teams::TeamShelf>>,
    /// The memory notes and grants (ADR 0091): every person's own.
    pub(super) memory_notes: Arc<Cell<super::notes::NoteShelf>>,
}

/// Test hooks of [`ThreadSearch::search_threads`]: a search can be made to fail as an unreachable store
/// does, or to wait (and be counted) until it is let go.
struct SearchControl {
    down: std::sync::atomic::AtomicBool,
    /// `true` lets searches through.
    gate: tokio::sync::watch::Sender<bool>,
    /// One permit per search that is waiting at the gate.
    waiting: tokio::sync::Semaphore,
}

impl Default for SearchControl {
    fn default() -> Self {
        SearchControl {
            down: std::sync::atomic::AtomicBool::new(false),
            gate: tokio::sync::watch::channel(true).0,
            waiting: tokio::sync::Semaphore::new(0),
        }
    }
}

impl std::fmt::Debug for MemoryStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("MemoryStore")
    }
}

impl MemoryStore {
    /// An empty store.
    pub fn new() -> Self {
        Self::default()
    }

    /// The next `n` commits fail with what `error` builds (a `StoreError` is not `Clone`),
    /// before anything is written: `|| StoreError::VersionConflict` exhausts the optimistic
    /// loop, `|| StoreError::unavailable(..)` simulates an outage. A running dispatcher commits
    /// too and would consume them: use it where nothing else writes.
    pub fn fail_next_commits(&self, n: usize, error: impl Fn() -> StoreError) {
        self.inner.with(|inner| {
            for _ in 0..n {
                inner.commit_faults.push_back(error());
            }
        })
    }

    /// Before the next `commit`, `commit` is applied to `thread` at its version then, as by a
    /// concurrent writer that won the race: the commit that follows was decided on what it read
    /// before, so it conflicts when it is of the same thread and is decided again. What a test
    /// uses to put another writer between a read and a write. A running dispatcher commits too
    /// and would consume it: use it where nothing else writes.
    pub fn interleave_next_commit(&self, thread: ThreadId, commit: Commit) {
        self.inner
            .with(|state| state.interlopers.push_back((thread, commit)));
    }

    /// What [`ThreadStore::commit`] does, after the commits that were made to win its race.
    fn commit_now(
        &self,
        thread: ThreadId,
        expected_version: i64,
        commit: Commit,
    ) -> Result<CommitOutcome, StoreError> {
        self.inner.with(|inner| {
            if let Some(fault) = inner.commit_faults.pop_front() {
                return Err(fault);
            }
            let entry = inner.threads.get(&thread).ok_or(StoreError::NotFound)?;
            if let Some(lease) = &commit.lease
                && !inner
                    .outbox
                    .iter()
                    .any(|r| r.thread_id == thread && holds(r, lease))
            {
                inner.fenced_commits += 1;
                return Ok(CommitOutcome::Fenced);
            }
            if let Some(lease) = &commit.inbox
                && !inner.inbox.iter().any(|r| inbox_holds(r, lease))
            {
                inner.fenced_commits += 1;
                return Ok(CommitOutcome::Fenced);
            }
            if entry.record.version != expected_version {
                return Err(StoreError::VersionConflict);
            }
            let duplicate = commit
                .events
                .iter()
                .filter_map(|e| e.idempotency_key.as_deref())
                .any(|key| entry.events.iter().any(|s| s.key.as_deref() == Some(key)));
            if duplicate {
                return Ok(CommitOutcome::Duplicate);
            }
            if let Some(SharingChange::Set { nonce, .. }) = &commit.sharing
                && inner.threads.values().any(|e| {
                    e.record.id != thread
                        && e.record.share.as_ref().is_some_and(|s| s.nonce == *nonce)
                })
            {
                // The unique index of the Postgres store: a capability is one thread's.
                return Err(StoreError::corrupt("share nonce already in use"));
            }
            if commit.only_finishes_inbox() && entry.record.state == commit.new_state {
                // Nothing to write to the thread: the row is finished and the thread left alone.
                let record = entry.record.clone();
                if let Some(lease) = &commit.inbox
                    && let Some(row) = held_inbox(inner, lease)
                {
                    row.status = InboxStatus::Applied;
                    row.lease_owner = None;
                    row.lease_until = None;
                }
                return Ok(CommitOutcome::Applied {
                    thread: record,
                    events: Vec::new(),
                });
            }
            let (thread, events) =
                write_commit(inner, thread, commit).ok_or(StoreError::NotFound)?;
            Ok(CommitOutcome::Applied { thread, events })
        })
    }

    /// The next `n` `create_thread`s fail with what `error` builds. Only the API creates
    /// threads, so this is safe next to a running dispatcher.
    pub fn fail_next_creates(&self, n: usize, error: impl Fn() -> StoreError) {
        self.inner.with(|inner| {
            for _ in 0..n {
                inner.create_faults.push_back(error());
            }
        })
    }

    /// Every outbox row of `thread`, whatever its status, oldest first: what a test looks at to see
    /// what was asked and how each request ended (the port reads only the open ones).
    pub fn outbox_of(&self, thread: ThreadId) -> Vec<OutboxItem> {
        self.inner.with(|state| {
            state
                .outbox
                .iter()
                .filter(|r| r.thread_id == thread)
                .cloned()
                .collect()
        })
    }

    /// How a thread's purge row stands, as (claims so far, the worker that holds it): what a test
    /// looks at to see that a sweep claimed it and how often. `None` when there is no row (never
    /// deleted, or finished).
    pub fn purge_of(&self, thread: ThreadId) -> Option<(u32, Option<String>)> {
        self.inner.with(|state| {
            state
                .purges
                .iter()
                .find(|p| p.thread == thread)
                .map(|p| (p.attempts, p.lease_owner.clone()))
        })
    }

    /// How many commits have been refused so far because the claim they carried was lost: what
    /// a test waits for to know that a worker whose claim was taken over has tried to write.
    pub fn fenced_commits(&self) -> usize {
        self.inner.with(|state| state.fenced_commits)
    }
}

fn add(ts: Timestamp, d: Duration) -> Timestamp {
    SignedDuration::try_from(d)
        .ok()
        .and_then(|d| ts.checked_add(d).ok())
        .unwrap_or(ts)
}

fn apply_binding(binding: &mut AgentBinding, update: &BindingUpdate) {
    // adopted once: the first context the agent assigned stands (ADR 0055)
    if binding.context_id.is_none()
        && let Some(context) = update.context_id.as_deref().filter(|c| !c.is_empty())
    {
        binding.context_id = Some(context.to_owned());
    }
    if let Some(task) = &update.task_id {
        binding.task_id = Some(task.clone());
    }
    if let Some(state) = update.task_state {
        binding.task_state = Some(state);
    }
    if let Some(rev) = &update.revision {
        binding.revision = Some(rev.clone());
    }
}

/// Finishes the thread's unsent messages (`delegate` and `steer` rows) as `skipped`: those
/// `pending`, and those `inflight` whose lease expired before `now`. A round to follow and a
/// person's start or close of a session are no messages and stay. Returns the count.
fn skip_unsent(inner: &mut Inner, thread: ThreadId, now: Timestamp) -> u32 {
    let mut n = 0;
    for row in inner.outbox.iter_mut().filter(|r| {
        r.thread_id == thread
            && matches!(r.kind, OutboxKind::Delegate | OutboxKind::Steer)
            // a round to follow, and a person's start or close of a session, are no messages (ADR 0072)
            && !matches!(
                r.payload,
                crate::OutboxPayload::Observe { .. }
                    | crate::OutboxPayload::SessionStart { .. }
                    | crate::OutboxPayload::SessionClose { .. }
            )
            && r.sent_at.is_none()
    }) {
        let skippable = match row.status {
            OutboxStatus::Pending => true,
            OutboxStatus::Inflight => row.lease_until.is_some_and(|until| until < now),
            OutboxStatus::Delivered | OutboxStatus::Dead | OutboxStatus::Skipped => false,
        };
        if skippable {
            row.status = OutboxStatus::Skipped;
            row.lease_owner = None;
            row.lease_until = None;
            n += 1;
        }
    }
    n
}

/// Appends the commit's events, sets state and version, inserts outbox rows and applies the
/// binding. The caller has already checked the version and the idempotency keys.
fn write_commit(
    inner: &mut Inner,
    thread: ThreadId,
    commit: Commit,
) -> Option<(ThreadRecord, Vec<Event>)> {
    let entry = inner.threads.get_mut(&thread)?;
    // The usage ledger is written in the step that appends the events (ADR 0065). First what it has
    // not been through: events a build without the ledger appended, or none at all in steady state.
    let owner = entry.record.owner.clone();
    let behind = entry.counted_through();
    // the log is contiguous from seq 1, so the events above `behind` are those after that many
    inner.ledger.fold(
        &owner,
        entry
            .events
            .iter()
            .skip(usize::try_from(behind).unwrap_or(0))
            .map(|s| &s.event),
        behind,
    );
    let mut stored = Vec::with_capacity(commit.events.len());
    for new in commit.events {
        entry.record.last_seq += 1;
        let event = Event {
            seq: entry.record.last_seq,
            thread_id: thread,
            at: new.at,
            actor: new.actor,
            body: new.body,
        };
        entry.events.push(StoredEvent {
            event: event.clone(),
            key: new.idempotency_key,
        });
        if let Some(change) = usage_change(&owner, &event) {
            inner.ledger.apply(&change);
        }
        stored.push(event);
    }
    entry.usage_through = entry.record.last_seq;
    // The search index: what it is behind is caught up at most COMMIT_CATCH_UP_EVENTS events at a time,
    // the commit's own events are always indexed, and the watermark never skips a range.
    if entry.search_fold != search::FOLD_VERSION {
        entry.search_fold = search::FOLD_VERSION;
        entry.search_through = 0;
        entry.search_ahead.clear();
    }
    let before = entry.record.last_seq - i64::try_from(stored.len()).unwrap_or(0);
    let reached = before.min(entry.search_through + search::COMMIT_CATCH_UP_EVENTS);
    let reached = reached.max(entry.search_through);
    if reached >= before {
        entry.search_through = entry.record.last_seq;
        entry.search_ahead.clear();
    } else {
        entry.search_through = reached;
        entry.search_ahead.retain(|seq| *seq > reached);
        entry
            .search_ahead
            .extend(before + 1..=entry.record.last_seq);
    }
    entry.record.state = commit.new_state;
    if let Some(job) = commit.job {
        entry.record.job = job;
    }
    if let Some(title) = commit.title {
        entry.record.title = title;
    }
    if let Some(description) = commit.description {
        entry.record.description = Some(description).filter(|d| !d.is_empty());
    }
    match commit.sharing {
        Some(SharingChange::Set { level, nonce }) => {
            entry.record.share = Some(ThreadShare {
                level,
                nonce,
                shared_at: commit.now,
            });
        }
        Some(SharingChange::Clear) => entry.record.share = None,
        None => {}
    }
    entry.record.version += 1;
    entry.record.updated_at = commit.now;
    if let Some(update) = &commit.binding {
        apply_binding(&mut entry.binding, update);
    }
    let record = entry.record.clone();
    for key in commit.watches {
        inner
            .watches
            .entry(key.as_str().to_owned())
            .or_insert(thread);
        // The same step re-arms what arrived before the watch existed.
        for row in inner.inbox.iter_mut().filter(|r| {
            r.status == InboxStatus::Parked && r.correlation.as_deref() == Some(key.as_str())
        }) {
            row.status = InboxStatus::Pending;
            row.available_at = commit.now;
            row.parked_at = None;
            // Parking was a wait, not a failure: the claims so far do not count.
            row.refunded = row.attempts;
        }
    }
    for timer in commit.timers {
        let key = timer.idempotency_key(thread);
        if inner
            .inbox
            .iter()
            .any(|r| r.source == TIMER_SOURCE && r.idempotency_key == key)
        {
            continue;
        }
        inner.inbox.push(new_row(
            NewInbox {
                id: timer.id,
                source: TIMER_SOURCE.to_owned(),
                idempotency_key: key,
                payload: timer.payload(thread),
                correlation: None,
            },
            timer.due(commit.now),
            commit.now,
        ));
    }
    if let Some(lease) = &commit.inbox
        && let Some(row) = held_inbox(inner, lease)
    {
        row.status = InboxStatus::Applied;
        row.lease_owner = None;
        row.lease_until = None;
    }
    if let (Some(lease), Some(outcome)) = (&commit.lease, commit.finishes_outbox.clone())
        && let Some(row) = leased(inner, lease)
    {
        finish_row(row, outcome);
    }
    // The abandoned job's unsent delegations are finished before this commit's own rows exist,
    // in the same step (ADR 0036).
    if commit.skip_unsent_delegates {
        skip_unsent(inner, thread, commit.now);
    }
    for row in commit.outbox {
        inner.outbox.push(OutboxItem {
            id: row.id,
            thread_id: thread,
            kind: row.payload.kind(),
            payload: row.payload,
            status: OutboxStatus::Pending,
            attempts: 0,
            refunded: 0,
            sent_at: None,
            task_id: None,
            next_attempt_at: commit.now,
            lease_owner: None,
            lease_until: None,
            last_error: None,
            created_at: commit.now,
        });
    }
    Some((record, stored))
}

/// Whether `lease` is the current claim of `row`.
fn holds(row: &OutboxItem, lease: &Lease) -> bool {
    row.id == lease.id
        && row.status == OutboxStatus::Inflight
        && row.lease_owner.as_deref() == Some(lease.owner.as_str())
        && row.attempts == lease.attempt
}

/// Whether `lease` is the current claim of `row`.
fn inbox_holds(row: &InboxItem, lease: &InboxLease) -> bool {
    row.id == lease.id
        && row.status == InboxStatus::Inflight
        && row.lease_owner.as_deref() == Some(lease.owner.as_str())
        && row.attempts == lease.attempt
}

fn held_inbox<'a>(inner: &'a mut Inner, lease: &InboxLease) -> Option<&'a mut InboxItem> {
    inner.inbox.iter_mut().find(|r| inbox_holds(r, lease))
}

/// A new `pending` row, due at `available_at`.
fn new_row(new: NewInbox, available_at: Timestamp, now: Timestamp) -> InboxItem {
    InboxItem {
        id: new.id,
        source: new.source,
        idempotency_key: new.idempotency_key,
        kind: new.payload.kind().to_owned(),
        payload: serde_json::to_value(&new.payload).unwrap_or(serde_json::Value::Null),
        correlation: new.correlation,
        status: InboxStatus::Pending,
        available_at,
        attempts: 0,
        refunded: 0,
        lease_owner: None,
        lease_until: None,
        parked_at: None,
        last_error: None,
        created_at: now,
    }
}

/// Ends a claimed row as `outcome` and lets go of the claim.
fn finish_row(r: &mut OutboxItem, outcome: OutboxFinal) {
    match outcome {
        OutboxFinal::Delivered => r.status = OutboxStatus::Delivered,
        OutboxFinal::Dead { error } => {
            r.status = OutboxStatus::Dead;
            r.last_error = Some(error);
        }
        OutboxFinal::Skipped => r.status = OutboxStatus::Skipped,
    }
    r.lease_owner = None;
    r.lease_until = None;
}

fn leased<'a>(inner: &'a mut Inner, lease: &Lease) -> Option<&'a mut OutboxItem> {
    inner.outbox.iter_mut().find(|r| holds(r, lease))
}

/// Inserts the thread `new` and writes its first commit; for a fork, after the parent's events up
/// to the cut have been copied in.
fn insert_thread(
    inner: &mut Inner,
    new: NewThreadRecord,
    fork: Option<ForkOrigin>,
    first: Commit,
    child: bool,
) -> Result<(ThreadRecord, Vec<Event>), StoreError> {
    // only `open_child_thread` makes a child
    if new.child_of.is_some() && !child {
        return Err(StoreError::Refused("child_of"));
    }
    // A thread that does not exist yet has no inbox row to be applied.
    let first = Commit {
        inbox: None,
        finishes_outbox: None,
        title: None,
        description: None,
        // A new thread, a fork included, is private: its share is nobody's but its own.
        sharing: None,
        skip_unsent_delegates: false,
        ..first
    };
    if inner.threads.contains_key(&new.id) {
        return Err(StoreError::corrupt("thread id already exists"));
    }
    let copied: Vec<StoredEvent> = match fork {
        None => Vec::new(),
        Some(origin) => {
            let parent = inner
                .threads
                .get(&origin.parent)
                .filter(|e| e.record.owner == new.owner)
                .ok_or(StoreError::NotFound)?;
            if parent.record.last_seq < origin.cut || origin.cut < 0 {
                return Err(StoreError::corrupt("the cut is beyond the parent's log"));
            }
            parent
                .events
                .iter()
                .filter(|s| s.event.seq <= origin.cut)
                .map(|s| StoredEvent {
                    event: Event {
                        thread_id: new.id,
                        ..s.event.clone()
                    },
                    key: None,
                })
                .collect()
        }
    };
    if let Some(parent) = new.rail_parent {
        let top_level = inner
            .threads
            .get(&parent)
            .is_some_and(|e| e.record.owner == new.owner && e.record.rail_parent.is_none());
        if !top_level {
            return Err(StoreError::corrupt(
                "a thread is nested under a top-level thread of its owner's",
            ));
        }
    }
    let hidden = fork.is_some_and(|o| o.kind == ForkKind::Edit);
    let rail_rank = if new.rail_parent.is_some() || hidden {
        // a row the list does not rank: it takes the rank of the first, and burns no key
        lowest_rank(inner, &new.owner, None).unwrap_or_else(|| "i".to_owned())
    } else {
        new_rank(inner, &new.owner, new.id, Place::Top)?
    };
    let record = ThreadRecord {
        id: new.id,
        owner: new.owner,
        title: new.title,
        description: new.description.filter(|d| !d.is_empty()),
        target: new.target.clone(),
        state: first.new_state,
        job: Job::default(),
        version: 1,
        forked_from: fork.map(|o| ForkedFrom {
            thread_id: Some(o.parent),
            seq: o.cut,
            kind: o.kind,
        }),
        share: None,
        pinned_at: None,
        archived_at: None,
        rail_parent: new.rail_parent,
        child_of: new.child_of.clone(),
        rail_rank,
        last_seq: fork.map_or(0, |o| o.cut),
        created_at: new.now,
        updated_at: new.now,
    };
    let binding = AgentBinding {
        thread_id: new.id,
        agent_id: new.target.agent_id,
        context_id: new.context_id,
        task_id: None,
        task_state: None,
        revision: None,
    };
    inner.threads.insert(
        new.id,
        ThreadEntry {
            record,
            events: copied,
            binding,
            // the events a fork copied were counted in its parent
            usage_through: fork.map_or(0, |o| o.cut),
            search_through: 0,
            search_fold: search::FOLD_VERSION,
            search_ahead: std::collections::BTreeSet::new(),
            pick: orch_core::ModelPick::default(),
        },
    );
    let (mut record, events) =
        write_commit(inner, new.id, first).ok_or_else(|| StoreError::corrupt("thread vanished"))?;
    // Creation is version 1 whatever the first commit wrote.
    if let Some(entry) = inner.threads.get_mut(&new.id) {
        entry.record.version = 1;
    }
    record.version = 1;
    Ok((record, events))
}

/// [`ThreadStore::open_child_thread`] on the data.
fn open_child(
    inner: &mut Inner,
    new: NewThreadRecord,
    first: Commit,
) -> Result<ChildThread, StoreError> {
    let of = new
        .child_of
        .clone()
        .filter(|of| of.thread != new.id)
        .ok_or(StoreError::Refused("child_of"))?;
    if !(1..=crate::MAX_CHILD_SESSION_CHARS).contains(&of.session.chars().count()) {
        return Err(StoreError::Refused("child_session"));
    }
    let parent = inner
        .threads
        .get(&of.thread)
        .filter(|e| e.record.owner == new.owner)
        .ok_or(StoreError::NotFound)?;
    if parent.record.child_of.is_some() {
        return Err(StoreError::Refused("nested_child"));
    }
    if let Some(found) = inner
        .threads
        .values()
        .find(|e| e.record.child_of.as_ref() == Some(&of))
    {
        return Ok(ChildThread::Existing(found.record.clone()));
    }
    let (thread, events) = insert_thread(inner, new, None, first, true)?;
    Ok(ChildThread::Created { thread, events })
}

/// The owner's top-level rows, whatever they are (hidden ones too), as ranks are kept for all.
fn roots<'a>(inner: &'a Inner, owner: &'a UserId) -> impl Iterator<Item = &'a ThreadRecord> {
    inner
        .threads
        .values()
        .map(|e| &e.record)
        .filter(move |r| &r.owner == owner && r.rail_parent.is_none())
}

/// The lowest rank of the owner's top-level rows, leaving `except` out.
fn lowest_rank(inner: &Inner, owner: &UserId, except: Option<ThreadId>) -> Option<String> {
    roots(inner, owner)
        .filter(|r| Some(r.id) != except)
        .map(|r| &r.rail_rank)
        .min_by(|a, b| a.as_bytes().cmp(b.as_bytes()))
        .cloned()
}

/// Order of two rows of one section: by rank, ties newest first.
fn by_rank(a: &ThreadRecord, b: &ThreadRecord) -> std::cmp::Ordering {
    a.rail_rank
        .as_bytes()
        .cmp(b.rail_rank.as_bytes())
        .then_with(|| b.id.cmp(&a.id))
}

fn is_edit(r: &ThreadRecord) -> bool {
    r.forked_from.is_some_and(|f| f.kind == ForkKind::Edit)
}

/// The rows of one section of the owner's list in order: top-level, listed, not archived, pinned
/// or not as asked. `except` is the row being moved, which is nobody's neighbour.
fn section<'a>(
    inner: &'a Inner,
    owner: &'a UserId,
    pinned: bool,
    except: Option<ThreadId>,
) -> Vec<&'a ThreadRecord> {
    let mut rows: Vec<&ThreadRecord> = roots(inner, owner)
        .filter(|r| {
            !is_edit(r)
                && r.archived_at.is_none()
                && r.pinned_at.is_some() == pinned
                && Some(r.id) != except
        })
        .collect();
    rows.sort_by(|a, b| by_rank(a, b));
    rows
}

/// Writes the owner's top-level ranks again, evenly spread, in the order they have now.
fn respread(inner: &mut Inner, owner: &UserId) {
    let mut rows: Vec<(String, ThreadId)> = roots(inner, owner)
        .map(|r| (r.rail_rank.clone(), r.id))
        .collect();
    rows.sort_by(|a, b| {
        a.0.as_bytes()
            .cmp(b.0.as_bytes())
            .then_with(|| b.1.cmp(&a.1))
    });
    for ((_, id), rank) in rows.iter().zip(spread(rows.len())) {
        if let Some(entry) = inner.threads.get_mut(id) {
            entry.record.rail_rank = rank;
        }
    }
}

/// The key of the slot `place` names for `moving` among the owner's rows. Where no key fits (two
/// neighbours of one rank, or the cap), the owner's ranks are re-spread first.
fn new_rank(
    inner: &mut Inner,
    owner: &UserId,
    moving: ThreadId,
    place: Place,
) -> Result<String, StoreError> {
    for attempt in 0..2 {
        let (lower, upper) = match place {
            Place::Top => (None, lowest_rank(inner, owner, Some(moving))),
            Place::Before(anchor) | Place::After(anchor) => {
                let pinned = inner
                    .threads
                    .get(&anchor)
                    .is_some_and(|e| e.record.pinned_at.is_some());
                let rows = section(inner, owner, pinned, Some(moving));
                let at = rows
                    .iter()
                    .position(|r| r.id == anchor)
                    .ok_or(StoreError::Refused("bad_anchor"))?;
                let rank =
                    |i: Option<usize>| i.and_then(|i| rows.get(i)).map(|r| r.rail_rank.clone());
                if matches!(place, Place::Before(_)) {
                    (rank(at.checked_sub(1)), rank(Some(at)))
                } else {
                    (rank(Some(at)), rank(Some(at + 1)))
                }
            }
        };
        match between(lower.as_deref(), upper.as_deref()) {
            Ok(key) => return Ok(key),
            Err(RankError::Order | RankError::TooLong) if attempt == 0 => respread(inner, owner),
            Err(e) => return Err(StoreError::corrupt(e.to_string())),
        }
    }
    Err(StoreError::corrupt("no rank fits after a re-spread"))
}

/// [`ThreadStore::arrange_thread`] on the data.
fn arrange(
    inner: &mut Inner,
    owner: &UserId,
    id: ThreadId,
    change: Arrangement,
    now: Timestamp,
) -> Result<ThreadRecord, StoreError> {
    let rec = inner
        .threads
        .get(&id)
        .filter(|e| &e.record.owner == owner)
        .map(|e| e.record.clone())
        .ok_or(StoreError::NotFound)?;
    let nested = rec.rail_parent.is_some();
    let unnest = change.unnest && nested;
    if nested && !unnest && (change.pinned == Some(true) || change.place.is_some()) {
        return Err(StoreError::Refused("nested_row"));
    }
    if let Some(Place::Before(a) | Place::After(a)) = change.place {
        let usable = a != id
            && inner.threads.get(&a).is_some_and(|e| {
                &e.record.owner == owner
                    && e.record.rail_parent.is_none()
                    && e.record.archived_at.is_none()
                    && !is_edit(&e.record)
            });
        if !usable {
            return Err(StoreError::Refused("bad_anchor"));
        }
    }
    let want_pinned = change.pinned.unwrap_or(rec.pinned_at.is_some());
    let want_archived = change.archived.unwrap_or(rec.archived_at.is_some());
    let pin_changed = want_pinned != rec.pinned_at.is_some();
    let archive_changed = want_archived != rec.archived_at.is_some();

    // Where the row goes: nowhere new (`None`), or a slot.
    let in_place = !pin_changed && !unnest;
    let slot = match change.place {
        Some(place) if !(in_place && already_there(inner, owner, &rec, place)) => Some(place),
        Some(_) => None,
        None if pin_changed => Some(Place::Top),
        None if unnest => Some(after_block(inner, owner, &rec)),
        None => None,
    };
    if slot.is_none() && !archive_changed && !pin_changed && !unnest {
        return Ok(rec);
    }
    let rail_rank = match slot {
        Some(place) => Some(new_rank(inner, owner, id, place)?),
        None => None,
    };
    let entry = inner.threads.get_mut(&id).ok_or(StoreError::NotFound)?;
    if pin_changed {
        entry.record.pinned_at = want_pinned.then_some(now);
    }
    if archive_changed {
        entry.record.archived_at = want_archived.then_some(now);
    }
    if unnest {
        entry.record.rail_parent = None;
    }
    if let Some(rank) = rail_rank {
        entry.record.rail_rank = rank;
    }
    Ok(entry.record.clone())
}

/// Whether `rec` is already where `place` puts it, in its own section.
fn already_there(inner: &Inner, owner: &UserId, rec: &ThreadRecord, place: Place) -> bool {
    if rec.rail_parent.is_some() || rec.archived_at.is_some() {
        return false;
    }
    let rows = section(inner, owner, rec.pinned_at.is_some(), None);
    let at = |id: ThreadId| rows.iter().position(|r| r.id == id);
    let Some(mine) = at(rec.id) else {
        return false;
    };
    match place {
        Place::Top => mine == 0,
        Place::Before(a) => at(a).is_some_and(|a| mine + 1 == a),
        Place::After(a) => at(a).is_some_and(|a| mine == a + 1),
    }
}

/// Where an ejected row goes: right after the block it left, unless that block is pinned or
/// archived, which the row is not: then on top of the unpinned ones.
fn after_block(inner: &Inner, owner: &UserId, rec: &ThreadRecord) -> Place {
    rec.rail_parent
        .and_then(|p| inner.threads.get(&p))
        .filter(|e| {
            &e.record.owner == owner
                && e.record.pinned_at.is_none()
                && e.record.archived_at.is_none()
                && !is_edit(&e.record)
        })
        .map_or(Place::Top, |e| Place::After(e.record.id))
}

/// [`ThreadStore::delete_threads`] on the data.
fn delete(
    inner: &mut Inner,
    owner: &UserId,
    threads: &[(ThreadId, i64)],
    now: Timestamp,
) -> Result<(), StoreError> {
    let doomed: HashSet<ThreadId> = threads.iter().map(|(id, _)| *id).collect();
    for (id, version) in threads {
        let entry = inner
            .threads
            .get(id)
            .filter(|e| &e.record.owner == owner)
            .ok_or(StoreError::NotFound)?;
        if entry.record.version != *version {
            return Err(StoreError::VersionConflict);
        }
    }
    // A thread made by an edit from one that goes is one the caller did not look at: it would be
    // left with nothing it was cut from, hidden from the list and out of the person's reach.
    let orphaned_edit = inner.threads.values().any(|e| {
        !doomed.contains(&e.record.id)
            && e.record.forked_from.is_some_and(|f| {
                f.kind == ForkKind::Edit && f.thread_id.is_some_and(|p| doomed.contains(&p))
            })
    });
    if orphaned_edit {
        return Err(StoreError::VersionConflict);
    }
    // so is a child of one that goes: the caller names the sessions it erases with their parent
    let orphaned_child = inner.threads.values().any(|e| {
        !doomed.contains(&e.record.id)
            && e.record
                .child_of
                .as_ref()
                .is_some_and(|c| doomed.contains(&c.thread))
    });
    if orphaned_child {
        return Err(StoreError::VersionConflict);
    }
    // The threads nested under one that goes take its place, in their order (newest first, as the
    // rank ties are broken): the rank, the pin and the archive of what they were nested under.
    let places: HashMap<ThreadId, (String, Option<Timestamp>, Option<Timestamp>)> = doomed
        .iter()
        .filter_map(|id| inner.threads.get(id))
        .map(|e| {
            (
                e.record.id,
                (
                    e.record.rail_rank.clone(),
                    e.record.pinned_at,
                    e.record.archived_at,
                ),
            )
        })
        .collect();
    for entry in inner.threads.values_mut() {
        if doomed.contains(&entry.record.id) {
            continue;
        }
        let record = &mut entry.record;
        if let Some((rank, pinned, archived)) = record.rail_parent.and_then(|p| places.get(&p)) {
            record.rail_parent = None;
            record.rail_rank.clone_from(rank);
            record.pinned_at = *pinned;
            record.archived_at = record.archived_at.or(*archived);
        }
        // ON DELETE SET NULL: a fork stands alone
        if let Some(from) = record.forked_from.as_mut()
            && from.thread_id.is_some_and(|p| doomed.contains(&p))
        {
            from.thread_id = None;
        }
    }
    let named_in = |payload: &serde_json::Value| {
        payload
            .get("thread")
            .and_then(serde_json::Value::as_str)
            .and_then(|t| t.parse::<uuid::Uuid>().ok())
            .is_some_and(|t| doomed.contains(&ThreadId(t)))
    };
    inner
        .inbox
        .retain(|r| !(r.source == TIMER_SOURCE && named_in(&r.payload)));
    inner.outbox.retain(|r| !doomed.contains(&r.thread_id));
    inner.watches.retain(|_, t| !doomed.contains(t));
    // The usage of the threads that go stays, naming no thread (ADR 0065).
    let named: Vec<UsageTaskKey> = inner
        .ledger
        .rows
        .keys()
        .filter(|k| doomed.contains(&k.thread))
        .cloned()
        .collect();
    for key in named {
        if let Some(row) = inner.ledger.rows.remove(&key) {
            inner.ledger.erased.push(row);
        }
    }
    for id in threads.iter().map(|(id, _)| id).collect::<HashSet<_>>() {
        inner.threads.remove(id);
        if !inner.purges.iter().any(|p| p.thread == *id) {
            inner.purges.push(Purge {
                thread: *id,
                deleted_at: now,
                attempts: 0,
                lease_owner: None,
                lease_until: None,
            });
        }
    }
    Ok(())
}

/// The rows of `listing`, flat: the newest first, a row at a time.
fn list_recent(inner: &Inner, owner: &UserId, listing: &ThreadListing) -> Vec<ThreadRecord> {
    let mut all: Vec<&ThreadRecord> = inner
        .threads
        .values()
        .map(|e| &e.record)
        .filter(|r| &r.owner == owner)
        .filter(|r| listing.include_edits || !is_edit(r))
        .filter(|r| match listing.archived {
            ArchivedFilter::Exclude => r.archived_at.is_none(),
            ArchivedFilter::Only => r.archived_at.is_some(),
            ArchivedFilter::Include => true,
        })
        .filter(|r| listing.before.is_none_or(|b| r.id < b))
        .collect();
    all.sort_by_key(|a| std::cmp::Reverse(a.id));
    all.into_iter()
        .take(listing.limit as usize)
        .cloned()
        .collect()
}

/// The owner's list in their own order: pages of top-level rows, each with its children.
fn list_rail(inner: &Inner, owner: &UserId, listing: &ThreadListing) -> Vec<ThreadRecord> {
    let section_of = |r: &ThreadRecord| match (r.archived_at, r.pinned_at) {
        (Some(_), _) => 2,
        (None, Some(_)) => 0,
        (None, None) => 1,
    };
    let order = |a: &&ThreadRecord, b: &&ThreadRecord| {
        let (sa, sb) = (section_of(a), section_of(b));
        sa.cmp(&sb).then_with(|| {
            if sa < 2 {
                by_rank(a, b)
            } else {
                b.archived_at
                    .cmp(&a.archived_at)
                    .then_with(|| b.id.cmp(&a.id))
            }
        })
    };
    let mine: Vec<&ThreadRecord> = inner
        .threads
        .values()
        .map(|e| &e.record)
        .filter(|r| &r.owner == owner)
        .filter(|r| listing.include_edits || !is_edit(r))
        .collect();
    let archived_root = |id: ThreadId| {
        inner
            .threads
            .get(&id)
            .is_some_and(|e| e.record.archived_at.is_some())
    };
    let mut units: Vec<&ThreadRecord> = mine
        .iter()
        .copied()
        .filter(|r| match listing.archived {
            ArchivedFilter::Exclude => r.rail_parent.is_none() && r.archived_at.is_none(),
            ArchivedFilter::Include => r.rail_parent.is_none(),
            ArchivedFilter::Only => {
                r.archived_at.is_some() && r.rail_parent.is_none_or(|p| !archived_root(p))
            }
        })
        .collect();
    units.sort_by(order);
    let start = match listing.before {
        None => 0,
        Some(cursor) => match units.iter().position(|r| r.id == cursor) {
            Some(at) => at + 1,
            None => return Vec::new(),
        },
    };
    let mut out = Vec::new();
    for unit in units.into_iter().skip(start).take(listing.limit as usize) {
        out.push(unit.clone());
        let mut children: Vec<&ThreadRecord> = mine
            .iter()
            .copied()
            .filter(|r| r.rail_parent == Some(unit.id))
            .filter(|r| listing.archived != ArchivedFilter::Exclude || r.archived_at.is_none())
            .collect();
        children.sort_by_key(|a| std::cmp::Reverse(a.id));
        out.extend(children.into_iter().cloned());
    }
    out
}

/// The positions in `inner.outbox` of the rows [`ThreadStore::claim_outbox`] takes, at most
/// `limit`, in the order `order` chooses them. Nothing is changed: the rows that may be claimed are
/// read from the outbox as it stands, which is also what the Postgres statement does.
fn choose(inner: &Inner, now: Timestamp, limit: usize, order: ClaimOrder) -> Vec<usize> {
    let candidates = (0..inner.outbox.len()).filter(|&i| claimable(inner, i, now));
    match order {
        ClaimOrder::Fifo => candidates.take(limit).collect(),
        ClaimOrder::Fair => {
            // the row's person is the owner of its thread
            let owner_of = |i: usize| {
                inner
                    .threads
                    .get(&inner.outbox[i].thread_id)
                    .map(|e| &e.record.owner)
            };
            let mut running: HashMap<Option<&UserId>, u64> = HashMap::new();
            for (i, row) in inner.outbox.iter().enumerate() {
                if row.status == OutboxStatus::Inflight && row.lease_until.is_some_and(|u| u > now)
                {
                    *running.entry(owner_of(i)).or_default() += 1;
                }
            }
            // a person's candidates are ranked by `next_attempt_at`, then by position (ANR-1175):
            // a wait or a retry moves it forward, a claim never does
            let mut ordered: Vec<usize> = candidates.collect();
            ordered.sort_by_key(|&i| (inner.outbox[i].next_attempt_at, i));
            let mut rank: HashMap<Option<&UserId>, u64> = HashMap::new();
            let mut keyed: Vec<(u64, usize)> = ordered
                .into_iter()
                .map(|i| {
                    if inner.outbox[i].kind == OutboxKind::Cancel {
                        return (0, i);
                    }
                    let person = owner_of(i);
                    let rank = rank.entry(person).or_default();
                    *rank += 1;
                    (running.get(&person).copied().unwrap_or(0) + *rank, i)
                })
                .collect();
            // equal loads: the older row, which is the lower position
            keyed.sort_unstable();
            keyed.into_iter().take(limit).map(|(_, i)| i).collect()
        }
    }
}

/// Whether row `i` is due at `now` and the per-thread rule lets it be claimed.
fn claimable(inner: &Inner, i: usize, now: Timestamp) -> bool {
    let row = &inner.outbox[i];
    let due = match row.status {
        OutboxStatus::Pending => row.next_attempt_at <= now,
        OutboxStatus::Inflight => row.lease_until.is_some_and(|until| until <= now),
        OutboxStatus::Delivered | OutboxStatus::Dead | OutboxStatus::Skipped => false,
    };
    due && match row.kind {
        OutboxKind::Cancel
        | OutboxKind::Verify
        | OutboxKind::Ask
        | OutboxKind::Title
        | OutboxKind::Description
        | OutboxKind::Suggestions => true,
        // one lane for delegations and one for steers: a steer is for the turn the open
        // delegation is running, so it never waits behind it (ADR 0036)
        OutboxKind::Delegate | OutboxKind::Steer => !inner.outbox[..i].iter().any(|older| {
            older.thread_id == row.thread_id && older.kind == row.kind && older.status.is_open()
        }),
    }
}

impl ThreadStore for MemoryStore {
    async fn ping(&self) -> Result<(), StoreError> {
        Ok(())
    }

    async fn create_thread(
        &self,
        new: NewThreadRecord,
        first: Commit,
    ) -> Result<(ThreadRecord, Vec<Event>), StoreError> {
        self.inner.with(|inner| {
            if let Some(fault) = inner.create_faults.pop_front() {
                return Err(fault);
            }
            insert_thread(inner, new, None, first, false)
        })
    }

    async fn fork_thread(
        &self,
        new: NewThreadRecord,
        origin: ForkOrigin,
        first: Commit,
    ) -> Result<(ThreadRecord, Vec<Event>), StoreError> {
        self.inner.with(|inner| {
            if let Some(fault) = inner.create_faults.pop_front() {
                return Err(fault);
            }
            insert_thread(inner, new, Some(origin), first, false)
        })
    }

    async fn open_child_thread(
        &self,
        new: NewThreadRecord,
        first: Commit,
    ) -> Result<ChildThread, StoreError> {
        self.inner.with(|inner| {
            if let Some(fault) = inner.create_faults.pop_front() {
                return Err(fault);
            }
            open_child(inner, new, first)
        })
    }

    async fn child_threads(
        &self,
        owner: &UserId,
        parent: ThreadId,
    ) -> Result<Vec<ThreadRecord>, StoreError> {
        self.inner.with(|inner| {
            let mut children: Vec<&ThreadRecord> = inner
                .threads
                .values()
                .map(|e| &e.record)
                .filter(|r| {
                    &r.owner == owner && r.child_of.as_ref().is_some_and(|c| c.thread == parent)
                })
                .collect();
            children.sort_by_key(|r| (r.created_at, r.id));
            Ok(children.into_iter().take(1000).cloned().collect())
        })
    }

    async fn thread_by_share_nonce(
        &self,
        nonce: &[u8; NONCE_LEN],
    ) -> Result<Option<ThreadRecord>, StoreError> {
        self.inner.with(|inner| {
            Ok(inner
                .threads
                .values()
                .find(|e| {
                    e.record
                        .share
                        .as_ref()
                        .is_some_and(|s| s.nonce.as_bytes() == nonce)
                })
                .map(|e| e.record.clone()))
        })
    }

    async fn fork_family(
        &self,
        owner: &UserId,
        thread: ThreadId,
    ) -> Result<Vec<ForkNode>, StoreError> {
        self.inner.with(|inner| {
            let mine = |id: &ThreadId| inner.threads.get(id).filter(|e| &e.record.owner == owner);
            // A link to follow: an edit whose parent still exists.
            let edit_parent = |e: &ThreadEntry| {
                e.record
                    .forked_from
                    .filter(|f| f.kind == ForkKind::Edit)
                    .and_then(|f| f.thread_id.filter(|p| mine(p).is_some()))
            };
            let Some(mut root) = mine(&thread) else {
                return Ok(Vec::new());
            };
            for _ in 0..inner.threads.len() {
                match edit_parent(root).and_then(|p| mine(&p)) {
                    Some(parent) => root = parent,
                    None => break,
                }
            }
            let mut family = vec![root.record.id];
            let mut next = 0;
            while next < family.len() {
                let parent = family[next];
                next += 1;
                for e in inner.threads.values() {
                    if &e.record.owner == owner
                        && edit_parent(e) == Some(parent)
                        && !family.contains(&e.record.id)
                    {
                        family.push(e.record.id);
                    }
                }
            }
            let mut nodes: Vec<ForkNode> = family
                .iter()
                .filter_map(mine)
                .map(|e| ForkNode {
                    id: e.record.id,
                    link: edit_parent(e)
                        .zip(e.record.forked_from)
                        .map(|(parent, from)| {
                            let message = e
                                .events
                                .iter()
                                .map(|s| &s.event)
                                .find(|ev| ev.seq > from.seq && ev.kind() == EventKind::UserMessage)
                                .map_or(from.seq + 2, |ev| ev.seq);
                            EditLink {
                                parent,
                                cut: from.seq,
                                message,
                            }
                        }),
                    created: e.record.created_at,
                })
                .collect();
            nodes.sort_by_key(|n| (n.created, n.id));
            nodes.truncate(1000);
            Ok(nodes)
        })
    }

    async fn get_thread(
        &self,
        owner: Option<&UserId>,
        id: ThreadId,
    ) -> Result<Option<ThreadRecord>, StoreError> {
        self.inner.with(|inner| {
            Ok(inner
                .threads
                .get(&id)
                .filter(|e| owner.is_none_or(|o| &e.record.owner == o))
                .map(|e| e.record.clone()))
        })
    }

    async fn list_threads(
        &self,
        owner: &UserId,
        listing: ThreadListing,
    ) -> Result<Vec<ThreadRecord>, StoreError> {
        self.inner.with(|inner| {
            if listing.order == ListOrder::Recent
                && let Some(cursor) = listing.before
                && inner
                    .threads
                    .get(&cursor)
                    .is_none_or(|e| &e.record.owner != owner)
            {
                return Ok(Vec::new());
            }
            Ok(match listing.order {
                ListOrder::Recent => list_recent(inner, owner, &listing),
                ListOrder::Rail => list_rail(inner, owner, &listing),
            })
        })
    }

    async fn arrange_thread(
        &self,
        owner: &UserId,
        id: ThreadId,
        change: Arrangement,
        now: Timestamp,
    ) -> Result<ThreadRecord, StoreError> {
        self.inner
            .with(|inner| arrange(inner, owner, id, change, now))
    }

    async fn delete_threads(
        &self,
        owner: &UserId,
        threads: &[(ThreadId, i64)],
        now: Timestamp,
    ) -> Result<(), StoreError> {
        self.inner.with(|inner| delete(inner, owner, threads, now))
    }

    async fn claim_purges(
        &self,
        owner: &str,
        limit: u32,
        lease: Duration,
        now: Timestamp,
    ) -> Result<Vec<ThreadId>, StoreError> {
        self.inner.with(|inner| {
            let mut due: Vec<&mut Purge> = inner
                .purges
                .iter_mut()
                .filter(|p| p.lease_until.is_none_or(|until| until <= now))
                .collect();
            due.sort_by_key(|p| (p.deleted_at, p.thread));
            let mut claimed = Vec::new();
            for purge in due.into_iter().take(limit as usize) {
                purge.lease_owner = Some(owner.to_owned());
                purge.lease_until = Some(add(now, lease));
                purge.attempts += 1;
                claimed.push(purge.thread);
            }
            Ok(claimed)
        })
    }

    async fn finish_purge(&self, thread: ThreadId) -> Result<(), StoreError> {
        self.inner
            .with(|state| state.purges.retain(|p| p.thread != thread));
        Ok(())
    }

    async fn purges_pending(&self) -> Result<u64, StoreError> {
        Ok(self.inner.with(|state| state.purges.len()) as u64)
    }

    async fn idle_threads(
        &self,
        before: Timestamp,
        after: Option<(Timestamp, ThreadId)>,
        limit: u32,
    ) -> Result<Vec<IdleThread>, StoreError> {
        self.inner.with(|inner| {
            let mut idle: Vec<IdleThread> = inner
                .threads
                .values()
                .map(|t| &t.record)
                .filter(|r| {
                    r.child_of.is_none()
                        && !matches!(
                            r.state,
                            ThreadState::Queued | ThreadState::Working | ThreadState::Verifying
                        )
                        && r.updated_at < before
                        && after.is_none_or(|(at, id)| (r.updated_at, r.id) > (at, id))
                })
                .map(|r| IdleThread {
                    id: r.id,
                    owner: r.owner.clone(),
                    updated_at: r.updated_at,
                })
                .collect();
            idle.sort_by_key(|t| (t.updated_at, t.id));
            idle.truncate(limit as usize);
            Ok(idle)
        })
    }

    async fn admit_create_thread(
        &self,
        limit: u32,
        new: NewThreadRecord,
        first: Commit,
    ) -> Result<Admission, StoreError> {
        // One step per person: the same admission lock `admit_commit` takes, then the create, so a
        // second first message of the same person counts this job.
        let _admission = self.admission.lock().await;
        let owner = new.owner.clone();
        let running = self.inner.with(|inner| {
            let open = inner.outbox.iter().filter(|row| {
                row.kind == OutboxKind::Delegate
                    && matches!(row.status, OutboxStatus::Pending | OutboxStatus::Inflight)
                    && inner
                        .threads
                        .get(&row.thread_id)
                        .is_some_and(|e| e.record.owner == owner)
            });
            u32::try_from(open.count()).unwrap_or(u32::MAX)
        });
        if running >= limit {
            return Ok(Admission::NoRoom { running });
        }
        self.create_thread(new, first)
            .await
            .map(|(thread, events)| Admission::Admitted(CommitOutcome::Applied { thread, events }))
    }

    async fn commit(
        &self,
        thread: ThreadId,
        expected_version: i64,
        commit: Commit,
    ) -> Result<CommitOutcome, StoreError> {
        let interloper = self.inner.with(|state| state.interlopers.pop_front());
        if let Some((other, first)) = interloper {
            let version = self.inner.with(|state| {
                state
                    .threads
                    .get(&other)
                    .map(|e| e.record.version)
                    .ok_or(StoreError::NotFound)
            })?;
            self.commit_now(other, version, first)?;
        }
        self.commit_now(thread, expected_version, commit)
    }

    async fn admit_commit(
        &self,
        owner: &UserId,
        limit: u32,
        thread: ThreadId,
        expected_version: i64,
        commit: Commit,
    ) -> Result<Admission, StoreError> {
        let _admission = self.admission.lock().await;
        let running = {
            self.inner.with(|inner| {
                let open = inner.outbox.iter().filter(|row| {
                    row.kind == OutboxKind::Delegate
                        && matches!(row.status, OutboxStatus::Pending | OutboxStatus::Inflight)
                        && inner
                            .threads
                            .get(&row.thread_id)
                            .is_some_and(|e| &e.record.owner == owner)
                });
                u32::try_from(open.count()).unwrap_or(u32::MAX)
            })
        };
        if running >= limit {
            return Ok(Admission::NoRoom { running });
        }
        self.commit(thread, expected_version, commit)
            .await
            .map(Admission::Admitted)
    }

    async fn ui_catalog_event(
        &self,
        thread: ThreadId,
        digest: &str,
    ) -> Result<Option<Event>, StoreError> {
        self.inner.with(|inner| {
            Ok(inner.threads.get(&thread).and_then(|e| {
                e.events
                .iter()
                .rev()
                .map(|s| &s.event)
                .find(|event| {
                    matches!(&event.body, EventBody::UiCatalog(data) if data.digest == digest)
                })
                .cloned()
            }))
        })
    }

    async fn latest_events(
        &self,
        thread: ThreadId,
        kind: EventKind,
        limit: u32,
    ) -> Result<Vec<Event>, StoreError> {
        self.inner.with(|inner| {
            Ok(inner
                .threads
                .get(&thread)
                .map(|e| {
                    e.events
                        .iter()
                        .rev()
                        .filter(|s| s.event.kind() == kind)
                        .take(limit as usize)
                        .map(|s| s.event.clone())
                        .collect()
                })
                .unwrap_or_default())
        })
    }

    async fn messages_since(
        &self,
        owner: &UserId,
        since: Timestamp,
    ) -> Result<Vec<Timestamp>, StoreError> {
        self.inner.with(|inner| {
            let mut at: Vec<Timestamp> = inner
                .threads
                .values()
                .filter(|e| &e.record.owner == owner)
                .flat_map(|e| e.events.iter())
                .filter(|s| s.event.kind() == EventKind::UserMessage && s.event.at >= since)
                .map(|s| s.event.at)
                .collect();
            at.sort_unstable();
            Ok(at)
        })
    }

    async fn list_events(
        &self,
        thread: ThreadId,
        after: i64,
        limit: u32,
    ) -> Result<Vec<Event>, StoreError> {
        self.inner.with(|inner| {
            Ok(inner
                .threads
                .get(&thread)
                .map(|e| {
                    e.events
                        .iter()
                        .filter(|s| s.event.seq > after)
                        .take(limit as usize)
                        .map(|s| s.event.clone())
                        .collect()
                })
                .unwrap_or_default())
        })
    }

    async fn key_recorded(&self, thread: ThreadId, key: &str) -> Result<bool, StoreError> {
        Ok(self.inner.with(|state| {
            state
                .threads
                .get(&thread)
                .is_some_and(|e| e.events.iter().any(|s| s.key.as_deref() == Some(key)))
        }))
    }

    async fn thread_pick(&self, thread: ThreadId) -> Result<orch_core::ModelPick, StoreError> {
        Ok(self.inner.with(|state| {
            state
                .threads
                .get(&thread)
                .map(|e| e.pick.clone())
                .unwrap_or_default()
        }))
    }

    async fn set_thread_pick(
        &self,
        owner: &UserId,
        thread: ThreadId,
        pick: orch_core::ModelPick,
    ) -> Result<(), StoreError> {
        self.inner.with(|inner| {
            let entry = inner
                .threads
                .get_mut(&thread)
                .filter(|e| &e.record.owner == owner)
                .ok_or(StoreError::NotFound)?;
            entry.pick = pick;
            Ok(())
        })
    }

    async fn get_binding(&self, thread: ThreadId) -> Result<Option<AgentBinding>, StoreError> {
        Ok(self
            .inner
            .with(|state| state.threads.get(&thread).map(|e| e.binding.clone())))
    }

    async fn claim_outbox(
        &self,
        owner: &str,
        now: Timestamp,
        lease: Duration,
        limit: u32,
        order: ClaimOrder,
    ) -> Result<Vec<OutboxItem>, StoreError> {
        self.inner.with(|inner| {
            let mut chosen = choose(inner, now, limit as usize, order);
            // claimed, and handed back, oldest first
            chosen.sort_unstable();
            let mut claimed = Vec::with_capacity(chosen.len());
            for i in chosen {
                let row = &mut inner.outbox[i];
                row.status = OutboxStatus::Inflight;
                row.lease_owner = Some(owner.to_owned());
                row.lease_until = Some(add(now, lease));
                row.attempts += 1;
                claimed.push(row.clone());
            }
            Ok(claimed)
        })
    }

    async fn renew_lease(&self, lease: &Lease, until: Timestamp) -> Result<bool, StoreError> {
        self.inner.with(|inner| {
            Ok(leased(inner, lease)
                .map(|r| r.lease_until = Some(until))
                .is_some())
        })
    }

    async fn mark_sent(
        &self,
        lease: &Lease,
        binding: BindingUpdate,
        now: Timestamp,
    ) -> Result<bool, StoreError> {
        self.inner.with(|inner| {
            let Some(row) = leased(inner, lease) else {
                return Ok(false);
            };
            row.sent_at = Some(now);
            let thread = row.thread_id;
            if let Some(entry) = inner.threads.get_mut(&thread) {
                apply_binding(&mut entry.binding, &binding);
            }
            Ok(true)
        })
    }

    async fn mark_verify_sent(
        &self,
        lease: &Lease,
        task_id: String,
        now: Timestamp,
    ) -> Result<bool, StoreError> {
        self.inner.with(|inner| {
            Ok(leased(inner, lease)
                .map(|row| {
                    row.sent_at = Some(now);
                    row.task_id = Some(task_id);
                })
                .is_some())
        })
    }

    async fn retry_outbox(
        &self,
        lease: &Lease,
        next_attempt_at: Timestamp,
        error: String,
    ) -> Result<bool, StoreError> {
        self.inner.with(|inner| {
            Ok(leased(inner, lease)
                .map(|r| {
                    r.status = OutboxStatus::Pending;
                    r.next_attempt_at = next_attempt_at;
                    r.lease_owner = None;
                    r.lease_until = None;
                    r.last_error = Some(error);
                })
                .is_some())
        })
    }

    async fn wait_outbox(
        &self,
        lease: &Lease,
        next_attempt_at: Timestamp,
        note: String,
    ) -> Result<bool, StoreError> {
        self.inner.with(|inner| {
            Ok(leased(inner, lease)
                .map(|r| {
                    r.status = OutboxStatus::Pending;
                    r.next_attempt_at = next_attempt_at;
                    r.lease_owner = None;
                    r.lease_until = None;
                    r.last_error = Some(note);
                    // A wait is not a failed try: this claim does not count against the caps.
                    r.refunded += 1;
                })
                .is_some())
        })
    }

    async fn complete_outbox(
        &self,
        lease: &Lease,
        outcome: OutboxFinal,
        _now: Timestamp,
    ) -> Result<bool, StoreError> {
        self.inner.with(|inner| {
            Ok(leased(inner, lease)
                .map(|r| finish_row(r, outcome))
                .is_some())
        })
    }

    async fn requeue_as_delegate(&self, lease: &Lease, now: Timestamp) -> Result<bool, StoreError> {
        self.inner.with(|inner| {
            let Some(row) = leased(inner, lease) else {
                return Ok(false);
            };
            let Some(payload) = row.payload.steer_as_delegate() else {
                return Ok(false);
            };
            row.kind = OutboxKind::Delegate;
            row.payload = payload;
            row.status = OutboxStatus::Pending;
            row.next_attempt_at = now;
            row.lease_owner = None;
            row.lease_until = None;
            Ok(true)
        })
    }

    async fn skip_unsent_delegates(
        &self,
        thread: ThreadId,
        now: Timestamp,
    ) -> Result<u32, StoreError> {
        self.inner.with(|inner| Ok(skip_unsent(inner, thread, now)))
    }

    async fn release_leases(&self, owner: &str, now: Timestamp) -> Result<u32, StoreError> {
        self.inner.with(|inner| {
            let mut n = 0;
            for row in inner.outbox.iter_mut().filter(|r| {
                r.status == OutboxStatus::Inflight && r.lease_owner.as_deref() == Some(owner)
            }) {
                row.lease_until = Some(now);
                n += 1;
            }
            Ok(n)
        })
    }

    async fn outbox_stats(&self, now: Timestamp) -> Result<OutboxStats, StoreError> {
        self.inner.with(|inner| {
            let mut stats = OutboxStats::default();
            for row in &inner.outbox {
                // The instant a due row became due; `None` when it is not due.
                let due_since = match row.status {
                    OutboxStatus::Pending if row.next_attempt_at <= now => {
                        Some(row.next_attempt_at)
                    }
                    OutboxStatus::Inflight => row.lease_until.filter(|until| *until <= now),
                    OutboxStatus::Pending
                    | OutboxStatus::Delivered
                    | OutboxStatus::Dead
                    | OutboxStatus::Skipped => None,
                };
                if let Some(since) = due_since {
                    stats.due += 1;
                    stats.oldest_due_at = Some(stats.oldest_due_at.map_or(since, |o| o.min(since)));
                } else if row.status == OutboxStatus::Pending {
                    stats.waiting += 1;
                } else if row.status == OutboxStatus::Inflight {
                    stats.leased += 1;
                }
            }
            Ok(stats)
        })
    }

    async fn get_outbox(&self, id: OutboxId) -> Result<Option<OutboxItem>, StoreError> {
        Ok(self
            .inner
            .with(|state| state.outbox.iter().find(|r| r.id == id).cloned()))
    }

    async fn list_open_outbox(&self, thread: ThreadId) -> Result<Vec<OutboxItem>, StoreError> {
        Ok(self.inner.with(|state| {
            state
                .outbox
                .iter()
                .filter(|r| r.thread_id == thread && r.status.is_open())
                .cloned()
                .collect()
        }))
    }

    async fn receive(&self, row: NewInbox, now: Timestamp) -> Result<Received, StoreError> {
        self.inner.with(|inner| {
            if inner
                .inbox
                .iter()
                .any(|r| r.source == row.source && r.idempotency_key == row.idempotency_key)
            {
                return Ok(Received::Duplicate);
            }
            let id = row.id;
            inner.inbox.push(new_row(row, now, now));
            Ok(Received::Stored { id })
        })
    }

    async fn claim_inbox(
        &self,
        owner: &str,
        now: Timestamp,
        lease: Duration,
        limit: u32,
    ) -> Result<Vec<InboxItem>, StoreError> {
        self.inner.with(|inner| {
            let mut due: Vec<usize> = (0..inner.inbox.len())
                .filter(|&i| {
                    let row = &inner.inbox[i];
                    match row.status {
                        InboxStatus::Pending => row.available_at <= now,
                        InboxStatus::Inflight => row.lease_until.is_some_and(|until| until <= now),
                        InboxStatus::Parked
                        | InboxStatus::Applied
                        | InboxStatus::Expired
                        | InboxStatus::Dead => false,
                    }
                })
                .collect();
            due.sort_by_key(|&i| (inner.inbox[i].available_at, inner.inbox[i].id));
            let mut claimed = Vec::new();
            for i in due.into_iter().take(limit as usize) {
                let row = &mut inner.inbox[i];
                row.status = InboxStatus::Inflight;
                row.lease_owner = Some(owner.to_owned());
                row.lease_until = Some(add(now, lease));
                row.attempts += 1;
                claimed.push(row.clone());
            }
            Ok(claimed)
        })
    }

    async fn park_inbox(&self, lease: &InboxLease, now: Timestamp) -> Result<Parking, StoreError> {
        self.inner.with(|inner| {
            let Some(index) = inner.inbox.iter().position(|r| inbox_holds(r, lease)) else {
                return Ok(Parking::Lost);
            };
            let watched = inner.inbox[index]
                .correlation
                .as_ref()
                .is_some_and(|key| inner.watches.contains_key(key));
            let row = &mut inner.inbox[index];
            row.lease_owner = None;
            row.lease_until = None;
            // Either way the claim ends without a failure: it does not count against the limit.
            row.refunded = row.attempts;
            if watched {
                row.status = InboxStatus::Pending;
                row.available_at = now;
                Ok(Parking::Rearmed)
            } else {
                row.status = InboxStatus::Parked;
                row.parked_at = Some(now);
                Ok(Parking::Parked)
            }
        })
    }

    async fn retry_inbox(
        &self,
        lease: &InboxLease,
        available_at: Timestamp,
        error: String,
    ) -> Result<bool, StoreError> {
        self.inner.with(|inner| {
            Ok(held_inbox(inner, lease)
                .map(|r| {
                    r.status = InboxStatus::Pending;
                    r.available_at = available_at;
                    r.lease_owner = None;
                    r.lease_until = None;
                    r.last_error = Some(error);
                })
                .is_some())
        })
    }

    async fn complete_inbox(
        &self,
        lease: &InboxLease,
        outcome: InboxFinal,
        _now: Timestamp,
    ) -> Result<bool, StoreError> {
        self.inner.with(|inner| {
            Ok(held_inbox(inner, lease)
                .map(|r| {
                    match outcome {
                        InboxFinal::Applied => r.status = InboxStatus::Applied,
                        InboxFinal::Dead { error } => {
                            r.status = InboxStatus::Dead;
                            r.last_error = Some(error);
                        }
                    }
                    r.lease_owner = None;
                    r.lease_until = None;
                })
                .is_some())
        })
    }

    async fn expire_parked_inbox(
        &self,
        parked_at_or_before: Timestamp,
        _now: Timestamp,
    ) -> Result<u32, StoreError> {
        self.inner.with(|inner| {
            let mut n = 0;
            for row in inner.inbox.iter_mut().filter(|r| {
                r.status == InboxStatus::Parked
                    && r.parked_at.is_some_and(|at| at <= parked_at_or_before)
            }) {
                row.status = InboxStatus::Expired;
                n += 1;
            }
            Ok(n)
        })
    }

    async fn release_inbox_leases(&self, owner: &str, now: Timestamp) -> Result<u32, StoreError> {
        self.inner.with(|inner| {
            let mut n = 0;
            for row in inner.inbox.iter_mut().filter(|r| {
                r.status == InboxStatus::Inflight && r.lease_owner.as_deref() == Some(owner)
            }) {
                row.lease_until = Some(now);
                // Handed back, not failed: this claim does not count against the attempt limit.
                row.refunded += 1;
                n += 1;
            }
            Ok(n)
        })
    }

    async fn get_watch(&self, key: &str) -> Result<Option<ThreadId>, StoreError> {
        Ok(self.inner.with(|state| state.watches.get(key).copied()))
    }

    async fn get_inbox(&self, id: InboxId) -> Result<Option<InboxItem>, StoreError> {
        Ok(self
            .inner
            .with(|state| state.inbox.iter().find(|r| r.id == id).cloned()))
    }

    async fn find_inbox(
        &self,
        source: &str,
        idempotency_key: &str,
    ) -> Result<Option<InboxItem>, StoreError> {
        Ok(self.inner.with(|state| {
            state
                .inbox
                .iter()
                .find(|r| r.source == source && r.idempotency_key == idempotency_key)
                .cloned()
        }))
    }
}

impl MemoryStore {
    /// Makes the store behave as if the usage events already in its log had been written before the
    /// ledger existed, or by a build without it: the ledger is emptied and no thread has been gone
    /// through. What the conformance cases that play a log older than the ledger need, as the
    /// Postgres adapter's test deletes its rows and zeroes the column.
    ///
    /// **Test only**, like every method of this double that breaks it on purpose: `memory` exists
    /// only with the `testkit` feature of this crate, which is a dev-dependency feature (the
    /// orchestrator binary's normal dependencies never enable it, `--all-features` included).
    pub fn forget_usage_ledger(&self) {
        self.inner.with(|inner| {
            inner.ledger = Ledger::default();
            for entry in inner.threads.values_mut() {
                entry.usage_through = 0;
            }
        })
    }

    /// Makes the store behave as if the search index had never been written for what is in its log:
    /// no thread has been gone through, so no title, description or message is found until a commit
    /// to the thread or [`ThreadSearch::backfill_search`] indexes it, as the Postgres adapter's
    /// test deletes its rows and zeroes the column.
    ///
    /// **Test only**, like [`forget_usage_ledger`](Self::forget_usage_ledger).
    pub fn forget_search_index(&self) {
        self.inner.with(|inner| {
            for entry in inner.threads.values_mut() {
                entry.search_through = 0;
                entry.search_ahead.clear();
            }
        })
    }

    /// Makes the store behave as if every thread had been indexed under an **older fold version**, as a
    /// build whose [`search::FOLD_VERSION`] was lower left it: such a thread is unindexed (not found)
    /// until a commit to it or [`ThreadSearch::backfill_search`] indexes it again.
    ///
    /// **Test only**, like [`forget_search_index`](Self::forget_search_index).
    pub fn age_search_index(&self) {
        self.inner.with(|inner| {
            for entry in inner.threads.values_mut() {
                entry.search_fold = search::FOLD_VERSION - 1;
            }
        })
    }
}

impl MemoryStore {
    /// While `down`, every search fails with [`StoreError::Unavailable`], as a store that is unreachable or
    /// too slow does (the API answers 503).
    ///
    /// **Test only.**
    pub fn set_search_down(&self, down: bool) {
        self.search_control
            .down
            .store(down, std::sync::atomic::Ordering::SeqCst);
    }

    /// Makes every search that starts from now on wait until [`release_searches`](Self::release_searches),
    /// and count itself for [`wait_until_searches_held`](Self::wait_until_searches_held).
    ///
    /// **Test only.**
    pub fn hold_searches(&self) {
        self.search_control.gate.send_replace(false);
    }

    /// Lets the searches that wait, and every later one, through.
    ///
    /// **Test only.**
    pub fn release_searches(&self) {
        self.search_control.gate.send_replace(true);
    }

    /// Returns when `n` more searches are waiting at the gate of [`hold_searches`](Self::hold_searches).
    ///
    /// **Test only.**
    pub async fn wait_until_searches_held(&self, n: u32) {
        if let Ok(permits) = self.search_control.waiting.acquire_many(n).await {
            permits.forget();
        }
    }
}

impl UsageLedger for MemoryStore {
    async fn month(
        &self,
        owner: &UserId,
        month: UsageMonth,
    ) -> Result<UsageMonthTotals, StoreError> {
        self.inner.with(|inner| {
            Ok(UsageMonthTotals::of(
                month,
                inner.ledger.month_of(owner, month),
            ))
        })
    }

    async fn thread_rows(
        &self,
        owner: &UserId,
        thread: ThreadId,
    ) -> Result<Vec<UsageRow>, StoreError> {
        self.inner.with(|inner| {
            let mut rows: Vec<UsageRow> = inner
                .ledger
                .rows
                .values()
                .filter(|r| &r.owner == owner && r.key.thread == thread)
                .cloned()
                .collect();
            rows.sort_by(|a, b| a.key.cmp(&b.key));
            Ok(rows)
        })
    }

    async fn backfill(
        &self,
        after: Option<ThreadId>,
        limit: u32,
    ) -> Result<UsageBackfill, StoreError> {
        let limit = limit.max(1) as usize;
        self.inner.with(|inner| {
            let mut due: Vec<ThreadId> = inner
                .threads
                .iter()
                .filter(|(id, e)| {
                    after.is_none_or(|a| **id > a) && e.counted_through() < e.record.last_seq
                })
                .map(|(id, _)| *id)
                .collect();
            due.sort_unstable();
            due.truncate(limit);
            let mut page = UsageBackfill {
                next: (due.len() == limit).then(|| due[limit - 1]),
                ..UsageBackfill::default()
            };
            for id in due {
                let Inner {
                    threads, ledger, ..
                } = &mut *inner;
                let Some(entry) = threads.get_mut(&id) else {
                    continue;
                };
                let from = entry.counted_through();
                let usage = entry
                    .events
                    .iter()
                    .filter(|s| {
                        s.event.seq > from && usage_change(&entry.record.owner, &s.event).is_some()
                    })
                    .count();
                ledger.fold(
                    &entry.record.owner,
                    entry.events.iter().map(|s| &s.event),
                    from,
                );
                entry.usage_through = entry.record.last_seq;
                page.threads += 1;
                page.events += usage as u64;
            }
            Ok(page)
        })
    }

    async fn sweep(&self, before: UsageMonth, limit: u32) -> Result<u64, StoreError> {
        self.inner.with(|inner| {
            let ledger = &mut inner.ledger;
            // the oldest months first; within a month, the rows of threads that exist and then the erased
            let mut old: Vec<(UsageMonth, Swept)> = ledger
                .rows
                .values()
                .filter(|r| r.month < before)
                .map(|r| (r.month, Swept::Live(r.key.clone())))
                .collect();
            old.extend(
                ledger
                    .erased
                    .iter()
                    .enumerate()
                    .filter(|(_, r)| r.month < before)
                    .map(|(i, r)| (r.month, Swept::Erased(i))),
            );
            old.sort();
            old.truncate(limit.max(1) as usize);
            let mut erased_gone = HashSet::new();
            for (_, row) in &old {
                match row {
                    Swept::Live(key) => {
                        ledger.rows.remove(key);
                    }
                    Swept::Erased(i) => {
                        erased_gone.insert(*i);
                    }
                }
            }
            let mut index = 0;
            ledger.erased.retain(|_| {
                let keep = !erased_gone.contains(&index);
                index += 1;
                keep
            });
            Ok(old.len() as u64)
        })
    }
}

/// A row the sweep removes: one of a thread that exists, by key, or one of an erased thread, by place.
#[derive(PartialEq, Eq, PartialOrd, Ord)]
enum Swept {
    Live(UsageTaskKey),
    Erased(usize),
}

impl ThreadSearch for MemoryStore {
    async fn search_threads(
        &self,
        owner: &UserId,
        request: &SearchRequest,
    ) -> Result<SearchRows, StoreError> {
        let control = &self.search_control;
        if control.down.load(std::sync::atomic::Ordering::SeqCst) {
            return Err(StoreError::unavailable(std::io::Error::other(
                "the search is down (a test made it so)",
            )));
        }
        let mut open = control.gate.subscribe();
        if !*open.borrow_and_update() {
            control.waiting.add_permits(1);
            while !*open.borrow_and_update() {
                if open.changed().await.is_err() {
                    break;
                }
            }
        }
        self.inner.with(|inner| {
            let terms = &request.terms;
            let mut found: Vec<SearchRow> = Vec::new();
            if !terms.is_empty() {
                for entry in inner.threads.values() {
                    let r = &entry.record;
                    if &r.owner != owner
                        || entry.search_fold != search::FOLD_VERSION
                        || (entry.search_through == 0 && r.last_seq > 0)
                        || (is_edit(r) && !request.include_edits)
                        || match request.archived {
                            ArchivedFilter::Exclude => r.archived_at.is_some(),
                            ArchivedFilter::Only => r.archived_at.is_none(),
                            ArchivedFilter::Include => false,
                        }
                    {
                        continue;
                    }
                    // events a fork copied from a parent that still exists are the parent's words
                    let copied_through = r
                        .forked_from
                        .filter(|f| f.thread_id.is_some())
                        .map(|f| f.seq);
                    let mut messages: Vec<crate::MatchedMessage> =
                        search::searched_messages(entry.events.iter().map(|s| &s.event))
                            .into_iter()
                            .filter(|m| {
                                (m.seq <= entry.search_through
                                    || entry.search_ahead.contains(&m.seq))
                                    && copied_through.is_none_or(|cut| m.seq > cut)
                                    && terms.matches(&m.text)
                            })
                            .map(|m| crate::MatchedMessage {
                                seq: m.seq,
                                role: m.role,
                                at: m.at,
                                text: m.text,
                            })
                            .collect();
                    messages.sort_by_key(|m| std::cmp::Reverse(m.seq));
                    let rank = if terms.matches(&r.title) {
                        SearchRank::Title
                    } else if r.description.as_deref().is_some_and(|d| terms.matches(d)) {
                        SearchRank::Description
                    } else if !messages.is_empty() {
                        SearchRank::Messages
                    } else {
                        continue;
                    };
                    let message_hits = u32::try_from(messages.len()).unwrap_or(u32::MAX);
                    messages.truncate(search::MAX_MESSAGE_HITS);
                    found.push(SearchRow {
                        thread: r.clone(),
                        rank,
                        messages,
                        message_hits,
                    });
                }
            }
            found.sort_by(|a, b| {
                b.rank
                    .cmp(&a.rank)
                    .then_with(|| b.thread.id.cmp(&a.thread.id))
            });
            if let Some(SearchPosition { rank, thread }) = request.after {
                found.retain(|row| row.rank < rank || (row.rank == rank && row.thread.id < thread));
            }
            let limit = request.limit.max(1) as usize;
            let more = found.len() > limit;
            found.truncate(limit);
            Ok(SearchRows { rows: found, more })
        })
    }

    async fn backfill_search(
        &self,
        after: Option<ThreadId>,
        limit: u32,
        rebuild: bool,
    ) -> Result<SearchBackfill, StoreError> {
        let limit = limit.max(1) as usize;
        self.inner.with(|inner| {
            let mut due: Vec<ThreadId> = inner
                .threads
                .iter()
                .filter(|(id, e)| {
                    after.is_none_or(|a| **id > a)
                        && (rebuild
                            || e.search_through < e.record.last_seq
                            || e.search_fold != search::FOLD_VERSION)
                })
                .map(|(id, _)| *id)
                .collect();
            due.sort_unstable();
            due.truncate(limit);
            let mut page = SearchBackfill {
                next: (due.len() == limit).then(|| due[limit - 1]),
                ..SearchBackfill::default()
            };
            for id in due {
                let Some(entry) = inner.threads.get_mut(&id) else {
                    continue;
                };
                let from = if rebuild || entry.search_fold != search::FOLD_VERSION {
                    0
                } else {
                    entry.search_through
                };
                let seen = search::searched_messages(entry.events.iter().map(|s| &s.event))
                    .into_iter()
                    .filter(|m| m.seq > from)
                    .count();
                entry.search_through = entry.record.last_seq;
                entry.search_fold = search::FOLD_VERSION;
                entry.search_ahead.clear();
                page.threads += 1;
                page.messages += seen as u64;
            }
            Ok(page)
        })
    }

    async fn search_backlog(&self, cap: u32) -> Result<u32, StoreError> {
        self.inner.with(|inner| {
            let behind = inner
                .threads
                .values()
                .filter(|e| {
                    e.search_through < e.record.last_seq || e.search_fold != search::FOLD_VERSION
                })
                .take(cap as usize)
                .count();
            Ok(u32::try_from(behind).unwrap_or(u32::MAX))
        })
    }
}
