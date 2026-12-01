---
name: adam-store-adapter
description: "Implement or update an adam_core::Store (the durable run store) or an adam_runtime::Notifier for another backend, and pass the conformance testkits (store_conformance!, notifier_conformance!). Use for 'new store backend', 'SQLite/Redis adapter for adam', or when a bump of adam-rs added a required Store method (for example lease_until) and your implementation stopped compiling."
---

# Implement or update an adam store or notifier

The run store is the one thing adam agents persist: runs, their journal and their leases. `Store`
is a trait in `adam-core`; each backend is a separate crate that must pass the shared conformance
suite. A `Notifier` (cross-process wake-ups) is the same pattern with its own testkit.

Every adam-rs path below is in `vymalo/another-adam-rs` at the revision you pin (replace `main`
by that revision). Entry point:
https://github.com/vymalo/another-adam-rs/blob/main/crates/adam-core/src/store/mod.rs. Read the
trait at your rev: its doc comments are the contract.

## When to use

* You write a backend (SQLite, Redis, FoundationDB, ...) in your own crate or repository.
* You bumped adam-rs and your `impl Store for ...` no longer compiles (a method was added).
* You wrap a store (metrics, retries) and must forward every method.
* Not for choosing between the shipped Postgres, MongoDB and SQLite adapters: use one, with
  `adam_core::DynStore` (`crates/adam-store-postgres/README.md`, `crates/adam-store-mongodb/README.md`,
  `crates/adam-store-sqlite/README.md`).

## Procedure

1. **Read the trait**: `crates/adam-core/src/store/mod.rs`, `pub trait Store`: `migrate`,
   `create_run`, `load_run` (**the contract's read**: the v5 head when the store has a current one,
   `head_version == version`, and the stored `state` otherwise — a v4 run, or a head a later commit
   did not rebuild; a **tombstoned** run whose head is behind the version, `state = null`, serves
   the head, which is the repair of a run a pre-S3 process failed), `run_header` (a run without its
   state; **defaulted** to
   `lease_until` + `load_run`, so overriding it is optional — override it with a projection that
   never reads the state, as both shipped adapters do, and pass `run_header_matches_the_record`),
   `commit_run` (compare-and-swap on `version`), `open_run_for_conversation`, `journal_get`,
   `journal_put` (first writer wins), `journal_list`, `claim_due`, `renew_lease`, `release_lease`,
   `lease_until`, `purge_finished`, then the listing (`list_runs` and `count_runs`: a caller's runs,
   newest update first, by keyset), the five push-notification methods (`push_put`, `push_list`,
   `push_delete`, `push_claim_due`, `push_commit`; schema version 3) and the **defaulted** methods:
   `release_worker_leases` (every run lease the worker holds, so a restarted process claims its
   runs at once; it does not clear the owner, and another worker's lease is untouched; a no-op by
   default), the five blob ones (`keeps_blobs`, `blob_stored`, `put_blob`, `get_blob`, `purge_blobs`; schema
   version 5, part 1: file bytes out of the run, content-addressed by `BlobId`) and the **four** body ones
   (`load_head`, which defaults to `load_run` — so it answers the same document, the head when the
   store has a current one — `keeps_bodies`, `body_list`, `gc_body`; schema version 5, part 2: an
   append-only transcript per generation beside the head). **`keeps_bodies` is the gate**: a store
   that answers `false` is never handed a head or a row — the runtime writes the whole v4 `state`
   for it — so only return `true` once `load_run` serves the head, `commit_run` writes
   `head`/`body` and `body_list` answers. A defaulted method left out of your
   implementation answers for your store with the trait's default — "I keep none" for the body and
   blob methods, a no-op for `release_worker_leases`.
   Errors are `StoreError` (`crates/adam-core/README.md`, "Errors"): build a backend failure with
   `StoreError::unavailable(e)` (transient), `StoreError::internal(e)` or
   `StoreError::corrupt_source(e)`; callers decide from the error class, never from the variant.
