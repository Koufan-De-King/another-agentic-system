//! A thread's projection, folded once and kept for the next request that reads the same thread
//! (ANR-1701).
//!
//! Every request of this surface that projects a thread's log started from [`Projector::new`] and
//! folded the events one by one, so a thread with a long log paid for its whole history on every
//! send — the path a person hits on every message.
//!
//! **What uses it today: the run path** (`run.rs`). The connect path still folds the log from the
//! first event, because a stream's frames are written from the viewer's cursor, and a projection
//! folded to the head cannot write the frames *before* that cursor: the preamble of a `mode=run`
//! stream and the replay of a run both need the state as it was **at** the cursor, not at the
//! head. Folding there is the remaining half of ANR-1701, and [`Snapshots::fold_until`] is the
//! seam it will use.
//!
//! # What is kept
//!
//! One [`Projector`] per thread, with the `seq` it is folded to and the record it was folded
//! under. A request asks for it, folds **only the events after that `seq`**, and files the result
//! back.
//!
//! # Why a cached projection can never be wrong
//!
//! The event log is the only state (ADR 0001), and this is a **read-side, per-process** cache of a
//! *function* of it: the projection is a pure fold of the events (ADR 0002), so folding
//! `1..=n` and then `n+1..=m` is folding `1..=m`. Nothing here is authoritative, and an entry is
//! used only when all of these hold, checked against the thread's record **read in the same
//! request**:
//!
//! - it is the same thread, by `created_at`: a thread that was erased and created again under the
//!   same id is another thread, and its log starts over at `seq` 1;
//! - it was folded under the same [`ThreadMeta`], which is the part of the record the frames
//!   carry (a title, a description, a gate or a helper that changed since would give other
//!   frames for the same events);
//! - its `seq` is at or before the thread's `last_seq`: the log only grows, and a `seq` the log
//!   does not hold yet is an entry from a log that is not this one.
//!
//! A miss, a cold process, a restart or a second replica folds the whole log and answers exactly
//! what the cache would have. **The events after the cached `seq` are always read from the log**,
//! never taken from the entry: an entry is a *prefix* of the fold, never the answer.
//!
//! # The bound
//!
//! [`MAX_THREADS`] threads, least recently used evicted first, and nothing is kept for a thread
//! whose log is longer than [`MAX_EVENTS`] events: a projection holds a record of every message in
//! the log, so its size grows with the log, and a very long thread's is not worth its bytes.

use std::collections::HashMap;
use std::sync::Mutex;

use orch_agui_projection::{Audience, Projector, ThreadMeta};
use orch_app::{App, AppError};
use orch_core::{Event, ThreadId, ThreadRecord, Timestamp};
use orch_ports::{Ports, Principal};

/// Events per page when a log is read.
pub(crate) const PAGE: u32 = 500;

/// How many threads' projections are kept. A busy deployment serves a handful of conversations at
/// a time; the rest fold their log, as every request did before this cache.
pub(crate) const MAX_THREADS: usize = 16;

/// The longest log a projection is kept for, in events.
pub(crate) const MAX_EVENTS: i64 = 20_000;

/// What a projection is filed under, beside its `seq`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Key {
    /// The thread it is of.
    pub(crate) id: ThreadId,
    /// When the thread was created: an id that was erased and created again is another thread.
    pub(crate) created_at: Timestamp,
    /// The record the frames carry, as the projection was built with it.
    pub(crate) meta: ThreadMeta,
}

impl Key {
    /// The key of `record`.
    pub(crate) fn of(record: &ThreadRecord) -> Self {
        Key {
            id: record.id,
            created_at: record.created_at,
            meta: crate::run::meta_of(record),
        }
    }
}

/// One thread's projection, folded to `seq`.
struct Entry {
    key: Key,
    seq: i64,
    projector: Projector,
    /// When it was last used, for the least-recently-used bound.
    used: u64,
}

#[derive(Default)]
struct Inner {
    entries: HashMap<ThreadId, Entry>,
    /// A counter that orders uses.
    clock: u64,
}

/// The cache: one fold per thread, reused until the log moves past what it holds.
#[derive(Default)]
pub(crate) struct Snapshots {
    inner: Mutex<Inner>,
    hits: std::sync::atomic::AtomicU64,
    misses: std::sync::atomic::AtomicU64,
    evicted: std::sync::atomic::AtomicU64,
}

/// A thread's projection, and the events read to reach it.
pub(crate) struct Folded {
    /// The projection of the log, folded to [`seq`](Self::seq).
    pub(crate) projector: Projector,
    /// The cached prefix this fold started from, when it started from one: the projection **before**
    /// the events in [`events`](Self::events) were applied. A caller that re-emits frames from an
    /// earlier point (a replay of a run, a connect whose cursor is behind the head) needs the state
    /// as it was *there*, not at the head — folding the tail onto the head's state would show the
    /// head's answer for the earlier frames (ANR-1701).
    pub(crate) prefix: Option<Projector>,
    /// The last `seq` folded (0 for a log with no events).
    pub(crate) seq: i64,
    /// The events read for this fold, oldest first: **the whole log** when the cache could not be
    /// used, only those after the cached `seq` otherwise ([`prefix`](Self::prefix) says which).
    pub(crate) events: Vec<Event>,
}

