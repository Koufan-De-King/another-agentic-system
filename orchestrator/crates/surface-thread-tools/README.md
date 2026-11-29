# orch-surface-thread-tools

The thread-tools surface ([`thread-tools/v1`](../../../docs/api/thread-tools-v1.md)): **one MCP endpoint per thread**,
at `/thread-tools/{threadId}/mcp`, for the agent that is working on that thread. An agent whose card lists the extension
receives `{url, token, expiresAt}` in the metadata of the A2A message and calls this endpoint with the token as a bearer.
Today it serves two tools, `get_ui_catalog` (the refetch seam of [ADR 0023](../../../docs/decisions/0023-ui-component-catalog-as-an-a2a-extension.md)) and `turn_output` (the agent announces its answer for the turn, [ADR 0031](../../../docs/decisions/0031-working-text-and-the-turns-answer.md));
the tools of the MCP servers attached to the thread (the **relay**, slice 8, [below](#the-relay)) and `ask_agent` (slice 10, [below](#ask_agent)) are added through the provider seam below, and so is `request_upload` ([below](#request_upload)).

## Where it sits

An adapter over [`orch-app`](../app/README.md)'s `App`, like every inbound surface
([ADR 0009](../../../docs/decisions/0009-swappable-implementations-at-build-time.md)): it depends on `App`,
[`orch-core`](../core/README.md), `orch-ports` (the `Ports` bound), [`orch-api`](../api/README.md) (the shared
`SurfaceRoutes`, problems and `is_host_authority`) and [`orch-thread-token`](../thread-token/README.md) (the token), and
on [`rmcp`](https://crates.io/crates/rmcp) 3.5 for the protocol. It is a Cargo feature of the binary
([`orchestrator`](../../bin/orchestrator/README.md), `surface-thread-tools`, on by default) and is mounted by
`ORCH_SURFACES` (name `thread-tools`). The route is a [machine route](../api/README.md): outside the identity layer, no
cookie, `X-Auth-Request-Email` never read, and **not under `/mcp`**, which belongs to
[`orch-surface-mcp`](../surface-mcp/README.md) (a path under that mount would collide with it).

## API at a glance

| Item | What |
|---|---|
| `routes::<P>(Arc<App<P>>, ThreadToolsConfig) -> orch_api::SurfaceRoutes` | `ROUTE` (`/thread-tools/{threadId}/mcp`) as a machine route, guarded as below |
| `ThreadToolsConfig::new(keys, allowed_hosts)`, `.with_tool_timeout(d)`, `.with_provider(p)` | the keys the tokens are verified with (`ThreadToolsKeys`), the `Host` values the server accepts (never empty, each a `host` or `host:port`), how long a built-in tool may take (default `DEFAULT_TOOL_TIMEOUT`, 30 s) and the providers of more tools. `ConfigError` says what is wrong |
| `ThreadTool` | the closed set of built-in tools (`GetUiCatalog`): names, schemas and definitions |
| `ThreadToolProvider` (`list(&ToolCtx)`, `call(&ToolCtx, name, args) -> Option<Result<CallToolResult, ErrorData>>`) | the seam later slices add tools through. Not a port: a provider is part of this surface's composition, chosen when the binary is built. Asked **for each request**, with no state kept between calls; `call` answers `None` for a name that is not its own |
| `RelayTools::new(app, client, servers)` (`RelayTools<P, C>`, a `ThreadToolProvider`) | the relay: `servers` are `(ToolServerInfo, ToolServerEndpoint)` pairs (the public part and the endpoint with its credentials), `client` a `ToolServerClient` (`orch-tools-mcp` in the binary, `MemoryToolServers` in tests); `RelayError` for a bad or duplicate id or an endpoint of another id. `RELAY_META_KEY` (`thread-tools/v1`), `RELAY_ERRORS`, `TASK_OVER`, `TIMEOUT_MARGIN`, `MAX_TOOL_NAME_BYTES`. **ADR 0080:** for a server whose endpoint is **signed**, the relay calls the client with a copy of the endpoint that says for whom (`with_acting_for(thread, owner)`: the thread of the call and the thread's owner, `ToolCtx.owner`, whichever agent calls and whoever asked it); any other server is called with the endpoint itself and learns neither |
| `RelayTools::with_user_servers(client)`, `.with_user_server_limits(global, per_owner, wait)`, `NEEDS_SIGN_IN`, `USER_SERVER_TIMEOUT`, `MAX_OWN_DESCRIPTION_BYTES`, `MAX_IN_FLIGHT` (16), `MAX_PER_OWNER` (4), `PERMIT_WAIT` (10 s) | **a person's own servers** ([ADR 0046](../../../docs/decisions/0046-people-add-their-own-mcp-servers-secrets-in-a-credential-broker.md), slice 5a): the relay also serves the thread owner's `u-` servers, through `client`, which **must judge every connection** (the binary passes `McpToolClient::guarded` with the bundle's egress policy). Without it a thread's `u-` servers are never served. `NEEDS_SIGN_IN` is the sentence a call gets when the credential ended; `USER_SERVER_TIMEOUT` is 60 s, the bound of one call, the lease included; `MAX_OWN_DESCRIPTION_BYTES` is 2 KiB. **At most `MAX_IN_FLIGHT` requests to people's servers run at once in a process and `MAX_PER_OWNER` for one person; a request waits `PERMIT_WAIT` for a place and is `busy` after** (the limits are constants; `with_user_server_limits` is for tests). See [A person's own servers](#a-persons-own-servers) |
| `AskTools::new(app)`, `.with_heartbeat(d)` (`AskTools<P>`, a `ThreadToolProvider`), `ASK_TOOL_NAME`, `ASK_HEARTBEAT` (30 s), `ASK_WAIT_MARGIN` (30 s), `ASK_MAX_MESSAGE_CHARS` (16 000) | `ask_agent` ([below](#ask_agent)): the limits and the deadline are the application's (`App::ask_limits`) |
| `UploadTools::new(app)` (`UploadTools<P>`, a `ThreadToolProvider`), `UPLOAD_TOOL_NAME` (`request_upload`), `UPLOAD_CALL_TIMEOUT` (30 s) | the provider of `request_upload` ([`uploads-v1.md`](../../../docs/api/uploads-v1.md#3-the-tool-request_upload), [ADR 0058](../../../docs/decisions/0058-large-files-go-up-through-a-presigned-url-the-orchestrator-gives-the-agent.md)), added by the binary with `with_provider`; [below](#request_upload) |
| `WindowTools::new(Arc<W>)` (`WindowTools<W: Window>`, a `ThreadToolProvider`), `WINDOW_OPEN`, `WINDOW_LOOK`, `WINDOW_ACT`, `WINDOW_CLOSE`, `WINDOW_CALL_TIMEOUT` (30 s) | the four window tools ([`windows-v1.md`](../../../docs/api/windows-v1.md), [ADR 0092](../../../docs/decisions/0092-a-window-is-a-port-on-the-runs-side-and-the-orchestrator-serves-its-tools.md)) over a [`Window`](../window/README.md) adapter. Listed and callable by the `main` caller only: an asked agent is offered none and a call by name is the tool error `not_main_caller: …` **before the arguments are read and before any adapter call**. Every other failure is a tool error whose text starts with the code (`window_unknown`, `url_refused`, `too_many_windows`, `invalid`, `unavailable`). The binary mounts it with the fake adapter only in a build with its Cargo feature `window-fake`; the access tier and the network tier of the message are **not** read (nothing carries them to a tool). `tests/windows.rs` holds the cases, with a counting adapter |
| `SecretCollect::new(Arc<V>, Arc<P>)` (`SecretCollect<V: VaultStore, P: KeyProver>`, a `ThreadToolProvider`), `SECRET_COLLECT` (`secret_collect`), `SECRET_CALL_TIMEOUT` (30 s) | **a key a person pasted, kept only once its provider has accepted it** (ANR-644, decision row 114 of 2026-11-22; [below](#secret_collect)). Listed and callable by the `main` caller only: an asked agent is offered none and a call by name is the tool error `not_main_caller: …` **before the arguments are read**. `{name, provider, value}` goes through the shape check of `orch_ports::check_format`, then one call to the `KeyProver`, and **only then** `VaultStore::put`; the answer is `{name, version, where}` (the reference `vault:<name>#v<n>`), never the bytes. Every failure is a tool error whose text starts with a code (`invalid`, `key_malformed`, `key_rejected`, `unavailable`). Mounted by a composition root that has a vault and a prover; `tests/secret_collect.rs` and `tests/secret_collect_logs.rs` hold the cases |
| `ToolCtx { owner, claims, meta, progress, cancel }` | what a provider knows of the call: the thread's owner, the verified `Claims` (thread, job, agent, caller, depth), the request's `_meta`, a `ProgressSink` (`send(progress, message)`; a no-op when the client sent no `progressToken`) and a `CancellationToken` |

### The guard

Every request is checked before any tool runs, in the order of the contract: a bearer token is present; it is a valid
token ([`orch_thread_token::verify`](../thread-token/README.md): size, header, key, signature, claims, issuer and
audience, lifetime); its thread is the path's; the thread exists and the caller is its agent (`main`: the thread's agent
is the token's `agt`; for `ask:<n>`, ask n of the token's job is on the thread's ledger as the token's agent at the token's depth, **running or not**: a call from an ask that ended is told "this task is over" by the tools, not by a dead token). Every failure is the same
`401`, `WWW-Authenticate: Bearer error="invalid_token"`, an RFC 9457 problem with no detail, nothing written and nothing
called. No bearer token (or two `Authorization` headers, or another scheme) is `401` with `WWW-Authenticate: Bearer` and
no error code (RFC 6750). A thread that cannot be read because the store failed is `503` with `Retry-After`, not a
`401`: an agent must not take a transient fault for a dead token. The `Host` header is then checked against the list
(`403`), and a request that carries an `Origin` is refused (`403`: an agent is not a browser).

### The tools

`tools/list` is the built-in tools, then each provider's, in the order they were added, computed for each request. A
provider's tool whose name a built-in or an earlier provider already has is left out, and a provider that is slow to list
leaves its tools out. `tools/call` offers the name to the built-ins, then to the providers in order; a name nobody owns is
the JSON-RPC error `-32602`. A built-in tool is cut off after 30 s (a tool error); a provider bounds its own calls.

| Tool | Arguments | Result (structured content, also as text) |
|---|---|---|
| `get_ui_catalog` | `knownDigest?` (`sha256:` and 64 lowercase hex) | `{catalogId, version, digest, unchanged, catalog?}`: the newest catalog the thread recorded; `catalog` is left out when `knownDigest` is the current digest (`unchanged: true`). A thread with no catalog is `isError: true`, "this thread has no UI catalog; answer in text". Read through `App::thread_ui_catalog` |
| `turn_output` | `text` (Markdown, 1 to 65 536 bytes, no other member) | `{"delivered": true}`. Records the agent's answer through `App::record_answer` (an `agent_message` `purpose: answer, via: turn_output`, id `out-<jti>-<n>`, by the token's agent): accepted only while the thread is `queued` or `working`, for the token's job and, once the turn has an announcement, under the token that made it. An empty (white space alone) or oversize text, and a turn that is over (`this turn is over`: the thread is not working, another job, another token) are `isError: true` and write nothing; a missing or mistyped `text` is `-32602`. Not read-only and not idempotent: a later call replaces the answer ([`thread-tools-v1.md`](../../../docs/api/thread-tools-v1.md#turn_output)) |

### `request_upload`

`UploadTools` ([`uploads-v1.md`](../../../docs/api/uploads-v1.md#3-the-tool-request_upload), [ADR 0058](../../../docs/decisions/0058-large-files-go-up-through-a-presigned-url-the-orchestrator-gives-the-agent.md)):
the addressed agent asks for a one-time slot for a file too large for the message and gets a presigned `PUT`. A provider and not a
built-in, because whether it exists depends on the deployment and on the agent. The rules are `App::request_upload`'s; this is the tool's face.

* **`tools/list`** offers it only to the thread's **addressed** agent (an asked agent is offered nothing), while the deployment offers uploads
  (`artifacts.upload` configured and a store that can presign) **and the agent's live card lists `uploads/v1` and `thread-tools/v1`**, read for this
  request and never cached: an agent that drops the extension loses the tool at its next list, and a card that cannot be read is not a card that lists it.
* **`tools/call`** takes `{filename, mediaType, size, sha256}` (all required, no other member) and answers `{uploadId, url, method: "PUT", headers,
  expiresAt}` as structured content and the same JSON as one text content. **Every failure is a tool error** (`isError: true`), never a protocol error,
  whose text starts with the contract's code and a reason: `not_activated`, `too_large`, `over_limit`, `unsupported`, `bad_request` (a missing, mistyped
  or unknown member, a name that is nothing once cleaned, a type that is not `type/subtype`, a size of 0, a hash that is not 64 lowercase hex digits),
  `caller_not_allowed` (an asked agent), and the tool's own `task_over` (the thread is finished or the token is of an earlier job) and `unavailable`
  (the thread, the store, the registry or the agent's card could not answer now, which a retry can mend; the call is cut off after 30 s). The checks run in the contract's
  order and the card, a call to the agent, is read last: a request that is too large or over the job's limits is told so whether or not the card can be read. Annotations: not read-only, not destructive, idempotent, closed world.
* **The answer is a secret for its minutes**: the URL opens one key for one `PUT`. Nothing here logs it or the id, nothing is written (the store signs, the id
  keeps no table), and the result goes to the agent alone.

### `secret_collect`

`SecretCollect` (ANR-644, the owner's ruling of 2026-11-22, decision row 114: *a pasted key gets a format check and a
test call before it is saved*, and agents get only a reference). The client half of that ruling is the trusted
component `SecretCollect` of [ADR 0083](../../../docs/decisions/0083-trusted-components-the-agent-names-and-the-client-draws.md),
which never puts a value in a data model; this is the tool for the case the contract names: an agent was handed a key
and must keep it.

* **The order is the contract, and every refusal before the last step writes nothing.** The arguments are read
  (`name`, `provider`, `value`, and nothing else); the name is a `VaultName` and the provider one of
  `orch_ports::KeyProvider::ALL` (`invalid` otherwise); the shape of the key is checked by
  `orch_ports::check_format` (`key_malformed`); the provider is asked **once** through `KeyProver::prove`
  (`key_rejected` when the provider says no, `unavailable` when it could not be asked); and **only then** is
  `VaultStore::put` called. A malformed key and a rejected one both leave the vault at the version it had —
  `tests/secret_collect.rs` shows it by asking for the next version.
* **The answer is `{name, version, where}`** as structured content and the same JSON as text, `where` being the
  reference a configuration names (`vault:<name>#v<n>`, [ADR 0083](../../../docs/decisions/0083-trusted-components-the-agent-names-and-the-client-draws.md)
  amendment). The key is in no answer, no log line and no event: the arguments are moved into a `Zeroizing` buffer,
  `SecretMaterial` wipes what it holds, no error is built from a value, and a call's timeout is the only thing logged.
* **`main` only.** A key is the person's, and an asked agent works for the agent that asked it: an asked agent is
  offered none and a call by name is `not_main_caller` before the arguments are read.
* Annotations: not read-only, not destructive, **not idempotent** (a second call is a second version), open world.

### `ask_agent`

`AskTools` ([`thread-tools-v1.md`](../../../docs/api/thread-tools-v1.md#ask_agent), [ADR 0026](../../../docs/decisions/0026-agent-mentions-as-structured-references.md)): the agent the thread is addressed to asks one of the agents the person mentioned and waits for its answer. The rules are the core's and the checks the application's (`App::ask`); this is the tool's face and its wait.

* `tools/list` offers it while the thread runs, the token's job is the thread's, the person mentioned someone in the job and the caller's depth is below `asks.maxDepth`; its description names the agents that may be asked and its `_meta` says `reportsStep: true` and `timeoutSecs` (the ask's timeout plus 30). An asked agent (`ask:<n>`) gets it and the relayed tools, and **none of the built-in tools** (`get_ui_catalog` and `turn_output` are the addressed agent's: they are not on its endpoint, `-32602`). A call that arrives when it is not offered is an `isError` result that says why, never `-32602`. **A form is the person's** (ADR 0026, amended): the result of an ask that ended waiting after the asked agent showed an interface has `form: true` (and the agent's `question`), and asking that agent again in the job is the refusal "<agent> is waiting for the person to answer a form it showed, and only the person can answer it …", so a model does not answer it; the description says so. An ask is sent the job's UI catalog, so a question with choices (adam-coder's consent is one) is a form and ends the ask, at the cost that any such question does; an asked agent that asks in words, ignores the catalog or has none in its thread is not covered: a narrowed known gap.
* `tools/call` validates the arguments (`agent`, `message` of 1 to 16 000 characters, `timeout_secs` 10 to 7200, nothing else: `-32602`), asks through `App::ask` and **waits**: it follows the log from the ask's own event (`thread_events_for_tools`) until `ask_finished` for this ask and gives `{ask, agent, state, text?, artifacts?, question?, error?}` as structured content and the same JSON as text, an error unless the state is `completed`, `input_required` or `auth_required`. A refusal (not mentioned, a cycle, depth, the job's asks, asks running, a task that is over, a call key used for another ask, an agent no role may invoke or the registry dropped, a registry that cannot say) is an `isError` text in the contract's words and writes nothing.
* With a `progressToken` it reports one notification per step under the ask (`<agent>: <label>`: an asked agent's relayed call is a step of `ask-<n>`) and per ask the asked agent started, and, in any case, `waiting for <agent>` every heartbeat (30 s).
* **A dropped call does not cancel the ask.** A client that goes or cancels ends the wait; the ask runs on and a call with the same `callId` re-attaches (a call key is `ask:<thread>:<caller>:<callId>`); one made after the end is answered at once with the recorded result. The wait is bounded by the ask's deadline plus 30 s; the deadline itself is the core's timer (`timed_out`, the asked agent told to stop).
* The relay's steps for an asked agent: its call is a step under `ask-<n>` (whatever `parentStepId` it says), attributed to it with no revision of the thread's task, and a call from an ask that ended is "this task is over" with no step.

### The relay

`RelayTools` serves the servers that are **attached to the thread** and **offered for the caller's agent** ([`thread-tools-v1.md`](../../../docs/api/thread-tools-v1.md#attached-servers-and-the-relay-slice-8), [ADR 0024](../../../docs/decisions/0024-mcp-tools-attached-per-conversation.md)):

* `tools/list`: each server's upstream `tools/list` (no cache), its allow-list intersected, each tool named `<server id>__<tool>` (left out, with a warning, when the name is over 64 bytes or outside `[A-Za-z0-9_-]`, or the tool's own name starts with `_`), `title` upstream's or `<server name>: <tool>`, `description` cut at 8 KiB, `inputSchema` with `"type": "object"` added when missing, `outputSchema` and `annotations` passed, `icons` the configured `data:` icon only, `_meta["thread-tools/v1"] = {reportsStep: true, timeoutSecs: <server timeout + 5>}`. A server that cannot be listed is left out and logged (its public detail only).
* `tools/call`: the call goes upstream through the `ToolServerClient` with the endpoint's bearer and headers and is **one step** recorded through `App::record_step` (actor the calling agent; `kind: tool`, label `<server name> · <tool>`, icon `mcp-server:<id>`, `input` the arguments, `output` the result's text, both under the ADR 0030 bounds): `running`, then `completed`, `failed` or `canceled`. The step's id is `tool-<callId>` when the request's `_meta["thread-tools/v1"].callId` is usable, so a retried call reports the same step (the call itself is made again, at least once), else `tool-<uuid>`; `parentStepId` nests it under `<task id>/<parentStepId>`. A step that cannot be recorded is logged and never fails the call; a call whose future is dropped (the agent's connection closed) ends its step as `canceled` from a guard, and so does `ToolCtx::cancel`.
* A name that is not on the endpoint (an unknown server, a detached one, a tool left out by the allow-list or the agent filter, a name that does not fit) is not owned by the relay, so the endpoint answers `-32602`; a thread whose task is over (terminal, or another job than the token's) is an `isError` result "this task is over" and no step. The other rows of the error table (`RELAY_ERRORS`) are `isError` results and a `failed` step, except the result over 256 KiB, which is cut with a note and is `completed`.
* The credentials are in the `ToolServerEndpoint` only, which prints none; the relay logs a server's id and the error's public detail, never an argument, a result or a credential.

### A person's own servers

The relay serves the servers the **thread's owner** added themselves (`u-` ids; `src/relay/own.rs` is the whole of it, with its
rules and a diagram) beside the deployment's. It asks the application's mode first (`UserToolPorts::mode`: with the feature off
the definitions' store refuses even a read, and the thread's `u-` servers are not on the endpoint) and then, for each attached
server:

* reads the definition (`list` once for a `tools/list`, `get` for a call): a server the owner no longer owns, or deleted, is not on the
  endpoint (`-32602`, no step, no lease);
* takes a **place** first (`limits.rs`): 4 requests at once for one person, 16 for the process, a wait of 10 s for both; after that a
  listing leaves the server out and a call is a `failed` step, "the MCP server '<name>' is busy; the call did not run, try again".
  The place is taken **before the lease**, so a request that waits holds no credential. Why: a stranger's server holds a connection and
  up to 4 MiB of buffered answer for as long as it likes, and a lookup that never answers pins a blocking-pool thread that cannot be
  cancelled (`orch-tools-mcp`'s docs);
* **does not ask the broker** for a server that is not `connected` (it is `needs_reauth`: left out, a call fails with
  `NEEDS_SIGN_IN`), for one of a kind that needs a credential where the deployment keeps none (`broker_down`), or for one that
  today's egress lists refuse (`egress_refused`: a token is not refreshed for a server that will not be connected to);
* otherwise takes a **fresh lease** (`CredentialBroker::lease`) for this one request and moves it into the endpoint: a `Bearer`
  lease with `with_bearer`, a `Header` lease with `with_header`, a lease past its `expires_at` is not used, and a server of the kind
  `none` is connected to with no credential. **No lease is cached or kept**: one per `tools/list`, one per `tools/call`, and the
  lease is taken inside the call's bound and its cancellation. **The lease and the URL belong to one revision**: the definition is read
  again after the lease and must have the revision the endpoint was made from; if the person edited the server in between, the lease is
  dropped, the definition is read once more and the whole is done again, and if it moves again the call is not made ("could not be had
  now"). A lease shorter than 8 bytes is not lent either (the relay could not take it out of a server's words);
* calls through the client, which refuses a URL or an address the egress guard refuses (`ToolServerError::EgressRefused`);
* maps what cannot be had to words that name no URL, address, rule or secret: `NeedsReauth` → `NEEDS_SIGN_IN`; the broker or its store
  down → "the credential for the MCP server '<name>' could not be had now; the call did not run"; an egress refusal → "the MCP server
  '<name>' is not reachable from here; the call did not run" (the same for every rule); a server deleted under the lease → "is no longer
  there". A call is then a `failed` step with `isError`; a listing leaves the server out and logs its id and reason. **Never a silent skip.**
* on a **401, or a 403 that carries a `WWW-Authenticate` challenge** (`ToolServerError::Unauthenticated`), **for a kind that holds a credential**,
  and when the broker says `NeedsReauth` for a definition that says `connected`, sets the definition to `needs_reauth` with `set_state`
  on the revision the endpoint was made from (a definition edited since is left as it is), so the picker shows `needs_auth` /
  `reauthorize`. A **403 with no challenge** (`ToolServerError::Forbidden`) and a **401 to a server added with no credential** change no
  state: the step fails ("the MCP server '<name>' refused the call; the call did not run", "... wants credentials and was added with
  none; ...") and the listing leaves the server out.
* presents the tools with **no `annotations`**, a `description` cut at 2 KiB, a `title` cut at 256 bytes, no icon, and the step's icon
  `mcp-server:<u-id>`; **leaves out** a tool whose input schema is over 64 KiB (an output schema over it is dropped), a tool whose name
  holds the credential it was lent, and every tool past the 200th (the client already stops at 10 pages); the log says how many, never
  which.
* **scrubs the credential out of what the server says back**: the exact value of each secret the endpoint carried (a bearer, a header value, at least 8 bytes) is replaced by `[redacted]` in a result's content and structured part, in a JSON-RPC error's message and in a listed tool's title, description and schemas, before the words reach the step, the thread's log, the export, the AG-UI stream, the agent or a log line of ours (`scrub_output`, `scrub_error`, `scrub_tool`; the log never quotes a server's own words). A result that was cut at 256 KiB (the port hands it back already cut) also loses, from the end of each text block, whatever is a **beginning** of a credential, so one that straddles the cut does not survive as a prefix. A server that encodes the credential first is not caught. The MCP library's own logs are **off** (`orch-log-filter`: `rmcp=off` unless the operator names it), and the client of the servers people name keeps the URL and the server's body out of its errors.

Everything else is the deployment's relay. What a server says in its answer is its own words.

Stateless: `rmcp`'s `StreamableHttpService` runs with `legacy_session_mode = false` and a session manager that keeps
nothing, so any replica serves any request; a call is one `application/json` response.

## Tests

`cargo test -p orch-surface-thread-tools`, with rmcp's own client over a real TCP port on the in-memory stack:

* `tests/tools.rs`: `tools/list` and its schemas; `get_ui_catalog` with no catalog (an error to read), with version 1
  then 2 recorded (the newest, the same JSON as text), the current catalog still given after 40 older screens were recorded after it, with `knownDigest` (unchanged, no catalog), an older screen (the
  newest stays), one catalog per thread, arguments that do not parse (`-32602`), an unknown name; the provider seam (order
  of the listing, routing of calls, the context a provider gets, a provider that cannot take a built-in's name, the
  listing built for each request).
* `tests/turn_output.rs`: `turn_output` is listed after `get_ui_catalog` with its schemas and description; an announced answer is the agent's `agent_message` (`out-<jti>-1`, `purpose: answer`, `via: turn_output`) and the thread goes on working; a second call is `out-<jti>-2` (the later one replaces the answer by the reader's rule); an empty or oversize text is an error to read and writes nothing (the largest text is accepted); a missing, mistyped or extra argument is `-32602`; the turn is over for a finished thread and for one cancelled after the first announcement; a token of another job, and a token of another message once one announced, are refused.
* `tests/guard.rs`: no credentials, two headers, every kind of bad token (garbage, another key, expired, issued in the
  future, another thread's, another agent's, an `ask` that no ledger holds, a thread nobody created, a changed signature) is the same `401`
  and nothing is called; an asked agent's token must name an ask on the ledger as that agent at that depth in that job (another agent, another depth, another job, another thread's ask: `401`; an ask that ended still opens the endpoint); the previous key still opens the endpoint and a replica that dropped it refuses; the `Host` and
  `Origin` checks; the route is a machine route that is not under `/mcp`; the configuration is checked.
* `tests/ask.rs`: `ask_agent` on the in-memory stack with the real dispatcher and a scripted asked agent: what is listed and for whom (the addressed agent, an asked agent with no built-in tools, depth 2 with none, a job nobody was mentioned in, a thread that is over); an answer (the same JSON as text, `ask_started` by the asker, the asked agent sent once in a context of its own as `ask:1`); a question back and the next ask continuing the task; a form the asked agent shows ending the ask with `form: true`, a re-ask (with an answer, or with the words of a form answer) refused and nothing sent while another agent is asked as ever, and two asks of one agent made together never both go on after the form; a failed task; every refusal (not mentioned, a call key used for another agent or question, depth, a cycle, asks running, a thread that is over) writing nothing; the job's asks, another job's token and a finished job; the arguments (`-32602`); a repeat of a call re-attaching to one ask on two connections and answered at once after the end; a dropped client leaving the ask running and a second call re-attaching; the deadline ending `timed_out` with the asked agent cancelled and the job still working; a call lowering the deadline to one timer of a minute; the person's cancel ending the ask and its child, both calls and both asked agents; progress for a step under the ask and a heartbeat. Units in `src/ask.rs`: the arguments, the definition, the refusal words, the results, the mapping of the application's errors.
* `tests/uploads.rs`: `request_upload` over real HTTP on a store that presigns (`MemoryArtifacts::presigning`) with the tool's provider: listed to the addressed agent beside the built-ins while the deployment offers uploads and the card lists both extensions, gone at the next list when the card drops one or cannot be read; not listed without an offer (no limit configured, a store that cannot presign) and a call by name says `not_activated` or `unsupported`; a call gives the presigned `PUT` for the thread's key, an expiry five minutes ahead, an id that reads back with the thread-tools key (thread, job, size), the text equal to the structured content, and **writes nothing** (not to the store, not to the log); every refusal is a tool error that starts with its code (`too_large` naming the limit, `over_limit`, eight shapes of `bad_request`, `not_activated` for a card that no longer lists the extension, `task_over` for a token of an earlier job) and none wrote an event; a token for another agent than the thread's is the guard's `401`; an asked agent is offered nothing and refused with `caller_not_allowed`.
* `tests/signed_relay.rs` (ADR 0080): the real relay, the real MCP client and a `FakeToolServer` that speaks only `2026-07-28` and verifies every request: both servers of the deployment's list are listed and called through the thread's endpoint; the signed one receives requests that are all accepted (a `server/discover` first and no `initialize`, no `Authorization`, a `cti` of its own each) for **the thread of the call and its owner**, and the plain one the bearer it always got, no claims, and nothing of the thread or the person in any header; no key and no claim reaches the log; a signed server that pins another key refuses every request, and nothing of it is offered.
  a server that has a credential, or signs its requests, and a plain `http://` URL logs a warning naming the server. **ADR 0080:** `protocol` (`legacy` or `2026-07-28`) and `signing { key, audience, ttlSecs }` reach the endpoint as `ToolProtocol` and `ToolSigning`; the `signing.key` is read as a secret reference, and with the feature `tool-relay` a value that is not an Ed25519 PKCS#8 PEM stops the process at startup (exit 78, `toolServers[i].signing.key`, never its text).
, a person's servers on `MemoryToolServers` with a broker that counts its leases and can move a definition under a lease: names `<u-id>__<tool>`, no annotations (the deployment's keep theirs), a description cut at 2 KiB on a character boundary, no icon, `timeoutSecs` 65; a lease **for every list and every call** (the server sees `lent-token-1`, `-2`, `-3`, and a list in between takes its own); a `bearer` lease as `Authorization: Bearer`, an `api_key` lease in the person's header and nothing else; a kind `none` with the broker not asked; a call is one step with the icon `mcp-server:<u-id>`; `NeedsReauth` leaves the server out and fails a call with `NEEDS_SIGN_IN` as a failed step and marks the definition (the picker and `GET /api/user-tool-servers` then say `needs_auth` / `reauthorize`); a broker that is down, an egress refusal, a server deleted under the lease and a lease that has ended each have their sentence and mark nothing; today's egress lists refuse a server before any lease; a server that is not `connected` is not offered and the broker is not asked; a 401 marks the definition, from a call and from a listing, and from then on no token is lent and the server is not attachable; a 401 does not overwrite a definition that changed since it was read; a server detached, deleted, not the owner's (the id re-made by Bob), switched off (`Off`) or served by a relay with no client for them is not on the endpoint after the list; a credential kind where none is kept; a call the agent drops ends `canceled`; the attach routes over HTTP answer `tool_server_needs_auth` and the code-less 422 that is the same for another person's id and for one nobody has; and nothing that was lent is in the log, a step or a reply; a definitions store that cannot be read leaves the server out of the list and fails a call as a step named by the id. Unit tests in `src/relay/own.rs`: the scrub (the exact value anywhere in JSON, keys included; a secret under 8 bytes is left alone; a remote message, a result and a listed tool; the log never quotes a server).
* `tests/user_relay_wire.rs`: the real broker, the real guarded MCP client and real servers on the loopback: a server that **says the credential back** (a result, a failed tool, an unknown tool's error) has it replaced by `[redacted]` in the agent's reply, in the steps and in the log of the thread (the control: the server was sent it and said it); a server added through the API receives **exactly** the credential the person typed (a bearer as `Authorization: Bearer`, a key in its header, nothing of the orchestrator); the real client's 401 (with and without `WWW-Authenticate`) marks the server; a server whose **name resolves to a private address** is never connected to (a tripwire counts the connections: none) and the control, the same stack with the name named exactly in the allow list, connects; the default policy refuses the loopback at the API and one that names it admits it.
* `tests/user_relay_secret.rs` (the sentinel, a test of its own process): four secrets are planted (a bearer, an API key, one a server refuses, one a server says back) and a fifth in the path of a URL and every output is searched for each: what the person's client and the agent's client saw, the pickers, the thread, an attach that is refused, the export, the AG-UI frames, the events, and the logs captured at TRACE with their spans, **under the filter the binary builds for `RUST_LOG=trace`** (`orch-log-filter`: the MCP library is off, and the test no longer exempts its lines); each appears in the request to its server and **nowhere else**, and the logs hold the canary and nothing more.
* `tests/user_relay_logs_default.rs`, `_info.rs`, `_named.rs`, `_warn.rs` (one process each, one scenario in `tests/support/hostile_logs.rs`): the whole relay against `HostileToolServer` (a 500 to the `GET` and the `DELETE` of a session, the credential said back in the handshake's `instructions`, in a notification before it and in every result, a secret in the URL's path), the log captured under the filter the binary builds for **`RUST_LOG` unset**, for **`RUST_LOG=info`** (the chart's) and, as controls, for `info,rmcp=info` (the library's lines are there and hold the server's words: the other two prove something) and `info,rmcp=warn` (the library's lines are there and hold no URL and no body): no secret in any line, and no `rmcp::` line at the first two.
* `tests/relay.rs`: the relay on `MemoryToolServers` over the in-memory stack: naming, `_meta`, the icon, a schema with no type, names that do not fit; the allow-list; the agent filter (at attach time and in the relay's own list); a server that cannot be listed; a call (the upstream sees the bearer and not the agent's `_meta`, one step with input, output and the server's icon, the credential in no event); `callId` and `parentStepId`; every row of the error table (unreachable, timeout, refused credentials, a JSON-RPC error, `isError`, a result over 256 KiB, a dropped call ends `canceled`); a detached or unknown name is `-32602` with no step and no call upstream; a task that is over; a bad relay configuration. An asked agent's call is a step under `ask-<n>` attributed to it, and its tools end with its ask.

* `tests/secret_collect.rs` (ANR-644): `secret_collect` after the built-ins with object schemas; a malformed key
  (not a key, a bare prefix, a paste cut short, another provider's key, white space, empty) is `key_malformed` with
  the provider **never asked** and the vault untouched; a name the vault refuses, a provider that does not exist and
  an extra argument are `invalid`; a well-formed key the provider rejects is `key_rejected` with the provider asked
  **exactly once** and the vault untouched (the control: the next good key is version 1); a good key is version 1,
  answers the reference, is read back byte for byte from the vault, is proved once and written once (a second call is
  version 2), and is in no answer and no event; an asked agent is offered none and refused before the arguments.
  `tests/secret_collect_logs.rs` (a test of its own process) captures every log line at TRACE under the binary's filter
  with a canary, and finds the kept key once — the canary — and the malformed and the rejected ones not at all, while
  the vault is read to show the kept one really is held.
The review added to `tests/user_relay.rs`: a definition that moves while its credential is leased is read again and the lease goes to no other URL (a call, a listing, and a definition that moves twice is not called); a lease of seven bytes is not lent; a person is held to 2 requests and a place freed is taken, the process to 2 whoever asks (both with the broker's lease count: a request that waits asks for none); a tool named with the credential is not offered; the title, the input and output schemas and the number of tools are bounded; a credential that straddles the cut of a long result does not survive as a beginning; a 403 with no challenge and a 401 to a server added with no credential fail the step and change no state, and a 401 after the person re-keyed the server meanwhile still does not overwrite it. Unit tests in `src/relay/limits.rs` (the two semaphores, a place freed, an owner forgotten) and `src/relay/own.rs` (the beginning of a secret at the end of a cut text, at a character boundary).
