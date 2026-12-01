# orch-credential-broker

The one implementation of `orch_ports::CredentialBroker` ([ADR 0046](../../../docs/decisions/0046-people-add-their-own-mcp-servers-secrets-in-a-credential-broker.md),
the amendment of 2026-10-11): it keeps the credentials of a person's own MCP servers in a `SecretStore`, runs the OAuth
work (discovery, PKCE `S256`, the `resource` parameter, client registration, refresh), and lends a short, fresh
`CredentialLease` for one call. It is generic over the two ports it is composed with, `S: SecretStore` and
`D: UserToolServerStore`, and reads a clock (`C: Clock`, `SystemClock` by default). It builds the HTTP client it
needs itself, and **every URL that client fetches goes through the egress guard** (`orch_ports::EgressPolicy`).

**Wired into the binary since slice 4a** (the composition root builds a `Broker<PgSecretStore, PgUserToolServers>` when
`userToolServers.enabled` and the file has a `secrets` section, with the egress policy, the system clock, and `BrokerConfig` from
`userToolServers.oauth.clientName` and `clientMetadataUrl`; with no `secrets` section the root puts `orch_ports::NoBroker` in its place,
which refuses every call). **Used by the authorize route and the OAuth callback since slice 4c** (`begin_oauth`, `complete_oauth`, `revoke`; the API keeps the `state` it is given in `orch_ports::PendingAuthorizations`, which the broker knows nothing of, so the callback can find the person from the `state` alone); **no relay uses it yet**: the relay's lease is slice 5. No
configuration, environment variable or feature here: the crate takes what the binary gives it, and the lease and flow lifetimes, the
timeouts and the response size keep their defaults (no configuration key tunes them).

## API

```rust
let broker = Broker::builder(secrets, definitions, egress_policy)   // S, D, EgressPolicy
    .clock(clock)                       // default SystemClock
    .config(BrokerConfig::default())    // default as below
    .lookup(SystemLookup)               // default; how a name becomes addresses
    .build()?;                          // Result<Broker<S, D, C>, BuildError>
```

