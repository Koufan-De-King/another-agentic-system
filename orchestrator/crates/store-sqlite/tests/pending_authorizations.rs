//! The `PendingAuthorizations` conformance against SQLite (ADR 0009, ADR 0046, ADR 0076 E2).
//!
//! A test binary of its own, as `store-postgres` splits its suites: two store macros in one binary
//! define the same case names, so each store's suite gets a target.
//!
//! Every case gets a store of its own, on a file of its own in the process's temporary directory:
//! the suite needs no docker, no Postgres and no `ORCH_TEST_DATABASE_URL`. `cargo nextest` runs each
//! case in a process of its own, so a case that runs alone leaves nothing behind but a directory the
//! operating system clears.
//!
//! `make` returns `Some`, never `None`: a skipped suite prints green and proves nothing, so this
//! file never gives it the chance (`orch_ports::testkit`).
#![allow(missing_docs)]

use orch_cell::OnceCell;
use std::sync::atomic::{AtomicU32, Ordering};

use orch_store_sqlite::SqliteStore;

/// The directory of this process's stores, made once.
fn directory() -> &'static std::path::Path {
    static DIR: OnceCell<std::path::PathBuf> = OnceCell::const_new();
    orch_cell::get_or_init(&DIR, || {
        let path = std::env::temp_dir().join(format!(
            "orch-store-sqlite-pending-authorizations-{}",
            std::process::id()
        ));
        std::fs::create_dir_all(&path).unwrap_or_else(|e| panic!("a temporary directory: {e}"));
        path
    })
}

/// A fresh, migrated store on a file of its own.
async fn make() -> Option<SqliteStore> {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    let path = directory().join(format!("store-{n}.sqlite"));
    let store = SqliteStore::open(&path).unwrap_or_else(|e| panic!("the store opens: {e}"));
    store
        .migrate()
        .await
        .unwrap_or_else(|e| panic!("the schema migrates: {e}"));
    Some(store)
}

/// The store refuses every write, as a file that became read-only does: a store that cannot be
/// reached, from the port's point of view.
async fn break_pending_authorizations(store: &SqliteStore) {
    store
        .refuse_writes()
        .await
        .unwrap_or_else(|e| panic!("refuse the writes: {e}"));
}

orch_ports::pending_authorizations_conformance!(make, breaker = break_pending_authorizations);
