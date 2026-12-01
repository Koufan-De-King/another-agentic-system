//! `ThreadStore` over Postgres.

use std::time::Duration;

use deadpool_postgres::Object;
use jiff::{SignedDuration, Timestamp};
use orch_core::{
    EditLink, Event, EventKind, ForkKind, ForkNode, Job, NONCE_LEN, RankError, ThreadId,
    ThreadRecord, UserId, WatchKey, between, spread,
};
use orch_pg_connect::PgOptions;
use orch_pg_migrate::Migrator;
use orch_ports::{
    Admission, AgentBinding, ArchivedFilter, Arrangement, BindingUpdate, ChildThread, ClaimOrder,
    Commit, CommitOutcome, ForkOrigin, IdleThread, InboxFinal, InboxId, InboxItem, InboxLease,
    Lease, ListOrder, NewEvent, NewInbox, NewOutbox, NewThreadRecord, NewTimer, OutboxFinal,
    OutboxId, OutboxItem, OutboxPayload, OutboxStats, Parking, Place, Received, SharingChange,
    StoreError, TIMER_SOURCE, ThreadListing, ThreadStore,
};
use tokio_postgres::Row as PgRow;

use crate::codec::{
    binding_from_row, enum_str, event_from_row, get_ts, get_ts_opt, inbox_cols, inbox_from_row,
    outbox_cols, outbox_from_row, parse_enum, thread_cols, thread_from_row, to_db, ts,
};
use crate::error::{SqlError, is_unique_violation, migrate_err, refused_while_starting, store_err};
use crate::notify::notify;
use crate::search;
use crate::sql::{Executor, PgPool, Tx, query, query_as, query_scalar, retrying};
use crate::usage;
use crate::wakeup::{CHANNEL_INBOX, CHANNEL_OUTBOX, CHANNEL_THREAD};

/// The name of the history of this crate's migrations: sqlx's default, which every database this
/// crate migrated has.
pub const MIGRATIONS_TABLE: &str = "_sqlx_migrations";

/// The embedded migrations, in the history sqlx kept (`orch-pg-migrate`: the same table, checksums
/// and advisory lock, so a database sqlx migrated is a no-op).
fn migrator() -> Result<Migrator, StoreError> {
    let migrations = orch_pg_migrate::migrations!("migrations":
        "0001_init.sql",
        "0002_ui_events.sql",
        "0003_job_ledger.sql",
        "0004_inbox.sql",
        "0005_job_started.sql",
        "0006_ui_catalog.sql",
        "0007_agent_step.sql",
        "0008_thread_titled.sql",
        "0009_title_requests.sql",
        "0010_thread_forks.sql",
        "0011_thread_description.sql",
        "0012_tools.sql",
        "0013_steer.sql",
        "0014_asks.sql",
        "0015_sharing.sql",
        "0016_thread_rail.sql",
        "0017_thread_purges.sql",
        "0018_reasoning.sql",
        "0019_binding_context_assigned.sql",
        "0020_model_usage.sql",
        "0021_user_tool_servers.sql",
        "0022_user_tool_oauth_pending.sql",
        "0023_usage_ledger.sql",
        "0024_outbox_owner.sql",
        "0025_thread_search.sql",
        "0026_user_prompts.sql",
        "0027_child_sessions.sql",
        "0028_child_sessions_person.sql",
        "0029_trusted_requests.sql",
        "0030_run_leases.sql",
        "0031_thread_pick.sql",
        "0032_user_team_presets.sql",
        "0033_user_tool_server_last4.sql",
        "0034_outbox_refunded.sql",
        "0035_run_leases_tombstone.sql",
        "0036_outbox_open_owner_due.sql",
        "0037_orch_commit_open.sql",
        "0038_orch_admit.sql",
        "0039_thread_suggestions.sql",
        "0040_orch_claims.sql",
        "0041_owner_sub_map.sql",
        "0042_owner_move.sql",
        "0043_owner_functions_pin_search_path.sql",
        "0044_user_memories.sql",
        "0045_search_indexes.sql",
        "0046_events_kind_index.sql",
    )
    .map_err(migrate_err)?;
    Migrator::new(MIGRATIONS_TABLE, migrations).map_err(migrate_err)
}

/// Default pool size of [`PgStore::connect`] (the wakeup listener's connection is not one of them).
const DEFAULT_MAX_CONNECTIONS: u32 = 10;

/// How long [`PgStore::migrate_direct`] tries to connect: thirty seconds, the acquire timeout of
/// the pool of one it made on sqlx.
const DIRECT_TIMEOUT: Duration = Duration::from_secs(30);

/// [`ThreadStore`] on Postgres (`tokio-postgres`). Cheap to clone: clones share the pool.
///
/// Every write that other processes should react to also sends a `NOTIFY` inside its own
/// transaction (delivered only if it commits): `orch_thread` with the thread id after a
/// commit, `orch_outbox` after new or freed outbox rows, `orch_inbox` after a received or
/// re-armed inbox row. Pair it with
/// [`PgWakeup`](crate::PgWakeup) to hear them.
#[derive(Clone, Debug)]
pub struct PgStore {
    pool: PgPool,
}

impl PgStore {
    /// Connects a pool of [`DEFAULT_MAX_CONNECTIONS`] (10) connections, and one connection now. Does
    /// not migrate; call [`migrate`](Self::migrate) at boot.
    ///
    /// # Errors
    /// [`StoreError::Unavailable`] if the database cannot be reached.
    pub async fn connect(url: &str) -> Result<Self, StoreError> {
        Self::connect_with(url, DEFAULT_MAX_CONNECTIONS).await
    }

    /// Like [`connect`](Self::connect) with an explicit pool size (at least 2 when a
    /// [`PgWakeup`](crate::PgWakeup) shares the pool).
    ///
    /// # Errors
    /// [`StoreError::Unavailable`] if the database cannot be reached.
    pub async fn connect_with(url: &str, max_connections: u32) -> Result<Self, StoreError> {
        Self::connect_with_statement_timeout(
            url,
            max_connections,
            Some(crate::sql::DEFAULT_STATEMENT_TIMEOUT),
        )
        .await
    }

    /// [`connect_with`](Self::connect_with) with the statement timeout every transaction sets
    /// (`SET LOCAL`), as `database.statementTimeoutMs` says it; `None` is no bound. The default
    /// is [`DEFAULT_STATEMENT_TIMEOUT`](crate::sql::DEFAULT_STATEMENT_TIMEOUT).
    ///
    /// # Errors
    /// [`StoreError::Unavailable`] if the database cannot be reached.
    pub async fn connect_with_statement_timeout(
        url: &str,
        max_connections: u32,
        statement_timeout: Option<Duration>,
    ) -> Result<Self, StoreError> {
        let pool =
            PgPool::with_statement_timeout(parse_url(url)?, max_connections, statement_timeout)
                .map_err(store_err)?;
        // One connection now, as sqlx's `connect_with` made one: a database that cannot be reached
        // fails here (after the pool's wait), not at the first call. It stays in the pool.
        drop(pool.acquire().await.map_err(store_err)?);
        Ok(Self { pool })
    }

    /// [`connect_with_statement_timeout`](Self::connect_with_statement_timeout) with every knob of
    /// the pool ([`PoolSettings`](crate::sql::PoolSettings): size, minimum of idle connections,
    /// the wait for a connection, an idle timeout, a lifetime), as `database.pool` says it.
    ///
    /// # Errors
    /// [`StoreError::Unavailable`] if the database cannot be reached.
    pub async fn connect_with_settings(
        url: &str,
        settings: &crate::sql::PoolSettings,
        statement_timeout: Option<Duration>,
    ) -> Result<Self, StoreError> {
        let pool = PgPool::with_settings(parse_url(url)?, settings, statement_timeout)
            .map_err(store_err)?;
        drop(pool.acquire().await.map_err(store_err)?);
        Ok(Self { pool })
    }

    /// Wraps an existing pool (tests use it to pin a `search_path`).
    pub fn from_pool(pool: PgPool) -> Self {
        Self { pool }
    }

    /// The underlying pool, e.g. to start a [`PgWakeup`](crate::PgWakeup) on it.
    pub fn pool(&self) -> &PgPool {
        &self.pool
    }

    /// Applies the embedded migrations. Idempotent, and safe to call from every replica at
    /// the same time: the migrator serialises runners with a Postgres advisory lock (sqlx's, by
    /// `orch-pg-migrate`) and records what it applied in `_sqlx_migrations`, so a second runner
    /// finds nothing left to do.
    ///
    /// The run's connection is taken out of the pool and closed when the run ends, a success, an
    /// error or a cancelled future alike: its session lock, and the settings the migrator gives the
    /// session, never go back to the pool. The pool makes another when a call needs one.
    ///
    /// # Errors
    /// [`StoreError::Unavailable`] if the database is unreachable; [`StoreError::Internal`] if
    /// it rejects a migration's statements; [`StoreError::Corrupt`] if an applied migration was
    /// edited afterwards.
    pub async fn migrate(&self) -> Result<(), StoreError> {
        let migrator = migrator()?;
        let mut client = Object::take(self.pool.acquire().await.map_err(store_err)?);
        migrator.run(&mut client).await.map_err(migrate_err)
    }

    /// [`migrate`](Self::migrate) on one connection of its own to `url`, closed when it is done.
    ///
    /// For a deployment whose request pool goes through a transaction-mode pooler (PgBouncer): the
    /// migrator takes a **session** advisory lock (`pg_advisory_lock`) and holds it across its
    /// statements, which a pooler that hands the server connection to someone else between two
    /// transactions cannot keep (the lock would be left on a connection nobody owns, and the next
    /// replica's migration would wait for it). `url` is the database itself. Same effect and errors as
    /// [`migrate`](Self::migrate), safe from every replica at the same time; it touches no pool. A
    /// database that refuses the connection because it is starting is tried again for thirty
    /// seconds, as the pool of one it made on sqlx did.
    ///
    /// # Errors
    /// [`StoreError::Unavailable`] if the database is unreachable; [`StoreError::Internal`] if `url`
    /// is not a connection string (the error never holds the text, it may carry a password) or the
    /// database rejects a migration's statements; [`StoreError::Corrupt`] if an applied migration was
    /// edited afterwards.
    pub async fn migrate_direct(url: &str) -> Result<(), StoreError> {
        let options = parse_url(url)?;
        let migrator = migrator()?;
        let mut client = connect_direct(&options).await?;
        let outcome = migrator.run(&mut client).await.map_err(migrate_err);
        // The lock goes with the session whether or not this succeeded.
        drop(client);
        outcome
    }
}

/// One connection of its own to the database of `options`, tried again while the database refuses
/// it because it is starting, for [`DIRECT_TIMEOUT`].
pub(crate) async fn connect_direct(
    options: &PgOptions,
) -> Result<tokio_postgres::Client, StoreError> {
    retrying(
        DIRECT_TIMEOUT,
        || options.connect(),
        |e| matches!(e, orch_pg_connect::ConnectError::Database(e) if refused_while_starting(e)),
    )
    .await
    .map_err(|e| store_err(e.into_sql_error(SqlError::Connect)))
}

/// A connection string as options, for every connection this crate opens by itself. The error never
/// holds the text: it may carry a password.
///
/// No `extra_float_digits` is sent (nor any other startup parameter but the URL's own): sqlx sent
/// it unless told not to, and PgBouncer refuses a startup parameter it does not track
/// ("unsupported startup parameter: extra_float_digits", *verified 2026-10-28* against PgBouncer
/// 1.22.0).
pub(crate) fn parse_url(url: &str) -> Result<PgOptions, StoreError> {
    url.parse::<PgOptions>()
        .map_err(|_| StoreError::internal("the connection string cannot be parsed"))
}

impl PgStore {
    /// Inserts a thread, for [`ThreadStore::create_thread`] and [`ThreadStore::fork_thread`]: for a
    /// fork, the parent's events up to the cut are copied in before the first commit's.
    async fn create(
        &self,
        new: NewThreadRecord,
        fork: Option<ForkOrigin>,
        first: Commit,
    ) -> Result<(ThreadRecord, Vec<Event>), StoreError> {
        // only `open_child_thread` makes a child
        if new.child_of.is_some() {
            return Err(StoreError::Refused("child_of"));
        }
        match self.insert_thread(new, fork, first, false).await? {
            ChildThread::Created { thread, events } => Ok((thread, events)),
            ChildThread::Existing(_) => {
                Err(StoreError::corrupt("a thread that is no child exists"))
            }
        }
    }

    /// [`ThreadStore::open_child_thread`]: the thread of a session, or the one it has.
    async fn open_child(
        &self,
        new: NewThreadRecord,
        first: Commit,
    ) -> Result<ChildThread, StoreError> {
        let Some(of) = new.child_of.as_ref().filter(|of| of.thread != new.id) else {
            return Err(StoreError::Refused("child_of"));
        };
        if !(1..=orch_ports::MAX_CHILD_SESSION_CHARS).contains(&of.session.chars().count()) {
            return Err(StoreError::Refused("child_session"));
        }
        self.insert_thread(new, None, first, true).await
    }

    /// Begins a transaction that waits for a lock and then reads what its holder committed:
    /// `READ COMMITTED`, whatever the database or the role defaults to. A commit and an admission
    /// with its commit (the person's lock in `orch_admit`, the thread's row in `orch_commit_open`),
    /// a commit that arms watches, a thread's first one included (the key locks in
    /// `orch_watch_arm`), and a park (the key lock in `orch_inbox_park`). Under `REPEATABLE READ`
    /// the snapshot would be taken before the wait: the count would miss that holder's job, a lock
    /// on a row it changed would fail with `40001` where the answer is a version conflict, and a
    /// watch and the row parked for it would miss each other.
    async fn begin_commit(&self) -> Result<Tx, StoreError> {
        self.pool
            .begin_with("BEGIN ISOLATION LEVEL READ COMMITTED")
            .await
            .map_err(store_err)
    }

    /// The one transaction behind [`create`](Self::create) and [`open_child`](Self::open_child).
    async fn insert_thread(
        &self,
        new: NewThreadRecord,
        fork: Option<ForkOrigin>,
        first: Commit,
        child: bool,
    ) -> Result<ChildThread, StoreError> {
        let mut tx = self.begin_commit().await?;
        match self
            .insert_thread_in(&mut tx, new, fork, first, child)
            .await
        {
            Ok(created) => {
                tx.commit().await.map_err(store_err)?;
                Ok(created)
            }
            Err(e) => {
                rollback(tx).await;
                Err(e)
            }
        }
    }