| Item | What |
|---|---|
| `Broker<S, D, C>` | Implements `CredentialBroker` and the marker `orch_ports::KeepsCredentials` (a broker that keeps credentials, which the bundle's `UserTools::full` asks for and `NoBroker` does not have; `tests/conformance.rs` checks it). In the service it is the only holder of the sealed secret store: the bundle of people's servers has none to give. `Clone` is cheap and shares the single-flight table (one process); build another with `Broker::builder` for another replica. `Debug` prints nothing of what it holds. |
| `BrokerBuilder` | `clock`, `config`, `lookup`, `build`. |
| `BrokerConfig` | `with_client_name`, `with_client_metadata_url`, `with_refresh_margin`, `with_lease_ttl`, `with_flow_ttl`, `with_timeouts`, `with_max_response_bytes`; checked by `build`: every duration is above zero and at most its bound (`MAX_LEASE_TTL`, `MAX_FLOW_TTL`, `MAX_REFRESH_MARGIN`, `MAX_TIMEOUT`), the response size is in `1..=MAX_RESPONSE_BYTES`, the document URL is at most 2 KiB (`BuildError::Config`, `BuildError::ClientMetadataUrl`). |
| `HostLookup`, `LookupFuture`, `SystemLookup` | How a host name becomes addresses. The default asks the operating system. Whatever answers, the guard judges the addresses and the connection is made to those alone. `HostLookup` and `LookupFuture` are `orch-ports`' (shared with `orch-tools-mcp`, with the verdict `judge_lookup`); the resolver hook cuts a lookup that does not answer within `LOOKUP_TIMEOUT` (5 s, below the connect timeout), though the thread `getaddrinfo` runs on is not cancelled. |
| `egress_refusal(&CredentialError)` | The `EgressRefusal` behind an `Unavailable` error, if the guard is why, found in the error's chain. The API maps it to `UnavailableReason::EgressRefused` and shows a person `public_reason()`, never `rule()` ([ADR 0046](../../../docs/decisions/0046-people-add-their-own-mcp-servers-secrets-in-a-credential-broker.md), departure 17). |
| `BuildError` | `Config`, `ClientMetadataUrl`, `Http`. |

| Setting | Default | Meaning |
|---|---|---|
| refresh margin | 30 s (at most 10 min) | An access token with less than this to live is refreshed at `lease`. |
| lease TTL | 300 s (at most 1 h) | The longest a lease lasts (it ends sooner when the access token does). |
| flow TTL | 600 s (at most 1 h) | How long an authorization that has begun may take: `OAuthStart::expires_at`. |
| request / connect timeout | 10 s / 5 s (each at most 60 s) | One request to an authorization server, and the connection. A refresh's claim lasts one request timeout and 10 s. |
| max response bytes | 64 KiB (at most 1 MiB) | Metadata, a token, a registration; a longer response is refused. |
| client name | `another-agentic-system` | The `client_name` of a client registered dynamically. |
| client metadata URL | none | The `https` URL (with a path) of the orchestrator's Client ID Metadata Document, which the orchestrator serves; without it that step of the registration order is skipped. |

## What each call does

| Call | Does |
|---|---|
| `store` | For `bearer` and `api_key`: reads the definition, keeps the token (or key) **and the definition's normal-form URL** sealed under `SecretServer::credential(id)`, returns `CredentialRef` (`cred-<id>-v<version>`). `none` and `oauth2` are `Unknown`: an OAuth credential is obtained by `begin_oauth`, not typed. |
| `begin_oauth` | Discovers the authorization server, makes the PKCE verifier and the `state` (256 bits each), checks that the sealed flow fits the store **before anything is registered**, takes a client (below), keeps the pending flow sealed under `SecretServer::pending_flow(id)` with its `expires_at`, the **issuer** of the authorization server and whether it advertised `authorization_response_iss_parameter_supported`, and returns `OAuthStart { authorize_url, state, expires_at, issuer }`. The authorization request carries `response_type=code`, `client_id`, `redirect_uri`, `state`, `code_challenge` with `code_challenge_method=S256`, `resource` (the definition's URL) and `scope` (the definition's scopes; **none if the person named none**: the server's `scopes_supported` is a stranger's list and is not read). A request over 8 KiB is `Unavailable`. A flow already pending is replaced. **The API rate-limits it per person** (slice 4c): it is a call that can reach a registration endpoint. |
| `complete_oauth` | Loads the flow, compares the `state` in constant time (a wrong one is `Unknown` and leaves the flow), refuses it after `expires_at` (ending it with a swap), refuses it when **the definition is not the one the flow began with** (the URL, the scopes as a set or the client id differ: `Unknown`, the flow is **ended** with a swap, the code goes to nobody; a rename is not a difference; see below), applies **RFC 9207** to the `iss` of the callback (below; a refusal is `Unknown` and leaves the flow and the code unspent), **claims** the flow with `rotate` (so one callback wins across replicas and the code is spent once), exchanges the code with the verifier, `redirect_uri` and `resource`, and keeps the grant bound to the URL, the scopes and the client id the flow began with. The write is under the flight of the key and between two looks at the flow (below). A refused code is `NeedsReauth` and spends the state; a failing authorization server is `Unavailable`. |
| `lease` | See below. |
| `revoke` | Deletes the credential and any pending flow (under the flight of the key, so not while a refresh writes the tokens, and an authorization being kept loses to it), **then** asks the authorization server to revoke the grant (RFC 7009) if the grant names a revocation endpoint. The upstream call is best effort and a failure is logged, not returned. Idempotent, and it does not read the definition (the grant names its own endpoints), so it works for a definition that is already gone. |

```mermaid
sequenceDiagram
  autonumber
  participant API as API
  participant B as Broker
  participant S as SecretStore
  participant R as The server (resource metadata)
  participant A as Authorization server
  API->>B: begin_oauth(owner, server, redirect)
  Note over B,A: every request below: check_url, one lookup, check_resolved, connect to those addresses, no redirect, no proxy
  B->>R: GET /.well-known/oauth-protected-resource[/path]
  B->>A: GET /.well-known/oauth-authorization-server or openid-configuration
  Note over B: verifier, state and challenge, the flow sized with the largest client a registration can give
  B->>S: get(pending flow), get(credential): a client registered here, for this redirect, in the last hour
  B->>A: POST registration endpoint (only when there was none to reuse)
  B->>S: put(pending flow: verifier, state, issuer, iss advertised, client, endpoints, expires_at)
  B-->>API: OAuthStart (authorize_url, state, expires_at, issuer)
  Note over API,A: the person consents, the redirect brings code, state and iss
  API->>B: complete_oauth(owner, server, state, code, iss)
  B->>S: get(pending flow)
  Note over B: state, expiry, then RFC 9207 on iss: a refusal ends the call here, nothing spent
  B->>S: rotate(pending flow, used)
  B->>A: POST token endpoint (code, verifier, redirect_uri, resource)
  Note over B,S: under the flight of the key, between two looks at the flow
  B->>S: get(pending flow) is still the marker written above
  B->>S: put(credential: tokens, client, endpoints, URL, scopes), get(pending flow) again
  B-->>API: CredentialRef
```

```mermaid
stateDiagram-v2
  [*] --> Pending: begin_oauth
  Pending --> Pending: begin_oauth again, the flow is replaced
  Pending --> Used: complete_oauth with the state and an acceptable iss, rotate takes it
  Pending --> Used: a callback after expires_at ends it
  Pending --> Used: a callback for a definition edited since (URL, scopes, client id) ends it
  Used --> Pending: begin_oauth again
  Used --> [*]: revoke
  Pending --> [*]: revoke
```

A flow that was used is not deleted: it is swapped for the marker `used`, which holds nothing, and stays until the next
`begin_oauth` or a `revoke`. The store has no compare-and-delete, and a delete would take a flow begun since; the marker is
also what `complete_oauth` looks for to know that nobody revoked or began again while it exchanged the code.

**A flow is for the definition it began with.** The flow keeps the URL, the scopes and the client id of the definition at the time of `begin_oauth`, and `complete_oauth` compares them with the definition it reads now (the URL as the normal form, the scopes as a set, the client id as it is; the name is not compared, so a rename keeps the flow). Any difference ends the flow with a swap and is `Unknown`, with the code sent to nobody. The reason is the order of an edit (ADR 0046, departure 101): it writes the definition as `added` with no credential and **then** revokes, which deletes the pending flow, so for a moment the definition is the new one and the flow the old one's; a callback in that moment would otherwise exchange a code obtained for the old URL and have the new definition named `connected` with it (a lease would refuse it, `NeedsReauth`, but the definition would say `ready`). The other order of the race, a callback that read the definition before the edit, is the application's: its write loses the compare-and-swap and the credential is revoked (departure 117).

### The `iss` of the callback (RFC 9207), and why the broker checks it

A person's server names its authorization server in its own metadata, so a person with several servers talks to several
authorization servers, some a stranger's. That is the situation of the **mix-up attack** (RFC 9700, section 4.4): the browser
is sent to one authorization server and comes back with a code another one issued, and a client that sends it to the first
one's token endpoint hands the second one's grant to a stranger. RFC 9700 (section 2.1) makes a defence required for a client
that can talk to more than one authorization server, and names `iss` of RFC 9207.

`begin_oauth` keeps the issuer of the authorization server it sent the person to (the `issuer` of its metadata, which discovery
showed is the one the resource named) and whether the metadata said `authorization_response_iss_parameter_supported: true`
(only a JSON `true` counts). `complete_oauth` takes the `iss` of the redirect as the API got it, and applies section 2.4 before it
touches anything, comparing with `==` (simple string comparison, RFC 3986 6.2.1: a trailing slash or a capital is another issuer):

| Advertised | `iss` of the callback | Result |
|---|---|---|
| yes | equal to the issuer | accepted |
| yes | another | refused (MUST) |
| yes | none | refused (MUST) |
| no | one | refused (RFC: SHOULD discard; local policy may accept, this broker does not) |
| no | none | accepted: the server takes no part in RFC 9207, and the defence is the `state` alone |

A refusal is `Unknown` and a warning with a fixed reason (`mismatch`, `missing`, `unexpected`) and the server's id, never the value
(a stranger chose it). **It spends nothing**: the code is sent to nobody and the flow stays, so the person's own callback still
completes it. The issuer is in `OAuthStart` for the API to show the person which server the stranger's MCP server chose. An error
callback (`error=`) is not a call; RFC 9207 says its origin is not to be assumed either, so the API's callback never shows its text: the page says only that the authorization was not completed.

### The end of an authorization, beside a revoke or a new `begin_oauth`

The code is exchanged outside any lock (it is a request to a stranger). What follows is the write of the credential, and two
other calls can arrive during the exchange: a `revoke` (which deletes the credential and then the flow) and a `begin_oauth`
(which replaces the flow). The write therefore holds the flight of `(owner, server)`, which no refresh or revoke of this process
writes beside, and is bracketed by two looks at the flow, which reach the replicas the flight does not:

1. The flow must still be the marker `used` that this callback wrote (the same version). If it is gone (a revoke) or is another
   (a flow begun since), the tokens are revoked upstream, nothing is written and the call is `Unknown`; the newer flow is as it was.
2. The credential is written, and the flow is looked at again. If it changed in between, a revoke or a `begin_oauth` ran beside
   the write: the credential is taken back, by a swap and not a delete (a credential another authorization wrote since is not
   taken), for the grant without its tokens, and the tokens are revoked upstream. **A revoke wins** in this process and in another.

### Discovery, and what is refused

1. **Protected resource metadata** (RFC 9728): `GET` at `/.well-known/oauth-protected-resource` with the server's path
   inserted, then at the root. Its `resource` must be the definition's URL (same scheme, host, port and path; `https://h`
   and `https://h/` are the same), else the document is not used. Its `authorization_servers` are the issuers (the
   first three are tried).
