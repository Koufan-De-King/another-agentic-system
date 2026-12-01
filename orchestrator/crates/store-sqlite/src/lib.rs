//! SQLite implementation of the orchestrator's [`ThreadStore`] port (ADR 0076 decision 3, sys#382
//! E2).
//!
//! # One file, one process
//!
//! The store is a single SQLite file in WAL mode, and it belongs to one process (ADR 0076
//! decision 6: a thread has one home, and the home's store holds its log, and nothing else writes
//! it). [`open`](SqliteStore::open) takes an exclusive advisory lock on `<path>.lock`, named after
//! the file's real path so that a symlink and its target share it, and refuses a second process
//! with [`StoreError::Refused`]`("already_open")`. The operating system releases the lock when the
//! process exits, including a `SIGKILL`, so a restart opens the file at once.
//!
//! # What this crate is, in this milestone
//!
//! **`ThreadStore`, all of it**: threads, the append-only log, the binding, the outbox, the inbox,
//! the watches and the purge rows, with the leases and the fences the port's contract states.
//!
//! **`UsageLedger`** (ADR 0065, migration `0002`): what each person used, per task and UTC month,
//! written in the transaction that appends the usage event, kept when the thread is erased, folded
//! in for a log older than the ledger by the next commit or by the backfill, and swept by month.
//!
//! **`ThreadSearch`** (ADR 0068, migration `0002`): the index of the folded words of a person's
//! titles, descriptions and messages, a function of the log written with the event, erased with the
//! thread, rebuilt from the log by the backfill. It is a table of the keys
//! [`orch_core::search::document_keys`] makes, matched by prefix: **not** FTS5, which is not
//! compiled into every bundled SQLite and whose folding is not `fold`'s.
//!
//! **`PromptStore`** (ADR 0070, migration `0003`): a person's saved prompts and the roles they
//! share each with, in a table beside the log. [`SqliteWakeup`] is the in-process `Wakeup`.
//!
//! **`TeamPresetStore`** (ADR 0074, migration `0007`): a person's saved teams (a lead, two to eight
//! members, a charter, the cap of hand-offs, the approval mode, the checkpoint rules), in a table
//! beside the log with a revision per write and the limit of fifty per person.
//!
//! **`UserToolServerStore`** (ADR 0046, migration `0005`): the definitions of people's own MCP
//! servers, one table beside the log, one counter for revisions, the limit of eight and every
//! compare-and-swap kept by the one writing transaction.
//!
//! **`PendingAuthorizations`** (ADR 0046, slice 4c, migration `0006`): the OAuth authorizations
//! that have begun, `state → (owner, server, until)` kept as the state's SHA-256 and taken once by
//! one `DELETE … RETURNING`, in a table beside the log.
//!
//! # Conformance hooks
//!
//! [`SqliteStore::forget_usage_ledger`], [`SqliteStore::forget_search_index`],
//! [`SqliteStore::age_search_index`] and [`SqliteStore::refuse_writes`] make the store behave as if
//! the log predated the ledger or the index, as if every thread had been indexed under an older fold
//! version, or as a file that became read-only does. They are **test hooks, not production paths**:
//! the conformance testkit's `forget`, `age` and `breaker` arguments are the only callers, and
//! without them the cases that need one are skipped, which is not green.
//!
//! # Concurrency
//!
//! `rusqlite` is synchronous. Every call runs on a blocking thread
//! ([`tokio::task::spawn_blocking`]) and takes the one connection behind a `tokio::sync::Mutex` (ADR 0115), so the
//! async runtime never waits on the file and the calls of one process serialise instead of racing
//! for the write lock. Each change is one `BEGIN IMMEDIATE` transaction; the version check, the
//! outbox and inbox fences, the events, the ledger's rows, the index's keys and the fences'
//! completions are all in it, so a crash leaves none of them.
//!
//! # Schema
//!
//! [`MIGRATIONS_TABLE`] records what ran, with the SHA-256 of each file: an applied
//! migration is never edited, and the runner refuses one that was. [`SqliteStore::migrate`] is
//! idempotent and is one transaction.

#![forbid(unsafe_code)]