    /// [`insert_thread`] inside the caller's transaction: the admission of a first message counts
    /// and creates in one transaction (ADR 0081, decision 3). An error leaves the transaction to
    /// the caller, which rolls it back.
    async fn insert_thread_in(
        &self,
        tx: &mut Tx,
        new: NewThreadRecord,
        fork: Option<ForkOrigin>,
        first: Commit,
        child: bool,
    ) -> Result<ChildThread, StoreError> {
        let cut = fork.map_or(0, |o| o.cut);
        if child && let Some(of) = &new.child_of {
            // KEY SHARE: the parent cannot be deleted under us, and its own commits go on.
            let parent = query(
                "SELECT child_of IS NOT NULL AS is_child FROM threads \
                 WHERE id = $1 AND owner = $2 FOR KEY SHARE",
            )
            .bind(of.thread.0)
            .bind(new.owner.as_str())
            .fetch_optional(&mut *tx)
            .await
            .map_err(store_err)?;
            let Some(parent) = parent else {
                return Err(StoreError::NotFound);
            };
            if parent.try_get::<_, bool>("is_child").map_err(store_err)? {
                return Err(StoreError::Refused("nested_child"));
            }
            let found = query(concat!(
                "SELECT ",
                thread_cols!(),
                " FROM threads WHERE child_of = $1 AND child_session = $2"
            ))
            .bind(of.thread.0)
            .bind(&of.session)
            .fetch_optional(&mut *tx)
            .await
            .map_err(store_err)?;
            if let Some(found) = found {
                let record = thread_from_row(&found)?;
                return Ok(ChildThread::Existing(record));
            }
        }
        if let Some(origin) = fork {
            // KEY SHARE: the parent cannot be deleted under us, and its own commits go on.
            let parent: Option<i64> = query_scalar(
                "SELECT last_seq FROM threads WHERE id = $1 AND owner = $2 FOR KEY SHARE",
            )
            .bind(origin.parent.0)
            .bind(new.owner.as_str())
            .fetch_optional(&mut *tx)
            .await
            .map_err(store_err)?;
            let Some(last_seq) = parent else {
                return Err(StoreError::NotFound);
            };
            if origin.cut < 0 || last_seq < origin.cut {
                return Err(StoreError::corrupt("the cut is beyond the parent's log"));
            }
        }
        if let Some(parent) = new.rail_parent {
            // KEY SHARE: the thread it is nested under cannot go under us.
            let top_level = query(
                "SELECT 1 FROM threads WHERE id = $1 AND owner = $2 AND rail_parent IS NULL \
                 FOR KEY SHARE",
            )
            .bind(parent.0)
            .bind(new.owner.as_str())
            .fetch_optional(&mut *tx)
            .await
            .map_err(store_err)?;
            if top_level.is_none() {
                return Err(StoreError::corrupt(
                    "a thread is nested under a top-level thread of its owner's",
                ));
            }
        }
        let hidden = fork.is_some_and(|o| o.kind == ForkKind::Edit);
        let rail_rank = if new.rail_parent.is_some() || hidden {
            // a row the list does not rank: it takes the rank of the first, and burns no key
            lowest_rank(tx, new.owner.as_str(), None)
                .await?
                .unwrap_or_else(|| "i".to_owned())
        } else {
            new_rank(tx, new.owner.as_str(), new.id, Place::Top).await?
        };
        // Creation is version 1 whatever the first commit does.
        let inserted = query(
            "INSERT INTO threads (id, owner, title, description, agent_id, release, state, job, \
             version, last_seq, created_at, updated_at, forked_from, forked_at, fork_kind, \
             rail_parent, rail_rank, title_terms, description_terms, child_of, child_session) \
             VALUES ($1, $2, $3, $13, $4, $5, $6, $7, 1, $9, $8, $8, $10, $11, $12, $14, $15, \
             array_to_tsvector($16::text[]), array_to_tsvector($17::text[]), $18, $19)",
        )
        .bind(new.id.0)
        .bind(new.owner.as_str())
        .bind(&new.title)
        .bind(new.target.agent_id.as_str())
        .bind(new.target.release.as_deref())
        .bind(enum_str(&first.new_state)?)
        .bind(job_json(first.job.as_ref().unwrap_or(&Job::default()))?)
        .bind(to_db(new.now))
        .bind(cut)
        .bind(fork.map(|o| o.parent.0))
        .bind(fork.map(|o| o.cut))
        .bind(fork.map(|o| o.kind.as_str()))
        .bind(new.description.as_deref().filter(|d| !d.is_empty()))
        .bind(new.rail_parent.map(|p| p.0))
        .bind(&rail_rank)
        .bind(search::keys_of(Some(&new.title)))
        .bind(search::keys_of(
            new.description.as_deref().filter(|d| !d.is_empty()),
        ))
        .bind(new.child_of.as_ref().map(|of| of.thread.0))
        .bind(new.child_of.as_ref().map(|of| of.session.as_str()))
        .execute(&mut *tx)
        .await;
        if let Err(e) = inserted {
            // another caller opened this session between our look and our insert: it won, and the
            // thread it made is the answer
            if is_unique_violation(&e, Some("threads_child"))
                && let Some(of) = &new.child_of
            {
                let row = query(concat!(
                    "SELECT ",
                    thread_cols!(),
                    " FROM threads WHERE child_of = $1 AND child_session = $2"
                ))
                .bind(of.thread.0)
                .bind(&of.session)
                .fetch_optional(&self.pool)
                .await
                .map_err(store_err)?;
                return match row {
                    Some(row) => Ok(ChildThread::Existing(thread_from_row(&row)?)),
                    // gone again already (the winner and its parent were deleted): as if the
                    // parent were missing
                    None => Err(StoreError::NotFound),
                };
            }
            return Err(if is_unique_violation(&e, None) {
                StoreError::corrupt("thread id already exists")
            } else {
                store_err(e)
            });
        }
        query(
            "INSERT INTO a2a_bindings (thread_id, agent_id, context_id, updated_at) \
             VALUES ($1, $2, $3, $4)",
        )
        .bind(new.id.0)
        .bind(new.target.agent_id.as_str())
        .bind(new.context_id.as_deref())
        .bind(to_db(new.now))
        .execute(&mut *tx)
        .await
        .map_err(store_err)?;
        if let Some(update) = &first.binding {
            update_binding(tx, new.id, update, first.now).await?;
        }
        let has_outbox = !first.outbox.is_empty();
        if let Some(origin) = fork {
            // The parent's events as they are: the same seq, time, actor and data. Events up to
            // the cut never change, so no lock on them is needed.
            let copied = query(
                "INSERT INTO events (thread_id, seq, at, kind, actor, data) \
                 SELECT $1, seq, at, kind, actor, data FROM events \
                 WHERE thread_id = $2 AND seq <= $3",
            )
            .bind(new.id.0)
            .bind(origin.parent.0)
            .bind(origin.cut)
            .execute(&mut *tx)
            .await
            .map_err(store_err)?
            .rows_affected();
            if i64::try_from(copied).ok() != Some(origin.cut) {
                return Err(StoreError::corrupt(
                    "the parent's log has a gap before the cut",
                ));
            }
        }
        // from the cut: the row's `last_seq`, which the `UPDATE` below moves past these events
        let events = insert_events(tx, new.id, cut, first.events).await?;
        // the usage ledger, in the transaction of the events (ADR 0065); what a fork copied was
        // counted in its parent, so only the events of its own are folded in
        usage::fold_events(tx, &new.owner, &events).await?;
        // the search index, in the same transaction (ADR 0068): what a fork copied is indexed from the
        // fork's own log (the parent's rows may no longer hold a message it replaced), then the events
        // of its own
        let search_reached = if cut > 0 {
            search::catch_up_before_commit(tx, new.id, &new.owner, 0, cut).await?
        } else {
            0
        };
        search::index_events(tx, new.id, &new.owner, &events).await?;
        insert_outbox(tx, new.id, first.outbox, first.now).await?;
        let rearmed =
            insert_watches_and_timers(tx, new.id, &first.watches, first.timers, first.now).await?;
        let last_seq = events.last().map_or(cut, |e| e.seq);
        let search_through = if search_reached >= cut {
            last_seq
        } else {
            search_reached
        };
        let row = query(concat!(
            "UPDATE threads SET last_seq = $2, usage_through = $2, search_through = $4, search_fold = $5, \
             updated_at = $3 WHERE id = $1 RETURNING ",
            thread_cols!()
        ))
        .bind(new.id.0)
        .bind(last_seq)
        .bind(to_db(first.now))
        .bind(search_through)
        .bind(orch_core::search::FOLD_VERSION)
        .fetch_one(&mut *tx)
        .await
        .map_err(store_err)?;
        let record = thread_from_row(&row)?;
        // The notify is in the caller's transaction (it is delivered on its commit); the commit
        // itself is the caller's, which owns the `Tx`.
        notify_commit(tx, new.id, has_outbox, rearmed).await?;
        Ok(ChildThread::Created {
            thread: record,
            events,
        })
    }
}

/// Which threads a listing may name, as the SQL reads it: `$1` is the owner, `$2` whether the
/// threads made by an edit are listed.
macro_rules! listed {
    () => {
        "t.owner = $1 AND ($2 OR t.fork_kind IS DISTINCT FROM 'edit')"
    };
}

/// The three sections in order (pinned, the rest, archived); the `sec` of a row.
macro_rules! section {
    () => {
        "CASE WHEN t.archived_at IS NOT NULL THEN 2 \
         WHEN t.pinned_at IS NOT NULL THEN 0 ELSE 1 END"
    };
}

/// What follows the cursor in the order of the units, with `$4` the cursor's section, `$5` its
/// rank, `$6` its archived time and `$7` its id; with none, `$4` to `$7` are all null.
macro_rules! after_cursor {
    () => {
        "AND (u.sec > $4 \
           OR (u.sec = $4 AND $4 < 2 AND (u.rail_rank > $5 COLLATE \"C\" \
               OR (u.rail_rank = $5 COLLATE \"C\" AND u.id < $7))) \
           OR (u.sec = $4 AND $4 = 2 AND (u.archived_at < $6 \
               OR (u.archived_at = $6 AND u.id < $7))))"
    };
}

macro_rules! no_cursor {
    () => {
        "AND ($4::int IS NULL AND $5::text IS NULL AND $6::timestamptz IS NULL \
           AND $7::uuid IS NULL)"
    };
}

/// The top-level units of a [`ListOrder::Rail`] listing under a filter (ADR 0042), after the
/// cursor or from the start, in the owner's order: by section, then rank (ties newest first) for
/// the pinned and the rest, by archived time for the archived.
macro_rules! units {
    ($filter:expr, $cursor:expr) => {
        concat!(
            "SELECT ",
            thread_cols!(),
            " FROM (SELECT t.*, ",
            section!(),
            " AS sec FROM threads t WHERE ",
            listed!(),
            " AND ",
            $filter,
            ") u WHERE u.owner = $1 ",
            $cursor,
            " ORDER BY u.sec, CASE WHEN u.sec < 2 THEN u.rail_rank END, \
             u.archived_at DESC NULLS LAST, u.id DESC LIMIT $3"
        )
    };
}

/// The units a filter lists: top-level rows, minus the archived (`exclude`), all (`include`), or
/// the archived whose block is not (`only`).
macro_rules! unit_filter_exclude {
    () => {
        "t.rail_parent IS NULL AND t.archived_at IS NULL"
    };
}
macro_rules! unit_filter_include {
    () => {
        "t.rail_parent IS NULL"
    };
}
macro_rules! unit_filter_only {
    () => {
        "t.archived_at IS NOT NULL AND (t.rail_parent IS NULL OR NOT EXISTS ( \
         SELECT 1 FROM threads p WHERE p.id = t.rail_parent AND p.archived_at IS NOT NULL))"
    };
}

/// The query of the cursor's own position, for a filter: it is none when the filter does not list
/// the cursor as a unit.
macro_rules! cursor_position {
    ($filter:expr) => {
        concat!(
            "SELECT ",
            section!(),
            " AS sec, t.rail_rank, t.archived_at, t.id FROM threads t WHERE ",
            listed!(),
            " AND ",
            $filter,
            " AND t.id = $3"
        )
    };
}

impl PgStore {
    async fn list_recent(
        &self,
        owner: &UserId,
        listing: &ThreadListing,
    ) -> Result<Vec<ThreadRecord>, StoreError> {
        if let Some(cursor) = listing.before {
            let known = query("SELECT 1 FROM threads WHERE id = $1 AND owner = $2")
                .bind(cursor.0)
                .bind(owner.as_str())
                .fetch_optional(&self.pool)
                .await
                .map_err(store_err)?;
            if known.is_none() {
                return Ok(Vec::new());
            }
        }
        query(concat!(
            "SELECT ",
            thread_cols!(),
            " FROM threads WHERE owner = $1 AND ($2::uuid IS NULL OR id < $2) \
             AND ($4 OR fork_kind IS DISTINCT FROM 'edit') \
             AND (($5 = 'include') OR (($5 = 'only') = (archived_at IS NOT NULL))) \
             ORDER BY id DESC LIMIT $3"
        ))
        .bind(owner.as_str())
        .bind(listing.before.map(|b| b.0))
        .bind(i64::from(listing.limit))
        .bind(listing.include_edits)
        .bind(archived_name(listing.archived))
        .fetch_all(&self.pool)
        .await
        .map_err(store_err)?
        .iter()
        .map(thread_from_row)
        .collect()
    }