2. **Authorization server metadata** (RFC 8414 and OpenID Connect Discovery): for an issuer with a path,
   `oauth-authorization-server` with the path inserted, `openid-configuration` with it inserted, `openid-configuration`
   with it appended; for one without, the first two. Its `issuer` must be the issuer asked about.
3. **A server whose metadata does not list `S256` in `code_challenge_methods_supported` is refused** (`Unavailable`),
   and so is one that names no token or authorization endpoint.
4. The token endpoint is judged by the guard at once, so a flow that cannot finish does not send the person anywhere.
   The authorization endpoint is only a place to send the person (it may carry a query), so the rest of it is judged; a
   fragment in it is refused (RFC 6749, 3.1).
5. **The documents are a stranger's, so they are held to what the broker keeps.** A URL over 2 KiB (an endpoint, an issuer) is
   refused as `Unavailable`; the `resource` sent is **the definition's own URL** once the document's `resource` has been shown to
   name it, not the document's spelling of it; `scopes_supported` is not read, so a person who named no scope asks for none
   (the MCP specification would use the list; the list is the stranger's, and a consent for scopes nobody chose is the worse
   failure; a server that needs a scope tells the person to name it).

### Client registration, in the ADR's order

1. The `client_id` of the definition (`oauth2 { client_id }`): a public client.
2. A **Client ID Metadata Document**, when the authorization server says `client_id_metadata_document_supported` and
   `BrokerConfig::with_client_metadata_url` is set: the `client_id` is that URL. (The authorization server fetches the
   document, not the broker; the orchestrator serves it.)