impl Snapshots {
    /// An empty cache.
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// The thread's projection, folded to the thread's head: the cached one plus the events after
    /// it, or the whole log.
    ///
    /// # Errors
    ///
    /// [`AppError`] of the read (the store, or a page of the log).
    pub(crate) async fn fold<P: Ports>(
        &self,
        app: &App<P>,
        principal: &Principal,
        record: &ThreadRecord,
    ) -> Result<Folded, AppError> {
        self.fold_until(app, principal, record, i64::MAX).await
    }

    /// The thread's projection, folded no further than `at_most`: what a connect whose viewer
    /// holds the log up to a cursor needs, so that what the cache holds is never *ahead* of the
    /// frames the stream must write.
    ///
    /// # Errors
    ///
    /// [`AppError`] of the read (the store, or a page of the log).
    pub(crate) async fn fold_until<P: Ports>(
        &self,
        app: &App<P>,
        principal: &Principal,
        record: &ThreadRecord,
        at_most: i64,
    ) -> Result<Folded, AppError> {
        let key = Key::of(record);
        let cached = {
            let mut inner = self.lock();
            let usable = inner
                .entries
                .get(&key.id)
                .is_some_and(|entry| usable(&key, record, entry));
            if usable {
                // Taken, not cloned: the entry is folded on and filed back, and no other request
                // folds the same prefix at the same time.
                inner.clock += 1;
                inner
                    .entries
                    .remove(&key.id)
                    .map(|entry| (entry.seq, entry.projector))
            } else {
                None
            }
        };
        let (mut projector, after, whole) = match cached {
            Some((seq, projector)) => {
                self.hits.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                (projector, seq, false)
            }
            None => {
                self.misses
                    .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                (Projector::new(key.meta.clone()), 0, true)
            }
        };
        // What the cache held, before the tail is applied: a replay starts from here.
        let prefix = (!whole).then(|| projector.clone());
        let events = load_events_until(app, principal, record.id, after, at_most).await?;
        for event in &events {
            let _ = projector.apply(event, Audience::Viewer);
        }
        let seq = events.last().map_or(after, |event| event.seq);
        tracing::debug!(
            thread = %record.id,
            from = after,
            to = seq,
            from_cache = !whole,
            hits = self.hits.load(std::sync::atomic::Ordering::Relaxed),
            misses = self.misses.load(std::sync::atomic::Ordering::Relaxed),
            held = self.lock().entries.len(),
            evicted = self.evicted.load(std::sync::atomic::Ordering::Relaxed),
            "a thread's log was folded"
        );
        self.put(key, seq, projector.clone());
        Ok(Folded {
            projector,
            prefix,
            seq,
            events,
        })
    }

    /// Files a projection of the log at `seq`, evicting the least recently used when the cache is
    /// full. Nothing is filed for a thread with a log longer than [`MAX_EVENTS`].
    pub(crate) fn put(&self, key: Key, seq: i64, projector: Projector) {
        if seq > MAX_EVENTS {
            return;
        }
        let mut inner = self.lock();
        inner.clock += 1;
        let used = inner.clock;
        inner.entries.insert(
            key.id,
            Entry {
                key,
                seq,
                projector,
                used,
            },
        );
        while inner.entries.len() > MAX_THREADS {
            let Some(oldest) = inner
                .entries
                .iter()
                .min_by_key(|(_, entry)| entry.used)
                .map(|(id, _)| *id)
            else {
                break;
            };
            inner.entries.remove(&oldest);
            self.evicted
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        // A panic elsewhere while the map was held cannot leave it half-written: every operation
        // on it is one insert or one removal, so what is there is always a whole map.
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

/// Whether `entry` may be used for `record`: the same thread, folded under the same record, at or
/// before the head the log holds now.
fn usable(key: &Key, record: &ThreadRecord, entry: &Entry) -> bool {
    entry.key == *key && entry.seq <= record.last_seq && entry.seq <= MAX_EVENTS
}

/// Every event of the thread after `after`, oldest first, in pages.
pub(crate) async fn load_events<P: Ports>(
    app: &App<P>,
    principal: &Principal,
    id: ThreadId,
    after: i64,
) -> Result<Vec<Event>, AppError> {
    load_events_until(app, principal, id, after, i64::MAX).await
}

/// [`load_events`], stopping at the first event after `at_most`.
async fn load_events_until<P: Ports>(
    app: &App<P>,
    principal: &Principal,
    id: ThreadId,
    after: i64,
    at_most: i64,
) -> Result<Vec<Event>, AppError> {
    let mut all: Vec<Event> = Vec::new();
    let mut from = after;
    loop {
        let page = app.list_events(principal, id, from, PAGE).await?;
        let full = page.len() >= PAGE as usize;
        let mut stop = !full;
        for event in page {
            if event.seq > at_most {
                stop = true;
                break;
            }
            from = event.seq;
            all.push(event);
        }
        if stop {
            return Ok(all);
        }
    }
}