    /// The owner's list in their own order: the page of top-level rows, then the children of those.
    async fn list_rail(
        &self,
        owner: &UserId,
        listing: &ThreadListing,
    ) -> Result<Vec<ThreadRecord>, StoreError> {
        // Where the cursor stands in the order: its section, rank, archived time and id. A cursor
        // the filter does not list as a unit (unknown, foreign, nested) has no page after it.
        let cursor = match listing.before {
            None => None,
            Some(id) => {
                let position = match listing.archived {
                    ArchivedFilter::Exclude => cursor_position!(unit_filter_exclude!()),
                    ArchivedFilter::Include => cursor_position!(unit_filter_include!()),
                    ArchivedFilter::Only => cursor_position!(unit_filter_only!()),
                };
                let row = query(position)
                    .bind(owner.as_str())
                    .bind(listing.include_edits)
                    .bind(id.0)
                    .fetch_optional(&self.pool)
                    .await
                    .map_err(store_err)?;
                let Some(row) = row else {
                    return Ok(Vec::new());
                };
                Some((
                    row.try_get::<_, i32>("sec").map_err(store_err)?,
                    row.try_get::<_, String>("rail_rank").map_err(store_err)?,
                    get_ts_opt(&row, "archived_at")?,
                    row.try_get::<_, uuid::Uuid>("id").map_err(store_err)?,
                ))
            }
        };
        let statement = match (listing.archived, cursor.is_some()) {
            (ArchivedFilter::Exclude, true) => units!(unit_filter_exclude!(), after_cursor!()),
            (ArchivedFilter::Exclude, false) => units!(unit_filter_exclude!(), no_cursor!()),
            (ArchivedFilter::Include, true) => units!(unit_filter_include!(), after_cursor!()),
            (ArchivedFilter::Include, false) => units!(unit_filter_include!(), no_cursor!()),
            (ArchivedFilter::Only, true) => units!(unit_filter_only!(), after_cursor!()),
            (ArchivedFilter::Only, false) => units!(unit_filter_only!(), no_cursor!()),
        };
        let (sec, rank, at, id) = match cursor {
            Some((sec, rank, at, id)) => (Some(sec), Some(rank), at, Some(id)),
            None => (None, None, None, None),
        };
        let units = query(statement)
            .bind(owner.as_str())
            .bind(listing.include_edits)
            .bind(i64::from(listing.limit))
            .bind(sec)
            .bind(rank)
            .bind(at.map(to_db))
            .bind(id)
            .fetch_all(&self.pool)
            .await
            .map_err(store_err)?
            .iter()
            .map(thread_from_row)
            .collect::<Result<Vec<_>, _>>()?;
        if units.is_empty() {
            return Ok(units);
        }
        let ids: Vec<uuid::Uuid> = units.iter().map(|u| u.id.0).collect();
        let children = query(concat!(
            "SELECT ",
            thread_cols!(),
            " FROM threads WHERE owner = $1 AND rail_parent = ANY($2) \
             AND ($3 OR fork_kind IS DISTINCT FROM 'edit') AND ($4 OR archived_at IS NULL) \
             ORDER BY id DESC"
        ))
        .bind(owner.as_str())
        .bind(&ids)
        .bind(listing.include_edits)
        .bind(listing.archived != ArchivedFilter::Exclude)
        .fetch_all(&self.pool)
        .await
        .map_err(store_err)?
        .iter()
        .map(thread_from_row)
        .collect::<Result<Vec<_>, _>>()?;
        let mut out = Vec::with_capacity(units.len() + children.len());
        for unit in units {
            let id = unit.id;
            out.push(unit);
            out.extend(
                children
                    .iter()
                    .filter(|c| c.rail_parent == Some(id))
                    .cloned(),
            );
        }
        Ok(out)
    }
}

pub(crate) fn archived_name(filter: ArchivedFilter) -> &'static str {
    match filter {
        ArchivedFilter::Exclude => "exclude",
        ArchivedFilter::Only => "only",
        ArchivedFilter::Include => "include",
    }
}

/// The lowest rank of the owner's top-level rows, leaving `except` out.
async fn lowest_rank(
    tx: &mut Tx,
    owner: &str,
    except: Option<ThreadId>,
) -> Result<Option<String>, StoreError> {
    query_scalar(
        "SELECT min(rail_rank) FROM threads \
         WHERE owner = $1 AND rail_parent IS NULL AND ($2::uuid IS NULL OR id <> $2)",
    )
    .bind(owner)
    .bind(except.map(|e| e.0))
    .fetch_one(&mut **tx)
    .await
    .map_err(store_err)
}

/// The row right after (or before) the position `(rank, id)` in a section of the owner's list: the
/// top-level, listed, unarchived rows, pinned or not, by rank with ties newest first. `skip` is the
/// row being moved, nobody's neighbour. Its id and its rank.
async fn neighbour(
    tx: &mut Tx,
    owner: &str,
    pinned: bool,
    at: (&str, uuid::Uuid),
    skip: Option<ThreadId>,
    next: bool,
) -> Result<Option<(uuid::Uuid, String)>, StoreError> {
    // The row after (or before) a position, among the section's rows: by rank, ties newest first.
    let statement = if next {
        "SELECT id, rail_rank FROM threads \
             WHERE owner = $1 AND rail_parent IS NULL AND archived_at IS NULL \
               AND fork_kind IS DISTINCT FROM 'edit' AND (pinned_at IS NOT NULL) = $2 \
               AND ($5::uuid IS NULL OR id <> $5) \
               AND (rail_rank > $3 COLLATE \"C\" OR (rail_rank = $3 COLLATE \"C\" AND id < $4)) \
             ORDER BY rail_rank ASC, id DESC LIMIT 1"
    } else {
        "SELECT id, rail_rank FROM threads \
             WHERE owner = $1 AND rail_parent IS NULL AND archived_at IS NULL \
               AND fork_kind IS DISTINCT FROM 'edit' AND (pinned_at IS NOT NULL) = $2 \
               AND ($5::uuid IS NULL OR id <> $5) \
               AND (rail_rank < $3 COLLATE \"C\" OR (rail_rank = $3 COLLATE \"C\" AND id > $4)) \
             ORDER BY rail_rank DESC, id ASC LIMIT 1"
    };
    let row = query(statement)
        .bind(owner)
        .bind(pinned)
        .bind(at.0)
        .bind(at.1)
        .bind(skip.map(|s| s.0))
        .fetch_optional(&mut **tx)
        .await
        .map_err(store_err)?;
    row.map(|r| {
        Ok((
            r.try_get("id").map_err(store_err)?,
            r.try_get("rail_rank").map_err(store_err)?,
        ))
    })
    .transpose()
}

/// Writes the owner's top-level ranks again, evenly spread, in the order they have now.
async fn respread(tx: &mut Tx, owner: &str) -> Result<(), StoreError> {
    let ids: Vec<uuid::Uuid> = query_scalar(
        "SELECT id FROM threads WHERE owner = $1 AND rail_parent IS NULL \
         ORDER BY rail_rank, id DESC",
    )
    .bind(owner)
    .fetch_all(&mut **tx)
    .await
    .map_err(store_err)?;
    let ranks = spread(ids.len());
    query(
        "UPDATE threads t SET rail_rank = v.rank FROM unnest($1::uuid[], $2::text[]) AS v(id, rank) \
         WHERE t.id = v.id",
    )
    .bind(&ids)
    .bind(&ranks)
    .execute(&mut **tx)
    .await
    .map_err(store_err)?;
    Ok(())
}

/// The key of the slot `place` names for `moving` among the owner's rows. Where no key fits (two
/// neighbours of one rank, or the cap), the owner's ranks are re-spread first, in the same
/// transaction.
async fn new_rank(
    tx: &mut Tx,
    owner: &str,
    moving: ThreadId,
    place: Place,
) -> Result<String, StoreError> {
    for attempt in 0..2 {
        let (lower, upper) = match place {
            Place::Top => (None, lowest_rank(tx, owner, Some(moving)).await?),
            Place::Before(anchor) | Place::After(anchor) => {
                let anchored = query(
                    "SELECT rail_rank, pinned_at IS NOT NULL AS pinned FROM threads \
                     WHERE id = $1 AND owner = $2 AND rail_parent IS NULL \
                       AND archived_at IS NULL AND fork_kind IS DISTINCT FROM 'edit'",
                )
                .bind(anchor.0)
                .bind(owner)
                .fetch_optional(&mut **tx)
                .await
                .map_err(store_err)?
                .ok_or(StoreError::Refused("bad_anchor"))?;
                let rank: String = anchored.try_get("rail_rank").map_err(store_err)?;
                let pinned: bool = anchored.try_get("pinned").map_err(store_err)?;
                let at = (rank.as_str(), anchor.0);
                if matches!(place, Place::Before(_)) {
                    let before = neighbour(tx, owner, pinned, at, Some(moving), false).await?;
                    (before.map(|(_, r)| r), Some(rank.clone()))
                } else {
                    let after = neighbour(tx, owner, pinned, at, Some(moving), true).await?;
                    (Some(rank.clone()), after.map(|(_, r)| r))
                }
            }
        };
        match between(lower.as_deref(), upper.as_deref()) {
            Ok(key) => return Ok(key),
            Err(RankError::Order | RankError::TooLong) if attempt == 0 => {
                respread(tx, owner).await?;
            }
            Err(e) => return Err(StoreError::corrupt(e.to_string())),
        }
    }
    Err(StoreError::corrupt("no rank fits after a re-spread"))
}

/// Whether `rec` is already where `place` puts it, in its own section.
async fn already_there(
    tx: &mut Tx,
    owner: &str,
    rec: &ThreadRecord,
    place: Place,
) -> Result<bool, StoreError> {
    let listed = rec.rail_parent.is_none()
        && rec.archived_at.is_none()
        && !rec.forked_from.is_some_and(|f| f.kind == ForkKind::Edit);
    if !listed {
        return Ok(false);
    }
    let pinned = rec.pinned_at.is_some();
    let at = (rec.rail_rank.as_str(), rec.id.0);
    Ok(match place {
        Place::Top => neighbour(tx, owner, pinned, at, None, false)
            .await?
            .is_none(),
        Place::Before(a) => neighbour(tx, owner, pinned, at, None, true)
            .await?
            .is_some_and(|(id, _)| id == a.0),
        Place::After(a) => neighbour(tx, owner, pinned, at, None, false)
            .await?
            .is_some_and(|(id, _)| id == a.0),
    })
}

/// Where an ejected row goes: right after the block it left, unless that block is pinned or
/// archived, which the row is not: then on top of the unpinned ones.
async fn after_block(tx: &mut Tx, owner: &str, rec: &ThreadRecord) -> Result<Place, StoreError> {
    let Some(parent) = rec.rail_parent else {
        return Ok(Place::Top);
    };
    let kept = query(
        "SELECT 1 FROM threads WHERE id = $1 AND owner = $2 AND pinned_at IS NULL \
         AND archived_at IS NULL AND fork_kind IS DISTINCT FROM 'edit'",
    )
    .bind(parent.0)
    .bind(owner)
    .fetch_optional(&mut **tx)
    .await
    .map_err(store_err)?;
    Ok(if kept.is_some() {
        Place::After(parent)
    } else {
        Place::Top
    })
}

/// [`ThreadStore::arrange_thread`] in a transaction.
async fn arrange(
    tx: &mut Tx,
    owner: &UserId,
    id: ThreadId,
    change: Arrangement,
    now: Timestamp,
) -> Result<ThreadRecord, StoreError> {
    let row = query(concat!(
        "SELECT ",
        thread_cols!(),
        " FROM threads WHERE id = $1 AND owner = $2 FOR UPDATE"
    ))
    .bind(id.0)
    .bind(owner.as_str())
    .fetch_optional(&mut **tx)
    .await
    .map_err(store_err)?
    .ok_or(StoreError::NotFound)?;
    let rec = thread_from_row(&row)?;
    let who = owner.as_str();
    let nested = rec.rail_parent.is_some();
    let unnest = change.unnest && nested;
    if nested && !unnest && (change.pinned == Some(true) || change.place.is_some()) {
        return Err(StoreError::Refused("nested_row"));
    }
    if let Some(Place::Before(a) | Place::After(a)) = change.place {
        let usable = a != id
            && query(
                "SELECT 1 FROM threads WHERE id = $1 AND owner = $2 AND rail_parent IS NULL \
                 AND archived_at IS NULL AND fork_kind IS DISTINCT FROM 'edit'",
            )
            .bind(a.0)
            .bind(who)
            .fetch_optional(&mut **tx)
            .await
            .map_err(store_err)?
            .is_some();
        if !usable {
            return Err(StoreError::Refused("bad_anchor"));
        }
    }
    let want_pinned = change.pinned.unwrap_or(rec.pinned_at.is_some());
    let want_archived = change.archived.unwrap_or(rec.archived_at.is_some());
    let pin_changed = want_pinned != rec.pinned_at.is_some();
    let archive_changed = want_archived != rec.archived_at.is_some();

    let in_place = !pin_changed && !unnest;
    let slot = match change.place {
        Some(place) if in_place && already_there(tx, who, &rec, place).await? => None,
        Some(place) => Some(place),
        None if pin_changed => Some(Place::Top),
        None if unnest => Some(after_block(tx, who, &rec).await?),
        None => None,
    };
    if slot.is_none() && !archive_changed && !pin_changed && !unnest {
        return Ok(rec);
    }
    let rail_rank = match slot {
        Some(place) => new_rank(tx, who, id, place).await?,
        None => rec.rail_rank.clone(),
    };
    let pinned_at = if pin_changed {
        want_pinned.then_some(now)
    } else {
        rec.pinned_at
    };
    let archived_at = if archive_changed {
        want_archived.then_some(now)
    } else {
        rec.archived_at
    };
    let rail_parent = if unnest { None } else { rec.rail_parent };
    let row = query(concat!(
        "UPDATE threads SET pinned_at = $2, archived_at = $3, rail_parent = $4, rail_rank = $5 \
         WHERE id = $1 RETURNING ",
        thread_cols!()
    ))
    .bind(id.0)
    .bind(pinned_at.map(to_db))
    .bind(archived_at.map(to_db))
    .bind(rail_parent.map(|p| p.0))
    .bind(&rail_rank)
    .fetch_one(&mut **tx)
    .await
    .map_err(store_err)?;
    thread_from_row(&row)
}