3. **Dynamic registration** (RFC 7591) at the `registration_endpoint`: a public client (`token_endpoint_auth_method:
   none`) for the redirect URI, `authorization_code` and `refresh_token`. If the server answers with a client secret it is
   kept and used (`client_secret_basic`, or `client_secret_post` if the server says so); a client id over 2 KiB or a secret
   over 1 KiB is refused. **A client is registered once per hour** for an authorization server (its issuer) and a redirect URI:
   the next `begin_oauth` uses the client of the pending flow or of the grant when it was made for the same issuer and the same
   redirect URI less than an hour ago, so a caller that begins in a loop makes one registration; a registration is not trusted for
   longer, because the server may have forgotten it, and one made at another issuer is never offered to this one (it could carry
   a secret). Rate-limiting `begin_oauth` is the API's.
4. Otherwise `Unavailable`: the person needs to give a client id.

What can fail on this side (the randomness, the size of the sealed flow, which is checked with the largest client a registration
can give) is done **before** step 3 registers anything. What can still leave a registration behind is the store failing at the
`put`, or a request over 8 KiB once the real client id is in it.

## Leases, refresh and the URL binding

```mermaid
sequenceDiagram
  autonumber
  participant R as Relay
  participant B as Broker
  participant S as SecretStore
  participant A as Authorization server
  R->>B: lease(owner, server)
  B->>S: get(credential) and the definition
  Note over B: kept for another URL, scopes or client id than the definition's now: NeedsReauth
  alt bearer, api_key, or a token valid for 30 more seconds
    B-->>R: CredentialLease (the bare token, or the header and value)
  else the access token is inside its margin or ran out
    Note over B: a spawned task, so a caller that gives up does not lose a rotated refresh token
    Note over B: the first caller of (owner, server) in this process leads, the others wait for its outcome and ask nobody
    B->>S: get(credential) again
    alt another replica holds a claim (refreshing_until in the future)
      B-->>R: the access token as it is, if it has not expired
      B->>S: else get again with a backoff, until the version moves or the claim ends, and then take over
    else no claim
      B->>S: rotate(credential, the grant with refreshing_until): the claim
      B->>A: POST token endpoint (refresh_token, resource), once
      A-->>B: new access token (and a new refresh token if it rotates)
      B->>S: rotate(the claim's version, new tokens and no claim), tried three times
    end
    B-->>R: CredentialLease
  end
```

```mermaid
stateDiagram-v2
  [*] --> Absent
  Absent --> Granted: store, or complete_oauth
  Granted --> Granted: lease, refreshing when the token has under 30 s
  Granted --> Claimed: a replica claims the refresh
  Claimed --> Granted: tokens kept, the claim released after a failure, or the claim runs out
  Granted --> Ended: refresh refused with invalid_grant, tokens dropped
  Claimed --> Ended: refresh refused with invalid_grant, tokens dropped
  Granted --> Absent: revoke
  Claimed --> Absent: revoke
  Ended --> Granted: complete_oauth
  Ended --> Absent: revoke
```

- **The binding** (departure 15 of slice 1): the normal-form URL of the definition is kept inside the sealed
  material by `store` and `complete_oauth`, and `lease` compares it with the definition's now. A grant also keeps the
  definition's **scopes** (as a set: another order is the same) and **`client_id`**, and a definition edited to ask for other
  scopes or name another client is not the one the person authorized. A mismatch, a credential of another kind than the
  definition's, a revoked credential and one never given are `NeedsReauth`; a missing server and a `none` server are `Unknown`.