mod codec;
mod error;
mod pending_authorizations;
mod prompts;
mod schema;
mod search;
mod store;
mod teams;
mod usage;
mod user_tool_servers;
mod wakeup;

pub use schema::MIGRATIONS_TABLE;
pub use wakeup::SqliteWakeup;

use std::path::{Path, PathBuf};
use std::sync::Arc;

use orch_ports::StoreError;
use rusqlite::Connection;
use rustix::fs::FlockOperation;
use tokio::sync::Mutex;

/// [`ThreadStore`](orch_ports::ThreadStore) on one SQLite file.
///
/// Cheap to clone: clones share the file, the lock and the connection.
#[derive(Clone)]
pub struct SqliteStore {
    inner: Arc<Inner>,
}

struct Inner {
    /// The one connection: one writer, and every reader serialised behind it. A call waits for it
    /// here, on the runtime (the lock is fair, so calls go in the order they came), and then holds
    /// it on a blocking thread. Taken before the blocking task starts, so no thread pool worker is
    /// ever waiting for another call to finish.
    conn: Arc<Mutex<Connection>>,
    path: PathBuf,
    /// The lock file, held open: the operating system drops the lock when this is closed, which is
    /// when the store is.
    _lock: std::fs::File,
}

impl std::fmt::Debug for SqliteStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SqliteStore")
            .field("path", &self.inner.path)
            .finish_non_exhaustive()
    }
}

impl SqliteStore {
    /// Opens the store at `path`, creating the file and its lock file if they are not there.
    ///
    /// Takes the exclusive lock of `<path>.lock` and refuses a second process on the same file
    /// with [`StoreError::Refused`]`("already_open")`; sets WAL, `foreign_keys=ON`, a five-second
    /// busy timeout and `synchronous=NORMAL` (WAL's durable-against-a-crash setting: a power loss
    /// may lose the last transactions, an application crash loses none).
    ///
    /// It does not migrate: call [`migrate`](Self::migrate) at boot.
    ///
    /// # Errors
    /// [`StoreError::Refused`]`("already_open")` when another process holds the file;
    /// [`StoreError::Internal`] when the file or its lock cannot be opened, or SQLite refuses a
    /// pragma; [`StoreError::Corrupt`] when the file is not a SQLite database.
    pub fn open(path: impl AsRef<Path>) -> Result<Self, StoreError> {
        let path = real_path(path.as_ref())?;
        let lock = lock_file(&path)?;
        let conn = Connection::open(&path).map_err(error::store_err)?;
        conn.busy_timeout(std::time::Duration::from_secs(5))
            .map_err(error::store_err)?;
        // WAL is a property of the file, written once and kept; setting it again is a no-op. It
        // answers the mode it took, so it is read as a row and not run as an update.
        let _mode: String = conn
            .query_row("PRAGMA journal_mode = WAL", [], |row| row.get(0))
            .map_err(error::store_err)?;
        conn.pragma_update(None, "foreign_keys", true)
            .map_err(error::store_err)?;
        conn.pragma_update(None, "synchronous", "NORMAL")
            .map_err(error::store_err)?;
        Ok(Self {
            inner: Arc::new(Inner {
                conn: Arc::new(Mutex::new(conn)),
                path,
                _lock: lock,
            }),
        })
    }

    /// The file.
    pub fn path(&self) -> &Path {
        &self.inner.path
    }

    /// Applies the embedded migrations (see [`schema`]). Idempotent; one transaction.
    ///
    /// # Errors
    /// [`StoreError::Corrupt`] when an applied migration's file changed afterwards;
    /// [`StoreError::Internal`] when SQLite rejects a migration's statements.
    pub async fn migrate(&self) -> Result<(), StoreError> {
        self.call(schema::migrate).await
    }