/// [`ThreadStore::delete_threads`] in a transaction.
async fn delete(
    tx: &mut Tx,
    owner: &UserId,
    threads: &[(ThreadId, i64)],
    now: Timestamp,
) -> Result<(), StoreError> {
    let mut ids: Vec<uuid::Uuid> = threads.iter().map(|(id, _)| id.0).collect();
    ids.sort_unstable();
    ids.dedup();
    if ids.is_empty() {
        return Ok(());
    }
    // Locked in id order, whatever order the caller named them: two deletes of overlapping sets
    // cannot wait on each other. A fork or a commit that meets the lock waits, and finds the row
    // gone (or the version moved) when it gets it.
    let locked: Vec<(uuid::Uuid, i64)> = query_as(
        "SELECT id, version FROM threads WHERE id = ANY($1) AND owner = $2 ORDER BY id FOR UPDATE",
    )
    .bind(&ids)
    .bind(owner.as_str())
    .fetch_all(&mut **tx)
    .await
    .map_err(store_err)?;
    if locked.len() != ids.len() {
        return Err(StoreError::NotFound);
    }
    let moved = threads.iter().any(|(id, version)| {
        locked
            .iter()
            .find(|(locked_id, _)| *locked_id == id.0)
            .is_none_or(|(_, v)| v != version)
    });
    if moved {
        return Err(StoreError::VersionConflict);
    }
    // An edit of one that goes that the caller did not name: it would be left with the log it was
    // cut from gone and no way for the person to see it. (One made while we hold the locks waits.)
    let missed = query(
        "SELECT 1 FROM threads \
         WHERE fork_kind = 'edit' AND forked_from = ANY($1) AND NOT (id = ANY($1)) LIMIT 1",
    )
    .bind(&ids)
    .fetch_optional(&mut **tx)
    .await
    .map_err(store_err)?;
    if missed.is_some() {
        return Err(StoreError::VersionConflict);
    }
    // A child of one that goes that the caller did not name: a session opened since it looked. (One
    // opened while we hold the locks waits for them, and finds its parent gone.)
    let unnamed =
        query("SELECT 1 FROM threads WHERE child_of = ANY($1) AND NOT (id = ANY($1)) LIMIT 1")
            .bind(&ids)
            .fetch_optional(&mut **tx)
            .await
            .map_err(store_err)?;
    if unnamed.is_some() {
        return Err(StoreError::VersionConflict);
    }
    // The threads nested under one that goes take its place in the owner's list: top-level, with
    // its rank (children are told apart by `id`, newest first, as the list reads them), its pin and
    // its archive. Before the delete, which would only null `rail_parent`.
    query(
        "UPDATE threads c SET rail_parent = NULL, rail_rank = p.rail_rank, \
           pinned_at = p.pinned_at, archived_at = COALESCE(c.archived_at, p.archived_at) \
         FROM threads p \
         WHERE c.rail_parent = p.id AND p.id = ANY($1) AND NOT (c.id = ANY($1))",
    )
    .bind(&ids)
    .execute(&mut **tx)
    .await
    .map_err(store_err)?;
    // The timers of the inbox name the thread in their payload and have no foreign key.
    let names: Vec<String> = ids.iter().map(ToString::to_string).collect();
    query("DELETE FROM inbox WHERE source = $1 AND payload ->> 'thread' = ANY($2)")
        .bind(TIMER_SOURCE)
        .bind(&names)
        .execute(&mut **tx)
        .await
        .map_err(store_err)?;
    // The promise that the files will go, in the transaction that deletes the log.
    query(
        "INSERT INTO thread_purges (thread_id, deleted_at) \
         SELECT unnest($1::uuid[]), $2 ON CONFLICT (thread_id) DO NOTHING",
    )
    .bind(&ids)
    .bind(to_db(now))
    .execute(&mut **tx)
    .await
    .map_err(store_err)?;
    // The usage of the threads stays, naming no thread any more (ADR 0065): in the transaction that
    // deletes the log, so the ledger never points at a thread that is gone.
    usage::forget_threads(tx, &ids).await?;
    // Cascades the events, outbox, binding and watches; nulls `forked_from` of the forks.
    query("DELETE FROM threads WHERE id = ANY($1)")
        .bind(&ids)
        .execute(&mut **tx)
        .await
        .map_err(store_err)?;
    Ok(())
}

/// The family of edits of `$1` (a thread), the owner's `$2`: up the edit links to the thread the
/// family started from, then down them. `message` is the first message of a person after the
/// `thread_forked` event of a thread made by an edit.
const FORK_FAMILY: &str = "\
    WITH RECURSIVE up AS ( \
        SELECT id, forked_from, fork_kind, 0 AS depth FROM threads WHERE id = $1 AND owner = $2 \
        UNION ALL \
        SELECT p.id, p.forked_from, p.fork_kind, up.depth + 1 \
        FROM threads p JOIN up ON p.id = up.forked_from AND up.fork_kind = 'edit' \
        WHERE p.owner = $2 AND up.depth < 1000), \
    root AS (SELECT id FROM up ORDER BY depth DESC LIMIT 1), \
    down AS ( \
        SELECT id, 0 AS depth FROM root \
        UNION ALL \
        SELECT c.id, down.depth + 1 \
        FROM threads c JOIN down ON c.forked_from = down.id \
        WHERE c.fork_kind = 'edit' AND c.owner = $2 AND down.depth < 1000) \
    SELECT t.id, t.forked_from, t.forked_at, t.fork_kind, t.created_at, \
        (SELECT min(e.seq) FROM events e \
         WHERE e.thread_id = t.id AND e.kind = 'user_message' AND e.seq > t.forked_at) AS message \
    FROM threads t JOIN down ON down.id = t.id \
    ORDER BY t.created_at, t.id LIMIT 1000";

fn fork_node_from_row(row: &PgRow) -> Result<ForkNode, StoreError> {
    let id = ThreadId(row.try_get("id").map_err(store_err)?);
    let parent: Option<uuid::Uuid> = row.try_get("forked_from").map_err(store_err)?;
    let at: Option<i64> = row.try_get("forked_at").map_err(store_err)?;
    let kind: Option<String> = row.try_get("fork_kind").map_err(store_err)?;
    let message: Option<i64> = row.try_get("message").map_err(store_err)?;
    let created = row
        .try_get::<_, jiff::Timestamp>("created_at")
        .map_err(store_err)?;
    let kind: Option<ForkKind> = kind.map(|k| parse_enum("fork kind", &k)).transpose()?;
    // A link is an edit whose parent still exists; any other thread starts a family of its own.
    let link = match (kind, parent, at) {
        (Some(ForkKind::Edit), Some(parent), Some(cut)) => Some(EditLink {
            parent: ThreadId(parent),
            cut,
            message: message.unwrap_or(cut + 2),
        }),
        _ => None,
    };
    Ok(ForkNode { id, link, created })
}

/// What a commit does to the thread's share, as the UPDATE reads it: `set`, `clear`, or NULL to
/// leave it.
fn sharing_op(change: Option<SharingChange>) -> Option<&'static str> {
    change.map(|c| match c {
        SharingChange::Set { .. } => "set",
        SharingChange::Clear => "clear",
    })
}

fn sharing_level(change: Option<SharingChange>) -> Option<&'static str> {
    match change {
        Some(SharingChange::Set { level, .. }) => Some(level.as_str()),
        Some(SharingChange::Clear) | None => None,
    }
}

fn sharing_nonce(change: Option<SharingChange>) -> Option<Vec<u8>> {
    match change {
        Some(SharingChange::Set { nonce, .. }) => Some(nonce.as_bytes().to_vec()),
        Some(SharingChange::Clear) | None => None,
    }
}

fn plus(t: Timestamp, d: Duration) -> Timestamp {
    SignedDuration::try_from(d)
        .ok()
        .and_then(|d| t.checked_add(d).ok())
        .unwrap_or(t)
}

/// A row of the outbox is due at `$1`: `orch_outbox_due_at` (migration `0040`), which says it for
/// both claims and for the statistics. The planner puts the function's one expression in its place,
/// so the partial indexes of the open rows can still serve these statements (`tests/claims.rs` asks
/// `EXPLAIN`).
macro_rules! outbox_due {
    () => {
        "orch_outbox_due_at(o.status, o.next_attempt_at, o.lease_until, $1)"
    };
}

/// The per-thread rule: a delegate row is held back while an older delegate of the same thread is
/// `pending` or `inflight` (whatever its lease or due time says), which also covers an older row
/// the very statement claims; a steer row likewise waits for an older steer, and for no delegate
/// (ADR 0036); an ask row waits for nothing, as a verify, title, description or suggestions row
/// does (ADR 0026, ADR 0035).
macro_rules! outbox_thread_rule {
    () => {
        "(o.kind IN ('cancel', 'verify', 'ask', 'title', 'description', 'suggestions') OR NOT EXISTS ( \
            SELECT 1 FROM outbox p \
            WHERE p.thread_id = o.thread_id AND p.kind = o.kind \
              AND p.ord < o.ord AND p.status IN ('pending', 'inflight')))"
    };
}

/// What claiming does to the rows picked by a statement that names them in `c`, and the rows as
/// they come back: oldest first, whatever order they were chosen in. `RETURNING` has no order of its
/// own, so the statement selects from the `UPDATE` and orders there.
macro_rules! outbox_claimed {
    () => {
        concat!(
            "claimed AS ( \
               UPDATE outbox SET status = 'inflight', lease_owner = $2, lease_until = $3, \
                 attempts = attempts + 1, updated_at = $1 \
               WHERE id IN (SELECT id FROM c) RETURNING ord, ",
            outbox_cols!(),
            ") SELECT ",
            outbox_cols!(),
            " FROM claimed ORDER BY ord"
        )
    };
}

/// [`ClaimOrder::Fifo`]: the oldest due rows first, under the per-thread rule.
const CLAIM_FIFO: &str = concat!(
    "WITH c AS ( \
       SELECT o.id FROM outbox o \
       WHERE ",
    outbox_due!(),
    " AND ",
    outbox_thread_rule!(),
    " \
       ORDER BY o.ord LIMIT $4 FOR UPDATE OF o SKIP LOCKED), ",
    outbox_claimed!()
);

/// [`ClaimOrder::Fair`] (ADR 0066). Postgres refuses `FOR UPDATE` with a window function at the
/// same level, so the ranking is in CTEs that lock nothing and the locking select joins them by
/// id:
///  * `owners`: the people who have an open row (an index-only scan of `outbox_open_owner`);
///  * `running`: the rows each person has `inflight` under a lease that has not expired, of every
///    replica and every kind (`outbox_inflight_owner`);
///  * `ranked`: per person, their first `4 * limit` candidates (due, under the per-thread rule),
///    by `next_attempt_at` and then `ord` (ANR-1175: `wait_outbox` and `retry_outbox` move
///    `next_attempt_at` forward, so a row that only waited ranks behind newer work, while a claim
///    never changes it, so a row recovered after a crash keeps its place; the order is that of
///    the index `outbox_open_owner_due`, so the scan of a person stops after `4 * limit` rows),
///    `load = running + rank`, `rank` the position among the person's candidates; and the first `limit` cancel rows, with load 0, which take no place in anybody's
///    rank. A row whose rank passes `limit` cannot be among the `limit` first, so the rest of a
///    queue is never ranked;
///  * `picked`: the `4 * limit` rows with the lowest `(load, ord)`. The factor leaves room for the
///    rows other claimers hold at the same moment, which the locking select skips.
///
/// The locking select takes `limit` of them in that order, and repeats `due`: a row another
/// claimer took meanwhile no longer qualifies when Postgres rechecks it after the wait, and is
/// skipped.
const CLAIM_FAIR: &str = concat!(
    "WITH owners AS ( \
       SELECT DISTINCT owner FROM outbox WHERE status IN ('pending', 'inflight')), \
     running AS ( \
       SELECT owner, count(*) AS n FROM outbox \
       WHERE status = 'inflight' AND lease_until > $1 GROUP BY owner), \
     ranked AS ( \
       SELECT x.id, x.ord, coalesce(r.n, 0) + x.rank AS load \
       FROM owners w \
       CROSS JOIN LATERAL ( \
         SELECT s.id, s.ord, row_number() OVER (ORDER BY s.due_at, s.ord) AS rank FROM ( \
           SELECT o.id, o.ord, o.next_attempt_at AS due_at FROM outbox o \
           WHERE o.owner = w.owner AND o.status IN ('pending', 'inflight') \
             AND o.kind <> 'cancel' AND ",
    outbox_due!(),
    " AND ",
    outbox_thread_rule!(),
    " \
           ORDER BY o.next_attempt_at, o.ord LIMIT $4 * 4) s) x \
       LEFT JOIN running r ON r.owner = w.owner \
       UNION ALL \
       (SELECT o.id, o.ord, 0 FROM outbox o \
        WHERE o.kind = 'cancel' AND o.status IN ('pending', 'inflight') AND ",
    outbox_due!(),
    " \
        ORDER BY o.ord LIMIT $4)), \
     picked AS ( \
       SELECT id, ord, load FROM ranked ORDER BY load, ord LIMIT $4 * 4), \
     c AS ( \
       SELECT o.id FROM outbox o JOIN picked k ON k.id = o.id \
       WHERE ",
    outbox_due!(),
    " \
       ORDER BY k.load, k.ord LIMIT $4 FOR UPDATE OF o SKIP LOCKED), ",
    outbox_claimed!()
);

/// The statement that ends a claimed outbox row: `$1` id, `$2` owner, `$3` attempt, `$4` status,
/// `$5` the error to keep, `$6` the time.
const OUTBOX_FINISH: &str = "UPDATE outbox SET status = $4, last_error = COALESCE($5, last_error), \
     lease_owner = NULL, lease_until = NULL, updated_at = $6 \
     WHERE id = $1 AND lease_owner = $2 AND attempts = $3 AND status = 'inflight'";

fn outbox_outcome(outcome: OutboxFinal) -> (&'static str, Option<String>) {
    match outcome {
        OutboxFinal::Delivered => ("delivered", None),
        OutboxFinal::Dead { error } => ("dead", Some(error)),
        OutboxFinal::Skipped => ("skipped", None),
    }
}

/// Ends the claimed row inside the commit's transaction (the claim was checked, and is held, above).
async fn finish_outbox_row(
    tx: &mut Tx,
    lease: &Lease,
    outcome: OutboxFinal,
    now: Timestamp,
) -> Result<(), StoreError> {
    let (status, error) = outbox_outcome(outcome);
    query(OUTBOX_FINISH)
        .bind(lease.id.0)
        .bind(&lease.owner)
        .bind(attempt(lease))
        .bind(status)
        .bind(error)
        .bind(to_db(now))
        .execute(&mut **tx)
        .await
        .map_err(store_err)?;
    Ok(())
}

/// `outbox.attempts` is an `integer`; a lease past `i32::MAX` matches no row.
fn attempt(lease: &Lease) -> i32 {
    i32::try_from(lease.attempt).unwrap_or(i32::MAX)
}

fn job_json(job: &Job) -> Result<serde_json::Value, StoreError> {
    serde_json::to_value(job).map_err(|e| StoreError::corrupt_with("cannot serialise the job", e))
}

/// The hints of one commit, in one statement (ANR-1703): the thread, and the outbox and the inbox
/// when this commit has something new for them. Each is its own channel, so a listener hears each
/// as its own topic, in the order the rows are given here.
async fn notify_commit(
    tx: &mut Tx,
    thread: ThreadId,
    outbox: bool,
    inbox: bool,
) -> Result<(), StoreError> {
    let id = thread.to_string();
    let mut rows: Vec<(&str, &str)> = Vec::with_capacity(3);
    rows.push((CHANNEL_THREAD, id.as_str()));
    if outbox {
        rows.push((CHANNEL_OUTBOX, ""));
    }
    if inbox {
        rows.push((CHANNEL_INBOX, ""));
    }
    notify(&mut *tx, &rows).await.map_err(store_err)
}