- **Lease**: `Bearer` (the bare token, for `bearer` and `oauth2`) or `Header { name, value }` (for `api_key`, the
  definition's header), ending at `min(token end, now + lease TTL)`.
- **Refresh is lazy, and a refresh token is presented once.** An authorization server that rotates refresh tokens treats one
  presented a second time as stolen and revokes the grant (RFC 9700, 2.2.2 and 4.14.2), so two replicas must not both ask; a
  compare and swap on the new tokens does not prevent it (it prevents a lost update, not the second request). So:
  1. **In a process**, the first caller of an `(owner, server)` leads and every caller that arrives while it runs follows: it is told
     how the leader ended (the tokens were kept, or the error, with the egress refusal if that was why) and does not ask the
     authorization server. Eight leases against a server that is failing, or hanging until its timeout, are one request and one
     timeout, not eight.
  2. **Across replicas**, the leader first **claims** the refresh: it writes the grant with `refreshing_until` (one request timeout
     and 10 s ahead) with `rotate` on the version it read, and only the replica whose swap lands asks. A replica that finds a claim
     lends the access token if it has not expired (only the 30 s margin is skipped) and otherwise reads the store again with a
     backoff (20 ms, doubling to 250 ms) until the version moves (the other replica kept its tokens) or the claim ends (it died),
     and then claims itself. It gives up, `Unavailable`, after one claim's length of real time, in case a clock stands still.
  3. The claim ends with the tokens that answer it (`rotate` on the claim's version, tried three times if the store stumbles: the
     refresh token the server rotated to is the only one that works now). If the store stays down the caller still gets its
     lease, whose access token is good, and the log says the refresh token is lost; the callers of this process that waited for it are
     told the tokens were not kept (`Unavailable`) and do not wait for a claim that nobody will end. A refresh that fails, or is refused with a code
     other than `invalid_grant`, releases its claim, so the next caller asks at once. The claim is the broker's own record in the
     `SecretStore`; no lock is added to the port.
  4. A refusal first reads the credential again: if it is no longer the version this refresh claimed (another replica took over
     after the claim ran out, or the person authorized again or revoked), the refusal is about a token that stopped being the
     grant's, and nothing is written (before, `end_grant`'s lost swap was ignored and the definition was marked `needs_reauth`
     all the same). What is there is read, and this refresh is not repeated.
- **Failures**: `400` or `401` at the token endpoint is `NeedsReauth`, and with `invalid_grant` the broker drops the
  tokens (a compare and swap on the claim, so a newer grant is never touched) so nobody asks again with a refused refresh token.
  A network error, a timeout, a `5xx` or an answer that is not a token response is `Unavailable` and costs the
  person nothing: the grant is kept. Only the error codes of RFC 6749, 5.2 and RFC 8707 are logged (`invalid_grant`); any other
  text the server sends as `error` is logged as `unknown`, because it could be anything, a token among it.
- **State**: the broker writes one state of the definition, `needs_reauth`, with `UserToolServerStore::set_state` and
  the revision it read, when it learns the grant is over (a refused refresh; an expired token with no refresh token). A
  definition edited since is `Conflict` and nothing is written. `connected`, `revoked` and the credential reference are
  the API's `replace`, which writes the reference in the same compare and swap.
- **Token lifetime**: `expires_in` seconds (a number, a float or a numeric string; at most a year). When the server says
  nothing, an hour if there is a refresh token to ask again with; with none, the token has no known end and is lent
  until the server says otherwise. **`expires_in: 0` counts as nothing said** (some servers send it for a token that does not
  expire, and read as "ends now" it would make every lease a refresh).

## Run leases (ADR 0084)

**The orchestrator's side** is `RunBindingClient` (`src/run_client.rs`), implementing the
`RunBindings` port of `orch-ports`: `bind` sends `POST /internal/runs` with `{run, agent, person,
model?, expiresAt}` (camelCase, RFC 3339) and `unbind` sends `DELETE /internal/runs/{run}` (the id
percent-encoded, so a slash cannot address another route). Both present
`Authorization: Bearer <orchestrator token>` and expect `204`; `409` is
`RunBindingError::Conflict`, any other status `Refused(u16)`, and a connection that does not answer
`Unreachable`. The client follows no redirect, times out (5 s by default), reads nothing of the
answer, and its `Debug` shows the base URL and never the token. It deliberately **does not** go
through the egress guard: the broker is ours, on the cluster's internal listener, named by
configuration. A deployment with no broker uses `NoRunBindings`, which accepts every call and does
nothing. The address must be an `http(s)` URL with a host and no query, fragment or user
information (`BuildError::BrokerUrl`).

**Called by the dispatcher since ANR-417.** `orch-app`'s `Dispatcher` binds a run the moment its
stream first names the A2A task id (the person, the agent, no model endpoint, and `expiresAt` 24 h,
the cap above) and unbinds it once the thread is `done`, `failed` or `cancelled`, idempotently. The
binary builds the client when `RUN_BINDING_URL` is set (`RUN_BINDING_TOKEN`, `RUN_BINDING_TIMEOUT_SECS`),
and puts `NoRunBindings` in its place when it is not.