    /// Makes the store behave as if the usage events already in its log had been written before the
    /// ledger existed, or by a build without it: the ledger is emptied and no thread has been gone
    /// through. What the conformance cases that play a log older than the ledger need, as the
    /// Postgres adapter's test deletes its rows and zeroes the column.
    ///
    /// **A conformance hook, not a production path**: the `forget` argument of
    /// `orch_ports::usage_ledger_conformance!` is its only caller. A deployment has no way to empty
    /// a person's ledger, and must not gain one.
    ///
    /// # Errors
    /// [`StoreError::Unavailable`] when the file stays locked past the busy timeout;
    /// [`StoreError::Internal`] when SQLite rejects a statement.
    pub async fn forget_usage_ledger(&self) -> Result<(), StoreError> {
        self.call(|conn| {
            store::write(conn, |tx| {
                store::exec(tx, "DELETE FROM usage_tasks", &[])?;
                store::exec(tx, "UPDATE threads SET usage_through = 0", &[])?;
                Ok(())
            })
        })
        .await
    }

    /// Makes the store behave as if the search index had never been written for what is in its log:
    /// no title, description or message is indexed and no thread has been gone through, so nothing
    /// is found until a commit to the thread or [`ThreadSearch::backfill_search`] indexes it.
    ///
    /// **A conformance hook, not a production path**, like
    /// [`forget_usage_ledger`](Self::forget_usage_ledger).
    ///
    /// # Errors
    /// As [`forget_usage_ledger`](Self::forget_usage_ledger).
    pub async fn forget_search_index(&self) -> Result<(), StoreError> {
        self.call(|conn| {
            store::write(conn, |tx| {
                store::exec(tx, "DELETE FROM message_terms", &[])?;
                store::exec(tx, "DELETE FROM thread_terms", &[])?;
                store::exec(tx, "UPDATE threads SET search_through = 0", &[])?;
                Ok(())
            })
        })
        .await
    }

    /// Makes the store behave as if every thread had been indexed under an **older fold version**,
    /// as a build whose [`FOLD_VERSION`](orch_core::search::FOLD_VERSION) was lower left it: such a
    /// thread is unindexed (not found, whatever its keys hold) until a commit to it or
    /// [`ThreadSearch::backfill_search`] indexes it again.
    ///
    /// **A conformance hook, not a production path**, like
    /// [`forget_search_index`](Self::forget_search_index).
    ///
    /// # Errors
    /// As [`forget_usage_ledger`](Self::forget_usage_ledger).
    pub async fn age_search_index(&self) -> Result<(), StoreError> {
        let stale = orch_core::search::FOLD_VERSION - 1;
        self.call(move |conn| {
            store::write(conn, |tx| {
                store::exec(tx, "UPDATE threads SET search_fold = ?1", &[&stale])?;
                Ok(())
            })
        })
        .await
    }

    /// Makes every write of the store fail from now on, as a file that became read-only does:
    /// `PRAGMA query_only` is on, so `CREATE`, `DELETE`, `DROP`, `INSERT` and `UPDATE` are refused
    /// (`SQLITE_READONLY`) and nothing is lost. What the conformance case that looks into the text of
    /// a `PendingAuthorizations` error needs, as the Postgres adapter's closed pool is.
    ///
    /// **A conformance hook, not a production path**, like
    /// [`forget_usage_ledger`](Self::forget_usage_ledger): the `breaker` argument of
    /// `orch_ports::pending_authorizations_conformance!` is its only caller.
    ///
    /// # Errors
    /// [`StoreError::Unavailable`] when the file stays locked past the busy timeout;
    /// [`StoreError::Internal`] when SQLite rejects the pragma.
    pub async fn refuse_writes(&self) -> Result<(), StoreError> {
        self.call(|conn| {
            conn.pragma_update(None, "query_only", true)
                .map_err(error::store_err)
        })
        .await
    }

    /// Runs `f` on a blocking thread with the one connection.
    ///
    /// The connection is locked on the runtime first, so a queued call waits without occupying a
    /// blocking thread. A panic inside `f` (or in a statement it runs) leaves the connection as
    /// the statement left it, because the next statement sees whatever the transaction left, and a
    /// `BEGIN IMMEDIATE` that never committed is rolled back by SQLite.
    pub(crate) async fn call<T, F>(&self, f: F) -> Result<T, StoreError>
    where
        F: FnOnce(&mut Connection) -> Result<T, StoreError> + Send + 'static,
        T: Send + 'static,
    {
        let mut conn = Arc::clone(&self.inner.conn).lock_owned().await;
        let joined = tokio::task::spawn_blocking(move || f(&mut conn)).await;
        joined.map_err(|e| StoreError::internal(format!("the blocking task failed: {e}")))?
    }
}