/// Finishes the thread's unsent messages (`delegate` and `steer` rows) as `skipped`: those
/// `pending`, and those `inflight` whose lease expired before `now`. A round to follow and a
/// person's start or close of a session are no messages and stay. Returns the count.
async fn skip_unsent_rows<'c, E: Into<Executor<'c>>>(
    exec: E,
    thread: ThreadId,
    now: Timestamp,
) -> Result<u32, StoreError> {
    query(
        "UPDATE outbox SET status = 'skipped', lease_owner = NULL, lease_until = NULL, \
         updated_at = $2 \
         WHERE thread_id = $1 AND kind IN ('delegate', 'steer') AND sent_at IS NULL \
           AND payload -> 'observe' IS NULL \
           AND payload -> 'session_start' IS NULL AND payload -> 'session_close' IS NULL \
           AND (status = 'pending' OR (status = 'inflight' AND lease_until < $2))",
    )
    .bind(thread.0)
    .bind(to_db(now))
    .execute(exec)
    .await
    .map(|r| u32::try_from(r.rows_affected()).unwrap_or(u32::MAX))
    .map_err(store_err)
}

async fn notify_outbox<'c, E: Into<Executor<'c>>>(exec: E) -> Result<(), StoreError> {
    notify(exec, &[(CHANNEL_OUTBOX, "")])
        .await
        .map_err(store_err)
}

async fn notify_inbox<'c, E: Into<Executor<'c>>>(exec: E) -> Result<(), StoreError> {
    notify(exec, &[(CHANNEL_INBOX, "")])
        .await
        .map_err(store_err)
}

/// `attempts` columns are `integer`; a lease past `i32::MAX` matches no row.
fn inbox_attempt(lease: &InboxLease) -> i32 {
    i32::try_from(lease.attempt).unwrap_or(i32::MAX)
}

/// Arms the commit's watches in the same transaction (`orch_watch_arm`, migration `0040`: each key
/// locked in order, first come, the parked inbox rows that match re-armed), then inserts its timers.
/// Returns whether any inbox row became claimable now. `tx` must be `READ COMMITTED`
/// ([`PgStore::begin_commit`]).
///
/// A key that is watched already stays with its first thread. When the thread that asked for it
/// now is another one, the reports for the key will never reach it: the function names those keys,
/// and they are logged here.
async fn insert_watches_and_timers(
    tx: &mut Tx,
    thread: ThreadId,
    watches: &[WatchKey],
    timers: Vec<NewTimer>,
    now: Timestamp,
) -> Result<bool, StoreError> {
    let mut rearmed = false;
    if !watches.is_empty() {
        let keys: Vec<&str> = watches.iter().map(WatchKey::as_str).collect();
        let armed = query("SELECT * FROM orch_watch_arm($1, $2, $3)")
            .bind(thread.0)
            .bind(keys)
            .bind(to_db(now))
            .fetch_one(&mut **tx)
            .await
            .map_err(store_err)?;
        rearmed = armed.try_get("rearmed").map_err(store_err)?;
        let held_keys: Vec<String> = armed.try_get("held_keys").map_err(store_err)?;
        let held_by: Vec<uuid::Uuid> = armed.try_get("held_by").map_err(store_err)?;
        for (key, holder) in held_keys.iter().zip(held_by) {
            tracing::warn!(
                watch = %key,
                watched_by = %ThreadId(holder),
                asked_by = %thread,
                "a watch key is owned by another thread; this thread will not hear its reports"
            );
        }
    }
    for timer in timers {
        let payload = serde_json::to_value(timer.payload(thread))
            .map_err(|e| StoreError::corrupt_with("cannot serialise", e))?;
        query(
            "INSERT INTO inbox (id, source, idempotency_key, kind, payload, status, \
             available_at, created_at, updated_at) \
             VALUES ($1, $2, $3, 'timer', $4, 'pending', $5, $6, $6) \
             ON CONFLICT (source, idempotency_key) DO NOTHING",
        )
        .bind(timer.id.0)
        .bind(TIMER_SOURCE)
        .bind(timer.idempotency_key(thread))
        .bind(payload)
        .bind(to_db(timer.due(now)))
        .bind(to_db(now))
        .execute(&mut **tx)
        .await
        .map_err(store_err)?;
    }
    Ok(rearmed)
}

/// Appends `events` to the thread's log after `base`, returning them as stored. One statement: the
/// events take the seqs `base + 1..` in their order (ADR 0107 row 2).
///
/// `base` is the thread's `last_seq`, and the thread's row must be held by this transaction: a commit
/// passes the value `orch_commit_open` read under the lock it took, and the opening of a thread passes
/// the cut of the row it inserted. This does **not** move `last_seq`: the caller's final
/// `UPDATE threads` writes it, as the last seq returned, in the same transaction. That writes the row
/// once, and the sequence is gap-free because nobody else can append while the row is held.
async fn insert_events(
    tx: &mut Tx,
    thread: ThreadId,
    base: i64,
    events: Vec<NewEvent>,
) -> Result<Vec<Event>, StoreError> {
    if events.is_empty() {
        return Ok(Vec::new());
    }
    let mut ats = Vec::with_capacity(events.len());
    let mut kinds = Vec::with_capacity(events.len());
    let mut actors = Vec::with_capacity(events.len());
    let mut data = Vec::with_capacity(events.len());
    let mut keys: Vec<Option<String>> = Vec::with_capacity(events.len());
    for new in &events {
        ats.push(to_db(new.at));
        kinds.push(new.body.kind().as_str().to_owned());
        actors.push(
            serde_json::to_value(&new.actor)
                .map_err(|e| StoreError::corrupt_with("cannot serialise", e))?,
        );
        data.push(new.body.data_value());
        keys.push(new.idempotency_key.clone());
    }
    let seqs: Vec<i64> = query_scalar(
        "INSERT INTO events (thread_id, seq, at, kind, actor, data, idempotency_key) \
         SELECT $1, $2 + e.ord, e.at, e.kind, e.actor, e.data, e.key \
         FROM unnest($3::timestamptz[], $4::text[], $5::jsonb[], $6::jsonb[], $7::text[]) \
             WITH ORDINALITY AS e(at, kind, actor, data, key, ord) \
         RETURNING seq",
    )
    .bind(thread.0)
    .bind(base)
    .bind(ats)
    .bind(kinds)
    .bind(actors)
    .bind(data)
    .bind(keys)
    .fetch_all(&mut **tx)
    .await
    .map_err(|e| {
        if is_unique_violation(&e, Some("events_idempotency")) {
            StoreError::corrupt("the same idempotency key twice in one commit")
        } else {
            store_err(e)
        }
    })?;
    // `RETURNING` has no order: the seqs are consecutive, so sorted they are the events' own.
    let mut seqs = seqs;
    seqs.sort_unstable();
    if seqs.len() != events.len() {
        return Err(StoreError::corrupt(
            "the append wrote another number of events",
        ));
    }
    Ok(seqs
        .into_iter()
        .zip(events)
        .map(|(seq, new)| Event {
            seq,
            thread_id: thread,
            at: ts(new.at),
            actor: new.actor,
            body: new.body,
        })
        .collect())
}

async fn insert_outbox(
    tx: &mut Tx,
    thread: ThreadId,
    rows: Vec<NewOutbox>,
    now: Timestamp,
) -> Result<(), StoreError> {
    for row in rows {
        let payload = serde_json::to_value(&row.payload)
            .map_err(|e| StoreError::corrupt_with("cannot serialise", e))?;
        query(
            "INSERT INTO outbox (id, thread_id, kind, payload, status, next_attempt_at, \
             created_at, updated_at) VALUES ($1, $2, $3, $4, 'pending', $5, $5, $5)",
        )
        .bind(row.id.0)
        .bind(thread.0)
        .bind(enum_str(&row.payload.kind())?)
        .bind(payload)
        .bind(to_db(now))
        .execute(&mut **tx)
        .await
        .map_err(store_err)?;
    }
    Ok(())
}

/// What a [`BindingUpdate`] writes to the thread's binding, as the `SET` list of the two statements
/// that apply one ([`update_binding`] and [`MARK_SENT`]), each naming its own parameters. What is
/// not given is left as it is, and the context is adopted once: the first one the agent assigned
/// stands (ADR 0055).
macro_rules! binding_set {
    ($task:literal, $state:literal, $revision:literal, $now:literal, $context:literal) => {
        concat!(
            "task_id = COALESCE(",
            $task,
            ", task_id), task_state = COALESCE(",
            $state,
            ", task_state), revision = COALESCE(",
            $revision,
            ", revision), \
             context_id = COALESCE(context_id, ",
            $context,
            "), updated_at = ",
            $now
        )
    };
}

/// [`ThreadStore::mark_sent`] in one statement (ADR 0107 row 38): `$1` the outbox row, `$2` the
/// owner and `$3` the attempt of its claim, `$4` the time, `$5` to `$8` the task id, task state,
/// revision and context of the binding update. The binding is written only for the row the claim
/// still holds, and after it (the join gives it nothing to update before), so the two are locked in
/// the order they always were. One row comes back when the claim held, whether or not the thread has
/// a binding.
const MARK_SENT: &str = concat!(
    "WITH sent AS ( \
       UPDATE outbox SET sent_at = $4, updated_at = $4 \
       WHERE id = $1 AND lease_owner = $2 AND attempts = $3 AND status = 'inflight' \
       RETURNING thread_id), \
     bound AS ( \
       UPDATE a2a_bindings b SET ",
    binding_set!("$5", "$6", "$7", "$4", "$8"),
    " FROM sent WHERE b.thread_id = sent.thread_id) \
     SELECT thread_id FROM sent"
);

async fn update_binding(
    tx: &mut Tx,
    thread: ThreadId,
    update: &BindingUpdate,
    now: Timestamp,
) -> Result<(), StoreError> {
    let task_state = update.task_state.as_ref().map(enum_str).transpose()?;
    query(concat!(
        "UPDATE a2a_bindings SET ",
        binding_set!("$2", "$3", "$4", "$5", "$6"),
        " WHERE thread_id = $1"
    ))
    .bind(thread.0)
    .bind(update.task_id.as_deref())
    .bind(task_state)
    .bind(update.revision.as_deref())
    .bind(to_db(now))
    .bind(update.context_id.as_deref().filter(|c| !c.is_empty()))
    .execute(&mut **tx)
    .await
    .map(|_| ())
    .map_err(store_err)
}

/// Marks the inbox row `applied` (the caller holds it: its claim was checked `FOR UPDATE`).
async fn finish_inbox_row(
    tx: &mut Tx,
    lease: &InboxLease,
    now: Timestamp,
) -> Result<(), StoreError> {
    query(
        "UPDATE inbox SET status = 'applied', lease_owner = NULL, lease_until = NULL, \
         updated_at = $2 WHERE id = $1",
    )
    .bind(lease.id.0)
    .bind(to_db(now))
    .execute(&mut **tx)
    .await
    .map(|_| ())
    .map_err(store_err)
}

/// `admt`: the class of the per-person admission lock (ADR 0081), apart from the prompt library's.
/// `orch_admit` (migration `0038`) takes it, so it is passed to nothing here: a migration's text cannot
/// read a Rust constant. A unit test below keeps the two equal.
#[cfg(test)]
const ADMISSION_LOCK_CLASS: i32 = 0x6164_6d74;

/// What comes before a watch key in the text its advisory lock is hashed from. The two functions of
/// migration `0040` take it, so it is passed to nothing here; a unit test below keeps them equal.
#[cfg(test)]
const WATCH_LOCK_PREFIX: &str = "orch:watch:";

async fn rollback(tx: Tx) {
    // The transaction is abandoned either way; a failed ROLLBACK closes the connection.
    let _ = tx.rollback().await;
}