The broker's first part (B1): the orchestrator binds a run as soon as it knows the run's id (the
first frame of the delegation's stream), and the injector leases
the run's model credential for 30 s, on the broker's **internal listener only**. `src/run_leases.rs`
is the port implementation (`RunLeases`, with its conformance cases in `orch-ports`), and
`src/routes.rs` is the HTTP surface:

| Route | Caller | Answer |
|---|---|---|
| `POST /internal/runs` | the orchestrator | `204`; `409 run_already_bound` for a different binding of the same run (the same binding is idempotent), and the deadline is capped at 24 h |
| `DELETE /internal/runs/{run}` | the orchestrator | `204`, idempotent, and a no-op for a run that was never bound |
| `GET /internal/runs/{run}/lease` | the orchestrator or the injector — **never an agent, its own run included** | `200 {"token", "accountId", "expiresAt"}` (`accountId` is an `orch_core::AccountId`: the person's `UserId`, the `sub` trimmed and lower-cased, of the platform's closed alphabet `[A-Za-z0-9._:/-]{1,128}` and never an e-mail address ([ADR 0108](../../../docs/decisions/0108-a-run-is-charged-to-the-identity-providers-sub-and-an-ended-run-is-still-answered-to-the-meter.md)), beside the key, so the injector knows whose call it is; never logged, never in a refusal or an error, never in a message to an agent), `Cache-Control: no-store`; at most 30 s and never past the binding's; **`422 account_not_opaque`** when the person is not an account id (an e-mail address) |
| `GET /internal/runs/{run}/account` | **the operator's meter identity alone** (`SharedTokens::with_meter`) | `200 {"accountId"}` (the same `AccountId` as in the lease; never logged), `Cache-Control: no-store`; `404 run_not_bound` for an unknown run, for a run that **ended more than the tombstone bound ago** (24 hours, `RunLeaseBroker::with_tombstone_retention`; zero where no meter is configured) and for every other caller (the orchestrator, the injector, any agent), so the answer never says whether a run exists; **`422 account_not_opaque`** for an e-mail person. It holds no credential, so a binding past its deadline, and an ended run within the bound, still answer (a pod may outlive the lease); a run that ended is answered **to the meter only** and is never leased. The meter is refused the lease, binding and unbinding |

**The account is the identity provider's `sub`** ([ADR 0108](../../../docs/decisions/0108-a-run-is-charged-to-the-identity-providers-sub-and-an-ended-run-is-still-answered-to-the-meter.md), 2026-11-27): `accountId`, in the lease and in the meter's answer, is an `orch_core::AccountId` (`[A-Za-z0-9._:/-]{1,128}`, never an e-mail address), so a run whose person is not one is `422 account_not_opaque` and nothing of the person is in the answer; `RunLeaseBroker::with_tombstone_retention` bounds the tombstone (default `ACCOUNT_TOMBSTONE`, 24 hours): `DELETE /internal/runs/{run}` marks the binding ended (`RunBindingStore::end`, which also sweeps the tombstones past the bound) and only the account route reads it afterwards; a lease is never lent after the end.

**BREAKING for an implementer of `RunLeases` / `RunBindingStore` (ADR 0108):** `account` returns `AccountId`, `delete` is `end(run, ended_at, sweep_before)`, `person_of` is new, `RunLeaseError::AccountNotOpaque` is new, and `run_leases_conformance!` takes a second maker built with a bound of zero. `SharedTokens` compares the digests in constant time (`subtle`). An ended run is not rebound to another agent or person: the bind is `409 run_already_bound` and the tombstone is dropped.

Refusals are the ruled slugs with a `{"code"}` body: `run_not_bound` (`404`), `lease_expired`
(`410`), `account_not_opaque` (`422`), `unavailable` (`503`); the door answers `401 unauthenticated` (`WWW-Authenticate: Bearer`)
and `403 not_allowed` (an agent binding or unbinding). A `422 invalid_binding` covers a body that is
not JSON, names an id over 256 characters, or carries a deadline that is not RFC 3339. **The run id
alone is never enough**: the caller comes from `RunCallerAuth`, and a caller that is neither the
orchestrator nor the injector gets `run_not_bound`, so the answer never says whether a run exists.
An **agent is refused its own run's lease** too (ADR 0084 decision 2, amended 2026-11-24): the
binding names the agent, it does not authorise it, so a reachable agent holds no key. The lease value and the `accountId` beside it are
written to the response and to nothing else — no log line, no error, no `Debug` holds either.

`SharedTokens` is today's `RunCallerAuth`. It holds one bearer token for the orchestrator and one for the injector (`with_injector`, the file's `server.internal.injector`).
It holds one for the operator's meter (`with_meter`) and one per agent.
The deployment's configuration gives them, and they are compared by SHA-256 digest.
The meter's token reads an account and nothing else. The injector's token reads a lease and does nothing else: binding or unbinding with it is `403 not_allowed`, as it is for an agent.
S9 replaces it with a TokenReview of the service-account token, or mTLS (ADR 0084 decision 5). The routes do not change.
There is **no entry in `docs/api/chat-api.yaml`**.
`tests/run_routes.rs` holds that, the README's table, the wrong-caller and cross-run refusals, the deleted and expired cases, the lease bound, the conflict and the door's refusals.

