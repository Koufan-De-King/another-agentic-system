# Invariants — the amendments in full, and how to check each one

For agents. The index is [`CLAUDE.md`](../../CLAUDE.md) § *Invariants*, one or two lines per invariant; this page
carries the amendments in full and what to read to prove that a change keeps them. It is not published: the site
builds from `docs/` only.

Every change is checked against these. A change that needs one of them to give is a new ADR, not a quiet exception
([`write-adr`](../skills/write-adr/SKILL.md)).

| # | Invariant | Where the code holds it |
|---|---|---|
| 1 | Protocols only (ADR 0007) | the manifests: `orchestrator/Cargo.toml`, one feature per host convenience |
| 2 | Host conveniences are optional extensions (ADR 0008) | the extension URNs, the capability documents, `docs/api/extensions.md` |
| 3 | Stateless processes, one event log (ADR 0001) | `orch-store-postgres`, `orch-pg-migrate`, the ports the durable state is behind |
| 4 | Verification over consensus (ADR 0002), git is the artifact (ADR 0003) | `orch-core`'s gate and rework, `orch-artifacts-*` |
| 5 | The core is pure | `orchestrator/crates/core/Cargo.toml` (no async, no I/O crate) |
| 6 | Swappable implementations (ADR 0009) | `orchestrator/crates/ports` and its `testkit` feature |
| 7 | Naming | the prose of `docs/` and this repository |
| 8 | Only `tokio::sync` (ADR 0115) | `orchestrator/clippy.toml`, `orchestrator/crates/cell` |

## 1. Protocols only (ADR 0007)

No dependency on an agent host, gateway product or host SDK. An agent is an A2A agent-card URL; models are
OpenAI-compatible endpoints, named in the configuration (ADR 0005, ADR 0035).

*(Amended by ADR 0015: `adam-host` is a git dependency, and a worker may host adam agents in-process behind the
off-by-default feature `agent-local`; remote agents stay plain A2A.)*

**How to check.** `adam-host` and `adam-engine` are git dependencies of the workspace, pinned by rev
(`orchestrator/Cargo.toml`); the only in-process host is the binary's `agent-local` feature, off by default
(`orchestrator/bin/orchestrator/Cargo.toml`). A remote agent is still a card URL over plain A2A, through
`orch-agent-a2a`; a model is still an OpenAI-compatible endpoint behind the `ChatModel` port
(`orch-model-openai`). A change that adds any other agent host, gateway or SDK to a manifest contradicts this
invariant: make it an optional, capability-detected extension (invariant 2) or supersede ADR 0007.

## 2. Host conveniences are optional extensions (ADR 0008)

Capability-detected from a standard protocol's extension mechanism, read live, never cached, fail closed, removable
without breaking plain A2A.

**How to check.** The extension a change touches has a row in [`docs/api/extensions.md`](../../docs/api/extensions.md)
and, where it is ours, a contract page in `docs/api/`. The agent's card is read live: an agent whose card does not
list the extension is answered as plain A2A, and asking for the extension anyway is refused before anything is
written (`dev/tier-e2e.sh` and `dev/child-sessions-e2e.sh` assert both). Removing the feature from the build must
leave the protocol path working; if it does not, the convenience was not optional.

## 3. Stateless processes, one event log (ADR 0001)

Only the job ledger and event log (the chat) persist, in Postgres.

*(Amended by ADR 0015: a local agent's journal counts as job ledger. Amended by ADR 0032: the files agents hand
over are durable outside Postgres, in an artifact store behind a port, by content hash; the log keeps only the
reference. Amended by ADR 0042 (proposed): the thread row also keeps its owner's organisation of the list (pin,
archive, order, nesting), which no event records. Amended by ADR 0046 (accepted 2026-10-11): a person's definitions
of their own MCP servers and, sealed (AES-256-GCM in the default adapter `orch-secrets-pg`; any adapter behind the
`SecretStore` port may keep them elsewhere), their credentials: a sealed secret in Postgres is not the log, and is
read only to lease a credential. Amended by ADR 0065 (proposed): the usage ledger of the people is durable state
beside the log, written in the commit of the event that carries the usage (a function of the log, no content) and
kept, with the thread id cleared, when the thread is erased. Amended by ADR 0068 (proposed, 2026-11-15): the search
index of a person's threads (the folded words of their titles, descriptions and messages) is durable state beside
the log, a function of it written in the commit of the event, erased with the thread and rebuilt from the log by
`orchestrator search backfill`; unlike the ledger it holds content, and it is the owner's alone. Amended by ADR 0070
(proposed, 2026-11-15): a person's prompt library (their saved prompts, and the roles they share each with) is
durable state beside the log, the person's own, read and changed only through the API, never folded by the core and
never copied into a thread, a fork or an export; a shared prompt is read by its audience and never names its author.
Amended by ADR 0076 (accepted 2026-11-19): the orchestrator embedded as a library in an application keeps a thread's
log in SQLite on the device, written by that one process; a thread's home is fixed, a deployment or one application,
never both. Amended by ADR 0077 (accepted 2026-11-19): a person's push devices (sealed), their notification settings
and each thread's, presence leases and the notification intents (a function of the log, written in the commit of the
event) are durable state beside the log, erased with the thread or the account. Amended by ADR 0064 (accepted
2026-11-24): who linked which external account (no secret) is durable state beside the log, and, sealed in the
`SecretStore`, their tokens; it is not the log, no event records it, nothing reasons on it, and it is read only to
lease. A backup of the database does not restore the tokens without the key. Amended by ADR 0091 (accepted
2026-11-24): a person's memory (short notes, at most 1 KiB each, written by the person or by an agent they enabled,
and which agents may read or write them) is durable state beside the log, the person's own, read and changed only
through the API; the orchestrator never reads it to reason and never puts it into a prompt, an agent reaches it only
through a memory tool of `thread-tools/v1` that the person's grants and the thread's switch both allow, and it is
erased with the account and never copied into a thread, a fork or an export. Amended by ADR 0111 (proposed,
2026-11-27): when an agent lists `signed-turns/v1`, the signed rows it hands over (its turns, each with a detached
signature) are durable state beside the log, written in the commit of the message and verbatim, owned by the thread,
never in a frame, the search index, a notification or a model prompt, erased with the thread or the account, carried
by an export with the public keys that verified them and never copied into a fork; nothing is built.)*