/// The path a store and its lock are named after: the file's real path when it exists (so a
/// symlink and its target are one file), else the real parent plus the name.
fn real_path(path: &Path) -> Result<PathBuf, StoreError> {
    if let Ok(real) = std::fs::canonicalize(path) {
        return Ok(real);
    }
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let name = path
        .file_name()
        .ok_or_else(|| StoreError::internal("the store's path has no file name"))?;
    let parent = std::fs::canonicalize(parent)
        .map_err(|e| StoreError::internal(format!("the store's directory cannot be read: {e}")))?;
    Ok(parent.join(name))
}

/// The lock file of `path`, held with an exclusive `flock` for as long as the store lives.
fn lock_file(path: &Path) -> Result<std::fs::File, StoreError> {
    let mut lock_path = path.as_os_str().to_owned();
    lock_path.push(".lock");
    let lock_path = PathBuf::from(lock_path);
    let file = std::fs::OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(&lock_path)
        .map_err(|e| {
            StoreError::internal(format!(
                "the lock file {} cannot be opened: {e}",
                lock_path.display()
            ))
        })?;
    match rustix::fs::flock(&file, FlockOperation::NonBlockingLockExclusive) {
        Ok(()) => Ok(file),
        // A second process holds it: the operating system gives it up when that process exits.
        // (`WOULDBLOCK` is `AGAIN` on Linux, so one arm covers both.)
        Err(rustix::io::Errno::WOULDBLOCK) => Err(StoreError::Refused("already_open")),
        Err(e) => Err(StoreError::internal(format!(
            "the lock file {} cannot be locked: {e}",
            lock_path.display()
        ))),
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    /// A directory of its own for one test, removed when it is dropped.
    struct TempDir(PathBuf);

    impl TempDir {
        fn new(name: &str) -> Self {
            let path = std::env::temp_dir().join(format!(
                "orch-store-sqlite-{name}-{}-{}",
                std::process::id(),
                jiff::Timestamp::now().as_nanosecond()
            ));
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }

        fn file(&self) -> PathBuf {
            self.0.join("orch.sqlite")
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[tokio::test]
    async fn a_second_open_of_the_same_file_is_refused() {
        let dir = TempDir::new("lock");
        let store = SqliteStore::open(dir.file()).unwrap();
        store.migrate().await.unwrap();
        let second = SqliteStore::open(dir.file());
        assert!(
            matches!(second, Err(StoreError::Refused("already_open"))),
            "a second process is refused, and says so: {second:?}"
        );
        // a symlink to the same file is the same file
        #[cfg(unix)]
        {
            let link = dir.0.join("link.sqlite");
            std::os::unix::fs::symlink(dir.file(), &link).unwrap();
            let third = SqliteStore::open(&link);
            assert!(matches!(third, Err(StoreError::Refused("already_open"))));
        }
        drop(store);
        // the lock goes with the store
        let again = SqliteStore::open(dir.file()).unwrap();
        again.migrate().await.unwrap();
    }

    #[tokio::test]
    async fn the_file_is_in_wal_and_the_migrations_are_recorded_once() {
        let dir = TempDir::new("wal");
        let store = SqliteStore::open(dir.file()).unwrap();
        store.migrate().await.unwrap();
        store.migrate().await.unwrap();
        let mode: String = store
            .call(|conn| {
                conn.query_row("PRAGMA journal_mode", [], |row| row.get(0))
                    .map_err(error::store_err)
            })
            .await
            .unwrap();
        assert_eq!(mode, "wal");
        let count: i64 = store
            .call(|conn| {
                let table = schema::MIGRATIONS_TABLE;
                conn.query_row(&format!("SELECT count(*) FROM {table}"), [], |row| {
                    row.get(0)
                })
                .map_err(error::store_err)
            })
            .await
            .unwrap();
        assert_eq!(count, schema::MIGRATIONS.len() as i64);
    }
}
