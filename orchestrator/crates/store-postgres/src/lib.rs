//! Postgres implementation of the orchestrator's [`ThreadStore`](orch_ports::ThreadStore),
//! [`Wakeup`](orch_ports::Wakeup) and
//! [`UserToolServerStore`](orch_ports::UserToolServerStore) and
//! [`PendingAuthorizations`](orch_ports::PendingAuthorizations) ports (ADR 0001, ADR 0009, ADR 0046).
//!
//! - [`PgStore`]: threads, the per-thread event log (`seq` from a counter row updated in the
//!   same transaction as the insert), the A2A binding and the outbox
//!   (`FOR UPDATE SKIP LOCKED` claims with leases). Migrations are embedded and applied by
//!   [`PgStore::migrate`], which every replica may run at boot.
//! - [`PgWakeup`]: `LISTEN/NOTIFY` fan-out; a reconnect or a lagging subscriber yields
//!   [`Topic::Resync`](orch_ports::Topic::Resync).
//! - [`PgUserToolServers`]: the definitions of people's own MCP servers, at most eight each (the
//!   limit kept under a lock of the owner), every write of one a compare and swap on a revision.
//!   Its table is made by the same migrations.
//! - [`PgPendingAuthorizations`]: the OAuth authorizations of those servers that have begun and whose
//!   callback has not come, by the SHA-256 of the `state`, taken once. Same migrations.
//!
//! - The usage ledger of the people ([`UsageLedger`](orch_ports::UsageLedger), ADR 0065) is implemented
//!   by [`PgStore`] too: it is written in the transaction that appends a `model_usage` or
//!   `model_usage_total` event, kept when a thread is erased, and read per person and month.
//!
//! - The search index of a person's threads ([`ThreadSearch`](orch_ports::ThreadSearch), ADR 0068) is
//!   implemented by [`PgStore`] too: the folded words of titles, descriptions and messages, written in the
//!   transaction that appends the event and erased with the thread (migration `0025`).
//!
//! Statements are written with [`sql`] on `tokio-postgres` (ADR 0076): each parameter typed as sqlx
//! typed it, each statement prepared once per connection. Building needs no database.
//!
//! ```no_run
//! # async fn boot(url: &str) -> Result<(), orch_ports::StoreError> {
//! use orch_store_postgres::{PgStore, PgWakeup};
//! let store = PgStore::connect(url).await?;
//! store.migrate().await?;
//! let wakeup = PgWakeup::start(store.pool().clone());
//! # let _ = wakeup;
//! # Ok(())
//! # }
//! ```

mod codec;
mod error;
mod memory_notes;
mod notify;
mod owner_map;
mod pending_authorizations;
mod prompts;
mod run_leases;
mod search;
pub mod sql;
mod store;
mod teams;
mod usage;
mod user_tool_servers;
mod wakeup;

pub use error::DbFailure;
pub use memory_notes::{LOCK_TIMEOUT as MEMORY_LOCK_TIMEOUT, MEMORY_OWNER_LOCK_CLASS};
pub use owner_map::{OwnerMove, OwnerRelation, OwnerReport, OwnerUnmapped};
pub use pending_authorizations::{PENDING_LOCK_TIMEOUT, PgPendingAuthorizations};
pub use prompts::{
    LOCK_TIMEOUT as PROMPT_LOCK_TIMEOUT, PROMPT_OWNER_LOCK_CLASS, list_sql as prompt_list_sql,
};
pub use run_leases::PgRunBindings;
pub use sql::{PgPool, PoolStats};
pub use store::{MIGRATIONS_TABLE, PgStore};
pub use teams::{LOCK_TIMEOUT as TEAM_LOCK_TIMEOUT, TEAM_OWNER_LOCK_CLASS};
pub use user_tool_servers::{LOCK_TIMEOUT, OWNER_LOCK_CLASS, PgUserToolServers};
pub use wakeup::PgWakeup;
