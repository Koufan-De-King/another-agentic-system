---
sidebarTitle: "0041 · Helm on Kubernetes"
---

# ADR 0041 — Deployed with Helm on Kubernetes; secrets by ExternalSecret

- **Status:** accepted (2026-10-03), on the owner's answers of 2026-10-03 ("your recommendations are fine; only the
  domain shall be `agentic.servers.segning.pro`"), to the plan of the same day: a real production deployment on the
  netcup cluster, with real sign-in and the secrets kept the way the ARC runners' are. The details (what is in v0, the
  shape of the chart, the edge) are the planner's and the owner may revisit them. Numbered after ADR 0039 (nobody
  reads another person's thread) and ADR 0040 (sharing), which are in review: this ADR does not depend on their text, but
  production must not run before 0039 lands (see *Consequences*). Extends [ADR 0033](0033-the-orchestrator-is-an-oauth2-resource-server.md)
  (the edge and the sign-in, built for the dev stack, are now also a deployment) and
  [ADR 0034](0034-one-yaml-configuration-secrets-by-reference.md) (secrets are references; here is what they point at).
  Invariants 1 and 3 hold: protocols only (the chart names agents by card URL and models by one endpoint), and the
  processes are stateless (the event log is in Postgres; the one volume is the artifact store of
  [ADR 0032](0032-files-from-agents-live-in-an-artifact-store.md)). Amended (2026-10-04): the owner decided that the production gateway's address is kept in the same AWS secret, next to the model's key. A further property `model_base_url` is read, only with `model.baseUrlFromSecret: true` (off by default), by the orchestrator (a file, `baseUrl: { file }`, [ADR 0035](0035-utility-model-tasks.md)) and by the chat agent (a `secretKeyRef`), one property for both sides. It is turned on only once the pinned orchestrator image reads `{ file }` there; CI checks that by itself (`deploy.yml`). Amended (2026-10-04): the owner decided **one CNPG cluster with three databases** instead of one cluster per agent: the orchestrator keeps its cluster `another-agentic-db` and its database `orchestrator` (so its data survives), the chat agent's run store is the database `agent` and the coder's, with `sharedDatabase.coder.enabled`, the database `coder`, each owned by a CNPG managed role of its own (`spec.managed.roles`) with a `Database` object, the role's password a property of the AWS secret (`agent_db_password`, `coder_db_password`) that an ExternalSecret templates into a `kubernetes.io/basic-auth` Secret that also holds the connection `uri`. The chat agent's own cluster `another-agentic-chat-db` is no longer rendered and its data is not migrated (a few hours old; losing it is accepted); `chat.database.*` is removed. The password still passes through no Helm value. Also amended (2026-10-04): the chart can enable sharing ([ADR 0040](0040-thread-sharing-by-revocable-link.md)) with `sharing.mode` (`disabled` by default): the orchestrator's `sharing` key with its secret a `{ file }` reference to the AWS property `sharing_secret`, `thread.share` for the roles it names, and, only for `public`, the edge's carve-outs without sign-in. Details and what is unverified: `deploy/chart/README.md` ("One database cluster", "Sharing a thread"). Also amended (2026-10-04): the chart can keep oauth2-proxy's sessions in a Redis of its own release, `oauth2Proxy.sessionStore: redis` (`cookie`, the cookie store, by default: that render is unchanged). Behind the edge's `forward_auth` the cookie store loses a refresh: oauth2-proxy saves the renewed session as a `Set-Cookie` on the `/oauth2/auth` subrequest's response, Caddy passes only the `copy_headers` of a 2xx to the request and never that response to the browser, so every request after `--cookie-refresh` redeems the same refresh token again, with no lock, and a Keycloak that rotates refresh tokens, or the expiry of the first one, signs the person out. With `--session-store-type=redis` the cookie is a ticket, the session is saved in Redis under a lock on each refresh, and the ticket stays valid. The chart then renders one small Redis (tag and digest pinned like every third-party image, non-root, read-only root, probes, resources, no persistence unless `oauth2Proxy.redis.persistence.enabled`: a restart of the Redis signs everybody out, which is accepted), a NetworkPolicy that lets only oauth2-proxy reach it, and the password as the AWS property `oauth2_redis_password` read by both through the ExternalSecret pattern (the environment variable `OAUTH2_PROXY_REDIS_PASSWORD`, and for the Redis a file written in memory at startup: no password on a command line, in a ConfigMap or in a value). `_validate.tpl` refuses an unknown store and `redis` without the property's name. The property is added to AWS before the setting is turned on. Facts (*verified 2026-10-04* against oauth2-proxy v7.15.5 and Caddy v2.11.4 sources, the v7.15.5 binary, and a local Redis 7.0.15; the pod itself unverified on a cluster) and the deploy ordering: `deploy/chart/README.md` ("Sessions in Redis"). [ADR 0033](0033-the-orchestrator-is-an-oauth2-resource-server.md) does not state the session store and is not amended. Also amended (2026-10-05): the shared database serves **N coders**, not one. `sharedDatabase.coders` is a list of `{ name, secretName, passwordProperty }`, and each entry is a managed role, a `Database` and the Secret (key `uri`) that one coder's chart reads, on the same cluster, with the password a property of the AWS secret as before. The reason is the owner's: one coder per GitHub owner (`coder-vymalo`, `coder-stephane`), each its own release of adam-rs's chart with its own `github.app.owners` and its own A2A token (`agents` and `externalSecrets.agentTokens` already allow any number of agents, each with its own `tokenEnv` and AWS property), and **access by role**: a person reaches a coder only when a role they hold names it in `auth.roles[].agents`, which the orchestrator already enforces (roles are unioned, [ADR 0033](0033-the-orchestrator-is-an-oauth2-resource-server.md#4-roles-and-permissions), [`docs/api/config.md`](../api/config.md#roles-and-permissions)); the Keycloak client gets one role per coder. One Postgres still serves them all (the point of the amendment of 2026-10-04), each in a database and role of its own. A name is a Postgres identifier and a DNS label at once (lower-case letters and digits), is unique and is not `agent`, `postgres`, `template0`, `template1` or the orchestrator's database or owner; it is refused otherwise at render time. The older `sharedDatabase.coder.enabled` is kept and is the one entry named `coder` (the render of old values is byte-identical, asserted against a golden of the previous chart in `deploy/chart/tests/golden`); both keys at once are refused. Details and what is unverified: `deploy/chart/README.md` ("Several coders, one per GitHub owner"). Also amended (2026-10-05, later that day): the owner decided the coders' names and GitHub Apps. The coder `coder` is **renamed `coder-vymalo`** (same database, which keeps its entry named `coder` in `sharedDatabase.coders`; same GitHub App installation), with an alias `coder` for one release so old threads continue, and **`coder-me`** is added for the GitHub owner `stephane-segning`, replacing the `coder-stephane` of the examples above, which follow when the chart and its `tests/coders.values.yaml` change. There is **one GitHub App per coder**, each private key its own property of the AWS secret `prod/another-agentic/env` (proposed: `github_app_private_key_coder_vymalo`, which renames today's `github_app_private_key`, and `github_app_private_key_coder_me`; the token and the database password follow the existing pattern, `coder_me_a2a_token` and `coder_me_db_password`), so the single Secret `coder-github-app` of this chart's README becomes one per coder. Who may reach a coder moves from per-coder roles named in `auth.roles` to **use permissions**, Keycloak client roles `agent.use:<agent-name>` granted by composite roles, once the dashboard is built; until then the roles `coder-vymalo` and `coder-stephane` of `deploy/keycloak/` stand. Nothing in the chart or the exports is changed by this note: [ADR 0045](0045-admin-dashboard-in-the-web-and-agent-access-from-the-registry.md) (decisions 3 and 5) records it, with the platform's AD-033. Also amended (2026-10-17, issue #151): the chart can **back the database up**, `backup.enabled`, **off by default** (the render is then exactly what it was: `render-check.sh` compares the default's database and chat documents with the goldens, and the render with backups on with the default's, document by document; that the whole default render is byte-identical to `origin/main`'s was checked by hand on 2026-10-17). The mechanism is the barman-cloud plugin of CloudNativePG, since the in-tree `barmanObjectStore` is deprecated from 1.26: the one Cluster gains `spec.plugins` naming an `ObjectStore` of its own name, which archives the WAL to an S3 bucket (AWS, or a server given an `endpoint`) as it is written, and a `ScheduledBackup` (`method: plugin`, a cron of **six fields, seconds first**, daily at 03:17 UTC by default, one at once) takes the base backups; the objects are in `templates/cnpg-backup.yaml`. The credentials are the Secret `<fullname>-db-backup`, an ExternalSecret over **two new properties of the AWS secret**, `backup_s3_access_key_id` and `backup_s3_secret_access_key`, that are not the artifacts' (the render is refused if they are: the orchestrator's pod reads those, and these can delete the backups), in a file of its own so that turning backups on restarts no pod; no value is in the chart. **Retention is a recovery window of at most 28 days, 28 by default** (`28d` or `4w`): `_validate.tpl` refuses more, the unit `m` and 0, because [ADR 0040](0040-thread-sharing-by-revocable-link.md) ("the retention is stated to testers") and [ADR 0043](0043-deleting-a-thread-erases-it.md) (decision 7: backups keep a deleted thread until they expire) rest on that number. The plugin keeps the newest backup older than the window as well and deletes an obsolete backup after the next backup completes, so with a daily backup a window of W days keeps data about W+1 days and up to W+2 (*unverified* in a cluster): a ceiling of 30 would have kept it 31 or 32 days and broken the sentence testers are given, so the ceiling is 28, and a deleted thread leaves the bucket after about 29 days, within about 30. [`docs/tester-note.md`](https://github.com/vymalo/another-agentic-system/blob/main/docs/tester-note.md) says it to testers, as a **draft for the owner**. A restore is into a **new** cluster, never in place: `deploy/chart/examples/restore-cluster.yaml` tries it beside the running one. To replace a lost cluster the restored one keeps the cluster's name and archives under a **new server name**, the optional value `backup.serverName` (rendered as `parameters.serverName` of the Cluster's plugin entry, only when set; *verified 2026-10-17* as a parameter the plugin reads), because CloudNativePG refuses to archive into a path that already holds another server's files (`Expected empty archive`); `deploy/chart/examples/restore-cutover.yaml` and the steps by hand, none of which has run, are in `deploy/chart/README.md` ("Replace a lost cluster"). The plugin sweeps per server name, so the old server's files then stop expiring and are to be deleted by hand. The key of the stored secrets ([ADR 0046](0046-people-add-their-own-mcp-servers-secrets-in-a-credential-broker.md)) is in the AWS secret and not in the database, so a restored database needs it too. CI validates the new objects and the restore example against CRD schemas vendored from the same catalog commit as the others. Facts *verified 2026-10-17* by reading the plugin's docs and API (`raw.githubusercontent.com/cloudnative-pg/plugin-barman-cloud/main/web/docs/{intro,usage,concepts,retention,object_stores}.md`, `api/v1/objectstore_types.go`), CloudNativePG's (`cloudnative-pg/cloudnative-pg/main/docs/src/{backup,recovery}.md`, `api/v1/cluster_types.go`) and the tagged sources (plugin v0.15.1, barman-cloud v0.6.0, from the Go module proxy), with the other sources and the full list in `deploy/chart/README.md` ("Backups"). **Nothing of it has run on a cluster**: the plugin and cert-manager on netcup, the rollout of the database pod when the Cluster gains the plugin (one instance: a short outage), a backup, the WAL in the bucket and a restore are *unverified* until the owner does the restore on netcup, which is the proof this change does not have. Also amended (2026-10-17, later that day, issue #151, second change): a kind end-to-end, `.github/workflows/backup-e2e.yml` with `deploy/chart/tests/backup-e2e/` (required by nothing), applies the chart's own database objects with cert-manager, the CloudNativePG operator, the barman-cloud plugin (each pinned by version and SHA-256) and a RustFS, seeds the orchestrator's schema and two threads (one before a base backup, one only in the WAL), and applies `examples/restore-cluster.yaml` as written, expecting both threads back and no new server folder in the bucket; it **passed in CI** (run 39008626108 at `0e017d3`, *verified 2026-10-17* in its log; its first run, 39008071299, had already backed up and restored, and failed on a wrong check of `ContinuousArchiving` on the restored cluster, which CloudNativePG sets True after any `wal-archive` run that does not fail, even one with nothing to archive), and netcup's restore stays the owner's proof (`deploy/chart/README.md`, "The end-to-end on kind").

- **Amended (2026-11-28):** the database may be external. `database.external.enabled` renders no CloudNativePG `Cluster`, `Database`, role or `Pooler`, and the orchestrator reads its connection string from a Secret the deployer names (`database.external.existingSecret`, key `uri`), mounted at the same file. Reason: the owner's deployment keeps every service's database in one shared PostgreSQL cluster of its GitOps repository (*"even the orchestrator and chat should use the single same cnpg cluster"*, 2026-11-28; the data is disposable). Off by default, byte for byte the same render. The pooler, the backups, the chat and browser agents and the shared coder databases are refused with it, because each needs the cluster of the release. Proven on renders only.
- **Amended (2026-11-29, ANR-810):** the orchestrator pod's identity, with the provisioner on only. The pod still never automounts the API token and the default render does not change (no service account, no `serviceAccountName`, no extra volume). With `orchestrator.provisioner.url` set it runs as its own service account. The name is `orchestrator.provisioner.serviceAccount.name` (default `orchestrator`), and the chart makes it unless `create: false`. This lets OpenBao's Kubernetes auth role bind `<namespace>/<name>`. The pod also mounts one projected token for `orchestrator.provisioner.token.audience` (default `openbao`), which the chart names as `credentials.serviceAccountTokenFile`. A projected token is narrower than the automounted one (one audience, a short life), and [ADR 0110](0110-the-orchestrator-presents-its-workload-certificate-to-the-platform.md) reads it at each login. `orchestrator.provisioner.caBundles` mounts the PEM files that `credentials.caFile` and `serverCaFile` name, from a ConfigMap or a Secret. Also, `_validate.tpl` refuses a configured CA file with no mount (and a mount nothing names). Reason: an audit of the chart at `2d8e551` found the orchestrator could neither log in to OpenBao nor check the platform's certificate. Proven on renders only; OpenBao's role and the CA objects are the deployer's. The injector's model token, when on, is then the token of that service account.

## Context

The owner, 2026-10-03: "real prod (External secrets, ...) and clean (GitHub App, ...) deployment, and inviting some users to
test and ensure RBAC works, messages are split per user". Until now the system runs only in `compose.yaml`, on dummy
secrets, behind a mock issuer. Facts the decision stands on:

- **home-os** (*verified 2026-10-03* by reading its clone at `18acd3f`): "the ARC runners' mechanism" is External Secrets
  Operator, `ExternalSecret`s of `external-secrets.io/v1` on the `ClusterSecretStore` **`ssegning-aws`** (AWS Secrets
  Manager, `eu-central-1`), one remote key per AWS secret and a `property` per value
  (`charts/cd/templates/arc-runner-pools.yaml`). An application's chart lives **in the application's repository** and Argo CD
  tracks `HEAD` there, because home-os `main` is PR-only and no CI can write an image tag into it (`ssegning-com`, `vaam`:
  `deploy/chart`, CI bumps `image.tag` on green `main`). Traefik on netcup is a DaemonSet with host ports 80 and 443, its
  Gateway API provider is off, so a route is an `Ingress`; `cert-cloudflare` is a DNS-01 `ClusterIssuer`; CloudNativePG and
  Longhorn run there.
- **adam-rs** (*verified 2026-10-03*, `origin/main` at `3f109df`): the coder has its own chart, `deploy/coder`, written for the
  namespace `another-agentic-system`, with a CNPG database, an `ExternalSecret` on the same store, `github.auth: app` and a
  tag bump on green `main`. This ADR copies its patterns and does not deploy the coder.
- **This repository** (*verified 2026-10-03*): the images `ghcr.io/vymalo/another-agentic-system/{orchestrator,web}` are
  pushed from `main` as `sha-<7>` and `latest` and pull anonymously (the registry's token API, HTTP 200); the repository is
  public, so Argo CD needs no credential. The published web image was built **without** `NEXT_PUBLIC_SIGN_IN_PATH`, which
  Next inlines at build time: in a deployment a 401 would be an error line, not a redirect to sign in.
- **Keycloak**: realm `vymalo` at `https://auth.verif.fyi/realms/vymalo` on the `home-remote` cluster, with no client
  declared in git. The operator's `KeycloakRealmImport` only creates a realm and does not update one (*verified 2026-10-03*,
  <https://www.keycloak.org/operator/realm-import>), so the client is made by hand.

## Decision

**1. A Helm chart in this repository, `deploy/chart`, Argo CD in home-os.** The chart is read from git (not published as an
OCI chart): Argo CD tracks this repository's `HEAD` at `deploy/chart`, the Application and its values (`host`,
`auth.issuer`, the model) are declared in home-os, and CI writes the image tags into `deploy/chart/values.yaml` after each
image is pushed. The coder stays in adam-rs's chart and is named here only by its card URL.

```mermaid
sequenceDiagram
  accTitle: Interaction: deployed with Helm on Kubernetes
  accDescr: A sequence diagram, between Pull request, CI (Orchestrator, Web, Deploy), ghcr.io, main (deploy/chart/values.yaml), Argo CD (home-os, netcup-k8s), External Secrets + AWS SM, Pods.
  participant PR as Pull request
  participant CI as CI (Orchestrator, Web, Deploy)
  participant GHCR as ghcr.io
  participant Git as main (deploy/chart/values.yaml)
  participant Argo as Argo CD (home-os, netcup-k8s)
  participant ESO as External Secrets + AWS SM
  participant K as Pods
  PR->>CI: helm lint, kubeconform, render-check, print-config, tag-bump dry run
  CI-->>PR: green
  PR->>Git: merge
  Git->>CI: build the image, test it
  CI->>GHCR: push sha-<7>
  CI->>Git: chore(deploy): bump <component> to sha-<7>
  Argo->>Git: HEAD changed: render deploy/chart with the Application's values
  Argo->>K: apply (Deployments, Ingress, ExternalSecrets, CNPG Clusters)
  ESO->>K: Secrets from AWS SM prod/another-agentic/env
  K-->>Argo: Healthy (readyz 200 once Keycloak's keys are fetched)
```

```mermaid
stateDiagram-v2
  accTitle: Lifecycle: deployed with Helm on Kubernetes
  [*] --> Built: main builds an image
  Built --> Pushed: the smoke test passed
  Pushed --> Bumped: values.yaml names sha-7 (a no-op if it already does)
  Bumped --> Synced: Argo CD applies the render
  Synced --> Healthy: probes pass, /readyz 200
  Synced --> Degraded: a probe or a start-up check fails (a refused configuration exits 78)
  Degraded --> Synced: the next bump or a fix
  Healthy --> Bumped: a newer image
```

**2. What v0 deploys** (one namespace, `another-agentic-system`): the orchestrator as **one process, role `all`**, one replica,
`Recreate`, its files in a directory store on a ReadWriteOnce volume; the web; **oauth2-proxy** (provider
`keycloak-oidc`) and a **Caddy edge** on one origin (the Caddyfile of `dev/Caddyfile`, which was verified on containers in
ADR 0033 S16, with the changes a deployment needs); a Traefik `Ingress` with a `cert-manager` issuer named by a value
(`cert-cloudflare`); a CloudNativePG `Cluster`; the **chat** agent (`adam-agent` over a folder rendered into a
ConfigMap, with its own `Cluster`). Surfaces are `agui` and `thread-tools`: no `/mcp`, no webhooks. The edge answers
`/thread-tools/*` with 404, because the agents reach it inside the cluster; the pods' probes use `/healthz` and `/readyz`.
Not in v0 and why: [`deploy/chart/README.md`](../../deploy/chart/README.md#not-in-v0).

**3. The chart cannot render a development deployment.** `server.environment: production`, `auth.mode: jwt` and
`defaultRole: null` are written in the template, not values. `host` and `auth.issuer` have no default, and
`templates/_validate.tpl` refuses: a missing or malformed host or issuer (an `http://` issuer, a trailing slash), a role
whose `scope` is `any` (nobody reads or acts on another person's thread), a surface the edge does not route, a first-party
image whose tag is not `sha-<7 hex>`, a third-party image without a digest, an agent whose bearer has no AWS property, and a
chat agent without a model. The model is a value: the chart names none.

**4. Secrets come from AWS Secrets Manager through External Secrets, one AWS secret for this deployment.**
`ExternalSecret`s on `ClusterSecretStore` `ssegning-aws`, remote key **`prod/another-agentic/env`** (a new secret, its own
blast radius and rotation, rather than more properties on `prod/meta/test-app`), one JSON property per value. Each consumer
gets a Kubernetes Secret of its own with only what it reads: the orchestrator (`thread_tools_secret`, `model_api_key`, one
bearer per agent), oauth2-proxy (`oauth2_client_secret`, `oauth2_cookie_secret`), the chat agent (its bearer and the
model's key). A secret reaches the orchestrator as a **file** (`{ file: }`, mode `0440` with an `fsGroup`) or an
environment variable (an agent's bearer: the agents file has only `tokenEnv`), the database URL as the file `uri` of
CNPG's `<cluster>-app` Secret (the chat agent's and the coder's, since the amendment of 2026-10-04, the key `uri` of a Secret that an
ExternalSecret templates from the role's password), so no password passes through Helm. The bearer of an agent is **one AWS property** read by
both sides (the orchestrator and the agent's own chart), so the two cannot differ. Nothing secret is in the chart, its
values or its render: `tests/render-check.sh` asserts no `Secret`, no token-looking string, no literal value on a
secret-named variable and a reference where the configuration has a secret key. The Keycloak client id is a value (it is
the `aud` of the tokens and in oauth2-proxy's role flag), not a secret; its secret is the AWS property.
The pods read their secrets once, at startup (ADR 0034): the pod template carries a checksum of the rendered
ExternalSecret, which changes when its shape does and **not** when a value does, so a rotation is a
`kubectl rollout restart`, documented.

**5. Images are pinned.** First-party images by the commit that built them (`sha-<7>`, bumped by a job at the end of
`orchestrator.yml` and `web.yml` on `main`, after the image is pushed; the pattern of adam-rs's `coder.yml`); third-party
images (oauth2-proxy, Caddy, the adam image of the chat agent) by tag **and** digest, as `compose.yaml` pins them. Never
`latest`. **`web.yml` now builds the pushed image with `NEXT_PUBLIC_SIGN_IN_PATH=/oauth2/start`.**

**6. The Keycloak side is made by hand and kept as exports without secrets**, [`deploy/keycloak/`](../../deploy/keycloak/README.md):
the confidential client `another-agentic` (standard flow, PKCE `S256`, no direct grants, a 15-minute access token) with
an audience mapper and a flat claim `agentic_roles` of its client roles; the roles `user` and `admin`; the groups
`agentic-testers` and `agentic-admins`; and a public `another-agentic-cli` client for the device grant. A person is invited
by being added to a group with **Email verified on**.

**7. CI.** The `Deploy` workflow runs `helm lint`, `helm template` and `kubeconform` (core kinds against the Kubernetes
schemas, the CNPG `Cluster` and the `ExternalSecret` against pinned CRD schemas copied from adam-rs, and the CNPG `Database` from the same catalog commit), `render-check.sh`
(more than a hundred assertions, the refusals included), the rendered configuration read by **the orchestrator image the chart
deploys** (`orchestrator --print-config`: no connection, dummy secrets), `shellcheck`, the bump script's tests, the Keycloak
exports checked for a secret, and a dry run of the bumps on pull requests.

## Consequences

- A person can be invited by a group membership, and what they may do is the orchestrator's decision on a token it
  validates itself; the edge only decides who gets a session.
- **Production must not run before ADR 0039 lands.** The chart already refuses `scope: any` in `auth.roles`, and renders
  `scope: own` for `admin`, so the administrators' listing (`?owner=*`) and reading another person's thread are refused
  (*unverified*: read from [`config.md`](../api/config.md#roles-and-permissions), where the `admin` permission "also takes
  `thread.read` of scope `any`"; the orchestrator of `sha-d44f285` was not run with these roles). Once 0039 removes the
  key the validation is redundant and stays as a second wall.
- One more small pod, the edge, instead of Traefik middlewares. The wiring is the verified one (the request buffering that
  fixed a streaming bug, the replaced `Authorization`); a Traefik-native edge is a possible simplification once its
  behaviour on those two points is verified.
- An orchestrator upgrade is a restart of a pod that holds open streams: they end and the web reconnects with
  `Last-Event-ID`. One replica means a short gap while it restarts (`Recreate`).
- The chart is the only place a deployment's shape is written. The ARC mechanism is mirrored and not shared: the AWS
  secret is new, so the owner creates it before the first sync.
- Backups, S3 for artifacts, a split into roles, metrics, the share routes of the edge and the MCP and webhook
  surfaces are later PRs. (Amended 2026-10-17: the backups are built, off by default and unproven on a cluster; see the amendment in
  *Status*.)

## Verified and unverified

*Verified 2026-10-03:* the home-os and adam-rs facts above (their clones); the registry digests of oauth2-proxy
`v7.15.5-alpine` (quay.io registry API) and Caddy `2.11.4-alpine` (Docker Hub and `mirror.gcr.io` agree); the anonymous pull
of the orchestrator and web images and their newest tags (`sha-d44f285`, `sha-3165508`, equal to `latest`); every flag the chart
gives oauth2-proxy exists in `--help` of the pinned image, which runs as 65532, read-only, with no capability; the rendered
Caddyfile passes `caddy validate`, and the pinned Caddy serves it as 65532 with a read-only root, dropped capabilities and
`no-new-privileges` only with `NET_BIND_SERVICE` added (without it `exec /usr/bin/caddy: operation not permitted`);
`orchestrator --print-config` accepts the rendered configuration (a local debug binary; CI reads it with the deployed image) and refuses
an agent whose gate requires `ci`; `kubeconform` finds the 25 rendered resources valid.

*Unverified (the owner or the first sync shows it):* that netcup serves a public port 443 at all (no public host has
ever been served from it, plan risk R1); that `cert-cloudflare`'s token can edit the zone `segning.pro`; that the Keycloak
JSON imports as written (the shape follows Keycloak's realm export, no Keycloak was run) and that oauth2-proxy's
`keycloak-oidc` refresh re-issues an ID token it then forwards; that the `web` and `chat` images run with the
security context the chart sets (`web` has a read-only root; the chat agent's root is writable); that CNPG's `uri` key
is what the pods read; the sizes in the values (starting points); that `main` accepts the bump's push from
`github-actions` in this repository; that Traefik's `X-Forwarded-*` reach Caddy as the `trusted_proxies` line assumes.

## Alternatives rejected

- **A published OCI chart.** Argo CD reads the git path as `ssegning-com` does: no chart release flow, and the tag bump
  stays a one-line edit. Cost: a chart change is a git change, which is what a PR is.
- **Argo CD Image Updater.** home-os has it for other apps; the newer pattern there is a CI bump in the application's
  repository, which is what this follows.
- **A Traefik `ForwardAuth` + `errors` middleware edge** (the `redis-ha` precedent). It could replace Caddy; its handling of the
  replaced header and of request bodies on the streaming routes would be new and unverified on the path every request takes.
- **More properties on `prod/meta/test-app`.** A smaller blast radius and an independent rotation are worth one more AWS secret.
- **A plain Kubernetes `Secret` in the chart, or sealed secrets.** Not the mechanism the owner named, and a value in git.
- **Realm import by the Keycloak operator.** It does not update a realm that exists.
