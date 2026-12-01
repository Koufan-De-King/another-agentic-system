---
sidebarTitle: "0115 · Only tokio::sync, no std locks"
---

# ADR 0115 — Only `tokio::sync`: no lock, once-cell or channel of `std` anywhere

- **Status:** **Accepted (2026-11-29).** The owner's rule, given in the session
  <https://claude.ai/code/session_011WiJDpScs3rscaRKSiuPd1> and quoted below. The same rule was applied the same day to
  `vymalo/another-agentic-platform` (AD-081, PR 260) and to the operator's own backend; this record adopts it here, and
  the patterns below are theirs.
- **Amended 2026-11-29:** `orch_cell::get_or_init` ran `init` before it stored the value. Threads that arrived
  together on an empty cell each ran `init`. A side-effecting `init` (a global tracing dispatcher) ran twice and
  crashed a test. Now `init` runs at most once. The function wraps `OnceCell::get_or_init` over an async block with
  no await and polls it by hand. It calls `yield_now` while another thread initialises. The idempotence rule is gone.
  Source: <https://github.com/vymalo/another-adam-rs/pull/702>.

## Context

The owner, 2026-11-29: *"Ensure no backend uses std's sync:* too. Only tokio"* and, asked whether statics and locks in
code with no `await` were in scope, *"Everything, no exceptions"*.

This workspace had `std::sync` primitives in three places (*verified 2026-11-29 at `4f1e14b9`, the head before this
change*: `git grep -nE 'std::sync::(Mutex|OnceLock|LazyLock|Once|mpsc)|PoisonError' -- orchestrator apps/tauri` names
them):

- **Fakes and test kits** (the in-memory stores of `orch-ports`, the fake agent of `orch-testsupport`, the log captures
  of a dozen test binaries): a `Mutex` read from plain setters and getters, and from `Drop`s, as well as from `async`
  methods of a port.
- **Production state** that is touched for a moment and never across an await (the limiters of `orch-api`, the slot
  counts of `orch-surface-mcp`, the DPoP replay window of `orch-auth-jwt`, the key copy of `orch-auth-jwt`, the
  flights of `orch-app`'s provisioning and `orch-credential-broker`).
- **Statics**: `LazyLock<Regex>` in the pure `orch-core`, `OnceLock` caches in the testkits of `orch-agui-proto` and
  `orch-auth-jwt`, in `orch-config`, a `Once` in two Postgres tests.

The owner's reasons are a single family of primitives with one behaviour (no poisoning, no thread blocked on a lock the
runtime owns), and one lint that can say *no*. `orch-core` cannot take tokio (invariant 5: no async, no I/O), so its
statics need a way that holds no lock at all.

## Decision

1. **No `std::sync` synchronisation primitive** in `orchestrator/` (crates, binaries, tests, test kits, build scripts)
   or in `apps/tauri/src-tauri`: `Mutex`, `RwLock`, `Condvar`, `Barrier`, `Once`, `OnceLock`, `LazyLock`, `mpsc`,
   `PoisonError`. Not `parking_lot`, `once_cell::sync` or `lazy_static` either. `Arc`, `Weak` and atomics stay: they
   are not locks. No `blocking_lock`, `blocking_read`, `blocking_write`, `blocking_send` or `blocking_recv` of tokio's
   own: a thread never blocks on a tokio primitive.
