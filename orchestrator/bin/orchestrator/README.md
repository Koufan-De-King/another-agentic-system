# orchestrator (binary)

The orchestrator service: the composition root that wires the Postgres store,
the A2A adapter (and, with the feature `agent-local`, the local agents), the dispatcher, the inbox worker, the resource API and the interaction surfaces
chosen by `ORCH_SURFACES` into one stateless process. `ORCH_ROLE` says which
halves the process runs: the control plane, a worker, or both
([ADR 0015](../../../docs/decisions/0015-control-plane-and-workers-on-adam-rs.md)).

## Where it sits

The only crate that depends on every adapter, and the only place that chooses
implementations
([ADR 0009](../../../docs/decisions/0009-swappable-implementations-at-build-time.md)):
[`orch-store-postgres`](../../crates/store-postgres/README.md) for
`ThreadStore` and `Wakeup`, [`orch-agent-a2a`](../../crates/agent-a2a/README.md)
for `AgentClient` (and, with the feature `agent-local`, [`orch-agent-adam`](../../crates/agent-adam/README.md) for
in-process agents, routed by transport with `ByTransport`), [`orch-artifacts-fs`](../../crates/artifacts-fs/README.md) and
[`orch-artifacts-s3`](../../crates/artifacts-s3/README.md) for `ArtifactStore` (the files agents hand over; chosen by `artifacts.store`,
[ADR 0032](../../../docs/decisions/0032-files-from-agents-live-in-an-artifact-store.md)), [`orch-secrets-pg`](../../crates/secrets-pg/README.md) or [`orch-secrets-openbao`](../../crates/secrets-openbao/README.md) for `SecretStore` (a person's own credentials, sealed in the same Postgres, or kept in an OpenBao KV v2 mount; chosen by `secrets.store`, [ADR 0046](../../../docs/decisions/0046-people-add-their-own-mcp-servers-secrets-in-a-credential-broker.md), and used by [`secrets rewrap`](#the-command-secrets-rewrap) and, when `userToolServers.enabled`, by the service), [`orch-credential-broker`](../../crates/credential-broker/README.md) for `CredentialBroker` (built over the sealed store when `userToolServers.enabled` and the file has `secrets`; [`user_tools.rs`](#what-is-in-it)), the system clock and UUIDv7 ids. It has no logic of its own:
what the service does lives in [`orch-app`](../../crates/app/README.md) and
[`orch-api`](../../crates/api/README.md) and the surface crates
([`orch-surface-agui`](../../crates/surface-agui/README.md), [`orch-surface-mcp`](../../crates/surface-mcp/README.md)). Processes are stateless; the only
persistence is Postgres
([ADR 0001](../../../docs/decisions/0001-rust-state-machine-on-postgres.md)).
The role enum (`Role`) and the supervisor (`Host`) are not ours: they come from
the `adam-host` crate of [adam-rs](https://github.com/vymalo/another-adam-rs),
a git dependency pinned to a full commit sha in `orchestrator/Cargo.toml`
(ADR 0015, decision 4); a PR bumps it. Without the feature `agent-local` it brings two crates into the
dependency tree, `adam-host` and `adam-error`, and nothing else from adam-rs: `cargo tree -p orchestrator -i adam-runtime`
finds nothing.
The configuration file is defined and validated by the pure crate [`orch-config`](../../crates/config/README.md); this
binary reads the file, the environment and the secret files and builds its own `Config` from them
([below](#the-configuration-file)). Configuration is the composition root's input, not a port
([ADR 0034](../../../docs/decisions/0034-one-yaml-configuration-secrets-by-reference.md), decision 5).
Running it, the container image, configuration and shutdown are documented in
[`orchestrator/README.md`](../../README.md); the design is in
[`docs/orchestrator.md`](../../../docs/orchestrator.md).

## What is in it

| File | What |
|---|---|
| `src/main.rs` | the command line (clap), `--check`, `--print-config`, tracing setup, signals (SIGTERM, SIGINT), sysexits-style exit codes (`78` configuration, `69` database unavailable (the thread store's, the local agents' or the secret store's outage: a connection, the pool or a lock that timed out; **not** a statement the database refused, which is `1` as the thread store's), `71` listen address, `70` a component of the service stopped, ended early or panicked (`adam_host::HostError`), `1` otherwise). With a command (`artifacts migrate`, `secrets rewrap`, `openapi`) it hands over to `src/migrate.rs`, `src/secrets.rs` or `src/openapi.rs` before anything of the service starts; with none it is the service, as ever |
| `src/migrate.rs` | the binary's first command, [`artifacts migrate`](#the-command-artifacts-migrate) ([ADR 0058](../../../docs/decisions/0058-large-files-go-up-through-a-presigned-url-the-orchestrator-gives-the-agent.md) A5.4): the clap types (`Command` (`Artifacts` and `Secrets`), `refuse_service_flags(matches, command)` shared by both commands, `ArtifactsCommand::Migrate(MigrateArgs { from, to, fs_root, dry_run, allow_empty })`, `Source::Fs`, `Target::S3`, the only values), `run_command` (the configuration of the store alone, logging on stderr, the store built as the service builds it, the directory opened read-only, [`orch_artifacts_fs::migrate`](../../crates/artifacts-fs/README.md), the report on stdout, the exit code), `exit_code` and `summary`. A build without the two store features has the same command line and answers it with exit 78 naming them |
| `src/credentials.rs` | `ConfiguredCredentials`, the one `orch_ports::ModelCredentials` of the binary: the bearer a run's lease lends, by endpoint name, from the keys the configuration already resolved (`models.endpoints.<name>.apiKey`). **Fail closed**: a model with no endpoint, an endpoint with no key and a blank key are `RunLeaseError::Unavailable`, never an empty header; the `Debug` shows the model names and no key. A vault is S9's ([ADR 0084](../../../docs/decisions/0084-the-run-lease-the-broker-binds-a-run-and-lends-its-model-credential.md) decision 4) |
| `src/secrets.rs` | the binary's second command, [`secrets rewrap`](#the-command-secrets-rewrap) ([ADR 0046](../../../docs/decisions/0046-people-add-their-own-mcp-servers-secrets-in-a-credential-broker.md), slice 3): the clap types (`SecretsArgs`, `SecretsCommand::Rewrap`, no flag of its own), `run_command` (the database and the secret store of the configuration alone, logging on stderr, the keyring built from `secrets.pg`, the crate's migrations applied, [`PgSecretStore::rewrap`](../../crates/secrets-pg/README.md), the report on stdout, the exit code), `exit_code`, `error_exit_code` and `summary`. A build without the feature `secrets-pg` has the same command line and answers it with exit 78 naming it |
| `src/search.rs` | the binary's fourth command, [`search backfill`](#the-command-search-backfill) ([ADR 0068](../../../docs/decisions/0068-a-person-searches-their-own-threads.md)): indexes the logs that predate the search index |
| `src/openapi.rs` | the binary's sixth command, [`openapi`](#the-command-openapi) (ANR-1120, slice 1 of ANR-870): `OpenapiArgs { out }`, `run_command` and `write`. It reads no configuration, database or agent: the document is a function of the compiled handlers alone |
| `src/usage.rs` | the binary's third command, [`usage backfill`](#the-command-usage-backfill) ([ADR 0065](../../../docs/decisions/0065-a-usage-ledger-per-person.md)): `UsageArgs`, `BackfillArgs { page }`, `run_command`, the report (`summary`) and the exit codes (`exit_code`, `error_exit_code`). The work is `UsageLedger::backfill` of `orch-store-postgres` |
| `src/run_bindings.rs` | the broker's internal run routes in the composition root ([ADR 0084](../../../docs/decisions/0084-the-run-lease-the-broker-binds-a-run-and-lends-its-model-credential.md)): `ConfiguredRunBindings`, the one `RunBindings` type of the binary's dispatcher — `Off(NoRunBindings)` when `RUN_BINDING_URL` is unset, so nothing is bound, or `Client(RunBindingClient)` with `RUN_BINDING_TOKEN` and `RUN_BINDING_TIMEOUT_SECS`. `build(settings)` refuses a URL the client refuses as exit 78 naming `RUN_BINDING_URL` and never the token, and logs where the runs are bound. `boot::dispatcher` hands it to `Dispatcher::with_run_bindings` |
| `src/model.rs` | `ConfiguredModel`, the one `ChatModel` type of the binary's `PortSet`: `Off(NoModel)` or `OpenAi(OpenAiChat)` (from `orch-model-openai`), built from `Config.models` (`ConfiguredModel::build`): `OpenAiChat` over **every** endpoint of `models.endpoints`, each with its own base URL, key and timeout, and one startup log line per task that is on (the task, its endpoint, URL, model and tokens, and whether its guidance is the core's or configured); `Off` when no task is configured. Static dispatch over two variants, so tasks on and off are the same build |
| `src/artifacts.rs` | the one place that knows the two artifact stores ([ADR 0032](../../../docs/decisions/0032-files-from-agents-live-in-an-artifact-store.md)): `ArtifactSettings { store: StoreSettings::{Fs { root }, S3(S3Settings)}, max_file_bytes, max_per_job_bytes, fetch_hosts, upload: Option<UploadLimits { max_bytes, ttl }> }` (what `artifacts` of the file says: `config.rs` turns the limits into `AppConfig.files`, the ingest's, and `boot.rs` turns `fetch_hosts` and `max_file_bytes` into `A2aConfig.fetch_files` when the list is not empty; `S3Settings`' `Debug` shows no credential; `S3Settings.public_endpoint` is `artifacts.s3.publicEndpoint`, the host of every presigned URL) and `ConfiguredArtifacts`, the one `ArtifactStore` type of the binary's `PortSet`: `Off(NoArtifacts)`, `Fs(FsArtifacts)` with the feature `artifacts-fs`, `S3(S3Artifacts)` with `artifacts-s3`. `ConfiguredArtifacts::build(settings)` makes the directory and checks it can be written (a root that cannot be used stops startup, exit 78, naming `artifacts.fs.root`), builds the S3 store **without connecting** (a control plane does not wait for a bucket), and logs the store (the directory, or the bucket, region and endpoint; never a credential) and a warning for an `http://` endpoint. Static dispatch over the variants, so a deployment with a directory, one with a bucket and one with none are the same build. Every role builds it: a worker keeps the files, the control plane serves them. **Nothing uses the store yet** (the ingest of S11 does): it is only built and handed to the bundle |
| `src/user_tools.rs` (and `src/user_tools/tests.rs`) | **people's own MCP servers in the composition root** ([ADR 0046](../../../docs/decisions/0046-people-add-their-own-mcp-servers-secrets-in-a-credential-broker.md), slice 4a and its review): `UserToolsSettings { egress, allow_http, client_name, client_metadata_url, callback, keyring, openbao }` (what `userToolServers`, and the keys of `secrets` when the file has them, say; `Some` in `Config.user_tools` **only when `userToolServers.enabled`**, built from the valid file by `from_file` and `keyring(pg, keys)`, which `secrets rewrap` shares; its `Debug` shows the lists of hosts and the ids of the keys, never a key) and `ConfiguredUserTools = UserTools<ConfiguredServers, ConfiguredBroker, ConfiguredPending>`, the one `UserToolPorts` type of the binary's `PortSet`: **three** enums by static dispatch (the broker's has one arm per secret store, `Full` over `secrets-pg` and `FullOpenBao` over `secrets-openbao`, ANR-709: `openbao_store` builds the client from `OpenBaoSettings`, with no connection, and a CA bundle the client refuses is a configuration error that holds neither it nor the token), as `ConfiguredArtifacts`, `ConfiguredServers` (`Off(NoUserToolServers)`, `Pg(PgUserToolServers)` over the thread store's pool), `ConfiguredBroker` (`Off(NoBroker)`, `Full(Broker<PgSecretStore, PgUserToolServers>)`) and, since slice 4c, `ConfiguredPending` (`Off(NoPendingAuthorizations)`, `Pg(PgPendingAuthorizations)` over the thread store's pool, built only with the broker), each with the `From` the bundle's constructors need. **Slice 4c:** `UserToolsSettings.callback` is the `RedirectUri` the browser comes back to (`userToolServers.oauth.callbackUrl`, or `server.publicUrl` and the callback's path), which `Config::app_config()` hands to the application (`AppConfig::user_tool_redirect`); `UserToolsSettings::client_metadata()` is the Client ID Metadata Document (`orch_api::ClientMetadata`) when the file names its URL, the callback is known and a `secrets` section means credentials are kept, and `control_plane_router` puts it in `ApiConfig.client_metadata` so the API serves it (nothing is mounted otherwise). **The bundle has no secret store**: the root builds the sealed store and gives it to the broker, which holds the only handle (so no handler can read secret material), and the mode is what the constructor was (`UserTools::off()`, `without_credentials`, `full`), not a value set beside the ports. `build(settings, database_url, store)`: **off (`None`) builds the refusing bundle and opens nothing** (no connection, no HTTP client, no migration; the log says nothing); enabled **with** `secrets` connects a pool of four of its own for the secret store (`PgSecretStore::connect`, so its lock waits can never starve the thread store), runs its migrations (idempotent), builds the broker over the sealed store and the definitions with the egress policy, the system clock and `BrokerConfig` (`clientName`, `clientMetadataUrl`; a value the broker refuses is exit 78) and logs the ids of the keys; enabled **without** `secrets` is `UserToolsMode::WithoutCredentials` (definitions in Postgres, `NoBroker`), with one warning that only `none` servers can be added and, **when definitions already hold a credential** (the operator removed `secrets` after they were stored: a lost key, a response to a compromise), one more that says **how many** (`PgUserToolServers::count_with_credential`, one query; the number only, never an owner or an id) and that their owners can still delete them. A secret store whose database is down is exit 69 (the same outage as the thread store's), and one whose database refuses a statement (a missing privilege at `migrate`) is exit 1: `main.rs` asks `user_tools::is_outage`, which reads the failure `orch-secrets-pg` kept as the source (whether it is an outage, and the server's message and SQLSTATE or the driver's kind), because the port's `Unavailable` and its class `Transient` are true of both. **Which roles build it: `all` and `control-plane`**, the roles that serve routes (`settings_for`, `build_for_role`): people's servers are used by the API (slice 4b) and by the relay of `thread-tools/v1` (`RelayTools`, a provider of the thread-tools surface that `control_plane_router` mounts; an agent calls it over HTTP at `threadTools.url`), and a `worker` serves neither, so it gets the refusing bundle, opens no pool and migrates nothing for the feature, and says once that it does not. The routes of slice 4b (`/api/user-tool-servers` and the listing `GET /api/tool-servers`, in [`orch-api`](../../crates/api/README.md)) call them through `App`; the relay's lease is slice 5 |
| `src/config.rs` | `Args` (clap derive: a flag per setting, falling back to its environment variable), `Config`, `ModelsSettings` (`endpoints`: name to `EndpointSettings` (base URL, the key as a `SecretString`, the timeout); `tasks`: `TaskKind` to `orch_app::TaskSettings`; both empty when no task is configured, redacted in `Debug`; from a file they are the file's `models.endpoints` and `tasks`, with each prompt read, and from the environment alone the endpoint `default` the legacy `ORCH_MODEL_*` variables make with the title task `ORCH_TITLE_MODEL` names; `Config::app_config` carries the tasks and `Config.public`, the `ui` section `GET /api/config` serves, into `AppConfig`), `RegistrySettings` (the platform registry: the URL, the two tokens as `SecretString`s, the timeout and the longest a copy stays fresh; `None` when `AGENT_REGISTRY_URL` is unset, redacted in `Debug`, with the URL's query left out; `AGENTS_FILE` may then be unset or empty), `AuthSettings` (`mode`, `jwt`, `dpop` (`auth.dpop`, ADR 0054: the public origins and the proof's age and skew), `browser` (`auth.browser`: the web's client id and scope) and `policy`: the `orch_app::Policy` built from `auth.roles` and `auth.defaultRole`, the built-in `user` and `admin` with `user` the default without a file; `Config::app_config` carries it into `AppConfig.policy`), `McpSettings` (the tokens, each with the roles of its entry, as `SecretString`s read through the `env` and `read` closures, the hosts and the public URL, when `mcp` is mounted on a role that serves HTTP), `Surface`, `LocalAgentKind` (the closed set of in-process agent kinds `transport: local` may name; `Echo` so far; compiled in with the feature `agent-local`; `needs_model()` says whether a kind calls a model), `LogFormat`, `ConfigError`. Clap only collects raw strings; `Config::load` validates them, reading the agent file and the `tokenEnv` variables through closures, so tests build `Args` by hand and never touch the process environment. Every problem names the variable, file or agent at fault, carries no secret and exits 78 |
| `src/config/file.rs` | `load_database` / `DatabaseOnly` (`usage backfill`: the file's syntax and shape whole, then **only** `database.url`, [`Config::validate_database`](../../crates/config/README.md)); `load_user_secrets` / `UserSecretsOnly` (`secrets rewrap`): the file's syntax and shape whole, then **only** `database.url`, the rules of `secrets` and its keys ([`Config::validate_user_secrets`](../../crates/config/README.md)), the keys built as an `orch_secrets_pg::Keyring`; `config_file` reads the file for both commands, and the service checks `secrets.store` against the build (exit 78 naming `secrets-pg`). `load_store` / `StoreOnly` (`artifacts migrate`): the file's syntax and shape whole, then **only** the rules of `artifacts` and the two S3 credentials ([`Config::validate_artifacts`](../../crates/config/README.md)), the S3 store as `S3Settings` with no public endpoint. The configuration file's loader (ADR 0034): `Loaded::from_process` / `Loaded::load` (the environment and the file system passed in as closures, so a test reads neither), the table `SETTINGS` of the 51 legacy variables and the key each became (and how each is read: `Text`, `Uint`, `Bool`, `List`, `Role`, `Surfaces`, `Gate`, `LogFormat`, `Secret`, `SecretList`), the overlay of the variables onto the tree, the projection of the valid file onto `Args` (so [`Config::load`] and its rules are the one source of what is valid), the legacy errors put in the file's words and scrubbed of anything quoted, and `Note`: what startup says about where a setting came from. `usage_of`: `usage` of the file as `orch_app::UsageSettings`, the retention and the price table with every price read exactly into millionths by `orch_config::parse_price` (the section has no variable; without it 24 months and nothing priced) |
| `src/local.rs` | the one place that knows `orch-agent-adam`, in two variants of one surface. With the feature `agent-local`: `Local::start` builds the local agents' own pool on `DATABASE_URL` and migrates their journal (only when `AGENTS_FILE` lists a local agent), `compose` builds `ByTransport<A2aAgentClient, LocalAgentClient>`, `Local::register` adds the agents' worker as a worker component in the roles that run workers, `is_unavailable` maps a transient failure to exit 69. Without it: `Agents` is the A2A client alone and `Local` cannot be built |
| `src/profile.rs` | `--profile`, a named set of defaults for the same binary ([ADR 0099](../../../docs/decisions/0099-a-tui-and-a-headless-server-are-thin-clients-of-the-one-api.md) decision 2, slice T1): `Profile::Local` and the three keys it sets (`server.listen: 127.0.0.1:8080`, `server.role: all`, `auth.mode: internal`), `fill(&mut tree)`, which fills the keys the configuration file leaves out and refuses one it names another value for (naming the key and both values, never a secret), `describe()` for the startup note. It is applied in `src/config/file.rs`, before the variables, so they stay process overrides; the loopback-only and never-production rules of `internal` are `orch-config`'s, so they hold without the flag |
| `src/boot.rs` | `run(cfg, shutdown)`: shared `setup` (pool, migrations, wakeup, A2A client, agent directory, `App`), then the components of `cfg.role`, registered with `adam_host::Host`: the HTTP server (`control_plane_router` plus `serve`: health, the resource API, the configured surfaces) as a control-plane component, the dispatcher, the inbox worker (timers and stored reports, `orch_app::InboxWorker`) and the purge sweep (`orch_app::PurgeWorker`, the files of deleted threads whose inline purge did not finish, [ADR 0043](../../../docs/decisions/0043-deleting-a-thread-erases-it.md); no configuration: a pass every 30 s, a lease of 120 s) and the usage retention sweep (`orch_app::UsageSweepWorker`, [ADR 0065](../../../docs/decisions/0065-a-usage-ledger-per-person.md): removes the months of the usage ledger older than `usage.retentionMonths` (24 by default, the current month counted as one), once at start and then every hour, 1000 tasks at a time; no other configuration) as worker components, and for a worker-only process the health-only router ([`orch_api::health_router`](../../crates/api/README.md)) on `LISTEN_ADDR`. When `server.internal` is set and the role serves routes, `run_routes` binds that second listener before any component starts and `boot` registers the broker's router there as a second control-plane component (`orch_credential_broker::router` over `RunLeaseBroker<PgRunBindings, ConfiguredCredentials>` and `SharedTokens`): the three run routes and nothing else, drained with the HTTP server. **The provisioner** (ANR-806): `setup` builds `Provisioning` from `cfg.provisioner` (`provisioner::provisioning`: the adapter of `build`, the kinds the file lists and `readyTimeoutSecs` as the wait-ready bound) and puts it in `AppConfig.provisioning`, so a bad `provisioner` section still stops the process at startup (78) and the message path of `App` makes or resumes a person's agent before it dispatches (`docs/api/config.md`, `provisioner`). **Credentials (ANR-809):** `provisioner.credentials.type: openbao-pki` builds `orch_platform_credentials_openbao::OpenBaoClientCertificates` (the workload certificate: a Kubernetes service-account login, a key made in memory and a CSR signed by an OpenBao PKI role, renewed before it expires) and `PlatformConfig::with_client_certificate`, with the PEM of `caFile` and `serverCaFile` read at startup, behind the same feature `provisioner-platform`; no secret is resolved for it ([ADR 0110](../../../docs/decisions/0110-the-orchestrator-presents-its-workload-certificate-to-the-platform.md)). **The prompt statement (ANR-1425):** `setup` hands the A2A client the signer `promptStatement.signer` selected and the section's `aud` (`with_prompt_signer`, `with_statement_aud`), taken from the already-built `ConfiguredSigner` (`cfg.prompt_signer.as_signer()`, `None` when signing is off, so nothing is handed over and every message is today's); a key that cannot be read stopped the process earlier (78, naming `promptStatement.static.key`), and the signer is the test one (`prompt-signer-static`), since a deployment needs the certified key of [ADR 0087](../../../docs/decisions/0087-a-signing-app-signs-each-prompt-and-the-orchestrator-refuses-an-unsigned-one.md). Without the section nothing is signed. **The `Host` guard of an unauthenticated listener (ADR 0099 decision 6, its review of 2026-11-29):** `listen` returns the address it bound, `control_plane_router` takes it, and `host_authorities` fills `ApiConfig::host_authorities` with that address and `127.0.0.1`/`[::1]`/`localhost` on its port **only under `auth.mode: internal`** (`None` everywhere else, so every other mode is unchanged): the API then answers `421 host_not_allowed` to any other `Host`, before CORS, identity and every route. `Host` starts only what the role asks for, treats the first component to end on its own as fatal (exit `70`), and stops the control plane before the workers, each bounded by `SHUTDOWN_GRACE_SECS` and aborted after that (the dispatcher and the inbox worker release their leases as they stop). Readiness flips first, so probes answer 503 for the whole drain |

## Environment

Each is also a flag (`--database-url`, `--listen-addr`, `--surfaces`, and so on; `orchestrator --help`), and a flag wins over its variable.

**Deprecated in this release** ([ADR 0034](../../../docs/decisions/0034-one-yaml-configuration-secrets-by-reference.md)):
each variable below is a key of the [configuration file](#the-configuration-file) now (the key each one became is in
[`docs/api/config.md`](../../../docs/api/config.md#every-key)). It still works, over the file, and logs a warning when it is set; the
next release removes them, except `ORCH_CONFIG_FILE`, `ORCH_ROLE`, `ORCH_INSTANCE_ID`, `RUST_LOG`, `HOSTNAME` and the variables
that hold secrets.

| Variable | Default | |
|---|---|---|
| `ORCH_CONFIG_FILE` | unset | the configuration file (flag `--config`): YAML, `version: 1`, read once at startup ([below](#the-configuration-file)). Unset: the environment alone configures the process, as before, with one warning. Kept for good |
| `DATABASE_URL` | required | Postgres connection string, never logged |
| `DATABASE_DIRECT_URL` | none | the database itself, when `DATABASE_URL` is the address of a transaction-mode pooler (PgBouncer): **the migrations, the `LISTEN` connection, the in-process agents' notifier and the commands (`usage backfill`, `secrets rewrap`) use it**, everything else `DATABASE_URL`. Never the same text as `DATABASE_URL` (exit 78 naming the variable, no value). Never logged. It is the key `database.directUrl` ([`config.md`](../../../docs/api/config.md#database-behind-a-pooler)) |
| `AGENTS_FILE` | required, unless `AGENT_REGISTRY_URL` is set | YAML list of `{id, name, aliases?, transport?, cardUrl?, tokenEnv?, agent?, gate?}` ([`agents.example.yaml`](../../agents.example.yaml)); `aliases` are other names of the agent, slugs that are no entry's id and no other entry's alias (`ConfigError::AliasCollision`, 78; `Config.agent_aliases` holds them for the composition root, which gives them to `AgentDirectory::with_aliases`; a tool server's `agents` and a role's `agents` may name one, ADR 0049); `gate` is the entry's verification gate, `{require?, maxAttempts?, verifier?, ci?: {required?, timeoutSecs?}}` with `deny_unknown_fields` (see [The gate](#the-verification-gate)); `transport` is `a2a` (the default when absent; `cardUrl` required) or `local` (`agent` required, names a `LocalAgentKind`; `cardUrl` and `tokenEnv` refused). `local` is refused with `LocalAgentsNotCompiled` (78) unless the build has the Cargo feature `agent-local`; any other `transport` is a startup error |
| `AGENT_REGISTRY_URL` | unset | the platform's agent registry, `agent-registry/v1` ([ADR 0022](../../../docs/decisions/0022-platform-provisions-agents-system-discovers-them.md), [`orch-registry-platform`](../../crates/registry-platform/README.md)): the full URL of the document, `http` or `https` with a host and no user name or password (flag `--registry-url`). The agents it lists are read live, beside the `AGENTS_FILE` agents (which come first, win on an id both list and are the default agent); a registry that cannot be read leaves only those, and `GET /api/registry` says so. With it set, `AGENTS_FILE` may be unset or list no agent. **Who may use what it lists is the item's `audience`** ([ADR 0045](../../../docs/decisions/0045-admin-dashboard-in-the-web-and-agent-access-from-the-registry.md)): an item with none (or `[]`, or a malformed one) is for the people whose roles hold `admin` only, so a platform whose items carry no audience shows no agent to anybody else; `["*"]` is for everyone `auth.roles` lets use the agent, and values are roles of the credential's roles claim. Needs the Cargo feature `registry-platform`: without it the URL is refused at startup (78), never ignored. The registry is never read into the database: the copy lives in this process only |
| `AGENT_REGISTRY_TOKEN` | unset | the bearer token sent to the registry (flag `--registry-token`). Never logged; a warning when it goes over `http://` |
| `AGENT_REGISTRY_AGENT_TOKEN` | unset | the bearer token sent to **every agent the registry lists** (flag `--registry-agent-token`): one deployment-wide credential until authentication to the agents is decided (open question 11). Never logged |
| `AGENT_REGISTRY_TIMEOUT_SECS` | `3` | 1 to 60 (flag `--registry-timeout-secs`); how long one read of the registry may take. A slower one is down: its agents are not listed. Checked whether or not a URL is set |
| `AGENT_REGISTRY_MAX_AGE_SECS` | `60` | 1 to 3600 (flag `--registry-max-age-secs`); the longest a copy of the document is kept in this process, whatever the registry's `Cache-Control` allows. Checked whether or not a URL is set |
| `LISTEN_ADDR` | `0.0.0.0:8080` | control plane: the API; worker: the probes only. A port of `0` asks the operating system for a free one: the line `orchestrator listening` (`info`, every role) has the address that was bound in its `addr`, which is how the process tests find it, and SIGTERM and SIGINT are a graceful stop from that line on (the signal handlers are installed before the address is bound) |
| `ORCH_ROLE` | `all` | `all`, `control-plane` or `worker` (`--role`); see [Roles](#roles). Unknown is a startup error (78) |
| `AUTH_DEV_USER` | unset | e-mail served for requests without `X-Auth-Request-Email`; development only, logs a warning; the file refuses it unless `auth.mode` is `proxy_header` |
| `DATABASE_POOL_MAX_CONNECTIONS` | `10` | at least 2; `database.pool.maxConnections` |
| `DATABASE_MAX_CONNECTIONS` | | the older name of the same setting (`database.maxConnections`); two different numbers are refused |
| `DATABASE_POOL_MIN_CONNECTIONS` | `0` | `0` to the size: connections kept open when idle |
| `DATABASE_POOL_ACQUIRE_TIMEOUT_MS` | `30000` | at least 1: the wait for a connection (and for the making and the check of one) |
| `DATABASE_POOL_IDLE_TIMEOUT_MS` | `0` | `0` is never: an idle connection above the minimum is closed after this |
| `DATABASE_POOL_MAX_LIFETIME_MS` | `0` | `0` is never: an idle connection this old is replaced |
| `DISPATCHER_CONCURRENCY` | `32` | |
| `OUTBOX_LEASE_SECS` | `30` | also the lease of a local agent's run |
| *(`dispatcher.order`)* | `fair` | `fair` or `fifo`, **a key of the file only** (no variable): which due rows a claim takes first when more are waiting than there are free slots ([ADR 0066](../../../docs/decisions/0066-a-fair-share-of-the-dispatcher.md)); `Config.dispatcher_order` (an `orch_ports::ClaimOrder`) is what `DispatcherConfig.order` is built from. `fifo` is the oldest-first claim of before, the way back |
| `ORCH_VERIFIER_WATCH_SECS` | `5` | at least 1 (`--verifier-watch-secs`); how often a verification looks at its thread while it waits for the verifier. When the thread has moved on (the deadline held it, it was cancelled, the user wrote) the verifier is told to stop and the row ends: this is how late |
| `ORCH_STEPS_RECORD_IO` | `true` | `true`/`false` (also `1`/`0`, `yes`/`no`, `on`/`off`; `--steps-record-io`); whether a step's input and output (what a tool was called with and what it returned) are recorded in the log, redacted and capped at 4 KiB in, 8 KiB out and 2 MiB per job ([ADR 0030](../../../docs/decisions/0030-a-step-carries-its-input-and-output-bounded-and-redacted.md)). `false` keeps a step to its label and detail; a value that is neither is a startup error (78). It will be the configuration key `steps.recordToolIo` when the YAML configuration exists |
| `ORCH_ASK_MAX_DEPTH` | `2` | 1 to 4 (`--ask-max-depth`; `asks.maxDepth`); how deep a chain of asked agents goes: the addressed agent asks A (depth 1), A may ask B (depth 2), and B cannot ask ([`ask_agent`](../../../docs/api/thread-tools-v1.md#ask_agent)) |
| `ORCH_ASK_MAX_PER_JOB` | `16` | 1 to 64 (`--ask-max-per-job`; `asks.maxPerJob`); the asks one job may make, those that ended included |
| `ORCH_ASK_MAX_RUNNING` | `4` | 1 to 16 (`--ask-max-running`; `asks.maxRunning`); the asks of one thread that may run at once |
| `ORCH_ASK_TIMEOUT_SECS` | `1800` | 10 to 7200 (`--ask-timeout-secs`; `asks.timeoutSecs`); an ask that runs this long ends `timed_out` and the asked agent is told to stop; a call may ask for less, never for more |
| `ORCH_TITLE_MODEL` | unset | the model that writes thread titles (`--title-model`; **deprecated: `tasks.title.model`, [`config.md`](../../../docs/api/config.md#steps-asks-models-tasks-ui), which also has a model, endpoint, guidance and language rule per task and the description and suggestions tasks**; [ADR 0005](../../../docs/decisions/0005-openai-compatible-model-endpoint.md)): after the agent's first reply it is asked for a 3 to 6 word title, which replaces the first words of the first message unless a person renamed the thread. **Unset turns titles off** (and `ORCH_MODEL_*` are not read). Set, it needs `ORCH_MODEL_BASE_URL` (exit 78 otherwise) |
| `ORCH_MODEL_BASE_URL` | unset | the OpenAI-compatible endpoint the title model is asked at (`--model-base-url`), up to and not including `/chat/completions` (`https://api.openai.com/v1`; a trailing slash is cut); must start with `http://` or `https://` (exit 78). The file's `models.endpoints.<name>.baseUrl` may instead be `{ env: NAME }` or `{ file: PATH }` (the gateway's address kept in a secret store, [`config.md`](../../../docs/api/config.md)): it is read at startup and held to the same rule, and `EndpointSettings::shown_url` (what a `Debug` and the startup log line print) is then the reference, never the address; this variable stays text |
| `ORCH_MODEL_API_KEY` | unset | the bearer token that endpoint wants, when it wants one (`--model-api-key`). A sensitive header, never logged, in no error and not in `Debug` |
| `ORCH_MODEL_TIMEOUT_SECS` | `20` | at least 1 (`--model-timeout-secs`); how long one question to the model may take. A model that is slow, down or says nothing usable costs the thread nothing: it keeps the first message's words |
| `INBOX_LEASE_SECS` | `30` | at least 3; how long a crashed replica's claim on an inbox row blocks others |
| `INBOX_POLL_SECS` | `2` | at least 1; the inbox worker's safety poll, and so the latest a timer fires after its time |
| `INBOX_PARKED_TTL_SECS` | `86400` | at least 1; how long a report that no thread watches yet waits before it expires |
| `INBOX_MAX_ATTEMPTS` | `10` | at least 1; claims of one inbox row before it is dead-lettered (a row claimed more often without being finished is dead-lettered undelivered; claims handed back at shutdown or ended by a park are not counted) |
| `AGENT_LOCAL_CONCURRENCY` | `4` | only with the feature `agent-local`: runs of local agents stepped at once (at least 1); the local agents' pool is this plus 4 connections |
| `SHUTDOWN_GRACE_SECS` | `15` | |
| `ORCH_SURFACES` | `agui` | comma-separated surfaces to mount (`--surfaces`), as far as the build has them: `agui`, `mcp`, `thread-tools`, `webhook-generic`, `webhook-github`; unknown, empty, repeated or not compiled in is a startup error, and so is the removed `chat-api` (see [Surfaces](#surfaces)) |
| `WEBHOOK_GENERIC_SECRETS` | none | one or two comma-separated shared secrets of `POST /webhooks/ci` (`--webhook-generic-secrets`; a signature by either is good, so a secret can be rotated). **Required when a role that serves routes (`all`, `control-plane`) mounts `webhook-generic`** (exit 78); a third secret, or one under 32 bytes, is a startup error; never logged, and hidden in `--help` |
| `WEBHOOK_GITHUB_SECRETS` | none | one or two comma-separated secrets of `POST /webhooks/github` (`--webhook-github-secrets`); **required when a role that serves routes mounts `webhook-github`** (exit 78), a third secret is a startup error; never logged, hidden in `--help` |
| `WEBHOOK_GENERIC_MAX_SKEW_SECS` | `300` | at least 1; how far `X-Vymalo-Timestamp` may be from the clock, either way (`--webhook-generic-max-skew-secs`) |
| `WEBHOOK_GITHUB_MAX_AGE_SECS` | `86400` | at least 1; how old the signed `completed_at` (`updated_at` for a workflow run) of a GitHub event may be; an older event is acknowledged (202) and not stored (`--webhook-github-max-age-secs`) |
| `ORCH_CI_REQUIRED` | none | comma-separated names of the CI checks that must pass, the deployment's `ci.required` (`--ci-required`); **a gate that requires `ci` must name at least one** (here or in an entry's `gate.ci.required`), else exit 78; `ci` is refused (78) when no CI webhook surface is mounted |
| `ORCH_CI_TIMEOUT_SECS` | `3600` | at least 1; how long a job waits for the CI reports its gate needs before it is blocked with `ci_timeout` (no attempt is used); an `AGENTS_FILE` entry's `gate.ci.timeoutSecs` overrides it (`--ci-timeout-secs`) |
| `ORCH_GATE` | none | sources every job must pass before it is `done`, a comma list of `ci`, `agent-checks`, `verifier` (`--gate`). Empty is no gate: an agent that completes is done. **`ci` and `agent-checks` are accepted by this build** (`ci` since slice 6; it needs reports, so mount `webhook-generic`); `verifier` is a startup error (78) naming the slice that enables it |
| `ORCH_GATE` | none | sources every job must pass before it is `done`, a comma list of `ci`, `agent-checks`, `verifier` (`--gate`). Empty is no gate: an agent that completes is done. **All three are accepted by this build** (`ci` since slice 6, it needs reports, so mount `webhook-generic`; `verifier` since slice 10). `verifier` needs a verifier agent (`ORCH_VERIFIER`, or `gate.verifier` in an entry) |
| `ORCH_MAX_ATTEMPTS` | `3` | attempts a gated job's agent gets, the first included (`--max-attempts`); at least 1 and at most the cap |
| `ORCH_MAX_ATTEMPTS_CAP` | `10` | the most an `AGENTS_FILE` entry or a run may set the attempts to (`--max-attempts-cap`); at most `100`. When only the cap is set below `3`, the default attempts are lowered to it; an explicit `ORCH_MAX_ATTEMPTS` above the cap is a startup error |
| `ORCH_VERIFIER` | none | the verifier agent's id (`--verifier`): another configured agent than the ones it verifies (startup error otherwise, naming the agent and how to fix it). Used when the gate requires `verifier` |
| `ORCH_VERIFIER_TIMEOUT_SECS` | `1800` | how long a verification may wait for the verifier's verdict before the thread waits for the user (`--verifier-timeout-secs`); at least 1. Waiting does not use an attempt |
| `THREAD_TOOLS_SECRET` | none | the HMAC key of the thread-tools tokens, at least 32 bytes (`--thread-tools-secret`; `openssl rand -hex 32`). With `THREAD_TOOLS_URL` it makes the A2A adapter give a grant to every agent whose card lists `thread-tools/v1`, and it opens the surface `thread-tools`. **Both or neither** (a half is exit 78), and **in every role** when `thread-tools` is in `ORCH_SURFACES`: a worker mounts no route, but it mints; a process that does not name the surface still reads and checks them when they are set. A `SecretString`, never logged, hidden in `--help` |
| `THREAD_TOOLS_SECRET_PREVIOUS` | none | the previous key, verifying only (`--thread-tools-secret-previous`): for a rotation, move the current key here and set a new one, then remove it once the longest token lifetime has passed. At least 32 bytes, not the current key, and not without a current one (78) |
| `THREAD_TOOLS_URL` | none | the base URL under which agents reach this orchestrator (`--thread-tools-url`), `http` or `https`, a host, optionally a port and a path prefix, no credentials, query or fragment; the grant tells an agent `<URL>/thread-tools/<threadId>/mcp`. With the key, it is also what makes `boot.rs` give the A2A client an issuer (`A2aConfig.thread_tools`), in every role |
| `THREAD_TOOLS_TOKEN_TTL_SECS` | `7200` | how long a token lives (`--thread-tools-token-ttl-secs`), 60 to 86400 |
| `THREAD_TOOLS_ALLOWED_HOSTS` | the host of the URL | comma-separated `Host` values the surface accepts (`--thread-tools-allowed-hosts`), each `host` or `host:port` (a URL, `*` or a bad port is 78); the default is the host of `THREAD_TOOLS_URL`, with its port when the URL names one |
| `MCP_TOKENS_FILE` | required with `mcp` | YAML list of `{user, tokenEnv, role?}` (`--mcp-tokens-file`): who each bearer token is, and the optional `role` it has (one of `auth.roles`, the built-in `user` and `admin` without them: another is `Invalid`, 78; none means the default role; [ADR 0033](../../../docs/decisions/0033-the-orchestrator-is-an-oauth2-resource-server.md)); read by the roles that serve HTTP only, once at start. `user` is the person the jobs belong to, the id their token gives under `auth.jwt.userClaim` after `UserId::new` (trim, lower-case): an e-mail address (with an `@`) under `userClaim: email` or in a mode that also reads an identity header; under `sub` in a mode that reads no header, the identity provider's `sub` (1 to 128 of `[A-Za-z0-9._:/-]`, no `@`), so a job started over `/mcp` has an account the meter answers ([ADR 0108](../../../docs/decisions/0108-a-run-is-charged-to-the-identity-providers-sub-and-an-ended-run-is-still-answered-to-the-meter.md), ANR-1163); under any other claim (`preferred_username`, `oid`, ...) whatever the claim holds, an `@` or not, that is not blank, has no control character and is at most 256 bytes (ANR-1186); a user the rule refuses is `Invalid`, 78, naming the entry's position (the first is entry 1) and not the user's value. No refusal of the file shows a user or a token: a user that is blank or holds a control character, and a `tokenEnv` that is not shaped like a variable name (`[A-Z_][A-Z0-9_]*`), are `Invalid` by position, and the other messages name the entry too (a number as a user is quoted in YAML). A `tokenEnv` variable that is unset or empty is `McpTokenEnvMissing` and an unreadable file `McpTokensFileRead` (both 78) |
| `MCP_TOKEN_<NAME>` | required by the file | the variable a `tokenEnv` names: the bearer token (a `SecretString`, never logged), at least 32 bytes (shorter is `Invalid`, 78) |
| `MCP_ALLOWED_HOSTS` | required with `mcp` | comma-separated `Host` values the MCP server accepts (`--mcp-allowed-hosts`), each `host` or `host:port`: a URL, `*` or a port that is not a number is `Invalid` (78) |
| `MCP_WAIT_MAX_SECS` | `3600` | the largest `timeout_secs` of `wait_for_job` (`--mcp-wait-max-secs`), 1 to 86400, larger requests are cut to it |
| `MCP_WAIT_MAX_CONCURRENT`, `MCP_WAIT_MAX_PER_USER` | `256`, `16` | the most `wait_for_job` calls one process, and one user, may hold open (`--mcp-wait-max-concurrent`, `--mcp-wait-max-per-user`), at least 1 |
| `MCP_ALLOWED_ORIGINS` | none | comma-separated browser origins the MCP server lets through (`--mcp-allowed-origins`), each `http(s)://host[:port]`; a request with another `Origin` is 403 |
| `ORCH_PUBLIC_URL` | unset | the chat's public origin (`--public-url`), for the `web_url` of `start_job`; an origin with no path |
| `ORCH_INSTANCE_ID` | `$HOSTNAME-<uuid>` | names this replica in leases |
| `RUST_LOG`, `LOG_FORMAT` | `info,rmcp=off`, `json` | The file's `log.filter` says the filter now (`log.format` the format); `RUST_LOG` still wins while it is set, and is deprecated. `LOG_FORMAT=text` for humans. `RUST_LOG` replaces the default, **and `rmcp=off` is added to it unless it names `rmcp`** (`RUST_LOG=info` runs as `info,rmcp=off`, which is what the chart's `logLevel: info` renders). `rmcp` is the MCP library: it logs a line per request, the `instructions` a server sent in its handshake, the URL of a failed request and, at `debug` and `trace`, every message, and a server a person typed can make any of it say what it likes (the bearer it was lent included). An operator who names it (`RUST_LOG=info,rmcp=warn`) gets its lines whole. [`orch-log-filter`](../../crates/log-filter/README.md) is the one place the rule is written |

### The configuration file

One YAML file replaces the variables above ([ADR 0034](../../../docs/decisions/0034-one-yaml-configuration-secrets-by-reference.md);
every key, the variable it replaces and the PR that builds it are in [`docs/api/config.md`](../../../docs/api/config.md); the JSON Schema
is [`docs/api/config.schema.json`](../../../docs/api/config.schema.json), which an editor can validate against). It is read once, at
startup: processes are stateless and restart cheaply, so there is no hot reload (open question 43).

```sh
ORCH_CONFIG_FILE=dev/orchestrator.yaml orchestrator            # or --config dev/orchestrator.yaml
orchestrator --config dev/orchestrator.yaml --check            # loads it, resolves the references, prints every error; exit 0 or 78
orchestrator --config dev/orchestrator.yaml --print-config     # the merged configuration, secrets as references; exit 0 or 78
```

* **Secrets are references**, `{ env: NAME }` or `{ file: PATH }`, never a value; a plain string where a secret goes is an
  error. The variables and files are read at startup, and a reference that does not resolve is an error naming the key and the
  variable or path. A process that serves no routes (`worker`) is not asked for the secrets of the routes it would not mount.
* **Precedence**: a flag or its variable, then the file, then the default. Each variable that is set is read with its own
  parser first (`ORCH_STEPS_RECORD_IO=yes` is `true`), laid over the file, and logged once at startup: a `warn` naming the variable
  and the key (`ORCH_TITLE_MODEL overrides tasks.title.model of the configuration file`), never the value. A secret variable counts
  as a reference to itself, so a file that names `{ env: DATABASE_URL }` is not overridden by `DATABASE_URL`. `ORCH_ROLE` and
  `ORCH_INSTANCE_ID` are process overrides (one file serves a control plane and its workers): they win over `server.role` and
  `server.instanceId` and log at `info`, as do `RUST_LOG` and `HOSTNAME`, which have no key.
* **Three passes, then the rules the binary has always had** ([`orch-config`](../../crates/config/README.md#the-three-passes)):
  syntax (reported alone, by line and column); the variables over the tree; the shape against the JSON Schema (every violation,
  with reserved keys named by the PR and ADR that bring them); the rules between keys and the secrets. The valid file is then
  handed to [`Config::load`](src/config.rs), the same rules the variables go through (a gate against the agents, a surface this build
  compiled in, the agents file, the MCP tokens), so the file and the variables cannot disagree on what is valid. Any error is
  exit **78**, listed on stderr one per line, each naming a key path (a variable that does not parse names the variable) and
  **never a value**: a message of a library or of today's parsers that quotes the value it refused is scrubbed.
* **`--check`** loads the file, resolves its `{ env }` and `{ file }` references and prints every error, then exits 0 (valid) or 78
  (invalid): it opens no connection, installs no subscriber and starts nothing. `dev/check-config.sh` runs it on the dev stack's
  file, `deploy/chart/tests/config-check.sh` on the chart's rendered one, and the Orchestrator workflow runs both.
* **`--print-config`** prints the configuration this process would run with, the defaults filled in, and opens no connection (it
  reads the agents file and the secrets' variables, as a start does). The notes about variables go to stderr. With no file it
  prints what the environment alone says.
* `agents.file` and `mcp.tokensFile` (and a `{ file }` secret) are relative to the directory of the configuration file, also when a
  legacy variable gave them. The agents file and the MCP tokens file keep their formats.
* A build without a Cargo feature refuses the keys that need it, naming the feature (`server.surfaces` naming a surface that is not
  compiled in, `agents.registry` without `registry-platform`, `agents.localConcurrency` without `agent-local`, `artifacts.store`
  naming `fs` without `artifacts-fs` or `s3` without `artifacts-s3`, `secrets.store` naming `pg` without `secrets-pg` or `openbao` without `secrets-openbao`).

### The local profile (`--profile local`)

[ADR 0099](../../../docs/decisions/0099-a-tui-and-a-headless-server-are-thin-clients-of-the-one-api.md) decision 2, slice T1
(built 2026-11-29): **the same binary** as a headless server on a person's own computer. The flag sets three keys of the
configuration and nothing else, so the person's database, agents and models are their file's or their variables' as ever.

```sh
DATABASE_URL=postgres://… AGENTS_FILE=./agents.yaml orchestrator --profile local
orchestrator --profile local --print-config     # the three keys it sets, over the file's own, and nothing else
```

**What `--print-config` prints under `--profile local` is a laptop's configuration, not a deployment's**: a loopback
listener with no authenticator, which answers every request as `local@localhost`. A deployment must never run it —
`server.environment: production` refuses it, and the `Host` guard the API adds in this mode is the loopback's alone
(`docs/api/config.md`, "The local profile").

| Key | Value |
|---|---|
| `server.listen` | `127.0.0.1:8080` |
| `server.role` | `all` |
| `auth.mode` | `internal` (no sign-in: every request is `local@localhost`) |

* **A layer of defaults under the file**: a key the file leaves out is filled; a key the file names with another value is
  **refused** (78, naming the key and both values, never a secret). `LISTEN_ADDR` and `ORCH_ROLE` stay process overrides
  and win over the profile, and the rules then refuse what the profile cannot be.
* **No authenticator, so the loopback only** (decision 6): `auth.mode: internal` is refused unless `server.listen` is a
  loopback address — the message names the address and the missing authenticator — **and unless
  `server.internal.listen` is one too when the section is there** (its default, `0.0.0.0:8081`, is refused), and
  refused when `server.environment` is `production` (whose default is `development`: it is what keeps a file copied
  into a deployment from starting an unauthenticated server). `src/auth.rs`'s `LocalUser` is the one identity it answers
  with, and the API refuses a request whose `Host` is not the bound address or `127.0.0.1`/`[::1]`/`localhost` on its
  port (421 `host_not_allowed`: DNS rebinding is what a browser of the same machine can do). A file that lists
  `auth.roles` must name one in `auth.defaultRole` (the local user has no token, so no token's roles).
* **The home is Postgres** until ADR 0076's SQLite store is what the binary can run on (`orch-store-sqlite` exists; no
  `bin/orchestrator` depends on it), so the profile needs a local Postgres — the ADR's own caveat.
* **`--profile` takes no command**, as `--print-config` does not.
* **The Cargo feature `window-fake`** (off by default, **not in the image that ships**; `ORCH_FEATURES=window-fake` for the Dockerfile, which `compose.yaml` and
  `coder-e2e.yml` pass) mounts the window tools (`window_open`, `window_look`, `window_act`, `window_close`, [ADR 0092](../../../docs/decisions/0092-a-window-is-a-port-on-the-runs-side-and-the-orchestrator-serves-its-tools.md))
  on the thread-tools endpoint over the **fake adapter** of `orch-window` (made-up frames, no network), warns once at startup, and makes `GET /api/config` say
  `windows: {adapters: ["fake"]}` on a process that mounts `thread-tools` and serves routes (`Config::public_config`). It has no configuration key. The tools are for
  `dev/windows-e2e.sh` until a real adapter exists.
* **`artifacts`** ([ADR 0032](../../../docs/decisions/0032-files-from-agents-live-in-an-artifact-store.md)) has no variable: it is a key of
  the file only. Without the section the store is `NoArtifacts` and a file is refused with "no artifact store configured"; the
  environment alone (no file) never has one. `artifacts.fs.root` is relative to the directory of the file; `accessKeyId` and
  `secretAccessKey` of `artifacts.s3` are secret references like every other. **Uploads** ([ADR 0058](../../../docs/decisions/0058-large-files-go-up-through-a-presigned-url-the-orchestrator-gives-the-agent.md),
  [`uploads-v1.md`](../../../docs/api/uploads-v1.md)): `artifacts.s3.publicEndpoint` makes the S3 store sign for that host (it never calls it) and
  `artifacts.upload { maxBytes, ttlSecs }` turns the extension on; the file's rules make it need an S3 store with the public endpoint,
  `threadTools.url` and `secret` and the `thread-tools` surface (exit 78 naming `artifacts.upload` otherwise). `Config::app_config()` gives the
  application the limits **with the thread-tools keys** (`AppConfig.uploads`, a build without the `surface-thread-tools` feature cannot offer
  them), so every role signs and reads the same ids, and `boot.rs` adds `UploadTools` (`request_upload`) to the thread-tools endpoint when it is
  configured. `ConfiguredArtifacts` forwards the optional calls of the port (`can_presign`, `presign_put`, `presign_get`, `head`, `read_prefix`) to the store behind
  it; a default there would hide the S3 store's. **Downloads** ([ADR 0058](../../../docs/decisions/0058-large-files-go-up-through-a-presigned-url-the-orchestrator-gives-the-agent.md) A1): `artifacts.s3.downloads: redirect` (default `stream`, opt-in because the web's policy does not list the files host) and `artifacts.s3.presignTtlSecs` (30 to 3600, 300) reach the application as `AppConfig.downloads` (`ArtifactSettings.downloads`, an `orch_app::DownloadMode` already checked by the file's loader); `redirect` without `publicEndpoint` is exit 78 naming `artifacts.s3.downloads`, and so is a lifetime the application cannot sign (the file's range and `DownloadMode::redirect` agree today; if they did not, the start would refuse, never stream what it was told to redirect). A store that cannot presign streams whatever is set. A control plane that starts with `redirect` logs **one warning** (`ArtifactSettings::warn_about_redirect`): the web's `connect-src` and `img-src` must list the files host (A3, not built), and the files host must add `X-Content-Type-Options: nosniff`, `Content-Security-Policy: default-src 'none'; sandbox` and CORS (step 6c), or files break in the web or are served unsafely.
* **`toolServers`** ([ADR 0024](../../../docs/decisions/0024-mcp-tools-attached-per-conversation.md)) has no variable: it is a key of
  the file only, the MCP servers a person may attach to a conversation. What reaches the application (`Config.tool_servers`,
  `AppConfig.tool_servers`) is the public part of each server (id, name, description, icon, the `tools` allow-list, the `agents` it
  is for, the timeout); **the URL and the credentials are in `Config.tool_endpoints` only**, one `orch_ports::ToolServerEndpoint`
  per server (id, URL, timeout, the bearer and the header values resolved, as `ToolSecret`s), which the relay (feature `tool-relay`) reads and nothing else does, and which appear in no `Debug` (the configuration's lists the ids), event, answer or log line. A mistake is exit 78 naming the key, never a value; an `agents` id that is not an
  agent of the agents file is one too (checked only when the file's own list is the whole list, that is, with no platform registry);
  a server that has a credential, or signs its requests, and a plain `http://` URL logs a warning naming the server. **ADR 0080:** `protocol` (`legacy` or `2026-07-28`) and `signing { key, audience, ttlSecs }` reach the endpoint as `ToolProtocol` and `ToolSigning`; the `signing.key` is read as a secret reference, and with the feature `tool-relay` a value that is not an Ed25519 PKCS#8 PEM stops the process at startup (exit 78, `toolServers[i].signing.key`, never its text).
* **`server.internal`** ([ADR 0084](../../../docs/decisions/0084-the-run-lease-the-broker-binds-a-run-and-lends-its-model-credential.md) decision 5) has no variable. It is a key of the file only.
  It holds the credential broker's **run routes**: `POST /internal/runs`, `DELETE /internal/runs/{run}` and `GET /internal/runs/{run}/lease`.
  They sit on their own listener, and that listener serves **nothing else**. It has no surface, no `/healthz` and no resource API, and no Ingress or edge route names it.
  `token` is the orchestrator's own bearer, for the bind and the unbind. `agents` gives each agent its own, for the lease of the runs bound to it.
  All are secret references of at least 32 bytes. No two callers may share one: the file is refused (exit 78) naming the second key, because the door compares the orchestrator's token first.
  A `listen` that is not a socket address is exit 78 too, and so is one equal to `server.listen` on a port other than 0.
  Every role reads and checks the section, because one file serves a control plane and its workers. Only a role that serves routes (`all`, `control-plane`) binds it.
  A model the deployment has no key for answers the lease `503 unavailable`, never an empty header.
  `meter` ([ADR 0108](../../../docs/decisions/0108-a-run-is-charged-to-the-identity-providers-sub-and-an-ended-run-is-still-answered-to-the-meter.md)) is the bearer of the operator's pod-minute meter. It is the one caller of `GET /internal/runs/{run}/account` (`SharedTokens::with_meter`, composed by `boot::run_route_tokens`).
  The file is refused at startup (exit 78 naming `server.internal.meter`) unless `auth.mode` is `jwt` and `auth.jwt.userClaim` is `sub`. The answer is the person's `sub`, never an e-mail address.
  `injector` (ADR 0084 decision 2, amended 2026-11-30) is the bearer of the model-credential injector. It reads `GET /internal/runs/{run}/lease` and may do nothing else (`SharedTokens::with_injector`, composed by `boot::run_route_tokens`).
  It needs no particular `userClaim`. Without the key the injector's every lookup is a `401`.
  Each caller has one static token (`SharedTokens`). A TokenReview or mTLS and the vault come later, and the routes are absent from `docs/api/chat-api.yaml` on purpose.
* The compose stack is configured this way:* The compose stack is configured this way: [`dev/orchestrator.yaml`](../../../dev/orchestrator.yaml) (and
  [`dev/orchestrator.live.yaml`](../../../dev/orchestrator.live.yaml) for `compose.live.yaml`). The `local-agent` profile stays on
  variables, which keeps the old path covered by a stack that runs.

### Authentication

`auth.mode` ([ADR 0033](../../../docs/decisions/0033-the-orchestrator-is-an-oauth2-resource-server.md), keys in
[`docs/api/config.md`](../../../docs/api/config.md#authentication)) has no variable: `proxy_header` (the default, nothing changes), `jwt`,
`jwt_or_proxy_header`, or `internal` (no authenticator at all: every request is `local@localhost`, the mode of
[the local profile](#the-local-profile---profile-local), [ADR 0099](../../../docs/decisions/0099-a-tui-and-a-headless-server-are-thin-clients-of-the-one-api.md)
decision 6). `src/auth.rs` builds the one `ConfiguredAuth` of the binary's `PortSet` (static dispatch over
`RefuseAll`, the header authenticator, the JWT authenticator, `ByCredential` of both and `LocalUser`); the log says which at startup, and warns
that the header is trusted when the mode reads it, or that nothing is authenticated on the loopback when it is `internal`. The configuration refuses, before anything connects: `auth.jwt` missing
(or present with `proxy_header`), `auth.devUser` with another mode, `proxy_header` when `server.environment` is `production`, `internal` when `server.listen` is not a loopback address or `server.environment` is `production`, an
issuer that is not an `http(s)` URL without credentials, query or fragment, no audience, and a mode whose feature is not compiled in. In
`jwt` mode `/readyz` is 503 until the issuer's keys have been fetched (the probe is what fetches them), and the first fetch that
fails is not repeated for 5 seconds.

`auth.dpop` and `auth.browser` ([ADR 0054](../../../docs/decisions/0054-the-web-holds-its-own-tokens-dpop-bound-in-indexeddb.md)) are read into `AuthSettings`: `dpop` becomes the `DpopConfig` of the JWT authenticator (`src/auth.rs`, the public origins and the age and skew of a proof; `ConfiguredAuth` forwards `accepts_dpop()`), and `browser` with the issuer of `auth.jwt` becomes the `BrowserAuth` of `orch_api::ApiConfig` (`src/boot.rs`), which is what `GET /api/public/auth` says. The configuration refuses a `dpop` or `browser` without a mode that reads tokens, a `browser` without `dpop`, origins that are not origins, and, in production, an `http://` origin that is not `localhost`. The replay cache of proofs is in the memory of the process: a split deployment accepts a replayed proof once per process within its window.

### The verification gate

[ADR 0018](../../../docs/decisions/0018-verification-gate-and-rework-loop.md). Three layers (sources can only be added, attempts set anywhere
within the cap): the deployment (`ORCH_GATE`, `ORCH_MAX_ATTEMPTS`, `ORCH_MAX_ATTEMPTS_CAP`, `ORCH_VERIFIER`, `ORCH_VERIFIER_TIMEOUT_SECS`), an agent's
`gate:` in `AGENTS_FILE`, and the run that creates a thread (`forwardedProps["vymalo.gate"]`, see
[`docs/api/agui.md`](../../../docs/api/agui.md#verification-the-gate)). The result is copied into the thread's job when
it is created, so a change of configuration never reaches a running job.

```yaml
- id: coder
  name: Coder
  cardUrl: https://coder.example.com/.well-known/agent-card.json
  gate:
    require: [agent-checks]   # the agent's own `checks` artifact must pass, or it is sent back
    maxAttempts: 2            # 1..=ORCH_MAX_ATTEMPTS_CAP
- id: builder
  name: Builder
  cardUrl: https://builder.example.com/.well-known/agent-card.json
  gate:
    require: [verifier]       # another agent reviews the pushed commit; its `verdict` artifact decides
    verifier: reviewer        # a configured agent (below), never this one
- id: reviewer
  name: Reviewer
  cardUrl: https://reviewer.example.com/.well-known/agent-card.json
  tokenEnv: REVIEWER_A2A_TOKEN   # its own credentials: it never receives the worker's
```

Startup validates all of it and exits **78** with a message naming the variable or the agent: an unknown source; a
`maxAttempts` outside `1..=cap`; an entry whose `require` leaves out a source the deployment requires; a `verifier`
that is not another configured agent; a gate that requires `verifier` with no verifier configured; an agent whose own
gate requires the verifier and that is the verifier itself (its entry must leave `verifier` out of its `require`, the one
removal a layer may make); an unknown member of `gate`. `ci` is honoured since slice 6 (the inbox and timers, slice 5,
and the CI webhook write and apply its reports): a deployment or an entry may require it and set `ci: {required, timeoutSecs}`; a run may add `ci` to `require`
but not set the `ci` settings. **A gate that requires `ci` names the checks that count** (`ci.required`, `ORCH_CI_REQUIRED` for the deployment): the process
exits 78 for a deployment or an entry that requires `ci` without a name, and a run that adds `ci` on a policy with none is a 400.
A process that serves routes and mounts neither `webhook-generic` nor `webhook-github` refuses `ci` in every layer (78 at
startup, 400 for a run) with "no CI webhook surface is mounted (ORCH_SURFACES)"; a `worker` serves no routes and cannot tell, so it
honours what the control plane decides. A source this build cannot honour would be refused in every layer, naming the slice
that enables it (none is left). A run that asks for the same is a 400.

**The verifier** (slice 10): when the worker completes under a gate that requires it, the dispatcher asks the verifier agent
over A2A, in a conversation of its own (the request names no context and the verifier starts one, ADR 0055; it used to be `<thread>-verify-<attempt>-<verification>`), to review the commit the worker pushed, and
its `verdict` artifact `{passed, findings[]}` decides like any other source: findings send the worker back (quoted as
untrusted data), a pass counts toward done. No verdict is a failed check. A verifier that cannot be used (its task fails, it
cannot be reached, it does not answer within `ORCH_VERIFIER_TIMEOUT_SECS`) leaves the thread waiting for the user, `blocked`,
without spending an attempt. A thread may require the verifier in its run but not choose which agent it is.

### Sharing

A thread can be shared by a revocable link ([ADR 0040](../../../docs/decisions/0040-thread-sharing-by-revocable-link.md)). The configuration file's `sharing` section ([`docs/api/config.md`](../../../docs/api/config.md#sharing)) is the only way to turn it on: there is no environment variable. `mode` is `disabled` (the default: no key is read, no route serves a link, the share routes answer that sharing is off), `internal` or `public`; `secret` (and `previousSecret`, for a rotation) are references to secrets, required unless `disabled`, and the file is refused (exit 78, naming the key) when the secret is the thread tools' secret or a public option or a rate limit is set without `mode: public` or is out of range. `src/config/file.rs` (`sharing_of`) turns the section into `orch_app::SharingSettings` for the application and `orch_api::PublicLimits` for the public routes, and `src/boot.rs` passes them with `ApiConfig::check`, which refuses to start with `public` and no limiter. The roles' table in [`docs/api/config.md`](../../../docs/api/config.md#roles-and-permissions) lists `thread.share` (`user` and `admin`). No secret value reaches a log, an error or `--print-config`.

### Logs and metrics

Every log line carries the process's `role` and `instance` (the lease owner), so lines of several
replicas can be told apart in a collector. In JSON they are the first two keys of the object
(`{"role":"worker","instance":"w1","timestamp":...}`); in text the line starts
`role=worker instance=w1 `. They are added by the event formatter (`src/logging.rs`), not by a
span, so the dispatcher's spawned tasks have them too. The configuration is read before logging
starts: a line about an invalid configuration has neither (there is no role yet). While a
dispatcher processes an outbox row, its lines also sit in an `outbox` span (`id`, `thread`,
`kind`, `attempt`; JSON keys `span` and `spans`).

Every role serves `GET /metrics` on `LISTEN_ADDR` without an identity: the outbox queue as
Prometheus text, for dashboards and for scaling the workers (see
[`orch-api`](../../crates/api/README.md#get-metrics) for the samples, and
[`docs/orchestrator.md`](../../../docs/orchestrator.md#observability-and-scaling) for the KEDA
recipe). The edge proxy of the compose stack does not route it.

### Roles

`ORCH_ROLE` is `adam_host::Role`, a closed enum owned by adam-rs, so the names are the same for every
host (adam-coder reads its own `ROLE`). Every role runs the migrations, needs `DATABASE_URL` and
`AGENTS_FILE`, and binds `LISTEN_ADDR`.

| Role | Starts | Serves on `LISTEN_ADDR` | Ready when |
|---|---|---|---|
| `all` (default) | HTTP server, dispatcher, inbox worker, purge sweep and usage retention sweep, as before the role existed | health, resource API, surfaces | the database is migrated and answers |
| `control-plane` | HTTP server; **no dispatcher, no inbox worker, no purge sweep and no usage retention sweep**, so nothing is delivered to an agent and no timer fires from this process (a report received here is stored, and applied by a worker) | health, resource API, surfaces | the database is migrated and answers |
| `worker` | dispatcher, inbox worker, purge sweep, usage retention sweep, and a router with only `/healthz` and `/readyz` | health only: every other path is 404, with or without an identity | the database answers and the dispatcher has started |

The two halves share nothing but Postgres (outbox, thread version compare-and-swap, `LISTEN/NOTIFY`;
[ADR 0015](../../../docs/decisions/0015-control-plane-and-workers-on-adam-rs.md)), so a control plane
and its workers may be any number of processes on any machines. A thread created through a control
plane stays `queued` until some worker runs; a worker that dies mid-task hands it over through the
outbox lease, as before. On shutdown the server drains before the dispatcher stops; a worker's probe
router outlives its dispatcher, so a draining worker answers 503, not connection refused.

The authoritative table, with the meaning of each variable, is in
[`orchestrator/README.md`](../../README.md#configuration). Keep the two in step.

*Unverified:* the sysexits.h numbers come from memory of the BSD header, as
noted in `src/main.rs`.

## The command `artifacts migrate`

```text
orchestrator artifacts migrate --from fs --to s3 --fs-root <dir> [--dry-run] [--allow-empty] [--config <file>]
```

The binary's first command ([ADR 0058](../../../docs/decisions/0058-large-files-go-up-through-a-presigned-url-the-orchestrator-gives-the-agent.md) A5.4). With no command the process is the service, as it always was; every flag and variable above is unchanged (`--help` is not: it gains a `Commands:` section that names `artifacts`).
It copies the files of the **directory store** into the **S3 bucket** the configuration names, so that a deployment that switches `artifacts.store` from `fs` to `s3` does not lose the files of earlier threads (they would read as 404). The chart runs it as a Job on request
([`deploy/chart/README.md`](../../../deploy/chart/README.md#moving-the-files-of-the-directory-store-to-the-bucket-adr-0058-a54)); it can be run by hand.

| Flag | |
|---|---|
| `--from fs`, `--to s3` | both required; **the only values** (anything else is a usage error: clap's exit 2, with the possible values) |
| `--fs-root <dir>` | required: the directory of the directory store, what `artifacts.fs.root` used to be. **Opened read-only**: it must exist and be readable; nothing is created in it and no probe file is written, so a volume mounted read-only works |
| `--dry-run` | read, vet and ask the bucket; write nothing; the report says what would be put (`wouldUpload`, `replaced`) |
| `--allow-empty` | accept a directory that holds **no file of a directory store**: exit 0 and `complete: true` with `empty: true`. Without it that is exit 66: a claim that is not the store's, or is mounted at the wrong path, looks exactly like an empty store, and "nothing to do" would be a success nobody checked. It hides neither a failure nor a link |
| `--config <file>` | the configuration file; the variable `ORCH_CONFIG_FILE` too. They may come before or after the command. `--log-format` (`LOG_FORMAT`, else the file's `log.format`) is the other shared flag (both are the `global` arguments of the struct). Any other flag of the service given on the command line (`--listen-addr`, `--role`, `--print-config`, ...) is a usage error naming it, not ignored; a *variable* of the environment is not a mistake (a Job's environment is the orchestrator's) and means nothing here but `ORCH_CONFIG_FILE`, `LOG_FORMAT` and `RUST_LOG` |

**The configuration.** The file must say `artifacts.store: s3`; its syntax and shape are checked whole, then **only** the rules of the `artifacts` section and the two credentials of the store are checked and read. The database URL, the agents file, the thread-tools key, the model keys and every
other section are neither checked nor read, and **Postgres is never opened**: a Job that only reads a volume and writes a bucket is not given them. (The service's `Loaded::load` resolves every secret of the file; this command uses `Config::validate_artifacts` of
[`orch-config`](../../crates/config/README.md) instead.) The store is built as the service builds it (`ConfiguredArtifacts::build`: the same bucket, region, endpoint, prefix, credentials and timeout), without a public endpoint: nothing is presigned. A file with no `artifacts` section,
a store other than `s3`, or a credential that does not resolve is exit 78 naming the key.

**What it does**, per file of `<root>/threads/<thread uuid>/<sha256>` (with its `.meta.json`), in key order, one at a time: the directory store reads it (meta against key, size against meta); the migration holds the bytes (one file in memory, at most `artifacts.maxFileBytes`, the ingest's own limit: a file
over it is `tooLarge` and not read), runs `ArtifactMeta::check` (the bytes hash to the key, the type and name are text a header can carry); a file that fails is `failed` and **never uploaded**. Then it asks the bucket (`head`): present with the same size and the key's hash (the checksum the server says, else the
object is read back and hashed) is `skipped`; absent, or of another size or other bytes (`replaced`), it is put through `ArtifactStore::put` under **the same key**, with the meta as the object's metadata exactly as a plain put writes it, and asked again, **by content**: the bucket's checksum when it says one, else the object is read back and hashed as it streams (one read per uploaded file), so a bucket that kept other bytes of the same length is a failure and not an upload. It continues past a file that failed and reports them all. After five files in a row on which the bucket failed it stops
(`notAttempted`): an unreachable bucket would otherwise cost every remaining file its retries. **It deletes nothing, from the directory or from the bucket.** What the directory holds that is not a file of the store (a temporary file of a crashed write, bytes with no meta, a meta with no bytes, a link, a name the
store never writes, a name of a thread that is not a directory) is `ignored`: counted and named, never a failure. **A link is not**: the directory store follows one and the migration does not, so a link where a file or a thread's directory belongs (and a directory or a special file where a file belongs) is `unreadable`, named by path and reason, and the run is not complete (exit 65). A listing whose `threads` directory is a link is the same.

**The report** is stdout: one line of JSON (the logs are on stderr, in the configured format).

```json
{"dryRun":false,"complete":true,"empty":false,"files":3,"uploaded":2,"replaced":0,"skipped":1,"wouldUpload":0,"failed":0,"notAttempted":0,"unreadable":0,"ignored":1,
 "bytesUploaded":30,"bytesSkipped":11,"bytesWouldUpload":0,"failures":[],"unreadableEntries":[],"ignoredEntries":[{"path":"threads/<uuid>/.tmp-...","why":"a temporary file of a write that did not finish"}]}
```

`files` is `uploaded + skipped + wouldUpload + failed + notAttempted`. Each entry of `failures` is `{"key","kind","reason"}` with `kind` one of `unreadable`, `corrupt`, `invalid`, `tooLarge`, `target`; a reason names no path, URL or credential. Each entry of `unreadableEntries` is `{"path","reason"}` (a path under the root, such as `threads/<uuid>`; not a file, so not in `files`). At most 100 `ignoredEntries` and `unreadableEntries` are listed (all are counted and logged). `empty` is true when the directory holds no file. `complete` is true when nothing failed, nothing was left untried, no entry was unreadable **and there was at least one file** (or `--allow-empty` said that none is fine).

| Exit | Meaning |
|---|---|
| `0` | every file is in the bucket, proven by its content (on a dry run: nothing failed; `wouldUpload` says what a real run would do), and there was at least one file (or `--allow-empty`) |
| `2` | a usage error (clap): a missing flag, a value other than `fs` or `s3`, a flag of the service, `--print-config` |
| `65` | a file is damaged or cannot be migrated (`unreadable`, `corrupt`, `invalid`, `tooLarge`), or an entry is a link (or a directory or special file where a file belongs) that the migration does not follow, whatever else failed: the report names it; the others were migrated |
| `66` | `--fs-root` is missing, is not a directory or cannot be read, **or holds no file of a directory store** (`"empty":true`, `"complete":false`, and a line on stderr: `no file of a directory store under <root>`) unless `--allow-empty`. The same code: both are the wrong claim, or the wrong path |
| `69` | the bucket failed on a file and on nothing else (`target`: unreachable, refused credentials, not holding the file after a put): running it again resumes |
| `78` | the configuration (no file, a store that is not `s3`, an unresolved credential), or a build without the features `artifacts-fs` and `artifacts-s3` |

Run it twice and the second run changes nothing. `kill` it half way and run it again: it skips what is there.

## The command `secrets rewrap`

```text
orchestrator secrets rewrap [--config <file>]
```

The binary's second command ([ADR 0046](../../../docs/decisions/0046-people-add-their-own-mcp-servers-secrets-in-a-credential-broker.md), slice 3). It re-seals the secrets that people keep for their own MCP servers under the **current** key of `secrets.pg`, for a key rotation:
add a key to `secrets.pg.keys`, make it `secrets.pg.current`, restart every replica **and wait until none runs the old configuration** (a pod still on the old `current` seals under the old key after the run), run this, and when it exits `0` (and a second run finds every secret current) remove the old key from the file. **Never change the bytes behind a key id** (overwrite the property or file a key is read from, or remove a key and later add a different one under its name): add a new id. A key id is all a row says of its key, so the old rows no longer open. It is the one place the running binary uses
[`orch-secrets-pg`](../../crates/secrets-pg/README.md) today; the service reads and checks the `secrets` section (every role does) and uses it only when `userToolServers.enabled` is true and the process serves routes (`all`, `control-plane`: the sealed store and the broker are then built at startup; with it off, or in a `worker`, nothing is opened or migrated). No flag of its own: it is idempotent and keeps what it re-seals. The chart does not run it
([`deploy/chart/README.md`](../../../deploy/chart/README.md#the-key-of-the-stored-secrets-adr-0046-slice-3) says how to run it once, as a one-off command).

**The configuration.** The file must have a `secrets` section; its syntax and shape are checked whole, then **only** `database.url`, the rules of the section and its keys are checked and read ([`Config::validate_user_secrets`](../../crates/config/README.md)). The agents file, the thread-tools key, the model keys and every other section are neither checked nor read: the command is
not given them. `--config` (or `ORCH_CONFIG_FILE`) and `--log-format` are the shared flags and may come before or after the command; any other flag of the service on the command line is a usage error naming it, as for `artifacts migrate`.

**What it does.** It connects to the database (a pool of two connections, ten seconds to get one), applies the crate's migrations (so it can run before the service has ever started), and re-seals, one secret at a time, under that secret's lock: a secret that is not under the current key is opened with the key it names and sealed again **at the same version**, with a new nonce and
the current key (not through `rotate`: a refresh of an OAuth token that has claimed the grant would find a new version and lose the refresh token the authorization server rotated to). A secret that was written or deleted while the run was under way is left alone and counted. A secret sealed under a key the file does not list, or one that does not open, is counted as failed, named, and left as it was.
**A secret already under the current key is opened too** (nothing is written for it), and counted as failed if it does not open: the id of a key is not its bytes, so if the bytes behind the current id are not the ones that sealed the row (the rule above, broken), the run says so instead of reporting the row as current.
It writes nothing for a secret it counts as anything but rewrapped. A secret whose lock is held for more than two seconds (a writer that is wedged, a repair left open) ends the run with `69`: the secrets before it are done, and the run can be repeated once the lock is let go.

**The report** is stdout: one line of JSON (the logs are on stderr, in the configured format). It names a failure by the server (`u-…`) and the key the secret is sealed under, never the person, and no key or secret appears in either stream.

```json
{"complete":true,"currentKey":"k2","rewrapped":4,"alreadyCurrent":0,"changed":0,"failed":0,"failures":[]}
```

`failures` lists at most 100 (`{"server","kid","kind"}`, `kind` `keyUnknown` or `corrupt`); `failed` counts all. `complete` is true when nothing failed and nothing changed under the run.

| Exit | Meaning |
|---|---|
| `0` | every secret is under the current key and opens with it: none failed and none changed while the run was under way (nothing to do is also `0`) |
| `2` | a usage error (clap): an unknown flag, `secrets` alone, a flag of the service, `--print-config` |
| `65` | at least one secret could not be re-sealed or does not open: sealed under a key the file does not list (`keyUnknown`: put that key back and run again) or it does not open with the key it names, the current one included (`corrupt`: investigate; if every secret is `corrupt`, the bytes behind a key id changed). The others were re-sealed |
| `69` | the database could not be reached or failed, or a secret's lock was held for more than two seconds: run it again (the secrets done are counted as current) |
| `70` | the history of the crate's migrations does not match this build, or another internal error |
| `75` | nothing failed, but a secret was written or deleted while the run was under way, and was left alone. A writer on a replica that still runs the old configuration seals under the old key, so remove no key until a run exits `0` |
| `78` | the configuration (no file, no `secrets` section, a key or the database URL that does not resolve, or `secrets.store` other than `pg`: an OpenBao store seals what it keeps and has nothing to re-seal), or a build without the feature `secrets-pg` |

## The command `usage backfill`

```text
orchestrator usage backfill [--page <N>] [--config <file>]
```

The binary's third command ([ADR 0065](../../../docs/decisions/0065-a-usage-ledger-per-person.md)). It folds into the **usage ledger of the people** the usage events that the log holds and the ledger has not been through: the threads that existed before migration `0023`, and those a build without the ledger wrote to during a rollout. Run it **once after the rollout** that brings the ledger (`kubectl exec deploy/<orchestrator> -- /orchestrator usage backfill`, or a Job); a thread that someone writes to is caught up by its next commit anyway, so the command is for the threads no one writes to any more.

**The configuration.** `--config` (or `ORCH_CONFIG_FILE`) and `--log-format` are the shared flags and may come before or after the command. The file's syntax and shape are checked whole, then **only** `database.url` is checked and read ([`Config::validate_database`](../../crates/config/README.md)); the agents file, the thread-tools key, the model keys and the secret store's keys are neither checked nor read, and any other flag of the service on the command line is a usage error naming it. `--page <N>` (1 to 10 000, default 100) is how many threads a page goes through.

**What it does.** It connects (a pool of two connections), applies the store's migrations (so it can run before the service has ever started), then asks the store for pages of the threads whose log the ledger has not been through: each thread is one transaction, under the lock of the thread's row (the lock every commit takes), in which the usage events above the thread's `usage_through` are folded in and the watermark moves to the thread's last event. So it **can run while the service does**, and **running it again finds nothing**: the report of a second run has `threads` and `events` at zero. The events a fork copied from its parent are not counted (they were counted in the parent). A usage event that does not decode is left out and logged. The usage of a thread that was erased before the command ran is not in the log any more and is not recovered. The events of a thread are read in pages of 500 and folded into each task's row in memory, and each row that changed is written once, so a thread of 10 000 events on three tasks takes a fraction of a second under its lock, not tens of seconds. **It never waits long for a thread**: a thread whose lock is held for more than 5 seconds (a commit that is slow, or a transaction that is stuck) is left alone, counted as `skipped`, and the run goes on; the commit that holds the lock catches the thread up when it ends, and the next run of the command would. **The first page also cleans up after older builds**: a build that does not know the ledger erases a thread and leaves the `thread_id` of its rows, so the rows whose thread no longer exists are made to name none (`detached`); the usage stays.

**The report** is stdout: one line of JSON (the logs are on stderr, in the configured format). `pages` is how many pages it asked for, `threads` how many threads it went through, `events` how many usage events it folded in, `skipped` how many threads it left alone because their lock was held (then `complete` is `false`), `detached` how many rows it made to name no thread.

```json
{"complete":true,"pages":3,"threads":250,"events":4100,"skipped":0,"detached":0}
```

| Exit | Meaning |
|---|---|
| `0` | the ledger has been through every thread's log (nothing to do is also `0`) |
| `2` | a usage error (clap): an unknown flag, a `--page` outside 1 to 10 000, `usage` alone, a flag of the service, `--print-config` |
| `69` | the database could not be reached or failed: run it again, it resumes where the ledger is |
| `70` | the history of the store's migrations does not match this build, or another internal error |
| `75` | nothing failed, but `skipped` threads were left alone because their lock was held (`complete` is `false`): run it again, it takes them |
| `78` | the configuration (no file, a database URL that does not resolve) |


## The command `search backfill`

```text
orchestrator search backfill [--page <N>] [--rebuild] [--config <file>]
```

The binary's fourth command ([ADR 0068](../../../docs/decisions/0068-a-person-searches-their-own-threads.md)), `usage backfill`'s twin. It indexes into the **search index of the people's threads** the titles, descriptions and messages that the log holds and the index has not been through: the threads that existed before migration `0025`, those a build without the index wrote to, threads stored under another **fold version** (`orch_core::search::FOLD_VERSION`: the folding rules changed, so the stored keys are not the query's), and threads a commit only caught up in part (a commit catches an old log up by at most 500 events beside its own, so the command finishes the long ones). A thread under another fold version is indexed again from the start, replacing its rows; `--rebuild` does that for **every** thread, whatever it holds. **At startup the service logs one WARN line** when any thread is unindexed (the count, capped at 100 000, and this command): until then those threads are not found by a search. The count reads the `threads` table once per process start. It goes through the threads in pages of `--page` (1 to 10 000, default 100), each thread in a transaction of its own under the thread's lock (it waits at most 5 seconds for it: a thread whose lock is held longer is skipped and counted), so **it can run while the service does**; a fork's copied events are indexed from the fork's own log. It is idempotent: a second run finds nothing to do and the index is the same.

It reads the configuration file (`--config` or `ORCH_CONFIG_FILE`) but **only `database.url`** (and `database.directUrl`, as `usage backfill` does), applies the store's migrations and then indexes. The logs go to stderr; **stdout is one line of JSON with counts only** (nothing a person wrote is in a stream):

```json
{"complete":true,"pages":3,"threads":250,"messages":4100,"skipped":0,"remaining":0}
```

`messages` is the number of messages in the index for the threads it went through, exact; `remaining` is how many threads the index is still behind when the run is over (capped at 100 000): `0` after a run that skipped nothing, unless threads were written to meanwhile.

| Exit | Meaning |
|---|---|
| `0` | the index has been through every thread's log (nothing to do is also `0`) |
| `2` | a usage error (clap): an unknown flag, a `--page` outside 1 to 10 000, `search` alone, a flag of the service, `--print-config` |
| `69` | the database could not be reached or failed: run it again, it resumes where the index is |
| `70` | the history of the store's migrations does not match this build, or another internal error |
| `75` | nothing failed, but `skipped` threads were left alone because their lock was held (`complete` is `false`): run it again |
| `78` | the configuration (no file, a database URL that does not resolve) |

`tests/search.rs` runs it as a process: the exit codes, no database URL in a stream, and (with `ORCH_TEST_DATABASE_URL`) an index emptied by hand, indexed in pages of two, searched the same as before, a second run finding nothing, a thread under another fold version found again by the run and `--rebuild` going through all three, and no word of a thread in any stream. The startup warning (its text, one line, the count) is a unit test of `src/search.rs`.

## The command `owners report`

```text
orchestrator owners report [--config <file>]
```

The binary's fifth command (ANR-1523, the dry run of the owner-key migration, ANR-1517 / ANR-Q181). It reports, for **every relation of the schema with an `owner` column**, how many of its rows the e-mail -> `sub` map (`owner_sub_map`, migration `0041`) holds, and every owner the map does not hold, with how many rows each relation names them in. It **moves nothing and writes nothing**, so it is safe on a live database: run it before the migration (ANR-1524) and decide the owners it names (keep, erase, a support procedure).

**The configuration.** `--config` (or `ORCH_CONFIG_FILE`) and `--log-format` are the shared flags; **only** `database.url` is checked and read, as `usage backfill` does. It applies the store's migrations first, so a database that has not run the service has the table and the two read-only functions.

**The map.** `owner_sub_map (email text PRIMARY KEY, sub text NOT NULL)` is operator data: load it from the identity provider's export (an `INSERT`, or a file the operator's own tooling writes). No row is guessed, and two addresses may share one `sub` (one person), which the migration merges. Load `sub` **as the orchestrator reads the claim**: trimmed and lower-cased (the JWT adapter's normalization), so the owner the migration writes is the one a request names.

**The report** is stdout: one line of JSON. `relations` is one entry per owner column (`relation`, `total`, `mapped`, `unmapped`), `unmapped` one per owner the map does not hold (`owner`, `relation`, `rows`), and `complete` is true only when `unmapped` is empty.

```json
{"complete":false,"relations":[{"relation":"threads","total":12,"mapped":10,"unmapped":2}],"unmapped":[{"owner":"old@example.com","relation":"threads","rows":2}]}
```

| Exit | Meaning |
|---|---|
| `0` | the map holds every owner: the migration can move every row |
| `2` | a usage error (clap): an unknown flag, `owners` alone, a flag of the service, `--print-config` |
| `69` | the database could not be reached or failed: run it again |
| `70` | the history of the store's migrations does not match this build, or another internal error |
| `75` | nothing failed, but some owners have no `sub` (`complete` is `false`): decide them and run it again |
| `78` | the configuration (no file, a database URL that does not resolve) |

## The command `owners migrate`

```text
orchestrator owners migrate [--revert] [--allow-unmapped] [--config <file>]
```

The owner-key move itself (ANR-1524, ANR-1517 / ANR-Q181): every relation with an `owner` column, from the e-mail to the identity provider's `sub`, through `owner_sub_map` (migration `0041`). **Operator-driven**: nothing moves at boot (the map is operator data that arrives after the schema, and the relations include the secrets store's tables, which its own migrator creates). It reads only `database.url`, applies the thread store's migrations, then runs `orch_owner_move()` (migration `0042`) in **one transaction**: a failure moves nothing, and a second run moves nothing (the owners are no longer e-mails).

**Before it runs.** Start the service once (with `secrets` configured, if the deployment has one) so the secrets store's tables exist: the move goes through the relations the schema has, and it cannot create another store's tables. Then `orchestrator owners report`; while any owner has no `sub` the command **refuses** (exit `75`, printing the report) unless `--allow-unmapped` says the operator has decided those rows. A row whose owner is not in the map is left as it is, and the JSON's `left` lists it.

**The revert.** `--revert` reads the map the other way. It is **refused** (exit `70`) when one `sub` has more than one e-mail in the map: two addresses of one person were merged by the move, and a revert cannot say which row was whose. Narrow the map to one e-mail per `sub` and run it again.

**The report** is stdout: one line of JSON. `moved` is one entry per relation (`relation`, `moved`), `total` the rows moved in all, and `left` the owners a move left as they were (`--revert` has none).

```json
{"reverted":false,"moved":[{"relation":"threads","moved":10}],"total":10,"left":[]}
```

| Exit | Meaning |
|---|---|
| `0` | the move (or its revert) ran |
| `2` | a usage error (clap): an unknown flag, `owners` alone, a flag of the service, `--print-config` |
| `69` | the database could not be reached or failed: run it again |
| `70` | the revert met a `sub` with more than one e-mail, the migrations do not match this build, or another internal error |
| `75` | nothing moved: some owners have no `sub` (the report is printed), decide them or pass `--allow-unmapped` |
| `78` | the configuration (no file, a database URL that does not resolve) |

## The command `openapi`

```text
orchestrator openapi --out <file>
```

The binary's sixth command (ANR-1120, slice 1 of ANR-870): it writes the **OpenAPI document generated from the axum handlers** that carry `#[utoipa::path]` — the six thread operations of `listThreads`, `getThread`, `patchThread`, `deleteThread`, `forkThread` and `exportThread`, with the tags, summaries and operation ids of `docs/api/chat-api.yaml` — and the wire types they take and answer ([`orch_api::openapi`](../../crates/api/README.md)). **Every other route is still the hand-written YAML's**; this slice annotates the thread routes and leaves the cutover to slice 4. A route that is not annotated yet is simply absent from the file: the command writes what is annotated, and nothing else.

**No configuration is read.** There is no database, no agents file, no key and no log line: the document is a function of the compiled handlers alone, so the command runs wherever the binary does and writes nothing but the file. `--out` is required and overwritten when it exists. The file is pretty-printed JSON, one object with `openapi`, `info`, `paths`, `components` and `tags`, and ends with a newline.

```sh
orchestrator openapi --out openapi.json
```

`crates/api/tests/openapi_drift.rs` is the drift test: the generated document's thread operations must equal the committed `docs/api/chat-api.yaml`'s, compared as normalised JSON. Its module comment says exactly what is normalised (path-level parameters hoisted, shared `$ref`s resolved, descriptions and examples dropped, `format` dropped, body schemas compared by reference name, property names and required set) and why. There is no `UPDATE_*` regeneration: the committed artifact is the hand-written YAML, which this slice does not generate, so a drift is fixed on the annotated side or in both.

| Exit | Meaning |
|---|---|
| `0` | the document was written |
| `1` | the file could not be written (the error says which) |
| `2` | a usage error (clap): `--out` missing, an unknown flag, a flag of the service, `--print-config` |

## Features

| Feature | Default | Compiles in |
|---|---|---|
| `surface-agui` | yes | [`orch-surface-agui`](../../crates/surface-agui/README.md), the surface name `agui` |
| `surface-mcp` | yes | [`orch-surface-mcp`](../../crates/surface-mcp/README.md), the surface name `mcp` ([ADR 0019](../../../docs/decisions/0019-mcp-server-over-streamable-http.md)). On by default like `surface-agui`, so the image has it; it is mounted only when `ORCH_SURFACES` names it |
| `surface-thread-tools` | yes | [`orch-surface-thread-tools`](../../crates/surface-thread-tools/README.md) (the surface name `thread-tools`) and [`orch-thread-token`](../../crates/thread-token/README.md) ([`docs/api/thread-tools-v1.md`](../../../docs/api/thread-tools-v1.md)). On by default; mounted only when `ORCH_SURFACES` names it, and then `THREAD_TOOLS_SECRET` and `THREAD_TOOLS_URL` are required in every role. Without the feature those variables are not read and naming the surface is refused The endpoint also offers **`ask_agent`** ([`AskTools`](../../crates/surface-thread-tools/README.md#ask_agent), limits `asks.*` / `ORCH_ASK_*`), which has no feature of its own: it is part of the surface, and the A2A adapter is told it exists (`coordinate` in `mentions/v1`) in every role that mints grants |
| `tool-relay` | yes | [`orch-tools-mcp`](../../crates/tools-mcp/README.md) and the relay of [`orch-surface-thread-tools`](../../crates/surface-thread-tools/README.md): the tools of the MCP servers attached to a thread, called for the agent with the credentials of `toolServers`, each call a step with the server's icon ([ADR 0024](../../../docs/decisions/0024-mcp-tools-attached-per-conversation.md)). Implies `surface-thread-tools`; on by default because it does nothing without `toolServers` in the configuration (or `userToolServers.enabled`) and the surface mounted. **With `userToolServers.enabled`** (and a role that serves routes) it also relays the servers people added themselves ([ADR 0046](../../../docs/decisions/0046-people-add-their-own-mcp-servers-secrets-in-a-credential-broker.md), slice 5a), through a second `McpToolClient::guarded` built from the bundle's own egress policy (`App::user_tools().egress()`, the one the broker was composed with), so the URL and the address of every connection to a stranger's server are judged; a relay is built even when `toolServers` is empty. Without it, listed servers (and a person's own, with the feature on) can still be attached and the process warns at startup that they give an agent no tools |
| `surface-webhook` | yes | [`orch-surface-webhook`](../../crates/surface-webhook/README.md), the surface names `webhook-generic` (`POST /webhooks/ci`) and `webhook-github` (`POST /webhooks/github`) |
| `auth-header` | yes | [`orch-auth-header`](../../crates/auth-header/README.md): the proxy-header authenticator, `auth.mode: proxy_header` (the default) and `jwt_or_proxy_header` ([ADR 0033](../../../docs/decisions/0033-the-orchestrator-is-an-oauth2-resource-server.md)). Without it those modes are refused at startup (78, naming the feature); a process that serves no routes needs none. The tests of `--no-default-features` keep this feature, because the default mode needs it |
| `auth-jwt` | yes | [`orch-auth-jwt`](../../crates/auth-jwt/README.md): the OAuth2 resource server, `auth.mode: jwt` and `jwt_or_proxy_header` (`auth.jwt`: issuer, audiences, `jwksUrl`, `userClaim`, `rolesClaim`; `auth.dpop` for DPoP-bound tokens, [ADR 0054](../../../docs/decisions/0054-the-web-holds-its-own-tokens-dpop-bound-in-indexeddb.md)). Without it those modes are refused (78) |
| `registry-platform` | yes | [`orch-registry-platform`](../../crates/registry-platform/README.md): the platform's agent registry (`AGENT_REGISTRY_URL` and the variables that go with it). Used only when the URL is set; without the feature a URL is a startup error (78) |
| `artifacts-fs` | yes | [`orch-artifacts-fs`](../../crates/artifacts-fs/README.md): `artifacts.store: fs`, a directory. Without the feature the key is refused at startup (78), never ignored |
| `artifacts-s3` | yes | [`orch-artifacts-s3`](../../crates/artifacts-s3/README.md): `artifacts.store: s3`, a bucket, through the S3 backend of `object_store` (six crates more in the lock file, on the workspace's `reqwest` and `aws-lc-rs`, so still one TLS stack). On by default so that the image can be configured for production with no other build; a build that does not need it drops the feature, and a file that names `s3` is then refused (78) |
| `secrets-pg` | yes | [`orch-secrets-pg`](../../crates/secrets-pg/README.md): `secrets.store: pg`, a person's own credentials sealed with AES-256-GCM in a table of the orchestrator's own Postgres, and the command [`secrets rewrap`](#the-command-secrets-rewrap) ([ADR 0046](../../../docs/decisions/0046-people-add-their-own-mcp-servers-secrets-in-a-credential-broker.md)); ten packages more in the lock file (RustCrypto's `aes-gcm` and what it stands on), no second TLS stack. On by default so that the image can be configured for it; without the feature a file that names `pg` is refused (78) and the command answers 78 naming the feature. The service builds the store (and the credential broker over it, which is not behind a feature: it adds no third-party crate) only when `userToolServers.enabled`; no route uses it yet (ADR 0046, slice 4a). Without the feature, `userToolServers.enabled` with no `secrets` section still works, and keeps no credential |
| `secrets-openbao` | yes | [`orch-secrets-openbao`](../../crates/secrets-openbao/README.md): `secrets.store: openbao`, a person's own credentials in a KV v2 mount of a self-hosted OpenBao (the address, the mount, the token by reference, an optional CA file: [`config.md`](../../../docs/api/config.md#secrets)). No keys of ours and no migration: the process builds the client and sends nothing at startup. On by default; without the feature a file that names `openbao` is refused (78). Not covered by the command `secrets rewrap`, which exits 78 for it |
| `agent-local` | **no** | [`orch-agent-adam`](../../crates/agent-adam/README.md) and the adam-rs runtime: `transport: local` agents run in this process ([ADR 0015](../../../docs/decisions/0015-control-plane-and-workers-on-adam-rs.md)); the variable `AGENT_LOCAL_CONCURRENCY` |
| `prompt-signer-static` | **no** | [`orch-prompt-signer-static`](../../crates/prompt-signer-static/README.md): `promptStatement.signer: static` ([ADR 0087](../../../docs/decisions/0087-a-signing-app-signs-each-prompt-and-the-orchestrator-refuses-an-unsigned-one.md)), the test signer, built at startup from `promptStatement.static.key` and `.chain` and put in the port set as `ConfiguredSigner` ([`config.md`](../../../docs/api/config.md#promptstatement)). Without the feature a file that selects it is refused (78, naming the feature), never quietly signed with nothing. A `production` file never selects it: the file's rules refuse the static signer there (78), because it never renews or revokes its certificate |

The store features (`artifacts-fs`, `artifacts-s3`, `secrets-pg`, `secrets-openbao`) are independent of the rest and of each other: the binary builds and lints (`cargo clippy -p orchestrator --bins --locked -- -D warnings`) with both artifact stores, with neither (`--no-default-features`), and with only one (`--no-default-features --features artifacts-fs`, or `artifacts-s3`); CI runs the default build and `--no-default-features`.

The feature decides what *can* be mounted, `ORCH_SURFACES` what *is*: a surface
named but not compiled in stops startup with an error naming its feature. The
binary is `orchestrator` (`cargo run -p orchestrator`).

**Local agents (`agent-local`).** An `AGENTS_FILE` entry with `transport: local` needs a build with
`cargo run -p orchestrator --features agent-local`; without it the entry is refused at startup (78). With it and at
least one such entry, every role opens a pool of its own on `DATABASE_URL` (`AGENT_LOCAL_CONCURRENCY + 4`
connections, on top of `DATABASE_POOL_MAX_CONNECTIONS`) and creates the journal's tables, `orch_agent_runs`,
`orch_agent_journal` and `orch_agent_meta` (prefix `orch_agent_`), after the orchestrator's own migrations; both are
idempotent. The `worker` and `all` roles register the agents' worker (and its `NOTIFY` listener on the channels
`orch_agent_events` and `orch_agent_signals`) as a worker component next to the dispatcher; the `control-plane` role
runs neither and steps nothing. A transient failure of the local agents' database at boot exits `69`.

## Surfaces

The resource API (`GET /api/agents`, `GET /api/threads`, `GET /api/threads/{id}`,
`GET /api/threads/{id}/export`, `POST /api/threads/{id}/cancel`) and health are `orch-api`'s and are mounted whatever
`ORCH_SURFACES` says. The interaction surfaces are chosen by it:

| `ORCH_SURFACES` | Serves |
|---|---|
| unset, or `agui` (the default) | the AG-UI routes: `POST /agui/agents/{agentId}`, `GET /agui/threads/{threadId}/connect`, `GET /agui/agents/{agentId}/capabilities` |
| `agui,mcp` | and the MCP server at `/mcp`: a **machine route** outside the identity layer, guarded by `Authorization: Bearer <token>`; needs `MCP_TOKENS_FILE` and `MCP_ALLOWED_HOSTS` (a missing piece is exit 78 before anything connects) |
| `agui,thread-tools` (with `THREAD_TOOLS_SECRET` and `THREAD_TOOLS_URL`) | and the per-thread MCP endpoint `/thread-tools/{threadId}/mcp` ([`docs/api/thread-tools-v1.md`](../../../docs/api/thread-tools-v1.md)): a **machine route** outside the identity layer, guarded by the HMAC token the A2A adapter mints for an agent that lists `thread-tools/v1` (a bad, expired or foreign token is one `401`; no route is served for a thread that does not exist or is another agent's); the tools are `get_ui_catalog` and `turn_output` (an agent announces its answer, [ADR 0031](../../../docs/decisions/0031-working-text-and-the-turns-answer.md)). It is not under `/mcp`, and the edge should not route it from the public side: agents call the orchestrator directly |
| `webhook-generic` (with `WEBHOOK_GENERIC_SECRETS`) | `POST /webhooks/ci`: a signed CI report, a **machine route**: no user identity (it never reads `X-Auth-Request-Email`), guarded by an HMAC-SHA-256 over `"<timestamp>.<body>"`. The edge must pass `/webhooks/*` to the orchestrator without injecting an identity ([`api/webhooks.md`](../../../docs/api/webhooks.md)) |
| `webhook-github` (with `WEBHOOK_GITHUB_SECRETS`) | `POST /webhooks/github`: GitHub's `check_run` and `workflow_run` deliveries (`completed` only; `ping` is 204, every other event is 202 and ignored), a **machine route** guarded by `X-Hub-Signature-256` over the raw body |

That is the whole list. The legacy chat API interaction routes (`POST /api/threads`,
`POST /api/threads/{id}/messages`, `GET /api/threads/{id}/events`, `GET /api/threads/{id}/stream`),
the crate `orch-surface-chat-api` and its feature `surface-chat-api` were **removed on 2026-09-30**
([ADR 0012](../../../docs/decisions/0012-ag-ui-user-facing-protocol.md)). Those routes answer 404
(`POST /api/threads` answers 405, because its path is also the thread list).

**Migrating an existing deployment.** An `ORCH_SURFACES` (or `--surfaces`) that still lists
`chat-api` fails closed: the process exits 78 (`EX_CONFIG`) before it connects to anything,
with

```text
ORCH_SURFACES is invalid: surface "chat-api" was removed on 2026-09-30: the legacy chat API
interaction routes (createThread, postMessage, listEvents, streamEvents; POST /api/threads and
/api/threads/{id}/messages, GET /api/threads/{id}/events and /api/threads/{id}/stream). Use AG-UI
instead: set ORCH_SURFACES=agui (the default) and speak POST /agui/agents/{agentId}, GET
/agui/threads/{threadId}/connect and GET /agui/agents/{agentId}/capabilities (docs/api/agui.md);
the resource API (GET /api/threads, GET /api/threads/{id}, GET /api/agents, cancel) is unchanged
```

Nothing is quietly ignored: drop `chat-api` from the list (or unset the variable) and move the
client. Create a thread and send a message with one `POST /agui/agents/{agentId}` (a UUID you
mint as `threadId`), read the log with `GET /agui/threads/{threadId}/connect`
([`docs/api/agui.md`](../../../docs/api/agui.md)). The web app has run on AG-UI only since
2026-09-29.

## Tests

* `dev/provisioner-e2e.sh` (a stack with `-f dev/compose.provisioner.yaml`, run by the Coder E2E workflow; **not run where it was written, which has no Docker**): the composition root's half of ANR-806 on the dev stack's mocks. A first message to the coder makes the person's agent on `mock-platform` and is written after it is ready, a suspended agent is resumed by a first and by a later message, `chat` asks the platform nothing, and an agent that is never ready ends the run at `readyTimeoutSecs` with a 503. `dev/check-provisioner-config.sh` holds `dev/orchestrator.provisioner.yaml` to the default file plus its marked block.
* Unit tests in `src/config.rs`: no database, no environment (the gate: the defaults, the variables, `ci`
  accepted and `ORCH_CI_TIMEOUT_SECS` read (and overridden by a target's `ci.timeoutSecs`), the webhook: mounted by name with its secrets (both webhooks), a mounted route without secrets refused (a worker need not have them), the count, the 32-byte minimum, the skew and the redaction of the secrets, its feature off; a `ci` gate with no names or no webhook surface refused, and honoured beside a webhook or in a worker; the verifier read from `ORCH_GATE`, `ORCH_VERIFIER` and
  `ORCH_VERIFIER_TIMEOUT_SECS` (a missing or unknown verifier, a self-verifying one, a bad timeout refused), strict parsing of `gate:`, a
  target that weakens the deployment or exceeds the cap; defaults, the
  environment/flag mapping, unknown, empty and repeated surfaces, the removed
  `chat-api` refused with an error naming it and AG-UI (`RemovedSurface`, from the variable and from the
  flag), `--help` naming every variable, the role: default `all`, each
  value, blank, unknown, the flag collected raw). `src/main.rs` maps every
  `HostError` to exit 70. `src/logging.rs`: role and instance first on every JSON and text
  line (an instance with a quote stays valid JSON, no fields means the stock line).
* Unit tests of the thread-tools settings in `src/config.rs`: the key, the URL, the lifetime and the hosts read (the default host from the URL and its port, a rotation, a lifetime from 60 to 86400), read by every role and without the surface when set, refused when the surface is named without them, when only one of the key and the URL is set, when a key is short, repeated as the previous one or the previous one has no current key, and for a URL, lifetime or host that is not one; nothing prints a key, in `Debug` or in an error; a build without the feature refuses the surface.
* Unit tests of the models in `src/config.rs` and `src/config/file.rs` (ADR 0035): a file's several endpoints and both tasks reach the application as the settings they run with (each task's endpoint, model, prompt read from its file or inline, tokens, language rule as the core's, the description's length and `minNewMessages`, the endpoint's timeout as the bound of a try, `ui.showDescriptions`, and `ui.history` and `server.history` of ADR 0059: the file's counts and bounds reach `AppConfig`, and `ui.history`, with the build's `projection`, is served by `GET /api/config` only when the AG-UI surface is mounted on a role that serves routes, so it is the capability the web reads; and `ui.languages` of ADR 0085 reaches `PublicConfig` as the file wrote it, the four of the design when it names none), the legacy variables are the endpoint `default` beside the file's other endpoints (S9 refused them), every language of the file is a rule of the core, and the file and the variables give the same configuration. And of the title model in `src/config.rs`: off unless `ORCH_TITLE_MODEL` is set (the endpoint variables alone turn nothing on), the endpoint required with it (`Missing`), the trailing slash cut, the scheme checked (`Invalid` for `ftp://`, a bare host, `https://`), the timeout at least 1 and refused even when titles are off, the name and timeout reaching `AppConfig`, and no key in `Debug`.
* `src/config/file.rs` tests of `auth` (and of `auth.dpop` and `auth.browser`: they reach the settings, are off by default, and `browser` without `dpop` is refused through the file): without a section the mode is `proxy_header` (and without a file too); the section reaches the configuration; `AUTH_DEV_USER` beside `jwt` is refused through the file's rule; a mode whose feature is missing is refused naming it; a worker needs none; `--print-config` shows it. `tests/smoke.rs`: `with_dpop_and_browser_sign_in_the_binary_takes_bound_tokens_and_says_where_to_sign_in` (a real process: `GET /api/public/auth` says the issuer, the client and the default scope with no identity; a bound token with a good proof is 200, the same proof again 401 `invalid_dpop_proof`, the bound token as a bearer 401 `invalid_token`, a plain bearer 200, no credential 401 naming `Bearer` and `DPoP`; no token or proof reaches the log) and `without_browser_sign_in_the_public_route_is_a_404_and_the_dpop_scheme_is_refused`; `in_jwt_mode_only_a_valid_token_is_an_identity_and_readiness_follows_the_keys` (a real process against a local issuer: 503 and `/readyz` 503 while the keys cannot be fetched, 200 once they can; no token, a client-supplied header, a wrong audience, garbage, an unpublished key and `alg: none` are 401 with the challenge; no token reaches the log) and `a_production_process_refuses_the_proxy_header_before_anything_connects`.
* Unit tests of the registry settings in `src/config.rs`: no registry unless `AGENT_REGISTRY_URL` is set (the tokens alone turn nothing on), the defaults (3 s, 60 s) and the values read, the URL refused unless it is an absolute `http(s)` URL with a host and no user name or password (and the refusal repeats no password), the two numbers refused out of 1 to 60 and 1 to 3600 whether or not a registry is set, no secret and no query string in any `Debug`, `AGENTS_FILE` optional (unset, `[]`, empty, only comments) when a registry is set and still read and validated when it is, and still required, with agents, without one; and, in a build without the feature (`--no-default-features`), a URL refused with `RegistryNotCompiled` naming `registry-platform`.
* `src/config/file.rs` test of `sharing` (ADR 0040): the section reaches the application as the file says (the mode, the keys, the base URL, the public options and the limits) and the secret does not print; `disabled` drops the keys.
* Unit tests of the roles (S15): the built-in policy without a file and the same policy in `AppConfig`; the file's `auth.roles` and `auth.defaultRole` become the policy (the built-ins, `defaultRole: null`, custom roles that replace them with no default, a named default); the `role` of an MCP token reaches its principal and a role the policy does not define is `Invalid` naming the roles it has; `auth.roles.<role>.maxTier` ([ADR 0061](../../../docs/decisions/0061-the-person-picks-an-access-tier-for-each-message-the-agent-keeps-to-it.md)) reaches the policy (`RoleGrant.max_tier`: the built-ins have none, a person's cap for an agent is the highest cap of the roles that let them invoke it, one of those without a cap lifts it and a role that cannot invoke has no say, so a cap on one is a rule of the file) and a word that is not a tier is a rule of the file naming its key.
* Unit tests of the MCP settings in `src/config.rs`: tokens, hosts, public URL and wait bound read and normalised (user lower-cased, token trimmed, hosts split and required to be authorities, origins, the 32-byte token minimum, the wait limits; `MCP_WAIT_MAX_SECS` 1 to 86400), nothing read unless `mcp` is mounted (and not by a `worker`), every missing piece named (`Missing`, `McpTokenEnvMissing`, `McpTokensFileRead`, `Invalid` for a bad file, host list or URL), a rotation allowed and a shared token refused, no token in `Debug`; under `userClaim: sub` a `sub` user accepted (and `account_of` answers it) and an e-mail, a `|` or an over-long user refused by position, the e-mail rule unchanged under `userClaim: email` or a mode that reads the header (whatever the claim), and, under another claim, the user equal to `UserId::new` of what the claim yields (an e-mail, a GUID, non-ASCII, a `|`, exactly 256 bytes) and a blank, control-character or 257-byte user refused by position, the rule chosen by mode and claim; `src/main.rs` maps the new errors to exit 78.
* Unit tests of the file loader in `src/config/file.rs` (no database, no environment): **a file gives the `Config` the variables
  would have given** (compared whole, instance id apart); without a file, the environment alone and one note; a variable over the
  file is a note naming the variable and the key and never the value; one that says what the file says, or that the file names as
  `{ env }`, overrides nothing; a secret variable is a reference to itself and a flag wins over its variable; the process
  overrides are `Process` notes; each variable read with its own parser (`yes` is `true`, a comma list); one that does not
  parse is an error naming the variable and no value; the rest of a group whose first key is not set is read and left out; the
  `ORCH_MODEL_*` variables are the endpoint `default` and a file that names another is an error naming both; the webhook
  variables keep their comma rule and a file secret is one secret; the rules the binary has always had are put in the file's
  words with no value; every shape error at once; `--print-config` shows references and no value, and what it prints reads back;
  the table covers every variable and each key is a row of `docs/api/config.md`; `agents.localConcurrency` is refused without
  `agent-local` and read with it.
* `--profile local` ([ADR 0099](../../../docs/decisions/0099-a-tui-and-a-headless-server-are-thin-clients-of-the-one-api.md) decision 2, slice T1).
  `src/profile.rs`: the profile fills an empty tree with its three keys and nothing else, leaves a key the file names alone and
  fills the ones it does not, refuses a key the file names another value for (naming the key and both values), leaves a key that
  is not a string to the shape pass, and its note says what it sets and holds no secret. `src/config/file.rs`:
  `the_local_profile_sets_the_listener_the_role_and_no_authenticator` (the listener is `127.0.0.1:8080` — the loopback interface,
  which binds —, the role `all`, `auth.mode` `internal`, no "environment alone" note),
  `the_local_profile_fills_only_the_keys_the_file_leaves_out` (the file's log format and models stand),
  `a_file_that_names_a_profile_key_with_another_value_is_refused` (the three keys, and the profile's own values accepted) and
  `a_non_loopback_bind_with_no_authenticator_is_refused` (through `LISTEN_ADDR`, naming the bind and the missing authenticator;
  a loopback bind from the variable is accepted). `crates/config/tests/config.rs`:
  `the_internal_mode_is_a_loopback_listener_and_never_production` (the loopback literals valid, the wildcard and a LAN address
  refused naming both, production refused, and `auth.jwt`/`auth.devUser` refused beside it),
  `the_internal_listener_is_loopback_too_when_nothing_authenticates` (`server.internal.listen`'s wildcard default and a named
  one refused, `127.0.0.1` and `[::1]` accepted, a `jwt` deployment's wildcard untouched) and
  `auth_roles_under_an_unauthenticated_mode_needs_a_default_role` (a role list with no default, or `defaultRole: null`,
  refused naming both keys; a default naming one of them accepted; no roles, and another mode, untouched). `tests/smoke.rs`
  (the executable): `the_local_profile_prints_a_loopback_listener_and_no_authenticator` (`--print-config`; the printed
  address is loopback and binds), `a_non_loopback_listener_with_no_authenticator_does_not_start` (exit 78, the address and
  the missing authenticator in the log, no secret) and, with a database,
  `the_local_profile_serves_the_loopback_and_nobody_signs_in` (the bound address is loopback; `/api/me` with no credential
  and with a spoofed identity header is `local@localhost`; `Host: rebind.example` is 421 `host_not_allowed` while the bound
  address and `localhost:<port>` are answered — and `in_jwt_mode_only_a_valid_token_is_an_identity_and_readiness_follows_the_keys`
  shows the guard is absent there: a valid token with a foreign `Host` is 200, and without one the 401 is the identity
  layer's); `a_profile_takes_no_command` (exit 2).
* `tests/internal.rs` (the executable, against the database of `ORCH_TEST_DATABASE_URL`, skipped without): the run routes on the
  internal listener over a real socket — a bind then a lease with the deployment's key, `no-store`, the same binding idempotent
  and a different one `409`, a delete and then `404 run_not_bound`; the wrong callers (an agent binding `403 not_allowed`, another
  agent's token for the right run id `404 run_not_bound`, no token `401` with the challenge); a model with no credential and a
  binding that names none `503 unavailable`, and no lease in a refusal; the second port serving the three routes and nothing else
  (`/healthz`, `/readyz`, `/api/agents`, `/agui/...` and `/mcp` are 404 there while the main listener answers) and no token in the
  log; a SIGTERM that drains it (exit 0, the port closed) with the tokens in no log line.
* `tests/local.rs` (`#![cfg(feature = "agent-local")]`, run with `--features agent-local`): the executable hosting
  a local `echo` agent answers an AG-UI run and the journal holds the run (`orch_agent_runs`); a `control-plane`
  process with a local agent starts, accepts a run and leaves it `queued` with an empty journal until a `worker`
  process starts and completes it. A test that fails prints the binary's log. Unit tests in `src/config.rs` cover the flavours: without the feature a local agent is
  refused naming `agent-local`, with it it is accepted, and `AGENT_LOCAL_CONCURRENCY` defaults to 4.
* Unit tests in `src/artifacts.rs`: no settings is `Off`, which refuses every call with "no artifact store configured"; `Debug` shows no credential; a directory store is built (the root and its parents are made) and keeps, reads and removes a file; a root that is a file stops startup naming `artifacts.fs.root`; a bucket store is built with no connection (nobody listens on its endpoint) and shows no credential in any error; and, in a build without a store's feature, building it is refused naming the feature. Unit tests in `src/config/file.rs`: no section is no store; a directory store reaches the `Config` with its root resolved against the file's directory and `--print-config` shows the key as written; a bucket store arrives with its credentials resolved, in no `Debug` and not in what `--print-config` prints; missing credential variables are 78 naming each variable; a build without a store's feature refuses it (78, naming the feature); a store without its section is refused by every build.
* Uploads ([ADR 0058](../../../docs/decisions/0058-large-files-go-up-through-a-presigned-url-the-orchestrator-gives-the-agent.md)). Unit tests in `src/artifacts.rs`: a bucket with a `publicEndpoint` presigns through the enum and one without does not (`a_bucket_with_a_public_endpoint_presigns_through_the_enum_and_one_without_does_not`), no store cannot presign (`no_store_cannot_presign`), a directory store reads a prefix and cannot presign (`a_directory_store_reads_a_prefix_and_cannot_presign`). In `src/config/file.rs`: `uploads_reach_the_application_with_the_thread_tools_keys` (the limits and the lifetime arrive as `UploadSettings` beside the thread-tools key, and the tool is mounted) and `an_upload_without_what_it_rides_on_is_78_naming_the_key` (no public endpoint, no thread-tools key or no surface is exit 78 naming the key).
* Downloads (ADR 0058 A1). In `src/config/file.rs`: `downloads_reach_the_application_as_a_mode_and_stream_unless_asked` (no key and a public endpoint alone stream; `redirect` has the default lifetime and then the owner's; a redirect without a public endpoint is refused naming the key) and `a_lifetime_the_application_refuses_is_a_startup_error_and_never_a_quiet_stream` (0, 1, 29, 3601 and `u64::MAX` seconds are a `ConfigError::Document` naming `artifacts.s3.presignTtlSecs`, which exits 78; 30, 300 and 3600 are a `Redirect`; `stream` ignores the lifetime). In `src/artifacts.rs`: the enum forwards `presign_get` to the bucket (a URL at the public host with the signed `response-content-disposition`, shown by no `Debug`), and a bucket with no public endpoint, no store and a directory say `Unsupported`; a redirect logs one warning that names the web's `connect-src` and `img-src`, `nosniff`, the sandboxing `Content-Security-Policy` and CORS, and a stream logs nothing.
* `src/config/file.rs` tests also pin `toolServers` (ADR 0024): the public part reaches `AppConfig` (a name trimmed, the icon, the allow-list, the agents, the timeout) with no URL, credential or icon in any `Debug`; the servers also reach the relay's part of the configuration as `ToolServerEndpoint`s, in the order of the file, with the URL, the timeout and the credentials resolved and in no `Debug`; no key is nothing attachable; an `agents` id the agents file lacks is refused naming `toolServers[i].agents[j]`; a credential at an `http://` URL is a note that names the server and nothing else. `tests/smoke.rs` exits 78 for a list of mistakes, with no value on stderr, and `--print-config` shows the references and never a credential. `the_binary_relays_an_attached_servers_tool_with_the_configured_bearer` runs the real process on a configuration file that lists a web search with a bearer: a fake agent that lists `thread-tools/v1` calls the relayed tool with its grant, a real MCP server sees the bearer, the call is one step with the server's icon, and neither the bearer, the grant's token nor the key is in the thread or the log.
* `artifacts migrate` (ADR 0058 A5.4). Unit tests in `src/migrate.rs`: no command is the service and its flags are what they were; the command reads `--from`, `--to`, `--fs-root`, `--dry-run` and `--allow-empty` (an empty directory is refused by default); `--config` before or after the command; every other form is a usage error with exit 2 (each required flag missing, `--from s3`, `--to fs`, an unknown value, `artifacts` alone, `migrate` alone, an unknown flag), the possible values in the message; `--help` for the command and the service's help listing it; the exit code of a report (0 for a complete one and a dry run, 66 for a directory with no file unless `--allow-empty` (a dry run too), and 65 for a link even then, 65 for any file that is damaged or cannot be migrated whatever else failed, 69 for the bucket alone and for files left untried) and the one-line JSON summary (every field, each failure by key, kind and reason; an empty report and an allowed one; an unreadable entry by path and reason; a long list of ignored entries counted whole and listed in part). `src/config/file.rs`: the store is built from a file whose database and other secrets cannot be read (and the whole file cannot be loaded), with no public endpoint; a credential that does not resolve is named and nothing else is; a directory store is not a target; a file wrong in shape is refused whole; no file, and a file that cannot be read, are configuration errors that say how to give one. `tests/smoke.rs` (the executable): a command that is not one, and `--help`, exit 2 with nothing on stdout; the flags of the service and `--print-config` are refused, not ignored; `--config` and `--log-format` before the command work (clap also names the group `Args` of the derive, which a first version took for a flag), a variable of the service in the environment is tolerated and `--role` beside `--config` is refused naming `--role` alone; a directory with no file (bare, an empty `threads`) is 66 with `empty: true`, `complete: false` and the message, a dry run too, and `--allow-empty` makes it 0; a linked thread directory is 65 by path, with or without `--allow-empty`; no file is 78; a directory store is 78 naming `artifacts.store`; a missing credential is 78 naming it and nothing about the database or the agents; a directory that cannot be read is 66 and nothing is made; **an unreachable bucket** stops after five files with exit 69 and a report with `notAttempted: 4`, no credential anywhere; **against a real S3 server** (`ORCH_TEST_S3_URL`, skipped without it): a dry run puts nothing, a run puts six files, a second run skips six, a file whose bytes are not its key's is named in the report and is exit 65 while the other five are skipped, the report is the only line of stdout, the logs are on stderr and hold no credential, and the directory is never written. A build without the two store features answers the command with 78 naming them.
* `tests/smoke.rs`: the built executable as a process. **The address**: a test asks the binary for `LISTEN_ADDR=127.0.0.1:0` and reads the address it bound from the `orchestrator listening` line of its log (`tests/support/mod.rs`, shared with `tests/local.rs`: the parser of the line, `listening` and `bound`, which wait for it and fail with the log if the process exits first), so nothing else is answering where a test asks `/readyz` (a port picked by binding `:0` and dropping the listener can be handed to two tests running at once, and one binary then fails to listen while the other answers for it); the three tests that must name their own address to the binary before it starts (`THREAD_TOOLS_URL` is where an agent calls back) choose a port and start again on another when the binary exits 71 for it (`a_chosen_port_that_is_taken_is_chosen_again`, which asserts at least two starts, since the port chosen next may be taken too), and the reading of the line is `the_address_the_binary_listens_on_is_read_from_its_log_in_both_formats`. The configuration file: a file with many mistakes lists every one on stderr and exits 78 with no value in any line; a syntax error and a missing file are 78; `--print-config` prints the merged configuration with references and never a value (and the variable that won on stderr), lists errors with exit 78, and **runs on `dev/orchestrator.yaml` and `dev/orchestrator.live.yaml`**, each beside its agents file, as a control plane and as a worker that is not given the routes' secrets; a variable over the file is a `WARN` naming the variable and the key and a process override an `INFO`, before anything connects; without a file, one warning. With a database and a linkset server of its own, `the_platforms_agents_are_served_with_no_agent_file_and_leave_when_the_registry_goes_down`: no `AGENTS_FILE`, `AGENT_REGISTRY_URL` naming the registry; `/api/agents` lists its agent (`source: registry`, its tags; the item says `"audience": ["*"]`, because an item with none is for administrators only, ADR 0045), `/api/registry` says both sources are `ok`, a thread runs on that agent and the agent receives `AGENT_REGISTRY_AGENT_TOKEN`, then with the registry down the list is empty, `/api/registry` says `unavailable` with its detail, a run on the agent is a 503, and the list is back when the registry is; no secret in the log. Without the feature, a registry URL exits 78 naming `registry-platform`. Without the feature, `transport: local` exits 78 naming `agent-local`. The artifact store: `--print-config` prints the section with references and no credential; a bucket without a bucket name, a directory store without its section and a `maxFileBytes` of 0 are 78 before anything connects; with a database, a root that is a file stops the process with 78 naming `artifacts.fs.root` and a root that is not there yet is made (under the file's directory) and the process serves and exits 0 on SIGTERM; without `artifacts-fs`, `store: fs` exits 78 naming the feature. Configuration-error
  tests always run (including a gate this build cannot run (the verifier with no agent to ask), in the environment and in `AGENTS_FILE`: exit 78; the unreachable-database one waits out the store's 30 s
  connect timeout, sqlx's `acquire_timeout` kept). The CLI tests spawn the executable: `--help`, each variable
  read from the environment alone, a flag over its variable, a usage error, the removed
  `chat-api` (`the_removed_chat_api_surface_is_a_config_error_pointing_to_agui`: from the variable,
  beside `agui`, from the flag, and the flag over a valid variable: exit 78, the log says it was
  removed on 2026-09-30 and points to AG-UI, nothing connects first), and the default serving `agui`
  and the resource API only (the AG-UI route answers 400 to `{}` and 401 without identity; the
  four removed legacy routes answer 404, or 405 for `POST /api/threads`, while the thread list, an
  unknown thread and cancel answer as resources). With a database: a gate that requires the verifier (`ORCH_GATE`,
  `ORCH_VERIFIER`, `ORCH_VERIFIER_TIMEOUT_SECS`) through two fake agents, the verifier finding something once
  (one run, the verifier a subagent of its own, two verifications in contexts of their own, its own credentials);
  `/healthz`, `/readyz`, 401 without
  identity, a thread run and completed over AG-UI (the default surface) through a fake agent with the bearer from
  `tokenEnv`, JSON logs, a clean exit on SIGTERM, and two processes on one
  database with a SIGKILL mid-task. The MCP surface (`mcp_without_its_tokens_or_hosts_is_a_config_error`: each missing piece is
  exit 78 naming it, before anything connects, with no token in the log; `mcp_is_mounted_by_its_name_and_a_token_lists_the_tools`:
  the process mounted with `ORCH_SURFACES=agui,mcp` answers 401 with the challenge without or with a wrong token, `tools/list` (six tools) and
  `list_agents` with the token, 403 for a `Host` that is not listed; `mcp_is_not_there_unless_it_is_named`: 404). The thread-tools surface (`the_thread_tools_surface_fails_closed_and_never_prints_its_key`: named with no key, with a key and no URL, with a short key or a bad URL, in `all` and in a `worker`, is exit 78 naming the variable before anything connects and never prints the key; `the_thread_tools_endpoint_is_mounted_by_its_name_and_a_minted_token_opens_it`: the process mounted with `ORCH_SURFACES=agui,thread-tools` refuses no token, a token that is not one, a token for a thread nobody created and a token for another agent with the same `401`, and a token minted with the configured key for the thread a run created lists `get_ui_catalog` and `turn_output`, with the key never in the log; `thread_tools_is_not_there_unless_it_is_named`: not mounted, with the key and URL set; `an_agent_that_lists_the_extension_calls_the_binary_back_with_the_grant_it_was_given`: the whole loop through the real binary, whose A2A adapter mints the grant for a fake agent that lists `thread-tools/v1`, the agent calls the binary's own endpoint back with it and reports the catalog the run's screen sent, and neither the token nor the key is in the thread or the log). The roles: `--role worker` (over a
  nonsense `ORCH_ROLE`) serves `/healthz` and `/readyz` answers 404 on
  `/api/...` and `/metrics` with role and instance on every log line; a `control-plane` process serves the API but the thread stays
  `queued` and the agent is never called until a worker process starts (its `/metrics` shows one
  due row meanwhile), then it completes and the backlog reads zero; a due timer row that a control plane alone leaves pending and a worker process applies (`INBOX_POLL_SECS=1`); one control plane and two workers, where the worker that holds
  the delegation is SIGKILLed and the other finishes it (message delivered once,
  events once each); a worker stopped on SIGTERM within its grace hands a running
  task over at once.
* `userToolServers` (ADR 0046, slices 4a and 4c). Unit tests in `src/config/file.rs`; **the slice 4c review adds**: `the_reserved_paths_cover_what_the_edges_and_the_web_serve` (the paths the chart's, the dev stack's and the web image's Caddyfiles route, the pages and files of `web/src/app` and `web/public`, are all in `CLIENT_METADATA_RESERVED_PATHS`, so a route the edge or the web gains fails here until the list names it), the file takes the redirects the port takes **at the path the router serves** and no other (`the_file_takes_exactly_the_redirects_the_port_takes_at_the_served_path`, `a_callback_at_another_path_names_the_path_that_is_served`), and `callback_redirect` in `src/user_tools.rs` refuses any other path again where the redirect URI is built (`the_redirect_is_built_only_for_the_path_the_router_serves`). **Slice 4c adds**: the callback is the one the file names or the public URL and the path, as the `RedirectUri` the broker is given and `AppConfig::user_tool_redirect`, and the path agrees with the API's; **the file takes exactly the redirects `RedirectUri` takes** outside production (a sweep of 29 addresses: ports, query, fragment, user information, `localhost`, other loopback addresses, other schemes, empty); the document is made where credentials are kept, the file names its URL and the callback is known (`client_id`, `client_name` and `redirect_uris` as the draft asks), and not where no credentials are kept; the reserved paths of the file and of the route are one list. Earlier: a file without the section, or with it off (even with lists, an `allowHttp` and a `secrets` section), builds nothing (`Config.user_tools` is `None`); enabled without `secrets` has the default egress policy (`https` only, every public host) and no keyring; the lists and `allowHttp` become the policy (an allowed `http` host is taken, `deny` wins, a host the allow list does not name is `NotAllowed`); enabled with `secrets` reads the two keys into a ring (`k2` current) and prints no part of a key in the whole `Config`'s `Debug`; a key that is not a key is named whether the feature is on or off; a deployment server with the id `u-…` is a startup error only when enabled; and **the configuration and the egress guard agree** on fifty-odd host patterns, among them the first and the last byte of the longest label (63) and name (253) (the file's rule is written in `orch-config`, the policy's in `orch-ports`; a pattern one accepts and the other refuses would pass the check and fail at startup, or the reverse). Unit tests in `src/user_tools/tests.rs` (database): the feature off builds the refusing bundle on a pool that has not connected and **opens none** (`pool.size() == 0`), every port refuses naming `userToolServers.enabled`; enabled without `secrets` is `WithoutCredentials` (a definition is inserted and read back through the bundle, the broker refuses a token without echoing it, and **`user_secrets` is not made**); enabled with `secrets` is `Full` (a bearer token is stored through the real broker, comes back as a lease, is not in the sealed row, and the sealed store the broker holds, shown by the test's `assemble`, answers while both connections of the thread store's pool are held); **a deployment that lost its `secrets` section** logs how many definitions hold a credential (two, over two owners, and no owner, id, reference or URL in the line), once, a person can still delete one (the definition goes and the broker is not asked), and the count is not taken when the feature is off or a sealed store is there; a count that fails is a warning and not a stop; **the roles**: only `all` and `control-plane` are given the settings, a worker builds the refusing bundle and opens no connection (the database is not there and it is not told), says once why, and the roles that serve routes migrate `user_secrets` while the worker leaves it unmade; a metadata URL the broker refuses is exit 78 and a secret store whose database is down is exit 69 with the URL not echoed and one whose database refuses its migrations (a read-only session standing for a missing privilege) is exit 1. `tests/smoke.rs`, the binary as a process: with the section absent, with `secrets` alone and with `enabled: false` the process is ready, says nothing of the feature and **never creates `user_secrets`** (the proof that off builds nothing), while `user_tool_servers` is made by the migrations like every table; enabled with `secrets` it creates `user_secrets`, is ready, logs "kept sealed in Postgres" with the key ids and no part of a key; enabled without `secrets` it is ready, makes no secret store, warns that only `none` servers can be added and, with `allowHttp`, that a credential may travel in the clear; a `u-` tool server id with the feature on is exit 78 naming `toolServers[0].id`, before anything connects; **a `worker` with the feature and the keys creates no `user_secrets` and says why, a `control-plane` of the same file creates it**. `main.rs` pins `69` for a `SecretError` that is an outage, `1` for one the database refused and for a corrupt one.
* `secrets rewrap` (ADR 0046, slice 3). Unit tests in `src/secrets.rs`: the command reads no flag of its own (`--dry-run` and `--all` are usage errors); `secrets` alone and `secrets unseal` are usage errors with exit 2; `--config` and `--log-format` before or after the command; `--help` says what it does and how it ends (the exit codes); the exit code of a report (0, 75 for a secret that changed under the run, 65 whatever else happened when one failed), of a database that fails (69) and of anything else (70); the one-line JSON summary names each failure by server and key and no person. `src/config/file.rs`: the configuration and `orch-secrets-pg` agree on what a key id is (one sweep of ids through both: empty, 63 to 65 characters, every ASCII character alone and after a letter, spaces, a slash, non-ASCII, a newline), so a rule written twice cannot drift; the service reads and prints the section as references and no key, a build without the feature refuses it naming the feature, a key that is not a key is refused in every build and never quoted; the keys are built from a file whose thread-tools key and model key cannot be read (and the whole file cannot be loaded), a key the Job does not have is named and nothing else is, the database is named when not given, a file with no section is refused by name, a `current` the file does not list is refused, a file wrong in shape is refused whole, no file and an unreadable file are configuration errors that say how to give one. `tests/secrets.rs` (the executable, against the database of `ORCH_TEST_DATABASE_URL`, skipped without): four secrets sealed under `k1` are re-sealed under `k2` with the exit 0 and one line of JSON, read back at their versions under `k2` alone, with no key or secret in either stream, and a second run reports four as current; an empty database gets its migrations (0, zero rewrapped); a secret under a key the file does not list is 65, named by server and key and no person, left as it was and readable when the key is put back, while the one it could open is re-sealed; a file with no section is 78 naming `secrets`; no file is 78; a key file that is missing is 78 naming the key and `current`; a database nobody listens on is 69 with no report and nothing of the address in the output; a flag of the service is 2 naming it, and so is `--print-config` with the command; the service's `--print-config` shows the section as references and no key.
* `usage` (ADR 0065, PR 2). Unit test in `src/config/file.rs`: a file with no `usage` section reaches the application as `UsageSettings::default()` (24 months, no prices); one with the section reaches it with the retention, the currency, each model's three prices and the sandbox prices read exactly into millionths (`"0.40"` is 400 000, `"0.000001"` is 1, `"1000000"` is the bound), a month priced with the table as the file says, the merged file (`--print-config`) keeping the strings; and a price with seven decimals is refused naming `usage.prices.models[0].input` and quoting nothing.
* `usage backfill` (ADR 0065). Unit tests in `src/usage.rs`: the command takes `--page` and nothing else (`--all` is a usage error), a page is 1 to 10 000 threads (100 by default; `0`, `10001`, `-1`, `many` and nothing are exit 2); `usage` alone and `usage reset` are usage errors with exit 2; `--config` and `--log-format` before or after the command; `--help` says what it does and how it ends (75 included); the service flags stay the service's; a database that fails is 69 and anything else 70; a run that skipped a locked thread is 75 and `complete: false`, one that did not is 0; the summary is one line of JSON with `skipped` and `detached`. Unit tests in `src/config/file.rs` (`database_only`): the database is read from a file whose other secrets cannot be read, an unset database is named by its key alone, a file with a wrong shape is refused whole. `tests/usage.rs` runs the binary: no file is 78 naming `ORCH_CONFIG_FILE`; an unresolved database is 78 naming `database.url` and asking for nothing else; the service's flags, `--page 0`, `--all` and `usage` alone are exit 2 with nothing on stdout; a database that cannot be reached is 69 with its user and password in no stream and no report; and, against `ORCH_TEST_DATABASE_URL`, three threads whose ledger rows were deleted are folded in by pages of two (`pages: 2`, `threads: 3`, `events: 3`, `skipped` and `detached` zero), the ledger equals what the live path wrote, and a second run reports zero threads and zero events.

| Variable | Meaning |
|---|---|
| `ORCH_TEST_DATABASE_URL` | enables the database tests; without it they print a notice and pass without running |
| `ORCH_TEST_DIRECT_DATABASE_URL` | optional; set it **only** when `ORCH_TEST_DATABASE_URL` is the address of a transaction-mode pooler in front of the database, and make it the database itself. Every test then has a database of its own (a pooler cannot carry a `search_path`), the binary is also given `DATABASE_DIRECT_URL`, and the same tests run through the pooler. CI's job `pooler` sets both |

CI runs them against a Postgres service, against the built image, and, in the job `pooler`, through a pinned PgBouncer in
transaction mode ([`orchestrator.yml`](../../../.github/workflows/orchestrator.yml)).

The database behind a pooler (issue 290), in `tests/smoke.rs`, `tests/usage.rs` and `tests/secrets.rs`: **`with_a_direct_url_the_migrations_and_the_listener_take_it_and_nothing_else_does`** starts the binary with both URLs, told apart by `application_name`, on a database of its own with an event trigger that records the session of every DDL statement: all of the history was applied by the direct session, exactly one session listens and it is the direct one, and (without a pooler, where its connections stay) the request pool is the pooled URL's. It was made to fail by migrating on the pool (the DDL sessions were the pooled one) and by starting the listener on the pool (the listening session was the pooled one). **`it_connects_to_the_direct_url_when_the_file_has_one`** (`usage backfill` and `secrets rewrap`) gives the command a `database.url` nobody listens on and a real `directUrl`: it succeeds, prints neither URL, and without the key the same file exits 69. Unit tests in `src/config.rs` and `src/config/file.rs`: the key and `DATABASE_DIRECT_URL` are optional, read like the URL, shown as a reference (`--print-config`) and never as a value, and the same text as the URL is refused naming the key; the commands' loaders (`DatabaseOnly`, `UserSecretsOnly`) carry the key and `connection_url()` is the direct one when there is one.

## See also

[`orch-app`](../../crates/app/README.md),
[`orch-api`](../../crates/api/README.md),
[`orch-e2e`](../../crates/e2e/README.md).