/// [`ThreadStore::commit`] in `tx`, which it ends: committed when something was applied, else rolled
/// back (an early outcome and an unknown one say so; an error drops it, which rolls it back).
/// `ThreadStore::commit` begins `tx` for this alone; `admit_commit` begins it with `orch_admit`, whose
/// lock then lasts until it ends.
async fn commit_in(
    mut tx: Tx,
    thread: ThreadId,
    expected_version: i64,
    commit: Commit,
) -> Result<CommitOutcome, StoreError> {
    // `orch_commit_open` takes the locks (the thread, then the claimed outbox row, then the
    // claimed inbox row) and says whether the commit may go on, before anything is written. The
    // thread's row lock serialises every writer of the thread, so the append below leaves seq
    // without gaps and duplicates (READ COMMITTED, which `begin_commit` pins, is enough). A claimed
    // inbox row is locked while a stale `park_inbox` holding a watch key may wait for it and this
    // commit, holding the row, wants that key later: PostgreSQL detects the cycle (`40P01`), aborts
    // one side, and the store maps that to a transient error.
    let keys: Vec<&str> = commit
        .events
        .iter()
        .filter_map(|e| e.idempotency_key.as_deref())
        .collect();
    let (outbox_id, outbox_owner, outbox_attempts) = match &commit.lease {
        Some(lease) => (
            Some(lease.id.0),
            Some(lease.owner.clone()),
            Some(attempt(lease)),
        ),
        None => (None, None, None),
    };
    let (inbox_id, inbox_owner, inbox_attempts) = match &commit.inbox {
        Some(lease) => (
            Some(lease.id.0),
            Some(lease.owner.clone()),
            Some(inbox_attempt(lease)),
        ),
        None => (None, None, None),
    };
    let locked = query("SELECT * FROM orch_commit_open($1, $2, $3, $4, $5, $6, $7, $8, $9)")
        .bind(thread.0)
        .bind(expected_version)
        .bind(outbox_id)
        .bind(outbox_owner)
        .bind(outbox_attempts)
        .bind(inbox_id)
        .bind(inbox_owner)
        .bind(inbox_attempts)
        .bind(keys)
        .fetch_one(&mut *tx)
        .await
        .map_err(store_err)?;
    let outcome: String = locked.try_get("outcome").map_err(store_err)?;
    match outcome.as_str() {
        "applied" => {}
        "not_found" => {
            rollback(tx).await;
            return Err(StoreError::NotFound);
        }
        "fenced" => {
            rollback(tx).await;
            return Ok(CommitOutcome::Fenced);
        }
        "conflict" => {
            rollback(tx).await;
            return Err(StoreError::VersionConflict);
        }
        "duplicate" => {
            rollback(tx).await;
            return Ok(CommitOutcome::Duplicate);
        }
        _ => {
            rollback(tx).await;
            return Err(StoreError::corrupt(
                "orch_commit_open answered an unknown outcome",
            ));
        }
    }
    let last_seq: i64 = locked.try_get("cur_last_seq").map_err(store_err)?;
    let state: String = locked.try_get("cur_state").map_err(store_err)?;
    if commit.only_finishes_inbox() && enum_str(&commit.new_state)? == state {
        // Nothing to write to the thread. The claim and the version were checked above (a
        // "nothing to do" is only as good as the thread it was decided on); the row is
        // finished and the thread is left alone: no version bump, no wakeup.
        if let Some(lease) = &commit.inbox {
            finish_inbox_row(&mut tx, lease, commit.now).await?;
        }
        let row = query(concat!(
            "SELECT ",
            thread_cols!(),
            " FROM threads WHERE id = $1"
        ))
        .bind(thread.0)
        .fetch_one(&mut *tx)
        .await
        .map_err(store_err)?;
        let record = thread_from_row(&row)?;
        tx.commit().await.map_err(store_err)?;
        return Ok(CommitOutcome::Applied {
            thread: record,
            events: Vec::new(),
        });
    }
    let has_outbox = !commit.outbox.is_empty() || commit.finishes_outbox.is_some();
    // The usage ledger is written in this transaction (ADR 0065). First what it has not been
    // through: events a build without the ledger appended, or the log the thread had before
    // migration 0023; none at all in steady state, when `usage_through` is `last_seq`.
    let owner = UserId::new(
        &locked
            .try_get::<_, String>("cur_owner")
            .map_err(store_err)?,
    );
    let behind: i64 = locked.try_get("cur_counted_through").map_err(store_err)?;
    if behind < last_seq {
        usage::catch_up(&mut tx, thread, &owner, behind, last_seq).await?;
    }
    // The search index (ADR 0068), the same way, but **bounded**: some of what it has not been through
    // first (at most COMMIT_CATCH_UP_EVENTS events, the watermark advancing only as far as it got), with
    // the title and description of the row, then this commit's events, always. A thread stored under
    // another fold version starts again from nothing.
    let mut search_through: i64 = locked.try_get("cur_search_through").map_err(store_err)?;
    let search_fold: i32 = locked.try_get("cur_search_fold").map_err(store_err)?;
    if search_fold != orch_core::search::FOLD_VERSION {
        search::delete_index(&mut tx, thread).await?;
        search_through = 0;
    }
    let search_behind = search_through < last_seq || search_fold != orch_core::search::FOLD_VERSION;
    let (mut title_keys, mut description_keys) = (None, None);
    let mut search_reached = last_seq;
    if search_behind {
        search_reached =
            search::catch_up_before_commit(&mut tx, thread, &owner, search_through, last_seq)
                .await?;
        let title: String = locked.try_get("cur_title").map_err(store_err)?;
        let description: Option<String> = locked.try_get("cur_description").map_err(store_err)?;
        title_keys = Some(search::keys_of(Some(&title)));
        description_keys = Some(search::keys_of(description.as_deref()));
    }
    let events = insert_events(&mut tx, thread, last_seq, commit.events).await?;
    usage::fold_events(&mut tx, &owner, &events).await?;
    search::index_events(&mut tx, thread, &owner, &events).await?;
    // a title or description this commit writes is the one that is searched
    if let Some(title) = &commit.title {
        title_keys = Some(search::keys_of(Some(title)));
    }
    if let Some(description) = &commit.description {
        description_keys = Some(search::keys_of(Some(description)));
    }
    // the log's end after the append: the last seq it assigned
    let new_last_seq = events.last().map_or(last_seq, |e| e.seq);
    // the index is through the whole log only if the old part was finished; else exactly where it stopped
    let search_through_after = if search_reached >= last_seq {
        new_last_seq
    } else {
        search_reached
    };
    // The job is written with the state, under the same lock and version check; a commit
    // without one leaves the stored job alone.
    let job = commit.job.as_ref().map(job_json).transpose()?;
    let row = query(concat!(
        "UPDATE threads SET state = $2, job = COALESCE($4, job), title = COALESCE($5, title), \
         description = CASE WHEN $6::text IS NULL THEN description ELSE NULLIF($6, '') END, \
         visibility = CASE $7::text WHEN 'set' THEN $8::text WHEN 'clear' THEN 'private' \
             ELSE visibility END, \
         share_nonce = CASE $7::text WHEN 'set' THEN $9::bytea WHEN 'clear' THEN NULL \
             ELSE share_nonce END, \
         shared_at = CASE $7::text WHEN 'set' THEN $3 WHEN 'clear' THEN NULL \
             ELSE shared_at END, \
         version = version + 1, last_seq = $14, usage_through = $14, search_through = $12, \
         search_fold = $13, \
         title_terms = CASE WHEN $10::text[] IS NULL THEN title_terms \
             ELSE array_to_tsvector($10) END, \
         description_terms = CASE WHEN $11::text[] IS NULL THEN description_terms \
             ELSE array_to_tsvector($11) END, \
         updated_at = $3 \
         WHERE id = $1 RETURNING ",
        thread_cols!()
    ))
    .bind(thread.0)
    .bind(enum_str(&commit.new_state)?)
    .bind(to_db(commit.now))
    .bind(job)
    .bind(commit.title.as_deref())
    .bind(commit.description.as_deref())
    .bind(sharing_op(commit.sharing))
    .bind(sharing_level(commit.sharing))
    .bind(sharing_nonce(commit.sharing))
    .bind(title_keys)
    .bind(description_keys)
    .bind(search_through_after)
    .bind(orch_core::search::FOLD_VERSION)
    .bind(new_last_seq)
    .fetch_one(&mut *tx)
    .await
    .map_err(|e| {
        // The unique index of the link's nonce: a capability is one thread's.
        if is_unique_violation(&e, Some("threads_share_nonce")) {
            StoreError::corrupt("share nonce already in use")
        } else {
            store_err(e)
        }
    })?;
    let record = thread_from_row(&row)?;
    // The abandoned job's unsent delegations are finished before this commit's own rows
    // exist, in the same transaction (ADR 0036).
    if commit.skip_unsent_delegates {
        skip_unsent_rows(&mut *tx, thread, commit.now).await?;
    }
    insert_outbox(&mut tx, thread, commit.outbox, commit.now).await?;
    if let Some(update) = &commit.binding {
        update_binding(&mut tx, thread, update, commit.now).await?;
    }
    let rearmed =
        insert_watches_and_timers(&mut tx, thread, &commit.watches, commit.timers, commit.now)
            .await?;
    if let Some(lease) = &commit.inbox {
        finish_inbox_row(&mut tx, lease, commit.now).await?;
    }
    if let (Some(lease), Some(outcome)) = (&commit.lease, commit.finishes_outbox.clone()) {
        finish_outbox_row(&mut tx, lease, outcome, commit.now).await?;
    }
    notify_commit(&mut tx, thread, has_outbox, rearmed).await?;
    tx.commit().await.map_err(store_err)?;
    Ok(CommitOutcome::Applied {
        thread: record,
        events,
    })
}

impl ThreadStore for PgStore {
    async fn ping(&self) -> Result<(), StoreError> {
        query("SELECT 1")
            .execute(&self.pool)
            .await
            .map(|_| ())
            .map_err(store_err)
    }

    async fn create_thread(
        &self,
        new: NewThreadRecord,
        first: Commit,
    ) -> Result<(ThreadRecord, Vec<Event>), StoreError> {
        self.create(new, None, first).await
    }

    async fn fork_thread(
        &self,
        new: NewThreadRecord,
        origin: ForkOrigin,
        first: Commit,
    ) -> Result<(ThreadRecord, Vec<Event>), StoreError> {
        self.create(new, Some(origin), first).await
    }

    async fn open_child_thread(
        &self,
        new: NewThreadRecord,
        first: Commit,
    ) -> Result<ChildThread, StoreError> {
        self.open_child(new, first).await
    }

    async fn child_threads(
        &self,
        owner: &UserId,
        parent: ThreadId,
    ) -> Result<Vec<ThreadRecord>, StoreError> {
        let rows = query(concat!(
            "SELECT ",
            thread_cols!(),
            " FROM threads WHERE owner = $1 AND child_of = $2 ORDER BY created_at, id LIMIT 1000"
        ))
        .bind(owner.as_str())
        .bind(parent.0)
        .fetch_all(&self.pool)
        .await
        .map_err(store_err)?;
        rows.iter().map(thread_from_row).collect()
    }

    async fn fork_family(
        &self,
        owner: &UserId,
        thread: ThreadId,
    ) -> Result<Vec<ForkNode>, StoreError> {
        // Up from `thread` along edit links to the thread the family started from, then down from
        // it along edit links. The depth bounds are belts: a thread's parent is older than it, so
        // the links cannot loop.
        query(FORK_FAMILY)
            .bind(thread.0)
            .bind(owner.as_str())
            .fetch_all(&self.pool)
            .await
            .map_err(store_err)?
            .iter()
            .map(fork_node_from_row)
            .collect()
    }

    async fn get_thread(
        &self,
        owner: Option<&UserId>,
        id: ThreadId,
    ) -> Result<Option<ThreadRecord>, StoreError> {
        query(concat!(
            "SELECT ",
            thread_cols!(),
            " FROM threads WHERE id = $1 AND ($2::text IS NULL OR owner = $2)"
        ))
        .bind(id.0)
        .bind(owner.map(UserId::as_str))
        .fetch_optional(&self.pool)
        .await
        .map_err(store_err)?
        .as_ref()
        .map(thread_from_row)
        .transpose()
    }

    async fn thread_by_share_nonce(
        &self,
        nonce: &[u8; NONCE_LEN],
    ) -> Result<Option<ThreadRecord>, StoreError> {
        query(concat!(
            "SELECT ",
            thread_cols!(),
            " FROM threads WHERE share_nonce = $1"
        ))
        .bind(nonce.as_slice())
        .fetch_optional(&self.pool)
        .await
        .map_err(store_err)?
        .as_ref()
        .map(thread_from_row)
        .transpose()
    }

    async fn list_threads(
        &self,
        owner: &UserId,
        listing: ThreadListing,
    ) -> Result<Vec<ThreadRecord>, StoreError> {
        match listing.order {
            ListOrder::Recent => self.list_recent(owner, &listing).await,
            ListOrder::Rail => self.list_rail(owner, &listing).await,
        }
    }

    async fn arrange_thread(
        &self,
        owner: &UserId,
        id: ThreadId,
        change: Arrangement,
        now: Timestamp,
    ) -> Result<ThreadRecord, StoreError> {
        let mut tx = self.pool.begin().await.map_err(store_err)?;
        let outcome = arrange(&mut tx, owner, id, change, now).await;
        match outcome {
            Ok(record) => {
                tx.commit().await.map_err(store_err)?;
                Ok(record)
            }
            Err(e) => {
                rollback(tx).await;
                Err(e)
            }
        }
    }

    async fn delete_threads(
        &self,
        owner: &UserId,
        threads: &[(ThreadId, i64)],
        now: Timestamp,
    ) -> Result<(), StoreError> {
        let mut tx = self.pool.begin().await.map_err(store_err)?;
        match delete(&mut tx, owner, threads, now).await {
            Ok(()) => tx.commit().await.map_err(store_err),
            Err(e) => {
                rollback(tx).await;
                Err(e)
            }
        }
    }

    async fn claim_purges(
        &self,
        owner: &str,
        limit: u32,
        lease: Duration,
        now: Timestamp,
    ) -> Result<Vec<ThreadId>, StoreError> {
        // One statement, as `claim_inbox`: candidates are picked oldest first under
        // `FOR UPDATE SKIP LOCKED`, so concurrent claimers get disjoint rows.
        let rows = query(
            "WITH c AS ( \
               SELECT thread_id FROM thread_purges \
               WHERE lease_until IS NULL OR lease_until <= $1 \
               ORDER BY deleted_at, thread_id LIMIT $4 FOR UPDATE SKIP LOCKED) \
             UPDATE thread_purges SET lease_owner = $2, lease_until = $3, attempts = attempts + 1 \
             WHERE thread_id IN (SELECT thread_id FROM c) RETURNING deleted_at, thread_id",
        )
        .bind(to_db(now))
        .bind(owner)
        .bind(to_db(plus(ts(now), lease)))
        .bind(i64::from(limit))
        .fetch_all(&self.pool)
        .await
        .map_err(store_err)?;
        let mut rows = rows
            .iter()
            .map(|row| {
                Ok((
                    get_ts(row, "deleted_at")?,
                    row.try_get::<_, uuid::Uuid>("thread_id")
                        .map_err(store_err)?,
                ))
            })
            .collect::<Result<Vec<_>, StoreError>>()?;
        rows.sort();
        Ok(rows.into_iter().map(|(_, id)| ThreadId(id)).collect())
    }

    async fn idle_threads(
        &self,
        before: Timestamp,
        after: Option<(Timestamp, ThreadId)>,
        limit: u32,
    ) -> Result<Vec<IdleThread>, StoreError> {
        let (after_at, after_id) = match after {
            Some((at, id)) => (Some(to_db(at)), Some(id.0)),
            None => (None, None),
        };
        let rows = query(
            "SELECT id, owner, updated_at FROM threads \
             WHERE child_of IS NULL AND state NOT IN ('queued', 'working', 'verifying') \
               AND updated_at < $1 \
               AND ($2::timestamptz IS NULL OR (updated_at, id) > ($2, $3::uuid)) \
             ORDER BY updated_at, id LIMIT $4",
        )
        .bind(to_db(before))
        .bind(after_at)
        .bind(after_id)
        .bind(i64::from(limit))
        .fetch_all(&self.pool)
        .await
        .map_err(store_err)?;
        rows.iter()
            .map(|row| {
                Ok(IdleThread {
                    id: ThreadId(row.try_get::<_, uuid::Uuid>("id").map_err(store_err)?),
                    owner: UserId::new(&row.try_get::<_, String>("owner").map_err(store_err)?),
                    updated_at: get_ts(row, "updated_at")?,
                })
            })
            .collect()
    }

    async fn finish_purge(&self, thread: ThreadId) -> Result<(), StoreError> {
        query("DELETE FROM thread_purges WHERE thread_id = $1")
            .bind(thread.0)
            .execute(&self.pool)
            .await
            .map(|_| ())
            .map_err(store_err)
    }

    async fn purges_pending(&self) -> Result<u64, StoreError> {
        let n: i64 = query_scalar("SELECT count(*) FROM thread_purges")
            .fetch_one(&self.pool)
            .await
            .map_err(store_err)?;
        Ok(u64::try_from(n).unwrap_or(0))
    }