**How to check.** Every row of that list is a store behind a port, and the migration that creates it is the only
place the schema lives (`orch-pg-migrate`; SQLite for the embedded deployment). The process keeps no state of its
own: a second process reads the same log and agrees. A new durable thing needs an amendment here and a row in the
migrations; a change that caches a thread in memory, or writes state the log cannot rebuild, contradicts the
invariant. What is *not* the log — a sealed secret, a token, the search index, the ledger, the prompt library, the
memory — is written in the commit of the event that causes it, erased with what owns it, and read only for what it
is for.

## 4. Verification over consensus (ADR 0002), git is the artifact (ADR 0003)

A result is checked against real evidence — the gate, CI, the agent's own checks — not agreed on; and what survives
is a git commit, not a worker's disk.

**How to check.** The gate and the bounded rework loop are in `orch-core`'s transition (ADR 0018), the checks reach
it over the webhook surface and the agent's report, and the verifier agent is one more check. A worker is
ephemeral: a result that exists only on a worker is not a result.

## 5. The core is pure

`transition(&state, &event)` has no I/O; protocols are closed enums (ADR 0004).

**How to check.** `orchestrator/crates/core/Cargo.toml` names no async runtime and no I/O crate, and the crate is
built without them, so the compiler enforces the rule. A protocol that arrives as a string is parsed into a closed
enum at the edge, never dispatched through a registry.

## 6. Swappable implementations (ADR 0009)

Every infrastructure boundary is a trait in the `ports` crate, with a conformance testkit; implementations are
separate crates; binaries are only compositions. No implementation types in trait signatures. Swapping happens at
build time (features + config, or your own composition root) — not via runtime plugins.

**How to check.** The trait is in `orchestrator/crates/ports/src/`, the in-memory implementation and the
`conformance` testkit behind its `testkit` feature (`orchestrator/crates/ports/src/testkit`), and each real
implementation is a crate of its own (`orch-store-postgres`, `orch-secrets-pg`, `orch-artifacts-s3`, …) with the
testkit run against it. A trait signature that names a concrete adapter type, or a binary that reaches past the
trait, breaks the invariant.

## 7. Naming

This is the *orchestration layer*. "Harness" means an agent's internal framework in another-agentic-platform — do
not reuse it here.

**How to check.** `sh tools/check-private-names.sh` (also in CI) refuses a tracked file that names a private
repository or its organisation. Read the prose: a new page or a new type says "orchestration layer", "orchestrator",
"agent" — never "harness".

## 8. Only `tokio::sync` (ADR 0115)

The owner's rule of 2026-11-29: "Ensure no backend uses std's sync:* too. Only tokio", and, asked about statics and
locks in sync code, "Everything, no exceptions". No `std::sync` lock, `Condvar`, `Barrier`, `Once`, `OnceLock`,
`LazyLock`, `mpsc` or `PoisonError`, no `parking_lot`, `once_cell::sync` or `lazy_static`, in `orchestrator/` (crates,
binaries, tests, test kits, build scripts) and in `apps/tauri/src-tauri`. `Arc`, `Weak` and atomics stay. No
`blocking_lock`, `blocking_read`, `blocking_write`, `blocking_send` or `blocking_recv`.

**How to check.** `orchestrator/clippy.toml` (`disallowed-types`, `disallowed-methods`, `disallowed-macros`) turns each
of them into a clippy error, and CI runs `cargo clippy --workspace --all-targets -- -D warnings`;
`apps/tauri/src-tauri/clippy.toml` does the same for the desktop app. Which replacement fits:

| State | Use |
|---|---|
| Touched by code with no `await` (a `Drop`, a callback, a getter, a non-async port method, an in-memory fake, a captured log) | `orch_cell::Cell<T>` (`with(\|state\| ...)`, `get`, `set`, `take`); `T` must be `Send + Sync` |
| Held by async code, or `T` is only `Send` (a database connection, a boxed future) | `tokio::sync::Mutex`, awaited; never held across a call that locks it again |
| A counter or a flag | an atomic |
| A `static` computed once | `tokio::sync::OnceCell` and `orch_cell::get_or_init` (the `init` must be idempotent) |
| A pattern in the pure `core` crate (no tokio there) | `thread_local!`, compiled once per thread |
| A signal to another thread or task | `tokio::sync::mpsc`, `oneshot`, `watch`, `Notify` |

A `Cell` is never held across an await (`with` takes a closure), and `with` on one cell inside its own closure deadlocks,
as locking a mutex twice does.