2. **The replacement depends on who touches the state.**

   | State | Replacement |
   |---|---|
   | Touched by code with no `await` (a `Drop`, a callback, a getter, a non-async method of a port, a fake, a captured log) | `orch_cell::Cell<T>`: a `tokio::sync::watch` channel with no receiver, changed in place with `send_modify` and read with `borrow`. `with(\|state\| ...)` takes a closure, so the state is never held across an await; `T` is `Send + Sync` |
   | Held by async code, or `T` is only `Send` | `tokio::sync::Mutex`, awaited. `orch-store-sqlite`'s connection (a `rusqlite::Connection` is not `Sync`) is one, locked on the runtime and moved owned into the blocking task, which replaces the semaphore of one it had beside the `Mutex` |
   | A counter, a flag | an atomic |
   | A `static` computed once | `tokio::sync::OnceCell`, filled by `orch_cell::get_or_init` where there is no await (`init` runs at most once, as amended 2026-11-29) |
   | A pattern in the pure `orch-core` | `thread_local!`: each thread compiles its patterns once, on first use. No lock and no tokio, so invariant 5 holds |
   | A signal to another thread | `tokio::sync::mpsc`, `oneshot`, `watch`, `Notify`; a test thread that must wait on one waits inside `Runtime::block_on` |

3. **The build refuses a return.** `orchestrator/clippy.toml` and `apps/tauri/src-tauri/clippy.toml` list each type,
   method and macro under `disallowed-types`, `disallowed-methods` and `disallowed-macros`, each with a reason that
   points here; CI's `cargo clippy ... -D warnings` turns a use into an error. *Proven once, 2026-11-29*: a scratch
   test with a `std::sync::Mutex`, an `OnceLock`, `mpsc::channel()` and `blocking_lock()` raised seven `disallowed`
   warnings, and was removed.
4. **`tokio`'s `sync` feature is named once**, in the root `[workspace.dependencies]` of `orchestrator/` (and of
   `apps/tauri/src-tauri`); a member says `tokio.workspace = true` and names the other features it needs, never `sync`.

## Consequences

- **Built by this change.** The new crate `orch-cell` (`orchestrator/crates/cell`, a leaf over tokio, its README, its
  tests); every `std::sync::Mutex` (about 110 files, 600 sites) became a `Cell` or an awaited `tokio::sync::Mutex`;
  the `OnceLock`s and `Once`s became `OnceCell`s; `orch-core`'s `LazyLock` regexes became `thread_local!`s;
  `orch-store-sqlite`'s semaphore and `Mutex` became one `tokio::sync::Mutex`.
- **API changes.** None to a port trait. One bound in a testkit of `orch-ports`: `ScriptedAgent::on_next_send` takes
  `FnOnce() + Send + Sync + 'static` (a `Cell` holds `Sync` state), which a closure over a tokio channel or an `Arc`
  satisfies. `orch-agui-proto`'s `testkit` feature now depends on `orch-cell`, a leaf over tokio (its description said
  "no orchestrator dependencies"; it says what remains true).
- **A `Cell` is not a `Mutex`.** It needs `T: Send + Sync` (a boxed future or a connection goes behind a `tokio::sync::Mutex`);
  a closure cannot return a borrow of the state (return an owned copy, or run the work inside `with`); `with` on the same
  cell from inside its own closure deadlocks, as a second `lock()` would; and an early `return` inside the closure
  leaves the closure, so a function that held a guard and returned from the middle now returns a value from the
  closure and decides after it.
- **A panic no longer poisons.** The old code took poisoned locks over (`unwrap_or_else(PoisonError::into_inner)`);
  tokio's primitives never poison, so the same recovery is now the only behaviour.
- **Not covered:** `.agents/skills/rust-skills/checks`, a vendored skill's sample crate outside the workspace (never
  hand-edited), and `parking_lot`, `once_cell` or `std` locks that third-party crates use inside themselves.

## Alternatives rejected

- **A spin loop on `tokio::sync::Mutex::try_lock`** to give a synchronous guard: a hand-made spin lock, which is the
  thing the rule exists to avoid, and it would burn a thread under contention.
- **`blocking_lock` in synchronous code**: blocks a runtime thread when the caller runs on one; refused by the rule.
- **Keeping `std` locks in tests and test kits** "because nothing awaits there": the owner said no exceptions, and the
  fakes are what the application's own tests run on.
- **`tokio` in `orch-core`** for a `OnceCell` of regexes: breaks invariant 5 for no gain over a `thread_local!`.