    async fn admit_create_thread(
        &self,
        limit: u32,
        new: NewThreadRecord,
        first: Commit,
    ) -> Result<Admission, StoreError> {
        // One transaction: `orch_admit` takes the person's transaction-scoped lock and counts, then
        // the thread and its first delegation are written under it (ADR 0081, decision 3). The lock
        // is taken before the thread's row, always, as `admit_commit` takes it.
        let mut tx = self.begin_commit().await?;
        let limit = i32::try_from(limit).unwrap_or(i32::MAX);
        let admission = query("SELECT * FROM orch_admit($1, $2)")
            .bind(new.owner.as_str())
            .bind(limit)
            .fetch_one(&mut *tx)
            .await
            .map_err(store_err)?;
        let outcome: String = admission.try_get("outcome").map_err(store_err)?;
        if outcome.as_str() != "admitted" {
            let running: i32 = admission.try_get("running").map_err(store_err)?;
            rollback(tx).await;
            return Ok(Admission::NoRoom {
                running: u32::try_from(running).unwrap_or(u32::MAX),
            });
        }
        let created = self
            .insert_thread_in(&mut tx, new, None, first, false)
            .await;
        let created = match created {
            Ok(created) => created,
            Err(e) => {
                rollback(tx).await;
                return Err(e);
            }
        };
        let ChildThread::Created { thread, events } = created else {
            rollback(tx).await;
            return Err(StoreError::corrupt("a thread that is no child exists"));
        };
        tx.commit().await.map_err(store_err)?;
        Ok(Admission::Admitted(CommitOutcome::Applied {
            thread,
            events,
        }))
    }

    async fn admit_commit(
        &self,
        owner: &UserId,
        limit: u32,
        thread: ThreadId,
        expected_version: i64,
        commit: Commit,
    ) -> Result<Admission, StoreError> {
        // One transaction, on one connection. `orch_admit` takes the person's transaction-scoped
        // lock and then counts; the lock lasts until this transaction ends, so the count and the
        // commit below are one step per person: the next admission of theirs counts this job.
        // The lock is taken before the thread's row lock, always, and `commit` takes none.
        let mut tx = self.begin_commit().await?;
        let limit = i32::try_from(limit).unwrap_or(i32::MAX);
        let admission = query("SELECT * FROM orch_admit($1, $2)")
            .bind(owner.as_str())
            .bind(limit)
            .fetch_one(&mut *tx)
            .await
            .map_err(store_err)?;
        let outcome: String = admission.try_get("outcome").map_err(store_err)?;
        match outcome.as_str() {
            "admitted" => commit_in(tx, thread, expected_version, commit)
                .await
                .map(Admission::Admitted),
            "no_room" => {
                let running: i32 = admission.try_get("running").map_err(store_err)?;
                rollback(tx).await;
                Ok(Admission::NoRoom {
                    running: u32::try_from(running).unwrap_or(u32::MAX),
                })
            }
            _ => {
                rollback(tx).await;
                Err(StoreError::corrupt(
                    "orch_admit answered an unknown outcome",
                ))
            }
        }
    }

    async fn commit(
        &self,
        thread: ThreadId,
        expected_version: i64,
        commit: Commit,
    ) -> Result<CommitOutcome, StoreError> {
        let tx = self.begin_commit().await?;
        commit_in(tx, thread, expected_version, commit).await
    }

    async fn list_events(
        &self,
        thread: ThreadId,
        after: i64,
        limit: u32,
    ) -> Result<Vec<Event>, StoreError> {
        query(
            "SELECT seq, at, kind, actor, data FROM events \
             WHERE thread_id = $1 AND seq > $2 ORDER BY seq LIMIT $3",
        )
        .bind(thread.0)
        .bind(after)
        .bind(i64::from(limit))
        .fetch_all(&self.pool)
        .await
        .map_err(store_err)?
        .iter()
        .map(|row| event_from_row(thread, row))
        .collect()
    }

    async fn ui_catalog_event(
        &self,
        thread: ThreadId,
        digest: &str,
    ) -> Result<Option<Event>, StoreError> {
        query(
            "SELECT seq, at, kind, actor, data FROM events \
             WHERE thread_id = $1 AND kind = 'ui_catalog' AND data ->> 'digest' = $2 \
             ORDER BY seq DESC LIMIT 1",
        )
        .bind(thread.0)
        .bind(digest)
        .fetch_optional(&self.pool)
        .await
        .map_err(store_err)?
        .as_ref()
        .map(|row| event_from_row(thread, row))
        .transpose()
    }

    async fn latest_events(
        &self,
        thread: ThreadId,
        kind: EventKind,
        limit: u32,
    ) -> Result<Vec<Event>, StoreError> {
        query(
            "SELECT seq, at, kind, actor, data FROM events \
             WHERE thread_id = $1 AND kind = $2 ORDER BY seq DESC LIMIT $3",
        )
        .bind(thread.0)
        .bind(kind.as_str())
        .bind(i64::from(limit))
        .fetch_all(&self.pool)
        .await
        .map_err(store_err)?
        .iter()
        .map(|row| event_from_row(thread, row))
        .collect()
    }

    async fn user_messages(
        &self,
        thread: ThreadId,
        after: i64,
        limit: u32,
    ) -> Result<Vec<Event>, StoreError> {
        // the index `events_thread_kind_seq` (migration 0045) is this statement
        query(
            "SELECT seq, at, kind, actor, data FROM events \
             WHERE thread_id = $1 AND kind = 'user_message' AND seq > $2 ORDER BY seq LIMIT $3",
        )
        .bind(thread.0)
        .bind(after)
        .bind(i64::from(limit))
        .fetch_all(&self.pool)
        .await
        .map_err(store_err)?
        .iter()
        .map(|row| event_from_row(thread, row))
        .collect()
    }

    async fn messages_since(
        &self,
        owner: &UserId,
        since: Timestamp,
    ) -> Result<Vec<Timestamp>, StoreError> {
        // A person's messages of the minute, over the log: the thread's owner and the event's
        // time (ADR 0081, decision 3). No index of its own yet: the window is one minute.
        let rows = query(
            "SELECT e.at FROM events e JOIN threads t ON t.id = e.thread_id \
             WHERE t.owner = $1 AND e.kind = $2 AND e.at >= $3 ORDER BY e.at",
        )
        .bind(owner.as_str())
        .bind(EventKind::UserMessage.as_str())
        .bind(to_db(since))
        .fetch_all(&self.pool)
        .await
        .map_err(store_err)?;
        rows.iter()
            .map(|row| row.try_get::<_, Timestamp>("at").map_err(store_err))
            .collect()
    }

    async fn key_recorded(&self, thread: ThreadId, key: &str) -> Result<bool, StoreError> {
        Ok(
            query("SELECT 1 FROM events WHERE thread_id = $1 AND idempotency_key = $2 LIMIT 1")
                .bind(thread.0)
                .bind(key)
                .fetch_optional(&self.pool)
                .await
                .map_err(store_err)?
                .is_some(),
        )
    }

    async fn thread_pick(&self, thread: ThreadId) -> Result<orch_core::ModelPick, StoreError> {
        let row = query("SELECT pick FROM threads WHERE id = $1")
            .bind(thread.0)
            .fetch_optional(&self.pool)
            .await
            .map_err(store_err)?;
        let Some(row) = row else {
            return Ok(orch_core::ModelPick::default());
        };
        let value = row
            .try_get::<_, Option<serde_json::Value>>("pick")
            .map_err(store_err)?;
        value
            .map(serde_json::from_value)
            .transpose()
            .map_err(|e| StoreError::corrupt_with("cannot read the thread's pick", e))
            .map(Option::unwrap_or_default)
    }

    async fn set_thread_pick(
        &self,
        owner: &UserId,
        thread: ThreadId,
        pick: orch_core::ModelPick,
    ) -> Result<(), StoreError> {
        let value = (!pick.is_empty())
            .then(|| serde_json::to_value(&pick))
            .transpose()
            .map_err(|e| StoreError::corrupt_with("cannot serialise the thread's pick", e))?;
        let done = query("UPDATE threads SET pick = $3 WHERE id = $1 AND owner = $2")
            .bind(thread.0)
            .bind(owner.as_str())
            .bind(value)
            .execute(&self.pool)
            .await
            .map_err(store_err)?;
        if done.rows_affected() == 0 {
            return Err(StoreError::NotFound);
        }
        Ok(())
    }

    async fn get_binding(&self, thread: ThreadId) -> Result<Option<AgentBinding>, StoreError> {
        query(
            "SELECT thread_id, agent_id, context_id, task_id, task_state, revision \
             FROM a2a_bindings WHERE thread_id = $1",
        )
        .bind(thread.0)
        .fetch_optional(&self.pool)
        .await
        .map_err(store_err)?
        .as_ref()
        .map(binding_from_row)
        .transpose()
    }

    async fn claim_outbox(
        &self,
        owner: &str,
        now: Timestamp,
        lease: Duration,
        limit: u32,
        order: ClaimOrder,
    ) -> Result<Vec<OutboxItem>, StoreError> {
        // One statement either way; the rows are locked `FOR UPDATE SKIP LOCKED`, so concurrent
        // claimers get disjoint rows, and the statement returns them oldest first.
        let sql = match order {
            ClaimOrder::Fair => CLAIM_FAIR,
            ClaimOrder::Fifo => CLAIM_FIFO,
        };
        query(sql)
            .bind(to_db(now))
            .bind(owner)
            .bind(to_db(plus(ts(now), lease)))
            .bind(i64::from(limit))
            .fetch_all(&self.pool)
            .await
            .map_err(store_err)?
            .iter()
            .map(outbox_from_row)
            .collect()
    }

    async fn renew_lease(&self, lease: &Lease, until: Timestamp) -> Result<bool, StoreError> {
        query(
            "UPDATE outbox SET lease_until = $4 \
             WHERE id = $1 AND lease_owner = $2 AND attempts = $3 AND status = 'inflight'",
        )
        .bind(lease.id.0)
        .bind(&lease.owner)
        .bind(attempt(lease))
        .bind(to_db(until))
        .execute(&self.pool)
        .await
        .map(|r| r.rows_affected() == 1)
        .map_err(store_err)
    }

    async fn mark_sent(
        &self,
        lease: &Lease,
        binding: BindingUpdate,
        now: Timestamp,
    ) -> Result<bool, StoreError> {
        let task_state = binding.task_state.as_ref().map(enum_str).transpose()?;
        // One statement, so one transaction: the row and the binding are written, or neither.
        query(MARK_SENT)
            .bind(lease.id.0)
            .bind(&lease.owner)
            .bind(attempt(lease))
            .bind(to_db(now))
            .bind(binding.task_id.as_deref())
            .bind(task_state)
            .bind(binding.revision.as_deref())
            .bind(binding.context_id.as_deref().filter(|c| !c.is_empty()))
            .fetch_optional(&self.pool)
            .await
            .map(|sent| sent.is_some())
            .map_err(store_err)
    }

    async fn mark_verify_sent(
        &self,
        lease: &Lease,
        task_id: String,
        now: Timestamp,
    ) -> Result<bool, StoreError> {
        query(
            "UPDATE outbox SET sent_at = $4, task_id = $5, updated_at = $4 \
             WHERE id = $1 AND lease_owner = $2 AND attempts = $3 AND status = 'inflight'",
        )
        .bind(lease.id.0)
        .bind(&lease.owner)
        .bind(attempt(lease))
        .bind(to_db(now))
        .bind(task_id)
        .execute(&self.pool)
        .await
        .map(|r| r.rows_affected() == 1)
        .map_err(store_err)
    }

    async fn retry_outbox(
        &self,
        lease: &Lease,
        next_attempt_at: Timestamp,
        error: String,
    ) -> Result<bool, StoreError> {
        query(
            "UPDATE outbox SET status = 'pending', next_attempt_at = $4, lease_owner = NULL, \
             lease_until = NULL, last_error = $5, updated_at = clock_timestamp() \
             WHERE id = $1 AND lease_owner = $2 AND attempts = $3 AND status = 'inflight'",
        )
        .bind(lease.id.0)
        .bind(&lease.owner)
        .bind(attempt(lease))
        .bind(to_db(next_attempt_at))
        .bind(error)
        .execute(&self.pool)
        .await
        .map(|r| r.rows_affected() == 1)
        .map_err(store_err)
    }

    async fn wait_outbox(
        &self,
        lease: &Lease,
        next_attempt_at: Timestamp,
        note: String,
    ) -> Result<bool, StoreError> {
        // `retry_outbox` and the claim given back: `attempts`, the fencing token, is not touched.
        query(
            "UPDATE outbox SET status = 'pending', next_attempt_at = $4, lease_owner = NULL, \
             lease_until = NULL, last_error = $5, refunded = refunded + 1, \
             updated_at = clock_timestamp() \
             WHERE id = $1 AND lease_owner = $2 AND attempts = $3 AND status = 'inflight'",
        )
        .bind(lease.id.0)
        .bind(&lease.owner)
        .bind(attempt(lease))
        .bind(to_db(next_attempt_at))
        .bind(note)
        .execute(&self.pool)
        .await
        .map(|r| r.rows_affected() == 1)
        .map_err(store_err)
    }

    async fn complete_outbox(
        &self,
        lease: &Lease,
        outcome: OutboxFinal,
        now: Timestamp,
    ) -> Result<bool, StoreError> {
        let (status, error) = outbox_outcome(outcome);
        let done = query(OUTBOX_FINISH)
            .bind(lease.id.0)
            .bind(&lease.owner)
            .bind(attempt(lease))
            .bind(status)
            .bind(error)
            .bind(to_db(now))
            .execute(&self.pool)
            .await
            .map(|r| r.rows_affected() == 1)
            .map_err(store_err)?;
        if done {
            // A finished delegate releases the thread's next one.
            notify_outbox(&self.pool).await?;
        }
        Ok(done)
    }