2. **Match what the existing adapters promise**: the table "How each adapter keeps the
   contract" in `docs/reference/store-adapters.md` lists, per guarantee, how Postgres, MongoDB and SQLite do it
   (CAS commit, first-writer-wins journal, exclusive claiming, `busy` runs never claimed,
   pinned claims and the run `owner`, one open run per conversation, journal deleted with its
   run, blob put/get and the blob GC, schema version 5 part 1, and the head and body of schema
   version 5 part 2 — schema version 6 on PostgreSQL, which stamps 6 for the same shape). Time is truncated to milliseconds
   in every store; lease expiry uses the `now` the caller passes.
3. **Implement `Store`** in a crate of its own, depending on `adam-core` only (no driver type in
   a trait signature). Reference implementations: `crates/adam-core/src/store/memory.rs`
   (`MemoryStore`), `crates/adam-store-postgres/src/lib.rs`, `crates/adam-store-mongodb/src/lib.rs`,
   and `crates/adam-store-sqlite/src/lib.rs` for a store that owns a file.
4. **Add the conformance suite** as an integration test (`tests/conformance.rs`), with
   `adam-store-testkit` as a dev-dependency:

   ```rust
   async fn make_store() -> Option<adam_core::DynStore> {
       let url = adam_core::testing::test_env("MYSTORE_TEST_URL")?;
       Some(std::sync::Arc::new(MyStore::connect(&url).await.unwrap()))
   }
   adam_store_testkit::store_conformance!(make_store);
   adam_store_testkit::blob_conformance!(make_store); // a store that keeps blobs
   adam_store_testkit::body_conformance!(make_store); // a store that keeps bodies
   adam_store_testkit::worker_leases_conformance!(make_store); // a store that implements release_worker_leases
   ```

   `store_conformance!` generates one `#[tokio::test]` per case (50 at the time of writing) and
   calls `migrate` first. One of them, `a_message_canonicalizes_as_it_was_written` (and the body
   case `body_a_row_canonicalizes_as_it_was_written`), holds what a turn signature needs (adam ADR
   0068): a state, a journal payload and a body row read back canonicalize (RFC 8785,
   `adam_core::canonicalize`) to the bytes written, numbers and non-ASCII names included.
   `journal_signature_roundtrip` holds the other half of ADR 0068 (`adam-step/v1`): a journal
   entry's `signature` is stored and returned byte for byte, an entry written without one
   round-trips as `None`, and an entry changed after it was signed does not verify. **A store must
   therefore persist `JournalEntry.signature` as a nullable string and migrate the column** —
   PostgreSQL schema version 11, SQLite schema version 2 (`ALTER TABLE .. ADD COLUMN signature
   TEXT`), MongoDB a `signature` field that is a string or `null`; a new backend that skips it
   fails the suite, and an existing one that bumps adam-rs without the column stops compiling.
   `blob_conformance!` adds the **ten** blob cases (put/get, a 4 MiB round
   trip, an idempotent put, an unknown id, empty bytes, a run's reference keeping a blob alive
   (including after a commit that names a different one), a shared digest surviving until the last
   run is purged, the cutoff, `purge_finished`'s sweep, and `blob_stored` reporting what is
   stored); every
   case asserts `keeps_blobs()`, so do not give it to a store that keeps none. `body_conformance!`
   adds the **fifteen** body cases: the canonical round trip of a row, the append-only delta, the stable generation, the compaction
   and its GC, a stale version's conflict, the first split, **every read serving the current head**
   (`load_run`, `load_head`, `claim_due`, `open_run_for_conversation`, `list_runs`), a stale head
   serving the state, a tombstoned run serving its head (the repair), a JSON-null head not being a
   head, the idempotent retry, the purge, a non-contiguous index, an unknown generation, and a NUL
   stored as U+FFFD; every case asserts
   `keeps_bodies()`. `None` skips the
   suites. Cases isolate themselves with a unique agent name, so they run in parallel on one shared
   database — **except the blob cases and the cases that purge**, which sweep every unreferenced
   blob and therefore must not overlap: keep them in one nextest test group (`.config/nextest.toml`,
   `[test-groups.store-global-sweeps]`) and take the suite's `BLOB_SUITE` lock under libtest. A test
   that calls `purge_finished` or `purge_blobs` must carry `purge` in its name so the group's filter
   catches it.
   `worker_leases_conformance!` adds the **three** worker-lease cases: every run lease the worker
   holds goes and its runs are claimable at once (by another worker's unpinned claim too), with the
   owner unchanged; another worker's lease is untouched; and a lease the owner does **not** hold — w1
   owns the run, w2 holds its lease — survives `release_worker_leases("w1")`, because the sweep keys
   on the lease holder, not the owner. `release_worker_leases` is defaulted to a
   no-op, so a store that does not implement it still passes `store_conformance!`; give this suite
   only to a store that does.
   `counting::measure_transcript_write` is a measurement helper, not a conformance case: it runs one
   50-commit transcript and prints the bytes, and it asserts nothing.
5. **In CI set `ADAM_TEST_REQUIRE_DB=1`**: a suite whose database variable is unset then fails
   instead of skipping (`adam_core::testing::test_env`), so a typo cannot turn CI green.
6. **After a trait change in adam-rs** (a method added or a signature changed): implement it in
   every store you own, add it to every wrapper, and run the new suite. The change that added
   `Store::lease_until` (commit `7e5dcc3` in adam-rs) touched: the trait, `MemoryStore`, both
   adapters, a testkit case (`lease_until_reports_the_lease`) and `fault::Method::LeaseUntil` of
   `FaultyStore`. Its semantics: the end of the lease on a run, `None` if never claimed, released
   or unknown; a lease that ran out and was not released is **still reported**, because whether it
   counts is the caller's to say against its own clock (a claim treats `until <= now` as free).
7. **A `Notifier`** (`crates/adam-runtime/src/notify.rs`: `publish(Signal)` never fails,
   `subscribe()` is a stream of `Delivery`, where `Delivery::Resync` replaces what a slow
   subscriber missed): implement it, then
   `adam_notify_testkit::notifier_conformance!(make_pair)` with a `make_pair` returning
   `Option<adam_notify_testkit::Pair>` (two sides that reach each other, both already listening;
   `crates/adam-notify-testkit/README.md`). A notification is a latency optimisation, never the
   truth: correctness must not depend on it, polling stays on.
8. **Test callers against failures** with `adam_store_testkit::fault::FaultyStore` (it wraps a
   `DynStore` and fails scripted calls: `fail`, `fail_always`, `fail_after_apply`, `heal`).

## Verify

* `cargo test -p <your-store-crate>` with your database variable set, and
  `ADAM_TEST_REQUIRE_DB=1` to prove nothing skipped. `cargo test -p adam-store-sqlite` needs no
  variable: its `make_store` always answers, each case on its own file.
* adam-rs's own adapters show the pattern: `ADAM_TEST_POSTGRES_URL=... cargo test -p adam-store-postgres`
  and `ADAM_TEST_MONGODB_URI=... cargo test -p adam-store-mongodb`. Its CI runs the suites twice
  against a database that already has the schema, to exercise `migrate()` on an existing one
  (`.github/workflows/ci.yml`, job `conformance`).
* `crates/adam-store-testkit/tests/memory.rs` runs the suite against `MemoryStore` without any
  database: a quick check that a harness of yours is wired.

## Pitfalls

* `migrate` must be idempotent and safe to call from every replica at once.
* A run's state is JSON. Apply `adam_core::storable` (or `storable_owned`) to every JSON value
  before you write it — a NUL in a string or a key becomes U+FFFD — and return what you stored, so
  a tool that printed a NUL does not fail the run and every backend holds the same value
  (`docs/reference/store-adapters.md`, "Data caveats"; ADR 0051). Other data a backend cannot hold
  (an integer above `i64::MAX` in BSON) is `InvalidInput`, not a driver error.
* Claiming must be exclusive under concurrency (the suite races workers); a read-then-write claim
  without a conditional write fails it.
* `release_lease` never clears the run's owner (pinned claims).
* `release_worker_leases` drops only the named worker's run leases: never the owner, and never another
  worker's lease. It is defaulted to a no-op, so a bump does not break you — but until you implement
  it a restarted process waits for the TTL instead of claiming its runs at once.
* Implementing the trait with default or `unimplemented!()` bodies to get a bump compiling: the
  suite exists to catch exactly that.
* Blobs: `put_blob` is idempotent and **the bytes behind an id never change** (a second put under a
  taken digest writes nothing), the id is the SHA-256 of the bytes as 64 lower-case hex, and a
  commit's `RunUpdate.blobs` is a **delta** the store unions with what it already recorded — a
  commit that names none keeps the earlier references. `blob_stored(id)` is one indexed existence
  check (the runtime checks it before it re-sends a file's bytes; the default `false` means "put
  it"). A blob a surviving run references is never collected; `purge_blobs(before)` and
  `purge_finished` delete only unreferenced blobs older than the cutoff.
* The commit's write key: `RunUpdate.write_key` ([ADR 0094](https://github.com/vymalo/another-adam-rs/blob/main/docs/decisions/0094-the-adapters-are-thin-and-every-store-operation-is-a-database-procedure.md) K1) is stored with the run (the key of the **last** commit); a commit at `expected + 1` carrying that key returns the recorded record and writes nothing, any other commit at a used version is a `Conflict`. `store_conformance!` has two cases for it; a store that ignores the field fails the first.
* Bodies: a generation is `(run, generation, idx)` and is **append-only**. `RunUpdate.body` is
  `{generation, rows, writer}`: `generation: None` appends `rows[old_len..]` to the current head's
  generation (or starts one when there is no head), `Some(new)` is a compaction and writes all rows
  under `new`. Validate `rows[i].idx == i`, resolve the target, patch the head's `body` to
  `{generation, len}` (`adam_core::set_head_body`; `head_body` reads it), write the rows **before**
  the CAS with the attempt's `writer`, and check that all of them landed. A duplicate key is this
  attempt's retry when the row's `writer` is this attempt. A row another attempt wrote is resolved
  by content and age: **adopt** it when its message equals the one this attempt would write, delete
  it and retry the insert once when it is older than the **orphan grace** (5 minutes, far longer
  than the insert→CAS gap of a live attempt — milliseconds; the default lease is 30 s), and answer
  `Conflict` when a live attempt holds the slot with a different message. A live conflict is not a wedge: the runtime drops the result and the next
  claim steps the run again; an attempt that died before its CAS leaves rows that are adopted or
  collected. A **write-concern** error is not a completeness answer. A commit that loses the CAS deletes the
  rows and refs its `writer` added, but never a row or digest the winner's head names — and a commit
  with no body still cleans the refs it inserted. A commit with `head: None` leaves the stored head **and its `head_version`**
  alone. Every read that returns a record serves the head when it is current; a head behind the
  version serves the state when the state is a v4 envelope, and the head when the state is the
  tombstone. Collect superseded
  generations after a grace period (`gc_body`, and `purge_finished` removes them with the run).
  **Forward `keeps_bodies`, `body_list`, `gc_body`, `blob_stored`, `load_head` and
  `release_worker_leases` in every wrapper**: the trait defaults answer
  `false`/empty/`0`/`false`/`load_run`/a no-op, so a wrapper that omits them reports the wrong
  format, collects nothing, re-puts every blob and silently releases nothing on a restart.
  `load_head`'s default calls
  the wrapper's `load_run`, which serves the head in the contract release, so a wrapper that omits it
  is correct but pays the full read on every poll; forward it to keep the projected read (and a
  wrapper over a store that keeps no bodies answers the whole state either way).
* **A store that owns a file holds one process.** `adam-store-sqlite` takes an exclusive `flock` on
  `<path>.lock` and refuses a second process with `InvalidInput`; the operating system releases it
  on `SIGKILL`, and `migrate` then clears every lease it finds, because the lock proves no other
  process is alive. A killed process's runs are claimable at once, not after a lease expires. Write
  the schema version to a `meta` table and refuse a file stamped **newer** than the binary, rather
  than reading a schema you do not know. A store like this is not for a split role: `adam-service`
  refuses `sqlite://` with `ROLE=worker` or `control-plane` (exit 78).
* A transient backend error must be classified transient so the runtime retries it.

## See also

* `crates/adam-core/README.md`, `crates/adam-store-testkit/README.md`,
  `crates/adam-notify-testkit/README.md`, "Adding a backend" in `docs/reference/store-adapters.md`
  and `docs/how-to/testing.md`; `crates/adam-store-sqlite/README.md` for the one-process file.
* `adam-upgrade` (finding the trait change in the first place), `adam-embed`.
* https://github.com/vymalo/another-adam-rs/blob/main/crates/adam-store-testkit/README.md