**The binary serves them** (card ANR-578): when the configuration's `server.internal` is set and the
process serves routes, `boot` binds that listener and mounts `orch_credential_broker::router` on it —
`RunLeaseBroker::new(PgRunBindings, ConfiguredCredentials)` as the leases and `SharedTokens` as the
door — the three routes and **nothing else**, no surface and no health, as a second control-plane
component, so a SIGTERM drains it with the HTTP server. The bindings are `PgRunBindings` over the
orchestrator's own pool; the credentials are the deployment's `models.endpoints.<name>.apiKey` as
`ConfiguredCredentials`, which answers `Unavailable` for a model it has no key for and for a blank
one, never an empty header. The binary's `tests/internal.rs` covers it over a real socket.

## Egress

Nothing in this crate opens a connection except `http.rs`, and it does this for every request (resource metadata,
authorization-server metadata, the token, registration and revocation endpoints):

1. `EgressPolicy::check_url` on the URL, and the request goes to the **normal form** it returns; an address written in
   the URL is also judged by `check_resolved`.
2. A name is resolved by the client's `dns_resolver` hook (`reqwest::dns::Resolve`), which resolves **once**
   (`HostLookup`), judges the answer with `EgressPolicy::check_connection` (since slice 5a the one verdict that the hook
   of `orch-tools-mcp`'s guarded client shares: it applies the lists to the host and `check_resolved` to the answer) and
   hands the client only the addresses that passed: the address that was judged is the address connected to. One refused
   address among several refuses the answer.
3. No redirect (`Policy::none()`), no proxy of the environment, a connect and a request timeout (the timeout covers the body: a
   body that drips is cut), at most 64 KiB read by default (checked against `Content-Length` and, for a body with none, as it
   arrives), `pool_max_idle_per_host(0)` (no connection outlives its request).

The policy is the deployment's: the lists change, so a stored grant's endpoints are judged again when they are used (a
refresh under a stricter list is refused with nothing sent). A refusal is `Unavailable`; the operator's log gets
`rule()` (never an address or a URL) and the API finds the refusal with `egress_refusal`.

## Secrets

- The only places a secret is: the argument of `store` and `complete_oauth` (`ToolSecret`), a `CredentialLease`, the
  sealed material in the `SecretStore`, and, for the length of a request, the broker's memory. `ToolSecret` and
  `SecretMaterial` print `<redacted>` and are wiped on drop. (The wipe covers the copy those types hold; a request
  makes copies while it is sent, which it does not.)
- **No error, `Debug` or log line holds one.** The `detail` of every `Unavailable` this crate makes is a fixed phrase
  (no URL, no body), no `serde_json` error is ever kept (it can quote what it could not read), and an authorization
  server's error response is **never echoed**: of a token error the broker keeps the status and, if it is one of the error
  codes the RFCs define (`invalid_grant`), that code, in the log only; any other `error` is `unknown`, however well formed. The
  tests plant a sentinel in everything the authorization server issues and echoes, among it the `error` of a refusal, and look for
  it in every error, `Debug` and log line.
- What is kept is JSON `{"v":1,"d":…}` of two records, the credential and the pending flow (`src/material.rs`); a
  record that cannot be read is `Unavailable`, not a request to sign in.

## Tests

`cargo test -p orch-credential-broker` (no Postgres, no network beyond the loopback). The authorization server of the
tests is `tests/support` (axum on `127.0.0.1`, an ephemeral port): it **enforces** PKCE `S256`, the `resource`, the
redirect URI and the client's authentication, so a test that gets a token has proved the request was right. The
egress policy of the tests names `127.0.0.1` explicitly (`allowing_http` and an `allow` entry), which proves the guard
is in the path.

The mock enforces more than the broker owes it in the happy path: it can **rotate refresh tokens with reuse detection**
(a refresh token presented twice revokes the family, as RFC 9700 4.14.2 allows), send and advertise `iss` or not, play a
second, honest authorization server for a mix-up, chunk a body with no `Content-Length`, and drip one. Tests that read the log
hold the subscriber alone (`Captured::install`), and the files that use it have no test that does not; `tracing` caches which call
sites are wanted, and a subscriber of one thread misses a site another thread met first. `ORCH_TEST_REQUIRE_TRIPWIRE=1` makes a
test fail, instead of saying it is skipped on stderr, when `127.0.0.2` cannot be bound (the tripwire, a listener that counts
connections, cannot then prove that nothing connected).

| File | What |
|---|---|
| `tests/conformance.rs` | `orch_ports::credential_broker_conformance!` (38 cases, in `orch-ports`' `testkit::credential_broker`) over `MemorySecretStore` (behind a wrapper that yields after every call, so two replicas interleave as they do in production), `MemoryUserToolServers` and the mock. Among them: the `iss` of the callback in all its cases and a mix-up with a second authorization server; three replicas and six leases that present a rotating refresh token once; eight leases against a failing server that make one request; a grant not lent after the scopes or the client id change; **a flow is for the definition it began with** (an edit of the URL, the scopes or the client id between `begin_oauth` and `complete_oauth` makes the callback `Unknown`, sends the code to nobody, ends the flow so that the definition put back does not bring it back, and a new authorization works) and **a rename or a reordering of the scopes does not end a flow**; plus one test that the broker is a `KeepsCredentials`. |
| `tests/egress.rs` | A policy that does not name the address, `http` without `allowing_http`; **which endpoint is refused at which address**: the token endpoint at `169.254.169.254` with a policy that does not name it (`allow-list`) and with one that does, so that the class of the address decides (`private-address`); the registration endpoint at `169.254.169.254` (class decides) and at `127.0.0.2`; the revocation endpoint at `127.0.0.2` (and at `169.254.169.254`, whose rule is read from the log: `tests/logs.rs`); the token endpoint at `127.0.0.2`. Where the address is `127.0.0.2` a tripwire listener counts connections: none. Also: a stricter policy at a refresh, a name that resolves to a private address (DNS rebinding), to a mix, to nothing, a resolver that fails, a name admitted by `allow` and connected to only through the hook, a redirect not followed, an authorization endpoint that is not http(s) or has a fragment, a response over the limit with a `Content-Length` and **without one** (chunked), a body that drips, a slow server. |
| `tests/registration.rs` | The order of the ADR (client id, document, reuse, dynamic), the secret of a registered client, **one registration per hour per issuer and redirect URI** and never at another issuer, the authorization request (PKCE, `state`, `resource` as the definition's URL, scope or none, redirect), the root metadata fallback, OpenID-only issuers, metadata about another resource or issuer, a URL over 2 KiB in the metadata, a request over 8 KiB, a flow too large for the store refused before a client is registered, a token that is not a bearer token, and the settings checks and their upper bounds. |
| `tests/behaviour.rs` | What is kept, lifetimes and leases (`expires_in: 0`), rotating and non-rotating refresh tokens, **the claim to refresh** (written before the request, waited for, taken over when it runs out, the access token lent while another replica refreshes, released after a failure), **a refusal after another replica rotated**, a hanging refresh that is one request, a rotate that fails once or stays down (and the callers that waited for it hear so), the state the broker writes (and does not write after an edit), revocation upstream, stores that are down, a refresh that outlives its caller, **a revoke that runs beside an authorization (in this process and in another)**, **a flow begun while another ends**, the marker of a used flow, a corrupt record, **a flow for a URL that was edited meanwhile**, and **a callback between an edit's write and its revoke** (a store of definitions that stops after the `replace`: no code is exchanged, no credential and no flow is left once the edit has revoked; slice 4c review). |
| `tests/run_client.rs` | The orchestrator's client: the method, path, bearer and JSON body of a bind; no `model` key when the binding names none; the run id percent-encoded in an unbind; `409` as `Conflict`, `500` as `Refused(500)`, a closed port as `Unreachable`; a bad base URL refused and the token absent from `Debug`. |
| `tests/run_routes.rs` | The internal run routes (ADR 0084): the bound agent leases and the answer is `no-store`; a wrong caller holding the right run id is `run_not_bound`, and an agent bound to one run is refused another's; a deleted binding is `run_not_bound` and an expired one `lease_expired` (`410`); the lease never passes the binding's deadline; the same binding is idempotent and a different one is `409 run_already_bound`; **the same run bound to another endpoint label is `409` too and keeps the first endpoint's token** (ADR 0084, the status note of 2026-11-24), and **two runs bound to two endpoints each lease the token of the endpoint the caller named** (the route's optional `model`, kept as sent); an agent may not bind or unbind (`403`) and a bad body is `422`; the routes are absent from `docs/api/chat-api.yaml` and listed above. |
| `tests/hygiene.rs` | The whole life of a credential under a subscriber that keeps every level, with a planted sentinel (in the tokens, the echoed errors and the `error` code): no secret and no server path in the log. |
| `tests/logs.rs` | What the operator reads: a store that does not recover (the refresh token is lost, said without the token), the revocation endpoint at `169.254.169.254` refused by the class of the address, for which server. |
| unit tests | `src/discovery.rs` (the well-known URLs, the resource comparison), `src/oauth.rs` (the RFC 7636 appendix B vector, the error codes the RFCs define, `expires_in`), `src/material.rs` (records, the claim, the issuer check, the binding), `src/flights.rs` (the keyed lock, the leader and its followers), `src/http.rs` (a lookup that never answers is cut by the resolver hook at `LOOKUP_TIMEOUT`, on a paused clock, before the 30 s connect timeout of the test). |

## Dependencies

`orch-core` and `orch-ports` only among ours; `reqwest` (the workspace's, `rustls`), `url`, `serde`/`serde_json`, `sha2`,
`base64`, `getrandom` (PKCE and `state`), `jiff`, `tokio`, `tracing`, `zeroize`, `thiserror`, and `axum` (the run routes). Dev: `tower`
(`util`, to drive the router), `tracing-subscriber`, `futures`.