    async fn requeue_as_delegate(&self, lease: &Lease, now: Timestamp) -> Result<bool, StoreError> {
        let mut tx = self.pool.begin().await.map_err(store_err)?;
        let held = query(
            "SELECT payload FROM outbox \
             WHERE id = $1 AND lease_owner = $2 AND attempts = $3 AND status = 'inflight' \
               AND kind = 'steer' FOR UPDATE",
        )
        .bind(lease.id.0)
        .bind(&lease.owner)
        .bind(attempt(lease))
        .fetch_optional(&mut *tx)
        .await
        .map_err(store_err)?;
        let Some(held) = held else {
            rollback(tx).await;
            return Ok(false);
        };
        let payload: serde_json::Value = held.try_get("payload").map_err(store_err)?;
        let payload: OutboxPayload = serde_json::from_value(payload)
            .map_err(|e| StoreError::corrupt_with("outbox payload", e))?;
        let Some(delegate) = payload.steer_as_delegate() else {
            rollback(tx).await;
            return Ok(false);
        };
        let delegate = serde_json::to_value(&delegate)
            .map_err(|e| StoreError::corrupt_with("outbox payload", e))?;
        // `ord` and `created_at` stay: the delegation keeps the steer's place in the thread's order
        query(
            "UPDATE outbox SET kind = 'delegate', payload = $2, status = 'pending', \
             next_attempt_at = $3, lease_owner = NULL, lease_until = NULL, updated_at = $3 \
             WHERE id = $1",
        )
        .bind(lease.id.0)
        .bind(delegate)
        .bind(to_db(now))
        .execute(&mut *tx)
        .await
        .map_err(store_err)?;
        notify_outbox(&mut *tx).await?;
        tx.commit().await.map_err(store_err)?;
        Ok(true)
    }

    async fn skip_unsent_delegates(
        &self,
        thread: ThreadId,
        now: Timestamp,
    ) -> Result<u32, StoreError> {
        skip_unsent_rows(&self.pool, thread, now).await
    }

    async fn release_leases(&self, owner: &str, now: Timestamp) -> Result<u32, StoreError> {
        let n = query(
            "UPDATE outbox SET lease_until = $2, updated_at = $2 \
             WHERE status = 'inflight' AND lease_owner = $1",
        )
        .bind(owner)
        .bind(to_db(now))
        .execute(&self.pool)
        .await
        .map(|r| u32::try_from(r.rows_affected()).unwrap_or(u32::MAX))
        .map_err(store_err)?;
        if n > 0 {
            notify_outbox(&self.pool).await?;
        }
        Ok(n)
    }

    async fn outbox_stats(&self, now: Timestamp) -> Result<OutboxStats, StoreError> {
        // One scan of the `outbox_open` partial index (only open rows are in it). Due is
        // `orch_outbox_due_at`, as the claims have it; a due row became due at its next attempt
        // when it is `pending`, at the end of its lease when it is `inflight`. `count(*)` is
        // bigint, and the aggregate of no row is 0 / NULL, so an empty outbox gives zeros and
        // `None`.
        let row = query(
            "SELECT \
               count(*) FILTER (WHERE orch_outbox_due_at(status, next_attempt_at, lease_until, $1)) \
                 AS due, \
               count(*) FILTER (WHERE status = 'pending' AND next_attempt_at > $1) AS waiting, \
               count(*) FILTER (WHERE status = 'inflight' AND lease_until > $1) AS leased, \
               min(CASE status WHEN 'pending' THEN next_attempt_at ELSE lease_until END) \
                 FILTER (WHERE orch_outbox_due_at(status, next_attempt_at, lease_until, $1)) \
                 AS oldest_due_at \
             FROM outbox WHERE status IN ('pending', 'inflight')",
        )
        .bind(to_db(now))
        .fetch_one(&self.pool)
        .await
        .map_err(store_err)?;
        let count = |name: &str| -> Result<u64, StoreError> {
            let n: i64 = row.try_get(name).map_err(store_err)?;
            u64::try_from(n).map_err(|e| StoreError::corrupt_with("negative outbox count", e))
        };
        Ok(OutboxStats {
            due: count("due")?,
            waiting: count("waiting")?,
            leased: count("leased")?,
            oldest_due_at: get_ts_opt(&row, "oldest_due_at")?,
        })
    }

    async fn get_outbox(&self, id: OutboxId) -> Result<Option<OutboxItem>, StoreError> {
        query(concat!(
            "SELECT ",
            outbox_cols!(),
            " FROM outbox WHERE id = $1"
        ))
        .bind(id.0)
        .fetch_optional(&self.pool)
        .await
        .map_err(store_err)?
        .as_ref()
        .map(outbox_from_row)
        .transpose()
    }

    async fn list_open_outbox(&self, thread: ThreadId) -> Result<Vec<OutboxItem>, StoreError> {
        query(concat!(
            "SELECT ",
            outbox_cols!(),
            " FROM outbox WHERE thread_id = $1 AND status IN ('pending', 'inflight') ORDER BY ord"
        ))
        .bind(thread.0)
        .fetch_all(&self.pool)
        .await
        .map_err(store_err)?
        .iter()
        .map(outbox_from_row)
        .collect()
    }

    async fn receive(&self, row: NewInbox, now: Timestamp) -> Result<Received, StoreError> {
        let payload = serde_json::to_value(&row.payload)
            .map_err(|e| StoreError::corrupt_with("cannot serialise", e))?;
        let stored = query(
            "INSERT INTO inbox (id, source, idempotency_key, kind, payload, correlation, status, \
             available_at, created_at, updated_at) \
             VALUES ($1, $2, $3, $4, $5, $6, 'pending', $7, $7, $7) \
             ON CONFLICT (source, idempotency_key) DO NOTHING",
        )
        .bind(row.id.0)
        .bind(&row.source)
        .bind(&row.idempotency_key)
        .bind(row.payload.kind())
        .bind(payload)
        .bind(row.correlation.as_deref())
        .bind(to_db(now))
        .execute(&self.pool)
        .await
        .map(|r| r.rows_affected() == 1)
        .map_err(store_err)?;
        if !stored {
            return Ok(Received::Duplicate);
        }
        notify_inbox(&self.pool).await?;
        Ok(Received::Stored { id: row.id })
    }

    async fn claim_inbox(
        &self,
        owner: &str,
        now: Timestamp,
        lease: Duration,
        limit: u32,
    ) -> Result<Vec<InboxItem>, StoreError> {
        // One statement, as `claim_outbox`: candidates are picked earliest first under
        // `FOR UPDATE SKIP LOCKED`, so concurrent claimers get disjoint rows, and a timer
        // whose `available_at` is still ahead of `now` is not a candidate. The claim does not move
        // `available_at`, and the statement returns the rows in the order it chose them in.
        query(concat!(
            "WITH c AS ( \
               SELECT id FROM inbox \
               WHERE (status = 'pending' AND available_at <= $1) \
                  OR (status = 'inflight' AND lease_until <= $1) \
               ORDER BY available_at, id LIMIT $4 FOR UPDATE SKIP LOCKED), \
             claimed AS ( \
               UPDATE inbox SET status = 'inflight', lease_owner = $2, lease_until = $3, \
                 attempts = attempts + 1, updated_at = $1 \
               WHERE id IN (SELECT id FROM c) RETURNING ",
            inbox_cols!(),
            ") SELECT ",
            inbox_cols!(),
            " FROM claimed ORDER BY available_at, id"
        ))
        .bind(to_db(now))
        .bind(owner)
        .bind(to_db(plus(ts(now), lease)))
        .bind(i64::from(limit))
        .fetch_all(&self.pool)
        .await
        .map_err(store_err)?
        .iter()
        .map(inbox_from_row)
        .collect()
    }

    async fn park_inbox(&self, lease: &InboxLease, now: Timestamp) -> Result<Parking, StoreError> {
        // `orch_inbox_park` takes the watch key's lock, looks for the watch after it and moves the
        // row; the transaction keeps the lock until the wakeup is sent with the commit.
        let mut tx = self.begin_commit().await?;
        let parked = query("SELECT * FROM orch_inbox_park($1, $2, $3, $4)")
            .bind(lease.id.0)
            .bind(&lease.owner)
            .bind(inbox_attempt(lease))
            .bind(to_db(now))
            .fetch_one(&mut *tx)
            .await
            .map_err(store_err)?;
        let outcome: String = parked.try_get("outcome").map_err(store_err)?;
        let parking = match outcome.as_str() {
            "parked" => Parking::Parked,
            "rearmed" => Parking::Rearmed,
            "lost" => {
                rollback(tx).await;
                return Ok(Parking::Lost);
            }
            _ => {
                rollback(tx).await;
                return Err(StoreError::corrupt(
                    "orch_inbox_park answered an unknown outcome",
                ));
            }
        };
        if parking == Parking::Rearmed {
            notify_inbox(&mut *tx).await?;
        }
        tx.commit().await.map_err(store_err)?;
        Ok(parking)
    }

    async fn retry_inbox(
        &self,
        lease: &InboxLease,
        available_at: Timestamp,
        error: String,
    ) -> Result<bool, StoreError> {
        query(
            "UPDATE inbox SET status = 'pending', available_at = $4, lease_owner = NULL, \
             lease_until = NULL, last_error = $5, updated_at = clock_timestamp() \
             WHERE id = $1 AND lease_owner = $2 AND attempts = $3 AND status = 'inflight'",
        )
        .bind(lease.id.0)
        .bind(&lease.owner)
        .bind(inbox_attempt(lease))
        .bind(to_db(available_at))
        .bind(error)
        .execute(&self.pool)
        .await
        .map(|r| r.rows_affected() == 1)
        .map_err(store_err)
    }

    async fn complete_inbox(
        &self,
        lease: &InboxLease,
        outcome: InboxFinal,
        now: Timestamp,
    ) -> Result<bool, StoreError> {
        let (status, error) = match outcome {
            InboxFinal::Applied => ("applied", None),
            InboxFinal::Dead { error } => ("dead", Some(error)),
        };
        query(
            "UPDATE inbox SET status = $4, last_error = COALESCE($5, last_error), \
             lease_owner = NULL, lease_until = NULL, updated_at = $6 \
             WHERE id = $1 AND lease_owner = $2 AND attempts = $3 AND status = 'inflight'",
        )
        .bind(lease.id.0)
        .bind(&lease.owner)
        .bind(inbox_attempt(lease))
        .bind(status)
        .bind(error)
        .bind(to_db(now))
        .execute(&self.pool)
        .await
        .map(|r| r.rows_affected() == 1)
        .map_err(store_err)
    }

    async fn expire_parked_inbox(
        &self,
        parked_at_or_before: Timestamp,
        now: Timestamp,
    ) -> Result<u32, StoreError> {
        // Rows are locked in id order and a row somebody else holds is left for the next pass,
        // so this statement never waits for a row lock and cannot be part of a deadlock. (A
        // row held by a re-arm is not expired anyway: it is not parked any more.)
        query(
            "WITH c AS ( \
               SELECT id FROM inbox WHERE status = 'parked' AND parked_at <= $1 \
               ORDER BY id FOR UPDATE SKIP LOCKED) \
             UPDATE inbox SET status = 'expired', updated_at = $2 \
             WHERE id IN (SELECT id FROM c)",
        )
        .bind(to_db(parked_at_or_before))
        .bind(to_db(now))
        .execute(&self.pool)
        .await
        .map(|r| u32::try_from(r.rows_affected()).unwrap_or(u32::MAX))
        .map_err(store_err)
    }

    async fn release_inbox_leases(&self, owner: &str, now: Timestamp) -> Result<u32, StoreError> {
        let n = query(
            "UPDATE inbox SET lease_until = $2, refunded = refunded + 1, updated_at = $2 \
             WHERE status = 'inflight' AND lease_owner = $1",
        )
        .bind(owner)
        .bind(to_db(now))
        .execute(&self.pool)
        .await
        .map(|r| u32::try_from(r.rows_affected()).unwrap_or(u32::MAX))
        .map_err(store_err)?;
        if n > 0 {
            notify_inbox(&self.pool).await?;
        }
        Ok(n)
    }

    async fn get_watch(&self, key: &str) -> Result<Option<ThreadId>, StoreError> {
        let row = query("SELECT thread_id FROM watches WHERE key = $1")
            .bind(key)
            .fetch_optional(&self.pool)
            .await
            .map_err(store_err)?;
        row.map(|r| r.try_get("thread_id").map(ThreadId).map_err(store_err))
            .transpose()
    }

    async fn get_inbox(&self, id: InboxId) -> Result<Option<InboxItem>, StoreError> {
        query(concat!(
            "SELECT ",
            inbox_cols!(),
            " FROM inbox WHERE id = $1"
        ))
        .bind(id.0)
        .fetch_optional(&self.pool)
        .await
        .map_err(store_err)?
        .as_ref()
        .map(inbox_from_row)
        .transpose()
    }

    async fn find_inbox(
        &self,
        source: &str,
        idempotency_key: &str,
    ) -> Result<Option<InboxItem>, StoreError> {
        query(concat!(
            "SELECT ",
            inbox_cols!(),
            " FROM inbox WHERE source = $1 AND idempotency_key = $2"
        ))
        .bind(source)
        .bind(idempotency_key)
        .fetch_optional(&self.pool)
        .await
        .map_err(store_err)?
        .as_ref()
        .map(inbox_from_row)
        .transpose()
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    /// `migrations!` names its files one by one: a file added to `migrations/` and not to the
    /// list would never run.
    #[test]
    fn the_migrations_listed_are_the_files_of_the_directory() {
        let migrator = migrator().unwrap();
        migrator
            .check_directory(std::path::Path::new(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/migrations"
            )))
            .unwrap();
        let first = &migrator.migrations()[0];
        assert_eq!((first.version(), first.description()), (1, "init"));
        assert_eq!(migrator.migrations().len(), 45);
    }

    /// `orch_watch_arm` and `orch_inbox_park` take one lock for a watch key, in their own text, and
    /// it must be the one a build before them takes in a statement of its own
    /// (`hashtextextended('orch:watch:<key>', 0)`): with another one, a park and the commit adding
    /// its watch would not wait for each other, between the two functions or during a rollout.
    #[test]
    fn both_watch_functions_take_the_watch_key_lock() {
        let sql = include_str!("../migrations/0040_orch_claims.sql");
        for key in ["v_key", "v_correlation"] {
            let call = format!(
                "pg_advisory_xact_lock(hashtextextended('{WATCH_LOCK_PREFIX}' || {key}, 0))"
            );
            assert_eq!(sql.matches(&call).count(), 1, "{call}");
        }
        assert_eq!(sql.matches("PERFORM pg_advisory").count(), 2);
    }

    /// `orch_admit` takes the admission lock with a number of its own text, which must be
    /// [`ADMISSION_LOCK_CLASS`], the key a build before it takes in a statement of its own: with
    /// another one, the replicas of a rollout would not exclude each other.
    #[test]
    fn orch_admit_takes_the_admission_lock_class() {
        let sql = include_str!("../migrations/0038_orch_admit.sql");
        let call = format!("pg_advisory_xact_lock({ADMISSION_LOCK_CLASS}, hashtext(p_owner))");
        assert!(sql.contains(&call), "{call}");
    }
}
