# another-agentic-system chart

The orchestration layer for a real deployment, on the `netcup-k8s` cluster: the orchestrator, the chat web,
oauth2-proxy, a Caddy edge behind a Traefik `Ingress`, one CloudNativePG cluster and the `chat` agent, with every secret
read from AWS Secrets Manager by External Secrets. The decision is
[ADR 0041](../../docs/decisions/0041-deployed-with-helm-on-kubernetes-secrets-by-externalsecret.md). Argo CD (home-os)
tracks this repository's `HEAD` at `deploy/chart`; the deployment's own values are the Application's `helm.valuesObject`
([`examples/netcup.values.yaml`](examples/netcup.values.yaml)). The coder is **not** here: it is deployed by adam-rs's chart
(`deploy/coder`, release `coder`, the same namespace) and named in `agents` by its card URL.

**Installing it for the first time** on a cluster of your own: [Deploy to a Kubernetes cluster](../../docs/guides/deploy.md)
is the task, from an empty namespace to a person signed in. This page is the reference.

```mermaid
flowchart LR
  B[Browser] -->|https| T[Traefik<br/>TLS: cert-manager]
  T --> E[edge: Caddy]
  E -->|forward_auth| P[oauth2-proxy<br/>keycloak-oidc]
  P -. OIDC .-> K[(Keycloak<br/>auth.verif.fyi, realm vymalo)]
  P -. "sessions, optional<br/>oauth2Proxy.sessionStore: redis" .-> R[(Redis<br/>our pod)]
  E -->|/api, /agui<br/>Bearer ID token| O[orchestrator<br/>role all, 1 replica]
  E -->|everything else| W[web]
  O -. JWKS .-> K
  O --> PG[(CNPG<br/>another-agentic-db)]
  O -->|A2A + bearer| C[coder<br/>adam-rs chart]
  O -->|A2A + bearer| CH[chat<br/>adam-agent]
  C -->|thread tools, http| O
  O -. "MCP + bearer<br/>webSearch, optional" .-> S[websearch<br/>our pod]
  C -. MCP + bearer .-> S
  S -.-> BR[(Brave API)]
  O -. "MCP + bearer<br/>optional" .-> C7[(Context7<br/>hosted)]
  CH -->|"database agent<br/>role agent"| PG
  C -. "a database and a role per coder<br/>sharedDatabase.coders, optional" .-> PG
  CH -->|thread tools, http| O
  ES[ExternalSecrets<br/>ssegning-aws<br/>prod/another-agentic/env] -.-> O & P & CH & R
```

| Object | What |
|---|---|
| `Deployment` orchestrator | one process, `server.role: all`; **one replica, `Recreate`** (the artifact store is a directory on a ReadWriteOnce volume, [ADR 0032](../../docs/decisions/0032-files-from-agents-live-in-an-artifact-store.md)); uid 65532, read-only root; probes `/healthz`, `/readyz` (503 until the issuer's keys are fetched); restarts on a new ConfigMap |
| `ConfigMap` orchestrator | `config.yaml` and `agents.yaml`; no secret in it, only `{ file }`/`{ env }` references; `server.environment: production`, `auth.mode: jwt`, `defaultRole: null` are not values |
| `PersistentVolumeClaim` | `<fullname>-artifacts`, kept when the release goes (`helm.sh/resource-policy: keep`, Argo `Delete=false,Prune=false`); not rendered with [`orchestrator.artifacts.store: s3`](#artifacts-in-s3-and-rustfs) |
| `Deployment` web | the web's static export served by Caddy ([`web/Caddyfile`](../../web/Caddyfile): the shells of `/threads/*` and `/s/*`, the headers and the content security policy's header half), built with `NEXT_PUBLIC_SIGN_IN_PATH=/oauth2/start` ([`web.yml`](../../.github/workflows/web.yml)); not rendered with `web.enabled: false` ([the BFF-only shape](#the-bff-only-shape-the-web-and-the-edge-off)) |
| `Deployment` oauth2-proxy | `v7.15.5`, provider `keycloak-oidc`, auth_request mode, secrets from the environment; not rendered with `edge.enabled: false` |
| `Deployment` edge + `ConfigMap` | Caddy 2.11.4, [`files/Caddyfile`](files/Caddyfile), `NET_BIND_SERVICE` added to the dropped capabilities; not rendered with `edge.enabled: false` |
| `Ingress` | Traefik, host `host`, TLS from the `cert-manager` issuer `ingress.clusterIssuer`; not rendered with `edge.enabled: false` |
| `Middleware` (Traefik) | **off by default** (`ingress.rateLimit.enabled`): [a limit per client address](#a-limit-per-client-at-the-edge) on that Ingress, a `RateLimit` the Ingress names in `traefik.ingress.kubernetes.io/router.middlewares` |
| `PrometheusRule` (Prometheus Operator) | **off by default** (`alerts.enabled`): [example alert rules](#alert-rules) for running out of dispatcher slots, outbox age, pool connections and, by a second switch, the run-pod quota |
| `Cluster` (CNPG) | **one**, `another-agentic-db`: the orchestrator's database (its connection string is the `uri` key of `another-agentic-db-app`) and, beside it, [a role and a database per agent](#one-database-cluster) |
| `ObjectStore` + `ScheduledBackup` (CNPG), `ExternalSecret`, a plugin on the `Cluster` | **off by default** (`backup.enabled`): [continuous backups of that cluster to S3](#backups) by the barman-cloud plugin; a restore is a new cluster: [`examples/restore-cluster.yaml`](examples/restore-cluster.yaml) to try it, [`examples/restore-cutover.yaml`](examples/restore-cutover.yaml) to replace a lost one |
| `Database` (CNPG) ×1 | `agent`, owned by the role `agent` (the chat agent's runs); one more per coder in `sharedDatabase.coders` (or `coder`, with the older `sharedDatabase.coder.enabled`) |
| `ExternalSecret` ×4 | `ssegning-aws` / `prod/another-agentic/env`: [the properties](#the-aws-secret); the fourth makes the chat agent's database Secret, and one more each coder's (`sharedDatabase.coders`) |
| `Deployment` chat + `ConfigMap` | `adam-agent` (the adam image, entrypoint replaced) over [`files/chat/`](files/chat/) (`instructions.md`, the `subagents/` and the `modes/` a person picks from, `agent-mode/v1`), copies of `dev/agents/chat/agent/` that CI keeps equal; see [the chat agent's helpers](#the-chat-agents-helpers) |
| `Deployment` + `Service` + `ConfigMap` oauth2-redis, `ExternalSecret`, `NetworkPolicy` | **off by default** (`oauth2Proxy.sessionStore: redis`): [a small Redis for oauth2-proxy's sessions](#sessions-in-redis); uid 999, read-only root, no persistence unless asked; reached by oauth2-proxy only |
| `Deployment` + `Service` websearch, `ExternalSecret`, `NetworkPolicy` | **off by default** (`webSearch.enabled`): [our search pod](#web-search-and-context7), `dev/searxng-mcp` on Brave; uid 1000, read-only root; probes `/healthz`; a fourth ExternalSecret and a sixth NetworkPolicy when on |
| `NetworkPolicy` ×5 | ingress to each pod only from the pods that need it; egress open (the search pod's is closed: DNS and the public internet). Four with `web.enabled: false` (the web's goes), three with `edge.enabled: false` (the edge's and oauth2-proxy's go), and the orchestrator's admits `networkPolicy.bff` ([the BFF-only shape](#the-bff-only-shape-the-web-and-the-edge-off)) |
| `Ingress` + `Deployment` + `Service` + `ConfigMap` files, `NetworkPolicy` | **off by default** (`rustfs.ingress.enabled`, needs `rustfs.enabled`): [the public files host of RustFS](#the-files-host-adr-0058), a Traefik `Ingress` with TLS in front of a small Caddy proxy (the edge's image) in front of the RustFS Service; uid 65532, read-only root, TCP probes; the proxy routes the artifact keys of the bucket and nothing else; in from the ingress controller's namespace, out to DNS and RustFS |

```sh
# Needs Helm 4.3.2 (CI's version, and the only major supported since ADR 0105), nothing else. The chart needs Kubernetes 1.37 or later
# (`kubeVersion`, ADR 0105) and refuses to render without a host and an issuer.
helm lint deploy/chart -f deploy/chart/examples/netcup.values.yaml
helm template another-agentic-system deploy/chart --namespace another-agentic-system -f deploy/chart/examples/netcup.values.yaml
sh deploy/chart/tests/render-check.sh                     # the guarantees, asserted on the render and on the refusals
sh deploy/chart/tests/bump-tag-test.sh                    # the tag bump
sh deploy/chart/tests/release-pin-test.sh                 # a release pins a copy by version and digest (needs git and helm)
sh deploy/chart/tests/print-config.sh deploy/chart/examples/netcup.values.yaml bin ./orchestrator            # a local binary reads the rendered configuration
sh deploy/chart/tests/print-config.sh deploy/chart/examples/netcup.values.yaml docker ghcr.io/vymalo/another-agentic-system/orchestrator:sha-d44f285   # CI's form
```

## The AWS secret

One AWS Secrets Manager secret, **`prod/another-agentic/env`** (region `eu-central-1`, in the account behind
`ClusterSecretStore` `ssegning-aws`), a JSON object with these properties. The names are values
(`externalSecrets.properties`, `externalSecrets.agentTokens`), so a rename is a values change.

| Property | Value | Read by | How it is mounted |
|---|---|---|---|
| `thread_tools_secret` | at least 32 random bytes (`openssl rand -hex 32`) | orchestrator | Secret `another-agentic-orchestrator`, key `thread-tools-secret`, **file** `/run/secrets/orchestrator/thread-tools-secret` → `threadTools.secret: { file }` |
| `model_api_key` | the gateway's key | orchestrator (with `model.baseUrl`); chat; the browser agent; the coder's chart (`externalSecrets.properties.modelApiKey`) | orchestrator: file `/run/secrets/orchestrator/model-api-key` → `models.endpoints.default.apiKey: { file }`; chat: Secret `another-agentic-chat`, env `MODEL_API_KEY` |
| `model_base_url` | the gateway's address with its `/v1` (`https://…/v1`), **only with `model.baseUrlFromSecret: true`**: kept here next to the key and not in git ([owner decision of 2026-10-04](#the-gateways-address-from-the-aws-secret)). Not a credential, but private | orchestrator; chat | orchestrator: file `/run/secrets/orchestrator/model-base-url` → `models.endpoints.default.baseUrl: { file }`; chat: Secret `another-agentic-chat`, key and env `MODEL_BASE_URL` |
| `oauth2_client_secret` | the Keycloak client's secret (Credentials tab) | oauth2-proxy | Secret `another-agentic-oauth2-proxy`, env `OAUTH2_PROXY_CLIENT_SECRET` |
| `oauth2_cookie_secret` | 32 random bytes, 16, 24 or 32 characters (`openssl rand -hex 16`) | oauth2-proxy | the same Secret, env `OAUTH2_PROXY_COOKIE_SECRET` |
| `oauth2_redis_password` | random and URL-safe (`openssl rand -hex 32`): a quote or a backslash would break the file the Redis reads. **Only with `oauth2Proxy.sessionStore: redis`; add it before turning that on** ([deploy ordering](#sessions-in-redis)) | oauth2-proxy and its Redis (one property, so the sides cannot differ) | oauth2-proxy: Secret `another-agentic-oauth2-proxy`, env `OAUTH2_PROXY_REDIS_PASSWORD`; the Redis: Secret `another-agentic-oauth2-redis`, env `REDIS_PASSWORD` (written to a file in memory at startup: no password on a command line or in a ConfigMap) |
| `coder_a2a_token` | one token of at least 32 bytes | orchestrator; **the coder's chart** (`externalSecrets.properties.a2aBearerTokens: coder_a2a_token`, its `A2A_BEARER_TOKENS`, a list of one) | orchestrator: Secret `another-agentic-orchestrator`, key and env `CODER_A2A_TOKEN` (the agents file names it in `tokenEnv`: it has no file form) |
| `chat_a2a_token` | one token of at least 32 bytes | orchestrator; chat | orchestrator: env `CHAT_A2A_TOKEN`; chat: Secret `another-agentic-chat`, env `A2A_BEARER_TOKENS` |
| `browser_a2a_token` | one token of at least 32 bytes, **only with `browser.enabled`** | orchestrator; the browser agent; the chat (only with `browser.chatSubagent`) | orchestrator: env `BROWSER_A2A_TOKEN`; the browser: Secret `another-agentic-browser`, env `A2A_BEARER_TOKENS`; the chat: Secret `another-agentic-chat`, env `BROWSER_A2A_TOKEN` |
| `obscura_mcp_token` | at least 32 random bytes (`openssl rand -hex 32`: obscura refuses a shorter one), **only with `browser.enabled`**: the bearer of the browser's obscura sidecar | the browser pod only (the sidecar, and the agent beside it) | Secret `another-agentic-browser`, env `OBSCURA_MCP_TOKEN` of both containers |
| `artifacts_s3_access_key_id`, `artifacts_s3_secret_access_key` | the S3 credentials, **only with `orchestrator.artifacts.store: s3` or `orchestrator.artifacts.migrate.enabled`** (which reads them in a Secret of its own, also while the store is still `fs`): the keys AWS or the server gave, or, with `rustfs.enabled`, two random values (`openssl rand -hex 20`, `openssl rand -hex 32`) that become RustFS's root credentials | orchestrator; RustFS (with `rustfs.enabled`) | orchestrator: keys `artifacts-s3-access-key-id` and `artifacts-s3-secret-access-key`, **files** → `artifacts.s3.accessKeyId` and `secretAccessKey: { file }`; RustFS: Secret `another-agentic-rustfs`, env `RUSTFS_ACCESS_KEY`, `RUSTFS_SECRET_KEY` |
| `brave_api_key` | the Brave Search API's subscription token | **the search pod only**, with `webSearch.provider: brave` (not the default) | Secret `another-agentic-websearch`, env `BRAVE_API_KEY` |
| `search_mcp_token` | at least 32 random bytes (`openssl rand -hex 32`): the bearer that guards the search pod | the search pod; the orchestrator (with `toolServers.websearch`); **the chat agent** (with `webSearch.enabled`: its researcher sub-agent, [ADR 0050](../../docs/decisions/0050-the-chat-has-sub-agents.md)); **the coder's chart** (its own property: added by [vymalo/another-adam-rs#84](https://github.com/vymalo/another-adam-rs/pull/84), not merged when this was written) | the pod: Secret `another-agentic-websearch`, env `SEARCH_MCP_TOKEN`; the orchestrator: key `search-mcp-token`, **file** `/run/secrets/orchestrator/search-mcp-token` → `toolServers[websearch].bearer: { file }` |
| `context7_api_key` | Context7's API key | orchestrator, with `toolServers.context7` | key `context7-api-key`, **file** `/run/secrets/orchestrator/context7-api-key` → `toolServers[context7].bearer: { file }` |
| `agent_db_password` | the password of the database role `agent`, random and URL-safe (`openssl rand -hex 32`: it is written into a URI) | the chat agent's role and its ExternalSecret (the browser agent's runs are in the same database: [the browser agent](#the-browser-agent-adr-0057)) | Secret `another-agentic-db-agent` (`kubernetes.io/basic-auth`: `username`, `password`, `uri`): CNPG reads the role's password from it, the chat agent's `DATABASE_URL` is its key `uri` ([below](#one-database-cluster)) |
| `coder_db_password` | the same for the role `coder`, **only with `sharedDatabase.coder.enabled`** (or an entry named `coder` of `sharedDatabase.coders`) | the coder's role and its ExternalSecret | Secret `sharedDatabase.coder.secretName` (default `coder-db-uri`), the same three keys; **the coder's chart** reads its key `uri` |
| `backup_s3_access_key_id`, `backup_s3_secret_access_key` | the access key of the backup bucket's own IAM user (or of the S3-compatible server), **only with `backup.enabled`**; never the artifacts' (the chart refuses the same property names). **Add them before turning that on** ([backups](#what-the-owner-does-in-this-order)) | the plugin's sidecar in the database pod, from the Secret below (nothing of ours reads them) | Secret `another-agentic-db-backup` (its own ExternalSecret, not the orchestrator's): keys `ACCESS_KEY_ID` and `ACCESS_SECRET_KEY`, which the `ObjectStore`'s `s3Credentials` name; label `cnpg.io/reload`. **A rotated key needs no restart**: the sidecar reads the Secret at each archive, backup and retention call (*verified 2026-10-17*, [Facts](#facts-and-where-they-come-from)) |
| `<coder>_db_password`, `<coder>_a2a_token` (names are values) | **one pair per extra coder** ([several coders](#several-coders-one-per-github-owner)): the password of its database role (`sharedDatabase.coders[].passwordProperty`) and its A2A token (`externalSecrets.agentTokens`), each one random value of at least 32 bytes (`openssl rand -hex 32`) | the coder's role and ExternalSecret; the orchestrator and **that coder's chart** (`externalSecrets.properties.a2aBearerTokens`) | Secret `sharedDatabase.coders[].secretName` (default `<name>-db-uri`), the same three keys; orchestrator: Secret `another-agentic-orchestrator`, key and env the agent's `tokenEnv` |
| `sharing_secret` | at least 32 random bytes (`openssl rand -hex 32`), **never the same value as `thread_tools_secret`**, **only with `sharing.mode` other than `disabled`**: the HMAC key of the share links | orchestrator | key `sharing-secret`, **file** `/run/secrets/orchestrator/sharing-secret` → `sharing.secret: { file }` |
| `user_secrets_key` (and one more per extra key; names are values) | 32 random bytes as 64 hexadecimal characters (`openssl rand -hex 32`), **only with `orchestrator.userSecrets.enabled`**: the key that seals a person's own credentials in the orchestrator's database ([ADR 0046](../../docs/decisions/0046-people-add-their-own-mcp-servers-secrets-in-a-credential-broker.md), slice 3). **Add it before turning that on**: an ExternalSecret that asks for a property the AWS secret lacks stops the whole Secret syncing ([the key of the stored secrets](#the-key-of-the-stored-secrets-adr-0046-slice-3)). Losing every key loses every stored credential | orchestrator | key `user-secrets-key-<id>`, **file** `/run/secrets/orchestrator/user-secrets-key-<id>` → `secrets.pg.keys[].key: { file }` |
| `github_app_private_key` | the GitHub App's PEM | **the coder's chart** only (not this one) | a Secret `coder-github-app`, key `private-key.pem`, which adam-rs's chart mounts: [the coder](#the-coder) |

Not in AWS: the databases' URLs (CloudNativePG makes `<cluster>-app` Secrets), the images' pull credentials (the images
are public), Cloudflare's token (cert-manager's, `prod/meta/test-app`). Not secret, so values: the host, the issuer, the
Keycloak client **id** (`auth.clientId`), the GitHub App's id and the accounts it may act for (`owners`).

A value changes in AWS, ESO copies it within `externalSecrets.refreshInterval` (1 h), and **the pods read it once, at
startup**: after a rotation, `kubectl -n another-agentic-system rollout restart deploy/another-agentic-orchestrator
deploy/another-agentic-oauth2-proxy deploy/another-agentic-chat` (and `deploy/another-agentic-websearch` and `deploy/another-agentic-browser` when they are on, `deploy/another-agentic-oauth2-redis` and then oauth2-proxy again after a change of `oauth2_redis_password`, which signs everybody out; after a change of
`search_mcp_token`, the coder's pod too, once its chart reads it). (The pod templates carry a checksum of the rendered
ExternalSecret, which changes when its shape does, not when a value does.) Later properties, with the PRs that bring them:
`webhook_github_secret` (the CI webhook).

## Values

The deployment's own values have no default and are refused when empty. Every key is in [`values.yaml`](values.yaml),
commented; the ones that matter:

| Key | Default | What |
|---|---|---|
| `host` | **required** | the public hostname, no scheme: the Ingress, the redirect URL, `server.publicUrl` |
| `auth.issuer` | **required** | the OIDC issuer, https, no trailing slash |
| `auth.jwksUrl` | `""` | `auth.jwt.jwksUrl`: where the orchestrator reads the issuer's keys, for example the issuer's in-cluster Service (`http://<service>.<namespace>.svc.cluster.local:<port>/jwks.json`), while `auth.issuer` stays the public name every `iss` carries. Empty: discovery at `auth.issuer`, and the render has no `jwksUrl` key. **Refused:** a string that is not `https://` or `http://` to a cluster-local name |
| `auth.clientId` | `another-agentic` | the Keycloak client: oauth2-proxy's `--client-id`, the default audience, `--allowed-role=<clientId>:<allowedRole>` |
| `auth.audiences`, `userClaim`, `rolesClaim`, `allowedRole` | `[]` (= the client id), `email`, `agentic_roles`, `user` | `auth.jwt.*` of the orchestrator. Behind the deployment's own BFF, with this chart's web and edge off, `userClaim: sub` and an `orchestrator` audience ([the BFF-only shape](#the-bff-only-shape-the-web-and-the-edge-off)) |
| `auth.roles` | `user`, `admin`, both `scope: own` and both holding `thread.delete` | `auth.roles` of the orchestrator; a scope of `any` is refused. **A role you write yourself does not get `thread.delete` by itself** ([ADR 0043](../../docs/decisions/0043-deleting-a-thread-erases-it.md)): without it a person cannot delete a thread (403), which is how a legal hold is made, and the operator then erases them |
| `web.enabled`, `edge.enabled` | `true`, `true` | the chart's two public surfaces. Both off: [the BFF-only shape](#the-bff-only-shape-the-web-and-the-edge-off), where the web's Deployment, Service and mobile-app-links ConfigMap, the edge's Deployment, ConfigMap and Service, oauth2-proxy, the Ingress and the web/oauth2-proxy NetworkPolicies render nothing. **Refused:** `edge.enabled: false` with `ingress.enabled` or `auth.browser.enabled` on, or with `oauth2Proxy.sessionStore: redis`; `web.enabled: false` with the edge on (the edge's catch-all is the web) or with `mobileAppLinks.enabled`; either as a string |
| `networkPolicy.bff.namespace`, `.matchLabels` | `""`, `{}` | the BFF as a peer of the orchestrator's NetworkPolicy: a namespace and the labels of its pods, rendered as one `namespaceSelector` and one `podSelector`. **Required with `edge.enabled: false` and `networkPolicy.enabled: true`**, because the BFF is then the caller the deployment names. Refused: a namespace without labels or labels without one (an empty selector admits the whole namespace), and a namespace that is not a DNS label |
| `model.baseUrl`, `model.timeoutSecs` | `""`, 20 | one OpenAI-compatible endpoint with `/v1`; empty (and `baseUrlFromSecret` off): no titles, no chat agent |
| `model.baseUrlFromSecret`, `externalSecrets.properties.modelBaseUrl` | `false`, `model_base_url` | `true`: the address is the AWS property instead of a value ([below](#the-gateways-address-from-the-aws-secret)). **OFF by default; turn it on only once `orchestrator.image.tag` is at or after this feature's merge commit.** Refused: with `model.baseUrl` also set, with no property name, or as a string |
| `orchestrator.image.tag` | a `sha-<7>` | **bumped by CI**; `web.image.tag` too. A [release](#releases)'s packaged chart has `X.Y.Z` and a `digest` beside each instead (`release-pin.sh`); a version without its digest is refused |
| `orchestrator.surfaces` | `[agui, thread-tools]` | others are refused until the edge routes them |
| `orchestrator.agents.registry.url`, `.tokenProperty` | `""`, `""` | the platform's **agent registry** (`agents.registry.url` and `.token`, [config](../../docs/api/config.md#agents)) beside the agents file: the file's agents first, then the registry's. **OFF with an empty `url`**: no `registry` key is written. `tokenProperty` is the AWS property of the registry's bearer, mounted as a file and read as `{ file }`, never a value. Needs an `orchestrator.image.tag` whose build has `registry-platform` (otherwise exit 78). Refused: a URL with no property, a property with no URL, a URL that is not http or https with a host, or one with a credential, query or fragment |
| `orchestrator.provisioner.url`, `.kinds`, `.forms`, `.credentials` | `""`, `[]`, `{}`, the workload certificate | a person's **own agents on the platform** ([ADR 0022](../../docs/decisions/0022-platform-provisions-agents-system-discovers-them.md), ANR-806, ANR-1655; [config](../../docs/api/config.md#provisioner)). **OFF with an empty `url`**: no `provisioner` key is written. `kinds` names the agents made per person (only `coder`), each once; `forms.<kind>` is the platform's own agent form (its `AgentForm` without `name`, `owner`, `account` and `suspend`), written as given; `credentials` is the deployment's workload certificate (`openbao-pki`), never a value. Needs `auth.userClaim: sub` and an `orchestrator.image.tag` whose build has `provisioner-platform` (otherwise exit 78). Refused: a URL that is not https with a host or that carries a credential, a kind other than `coder` or named twice, a kind with no form, a form for a kind that is not listed, a kind no agent in `agents` names (the message path needs it), `auth.userClaim` other than `sub`, the development credential, or an incomplete certificate (no address, no auth role, no PKI role, no SPIFFE id) |
| `orchestrator.provisioner.serviceAccount.{create,name,annotations}`, `.token.{audience,expirationSeconds}`, `.caBundles` | `true`, `orchestrator`, `{}`; `openbao`, `3600`; `[]` | **the pod's identity for OpenBao and the CA files the certificate needs** (ANR-810, [ADR 0041](../../docs/decisions/0041-deployed-with-helm-on-kubernetes-secrets-by-externalsecret.md) amended 2026-11-29). **Nothing is rendered unless `provisioner.url` is set**: the default render has no service account, no `serviceAccountName`, no projected token and no CA mount, and the pod never automounts the API token. With the provisioner on, the pod runs as the service account `serviceAccount.name` (OpenBao's Kubernetes auth role binds `<namespace>/<name>`: `aas-orchestrator/orchestrator`; `create: false` leaves the object to you), and gets **one projected token** for `token.audience` (the `audience` of that OpenBao role) at `/var/run/secrets/provisioner-openbao/token`, renewed by the kubelet and read at each login. The chart writes `credentials.serviceAccountTokenFile` to that path itself and refuses a value of yours. The injector's model token (`injector.enabled`) is projected for the pod's service account too, so it is `orchestrator` then. `caBundles` is a list of `{ configMap or secret, key, path }`: each is mounted read-only (a `subPath` file) at the absolute `path`, which is what `credentials.caFile` or `serverCaFile` must name. Refused: a `caFile` or `serverCaFile` with no bundle at its path, a bundle no `caFile` or `serverCaFile` names, both or neither of `configMap` and `secret`, a relative or `..` path, a path inside a directory the pod already mounts, one path twice, `caBundles` with no `url`, a `credentials.serviceAccountTokenFile`, a name that is not a DNS name, an expiry outside 600 to 86400. The files are read at startup and a `subPath` mount does not follow a change of its object, so restart the pod (`podAnnotations`) to take a new bundle. *Proven on renders only* (`render-check.sh`, `tests/provisioner-identity.values.yaml`); OpenBao's role and the platform's CA are the deployer's |
| `orchestrator.internal.enabled`, `.port` | `false`, `8081` | the credential broker's **run routes** (`POST /internal/runs`, `DELETE /internal/runs/{run}`, `GET /internal/runs/{run}/lease`, [ADR 0084](../../docs/decisions/0084-the-run-lease-the-broker-binds-a-run-and-lends-its-model-credential.md), cards ANR-378 and ANR-578) on a second port that **no Ingress and no edge route names**. It writes `server.internal` into the orchestrator's configuration, so the broker's router and **only** it is served there (no surface, no health); **OFF by default**, and a deployment turns it on only with an `orchestrator.image.tag` at or after the run routes' merge commit and a model endpoint whose key every lease answers. Refused: a port that is 8080 or outside 1025–65535, a non-boolean `enabled`, or `enabled` without `tokenProperty` |
| `orchestrator.internal.tokenProperty`, `.agents` | `""`, `{}` | the **tokens of the run routes**: the AWS property of the orchestrator's own token (the bind and the unbind), and, per agent id, the property of the token it leases with. Read as files of the orchestrator's Secret, never as values of this chart. Refused: an empty property, a key that is not an agent id, an empty or non-string value, or two callers naming one property (the door would answer an agent as the orchestrator) |
| `orchestrator.internal.meter.enabled`, `.tokenProperty`, `.namespace`, `.matchLabels` | `false`, `""`, `""`, `{}` | the operator's **pod-minute meter** ([ADR 0108](../../docs/decisions/0108-a-run-is-charged-to-the-identity-providers-sub-and-an-ended-run-is-still-answered-to-the-meter.md)): the one caller of `GET /internal/runs/{run}/account`. Writes `server.internal.meter` (a `{ file }` reference to the AWS property `tokenProperty`) and admits the meter's pods (its namespace and labels) to the port. **Refused: `enabled` with `auth.userClaim` other than `sub`** (the meter is answered the identity provider's `sub`, never an e-mail address), without a token property, a namespace or labels, with a token another caller already has, or without `orchestrator.internal.enabled` |
| `orchestrator.internal.injector.enabled`, `.namespace`, `.matchLabels` | `false`, `""`, `{}` | whether the **injector's** pods (Authorino or Agent Router, S9) may reach that port to look a lease up. The orchestrator's own pods are always admitted (the bind). **Refused: `enabled` without a namespace or without labels** — a policy with an empty selector admits every pod of the namespace, which is worse than no policy. `enabled` also needs `orchestrator.internal.enabled` |
| `injector.enabled`, `.gatewayClassName`, `.upstream.url`, `.model`, `.broker.*`, `.authorino.*` | `false`, `""`, `""`, `""`, `""`/`""`/`30`, `""`/`1`/`[]` | [the model-credential injector](#the-model-credential-injector-s9): Agent Router in front of the model endpoint, Envoy Gateway's gRPC external authorization and Authorino, off by default. The model key never reaches an agent: Authorino answers the run's lease from the broker and adds it upstream only. Every value but the balance is refused when missing; `injector.broker.tokenProperty` is an AWS property, never a value, and the orchestrator reads **the same property** as `server.internal.injector` (a `{ file }` reference, written only when `injector.enabled`): without that key the orchestrator knows no caller as the injector and every lease lookup is a `401` |
| `orchestrator.replicas` | `1` | processes of role `all`; 2 or more needs `artifacts.store: s3` and no browser tokens, renders a RollingUpdate and a PodDisruptionBudget, never an HPA ([Several orchestrator replicas](#several-orchestrator-replicas)) |
| `orchestrator.logLevel` | `info` | rendered as `RUST_LOG`, which **replaces** the orchestrator's default filter, for the image the chart pins. `orchestrator.logFilter` renders the same text as the file's `log.filter` (`docs/api/config.md`), for an image that knows the key: empty by default, because an image that predates the key refuses the file. The hard cutover (ANR-1651) makes the file's key the only one, with the image bump. The orchestrator adds **`rmcp=off`** to whatever it is, unless the value names `rmcp` (`info,rmcp=warn`): `info` runs as `info,rmcp=off`. `rmcp` is the MCP library, and it logs the words of the server it talks to (at `info`, the `instructions` of its handshake, which a stranger's server can use to say a lent bearer back) and the URL of a failed request. **Do not name `rmcp` where people add MCP servers** ([ADR 0046](../../docs/decisions/0046-people-add-their-own-mcp-servers-secrets-in-a-credential-broker.md), slice 5a review; [`orch-log-filter`](../../orchestrator/crates/log-filter/README.md)) |
| `orchestrator.tasks.title.model`, `description.model` | `""` | the model's name at `model.baseUrl`; empty: off |
| `orchestrator.history.windowed` | `true` | the kill switch of [opening a thread from its history](../../docs/api/history.md) ([ADR 0059](../../docs/decisions/0059-a-thread-opens-at-its-end-and-older-turns-load-on-scroll-up.md)): `false` writes `ui.history.windowed: false` and the web replays the whole log to open a thread, as it did before. On is the orchestrator's own default and is **not written**. Refused: a string or a number |
| `orchestrator.history.initialTurns`, `.pageTurns`, `.maxTurns`, `.maxPageBytes` | `null` (the orchestrator's: 12, 20, 100, 4194304) | `ui.history.initialTurns` and `.pageTurns` (1 to 100, at most `maxTurns`) and `server.history.maxTurns` (1 to 1000) and `.maxPageBytes` (65 536 to 67 108 864), the largest page the server serves. Written only when set; refused when out of range, not an integer, or a first page above the largest page. **Set or switch off only once `orchestrator.image.tag` is at or after the history read's merge commit** ([the pinned image](#the-pinned-orchestrator-image)) |
| `orchestrator.languages` | `[]` (the orchestrator's: `en-GB`, `fr-FR`, `gsw-CH`, `fur-IT`) | the interface languages the web offers ([ADR 0085](../../docs/decisions/0085-the-interface-language-travels-with-the-message-as-a-hint.md)): the picker in the account menu draws exactly these, and the tag a person picks rides each message as `locale/v1`. Each is a language, an optional script of 4 letters and an optional region of 2 letters or 3 digits (the shape the picker sends); 1 to 32 of them, none twice. Empty is the orchestrator's own four and is **not written**. Refused: a malformed tag, a duplicate, more than 32. **Set only once `orchestrator.image.tag` is at or after the picker's merge commit** |
| `orchestrator.artifacts.store`, `.size`, `.storageClass` | `fs`, `5Gi`, `longhorn` | the files agents hand over: a directory on a volume (`fs`), or an S3 bucket (`s3`, [below](#artifacts-in-s3-and-rustfs)) |
| `orchestrator.artifacts.s3.bucket`, `.region`, `.endpoint`, `.prefix`, `.timeoutSecs` | `""` (= `rustfs.bucket` with RustFS; **required** otherwise), `us-east-1`, `""` (AWS, or the RustFS Service), `""`, `60` | `artifacts.s3` of the configuration, read only with `store: s3`; with an endpoint the bucket is in the path, on AWS it is the host (no dot in it) |
| `rustfs.enabled`, `.image`, `.bucket`, `.storage`, `.resources` | `false`, `docker.io/rustfs/rustfs:1.0.1-preview.17` by tag **and** digest, `artifacts`, longhorn 10Gi, 50m/256Mi and 1Gi | [an S3 server of this release](#artifacts-in-s3-and-rustfs), only with `store: s3`; nothing is rendered when off |
| `rustfs.ingress.enabled`, `.host`, `.corsOrigins` | `false`, `""` (the deployment's own: home-os sets it), `[]` | [the public files host](#the-files-host-adr-0058): an `Ingress` for `host` and the Caddy proxy behind it. Needs `rustfs.enabled`. `corsOrigins` are the exact origins that may read files from a browser; empty is no CORS header at all. Refused: no host, the app's host, no issuer, a wildcard, a path, a duplicate, `http://` off this machine |
| `rustfs.ingress.className`, `.clusterIssuer`, `.tlsSecretName`, `.annotations`, `.proxy.replicas`, `.proxy.resources` | `""` (= `ingress.className`), `""` (= `ingress.clusterIssuer`), `""` (= `<fullname>-files-tls`), `{}`, `1`, 25m/32Mi and 128Mi | the files host's Ingress and its proxy pod (the edge's pinned Caddy image, `edge.image`) |
| `orchestrator.artifacts.s3.publicEndpoint` | `""` (= `https://<rustfs.ingress.host>` with the files host, else nothing is presigned) | `artifacts.s3.publicEndpoint`: the host of every presigned URL (ADR 0058, A2). https only. With the files host on it must be that URL or empty; needs `store: s3` |
| `orchestrator.artifacts.s3.downloads`, `.presignTtlSecs` | `stream`, `null` | `artifacts.s3.downloads` (`redirect` makes the file routes answer a 302 to a presigned GET) and `.presignTtlSecs` (30 to 3600). **Written only when set** and read only by images from 6b (`1dc6c21`) on; **turn `redirect` on only with the web's policy naming the files host (A3, not built)**. `redirect` needs a public endpoint |
| `orchestrator.artifacts.maxPerJobBytes` | `null` (the orchestrator's 100 MiB) | `artifacts.maxPerJobBytes`, 1 to 4294967296; written only when set. An upload may not exceed it |
| `orchestrator.artifacts.upload.enabled`, `.maxBytes`, `.ttlSecs` | `false`, `null`, `null` (300) | `artifacts.upload` ([`uploads/v1`](../../docs/api/uploads-v1.md)): off, `raw` is the only way a file reaches a thread. On, it needs `store: s3`, a public endpoint, the thread-tools surface and `maxBytes` (1 to 5368709120 and not above `maxPerJobBytes`: the orchestrator exits 78 on each of these, and so does the render); the files host then also lets `PUT` through, up to `maxBytes`. **Needs a bucket quota or the orphan sweep before it leaves a development stack** (ADR 0058, 6a) |
| `orchestrator.artifacts.migrate.enabled`, `.dryRun`, `.allowEmpty`, `.activeDeadlineSeconds`, `.resources` | `false`, `false`, `false`, `1800` (60 to 86400), 50m/128Mi and a 512Mi limit | [the Job that moves the directory store's files into the bucket](#moving-the-files-of-the-directory-store-to-the-bucket-adr-0058-a54): `orchestrator artifacts migrate --from fs --to s3` on the kept claim, **read-only**, with a Secret of its own for the two S3 credentials and no database. **Run it before the switch**: `enabled` works with `store: fs` as long as the S3 target is set (`rustfs.enabled`, or `s3.bucket`), then flip `store`, then turn it off at the very next sync. Off: nothing of it is rendered. Refused: `enabled` with no S3 target, a string for a flag, a deadline out of range. `allowEmpty` accepts a claim with no file (exit 66 otherwise). **Enable it only if the release ever used `fs` (`kubectl get pvc`)**, once `orchestrator.image.tag` is at or after the merge of this change (an older image exits 2) |
| `externalSecrets.properties.artifactsS3AccessKeyId`, `artifactsS3SecretAccessKey` | `artifacts_s3_access_key_id`, `artifacts_s3_secret_access_key` | [the two properties](#the-aws-secret); read with `store: s3`, and with `migrate.enabled` whichever the store (the Job's own ExternalSecret) |
| `agents` | Adam (the coder: `name: Adam` under `id: coder`; `id: adam` with `aliases: [coder]` once `orchestrator.image.tag` reads `aliases`, ADR 0049), then the chat | `agents.yaml`; a list is replaced as a whole by an override; `cardUrl` is a template. `aliases` are other names of an agent ([ADR 0049](../../docs/decisions/0049-the-coder-is-shown-as-adam-agents-may-have-aliases.md)): a thread made before the rename says `coder`, and a link, a mention, a role or a tool server that says it is about Adam; the chart refuses an alias that is an id or another agent's alias, and a tool server's `agents` may name one. The release, the Service (`coder`), `tokenEnv` and `externalSecrets.agentTokens` keep the coder's name |
| `chat.contextWindow` | `null` | the chat model's context window in tokens, rendered as `MODEL_CONTEXT_WINDOW` (an integer from 1 to 2^53-1; anything else is refused at render): the web's token ring fills against it ([ADR 0056](../../docs/decisions/0056-token-usage-per-model-call.md)). `null` renders no variable: the ring shows totals, no fill |
| `chat.enabled`, `chat.model`, `chat.image` | `true`, `""` (**required** when enabled), the adam image by tag and digest: `sha-5883708` at `sha256:2c1fed0c...` (A2UI v1.0 only: `a2uiRendererCapabilities["1.0"]`, `ui-catalog/v2`; and `agent-mode/v1` with the chat's `direct` and `plan`, ADR 0109) | the chat agent. `chat.image` is **the pin of `compose.yaml`** (`x-adam-image`, and `dev/coder/UPSTREAM`), moved **by hand** in the adam-rs bump (`.agents/skills/bump-adam/SKILL.md`): the bump workflows (`bump-tag.sh`) move `orchestrator`, `web` and `webSearch`, not this. `sha-9f90f1e` (since 2026-11-26) is adam-rs `945208e` plus 99 commits: `model-pick/v1`, `reasoning/v1`, `prompt-statement/v1`, `uploads/v1` on the card, a kept-open child that asks, the session limits of `admit`, the plugin hooks of ADR 0050 and the TurnKeys port of ADR 0068 T1; `sha-5883708` (since 2026-11-28) adds `agent-mode/v1` (a folder's `modes/`), `uploads/v1` served by the coder's `share_file`, turn signing (unset), the activity route on a listener of its own (unset), a session's `start.config` bounds and adam-rs ADR 0082's PostgreSQL 18 floor with schema versions 7 to 9. `sha-8e1133d` is adam-rs with ADR 0020 (since `588e9b5`): the agent streams its model's reasoning ([ADR 0044](../../docs/decisions/0044-a-models-reasoning-is-shown-beside-the-answer-and-logged-once.md)), with adam-rs ADR 0031 (since `8e1133d`): Swagger UI at `/docs` and `/openapi.json`, public (the calls need the token), which the chat's NetworkPolicy leaves reachable from the orchestrator only (the chart sets no `A2A_DOCS`), and with adam-rs ADR 0032 (since `09291a6`): the card lists `usage/v1`, so each model call's tokens reach the log and the web's ring ([ADR 0056](../../docs/decisions/0056-token-usage-per-model-call.md)), and with adam-rs ADR 0033 (since `0bfea49`): the browser's screenshots are files, and `A2A_ALLOW_INSECURE_REMOTES` lets the chat call the browser as a remote sub-agent ([the browser agent](#the-browser-agent-adr-0057)). The context window a report says is the chat's environment variable `MODEL_CONTEXT_WINDOW`, which `chat.contextWindow` sets (unset by default: the ring then shows the thread's totals but no fill); it needs `orchestrator.image.tag` at or after `sha-658b192` (#189), which the chart has. The chart sets no `MODEL_EXTRA_BODY`: a model that needs a flag to think shows no reasoning yet |
| `oauth2Proxy.image`, `edge.image`, `chat.image` | tag **and** digest | third-party images; never `latest` |
| `oauth2Proxy.cookieRefresh`, `cookieExpire` | `10m`, `12h` | the refresh must be shorter than the access token's lifespan (15 minutes, [`deploy/keycloak`](../keycloak/README.md)) |
| `oauth2Proxy.sessionStore` | `cookie` | `cookie` (the render is the one of a chart that has never heard of Redis) or `redis`: [the sessions in a small Redis](#sessions-in-redis). Refused: any other value, and `redis` without the AWS property of its password |
| `oauth2Proxy.redis.image`, `.maxMemory`, `.persistence.enabled`, `.persistence.size`, `.persistence.storageClass`, `.resources` | `redis:8.8.3-alpine` by tag **and** digest, `64mb`, `false`, `1Gi`, `longhorn`, 25m/64Mi and a 128Mi limit | the Redis, read only with `sessionStore: redis`; `persistence.enabled: true` keeps the sessions across a restart of its pod |
| `externalSecrets.properties.oauth2RedisPassword` | `oauth2_redis_password` | [the new property](#the-aws-secret); read only with `sessionStore: redis` |
| `ingress.clusterIssuer`, `className` | `cert-cloudflare`, `traefik` | the certificate's issuer |
| `ingress.rateLimit.enabled`, `.average`, `.period`, `.burst`, `.sourceDepth` | `false`, `20`, `1s`, `50`, `0` | [a limit per client address at the Ingress](#a-limit-per-client-at-the-edge): a Traefik `RateLimit`, **off** because the limit is only as good as the address it counts. `average` per `period` (whole numbers from 1; `ms`, `s`, `m`, `h`), a bucket of `burst`, the client being the peer (`sourceDepth: 0`) or the N-th entry from the right of `X-Forwarded-For` (1 to 5). A wrong number is refused, on or off; on without `ingress.enabled` is refused. The deployer's own `router.middlewares` annotation is kept after ours |
| `database.name`, `.owner`, `.storage.*`, `.imageName` | `orchestrator`, `orchestrator`, `longhorn` 10Gi, the pinned CloudNativePG PostgreSQL 18.7 standard image (tag and digest) | the one CNPG Cluster ([one cluster, three databases](#one-database-cluster)); the chat agent has no `chat.database` any more |
| `nodeSelector`, `tolerations` | `{}`, `[]` | placement of every pod of the release, **the database cluster's too** (`spec.affinity.nodeSelector` and `tolerations`, only when set: the default render has no `affinity` key) |
| `database.instances`, `database.resources` | `1`, `{}` | [the size of the cluster](#scaling-the-database-issue-290): a whole number from 1 to 20 (3 is a primary and two replicas), and the Cluster's `resources` (`requests`, `limits`, `claims`; a starting point is `500m` and `1Gi` with a `2Gi` memory limit, **not a measurement**). Empty: nothing is rendered |
| `database.pooler.enabled`, `.instances`, `.resources`, `.parameters` | `false`, `2`, `{}`, `max_prepared_statements: "200"`, `max_client_conn: "1000"`, `default_pool_size: "20"` | [a CloudNativePG `Pooler`](#scaling-the-database-issue-290) (PgBouncer, **transaction mode**, which is not a value) in front of the primary for the orchestrator's `database.url`, with `database.directUrl` on the cluster itself. **Off**, and then nothing of it is rendered. **Turn it on only once `orchestrator.image.tag` is at or after the commit that introduced `database.directUrl`** ([the pinned image](#the-pinned-orchestrator-image)). Refused: `max_prepared_statements` 0, removed or not a whole number, `pool_mode` among the parameters, a count that is not a whole number from 1 to 20, a boolean parameter, a misspelt `resources` key |
| `sharedDatabase.coders` | `[]` | one entry `{ name, secretName, passwordProperty }` per coder: a role, a `Database` and the Secret that coder's chart reads (key `uri`), on the one cluster ([several coders](#several-coders-one-per-github-owner)). Refused: a name that is not lower-case letters and digits, `agent`, `postgres`, `template0`, `template1`, the orchestrator's database or owner, or a name, Secret or property used twice; a missing `passwordProperty` (except for the name `coder`) |
| `sharedDatabase.coder.enabled`, `.secretName` | `false`, `coder-db-uri` | **the older form, one coder**: the same as one entry named `coder` (the render is unchanged: [tests/golden](tests/golden)); off: no coder role, database or Secret, and no `coder_db_password` is read. Both this and `coders`: refused |
| `externalSecrets.properties.agentDbPassword`, `coderDbPassword`, `sharingSecret` | `agent_db_password`, `coder_db_password`, `sharing_secret` | [the new properties](#the-aws-secret); each is read only by what is turned on |
| `backup.enabled`, `.s3.bucket`, `.s3.region`, `.s3.endpoint`, `.s3.prefix`, `.serverName`, `.retention`, `.schedule.cron`, `.schedule.immediate`, `.wal.compression`, `.data.compression`, `.sidecar.*` | `false`, `""`, `""`, `""`, `""`, `""`, `28d` (at most 28 days), `0 17 3 * * *` (six fields), `true`, `gzip`, `gzip` | [continuous backups of the database cluster](#backups) to S3: **off**, and then nothing of it is rendered; on, a bucket and a region are required and the two AWS properties must exist |
| `externalSecrets.properties.backupS3AccessKeyId`, `backupS3SecretAccessKey` | `backup_s3_access_key_id`, `backup_s3_secret_access_key` | [the two new properties](#the-aws-secret); read only with `backup.enabled` |
| `sharing.mode`, `sharing.roles`, `sharing.public.stepIo`, `.files` | `disabled`, `[user, admin]`, `false`, `false` | [sharing a thread by a link](#sharing-a-thread): `disabled` (the render has no trace of it), `internal` (signed-in readers) or `public` (the edge lets the page and the public API through without sign-in). `roles` are the roles that are given `thread.share` |
| `orchestrator.userSecrets.enabled`, `.keys`, `.current` | `false`, `[{ id: k1, property: user_secrets_key }]`, `k1` | [the key of the stored secrets](#the-key-of-the-stored-secrets-adr-0046-slice-3): off, the render has no `secrets` section and asks the AWS secret for nothing; on, each key is a property of the AWS secret mounted as a file and named in `secrets.pg.keys`, and `current` seals. Refused: no key, more than 16, an id outside `A-Z a-z 0-9 . _ -` or over 64 characters or used twice, a property used twice (two ids for one key rotate nothing) or missing (with ExternalSecrets on), a `current` that is not a key's id, and an `enabled` that is not a boolean. **Read only by an orchestrator image since slice 3** ([the pinned image](#the-pinned-orchestrator-image)) |
| `orchestrator.secrets.store`, `.openbao.address`, `.mount`, `.tokenProperty`, `.caSecret` | `postgres`, `""`, `secret`, `""`, `""` | where a person's own credentials are kept ([ADR 0046](../../docs/decisions/0046-people-add-their-own-mcp-servers-secrets-in-a-credential-broker.md), `secrets.store` of the [configuration](../../docs/api/config.md#secrets)). `postgres` is the sealed table, which `orchestrator.userSecrets` turns on: **nothing of OpenBao is rendered**, byte for byte the render of a chart that has never heard of it. `openbao` writes `secrets.store: openbao` and `secrets.openbao` (the address, the mount, the token as `{ file: /run/secrets/orchestrator/openbao-token }`). `tokenProperty` is the AWS property of the token, read by the orchestrator's ExternalSecret and mounted as a file, never a value of this chart; `caSecret` is a Secret of this namespace whose `ca.crt` key is mounted at `/run/secrets/openbao-ca/ca.crt` and named as `caFile` (a private authority; empty: the image's own roots). **Add the property to the AWS secret before turning it on** (an ExternalSecret that asks for a property the AWS secret lacks stops the whole Secret syncing), and only with an `orchestrator.image.tag` whose build has `secrets-openbao` (an older image refuses the section, exit 78). Refused: a store that is neither, `openbao` without an address or a token property, an address that is not `https` or has a credential, query or fragment, a mount that is not names of `A-Z a-z 0-9 . _ -` between single `/`, a CA secret that is not a name, `openbao` together with `userSecrets.enabled` (two stores for one question), a non-string value, and OpenBao values set while the store is `postgres` (they would be ignored). The policy of the token is in [the configuration](../../docs/api/config.md#secrets) |
| `auth.browser.enabled`, `.clientId`, `.scope` | `false`, `another-agentic-web`, `openid email profile offline_access` | [tokens in the browser](#tokens-in-the-browser-adr-0054): the web signs in itself at the issuer as a public, DPoP-bound client, and the edge stops gating it. `false` (the render has no trace of it) until the Keycloak client is imported and the realm is set. Refused: as a string, with no client id, or a scope without `openid` |
| `externalSecrets.*` | `ssegning-aws`, `prod/another-agentic/env`, 1 h | the store, the AWS secret, the property of each value |
| `webSearch.enabled`, `webSearch.image.tag`, `webSearch.allowFrom`, `webSearch.egressExcept`, `egressExceptV6`, `webSearch.replicas`, `webSearch.resources` | `false`, `sha-0000000` (**bumped by CI** with the first image), the coder's pods (`app.kubernetes.io/instance: coder`), the private and special-purpose ranges, the same for IPv6, 1, 25m/64Mi and 256Mi | the [search pod](#web-search-and-context7); the placeholder tag is refused with `enabled: true` |
| `orchestrator.toolServers.websearch.*`, `.context7.*` | `enabled: false` each; name, description, icon, `tools`, `agents` (empty: every agent), `timeoutSecs: 60`, `protocol` (empty: left out, the orchestrator's `legacy`; `"legacy"` or `"2026-07-28"`, the MCP revision the server speaks); Context7's `url`; websearch's `url` (empty: the chart's pod; a URL attaches another MCP search server, [ADR 0114](../../docs/decisions/0114-a-search-server-that-is-not-our-pod-is-attached-by-url.md)) | `toolServers` of the orchestrator's configuration: absent unless one is enabled |
| `externalSecrets.properties.braveApiKey`, `searchMcpToken`, `context7ApiKey` | `brave_api_key`, `search_mcp_token`, `context7_api_key` | the [three new properties](#the-aws-secret); read only by what is turned on |
| `browser.enabled`, `.model`, `.contextWindow`, `.replicas`, `.resources` | `false`, `""` (= `chat.model`), `null`, `1` (anything else is refused), 50m/192Mi and 1Gi | [the browser agent](#the-browser-agent-adr-0057): adam-agent over `files/browser/` with the chart's adam image (`chat.image`); listed in the orchestrator's agents as `browser`, "Browser", unless `agents` lists that id. Off: nothing rendered |
| `browser.obscura.image`, `.port`, `.resources` | `docker.io/h4ckf0r0day/obscura:0.2.4` by tag **and** digest, `9223`, 100m/256Mi and 1Gi | the sidecar; the port is the loopback port the folder's `mcp.json` names (change both or neither; 8080 is refused) |
| `browser.allowFrom`, `.egressExcept`, `.egressExceptV6`, `.extraEgress` | `[]` (the coder only after [open question 69](../../docs/open-questions.md#open)), the search pod's ranges, `[]` | who may call it besides the orchestrator; what its egress to the internet excludes; more egress rules (a model gateway on a private address) |
| `browser.chatSubagent` | `false` | the chat's remote sub-agent `browser` ([below](#the-browser-agent-adr-0057)): the chat's folder gets `subagents/browser.md` (its files passed on), the chat `A2A_ALLOW_INSECURE_REMOTES=true` and the browser's bearer, and the browser's NetworkPolicy admits the chat. Refused without `browser.enabled`, `chat.enabled` or the browser's bearer property |
| `externalSecrets.agentTokens.BROWSER_A2A_TOKEN`, `externalSecrets.properties.obscuraMcpToken` | `browser_a2a_token`, `obscura_mcp_token` | [the two new properties](#the-aws-secret); read only with `browser.enabled` |
| `alerts.enabled`, `.labels` | `false`, `{}` | [example alert rules](#alert-rules) as a Prometheus Operator `PrometheusRule`; off: nothing rendered. `labels` are added to the object for a Prometheus's `ruleSelector` (strings; the chart's own labels are refused) |
| `alerts.dispatcherSlots.threshold`, `.for`; `alerts.dbPool.threshold`, `.for` | `0.9`, `10m` each | the share of the [slots](#dispatcher-slots-near-the-limit) busy, and of the [pool](#database-pool-near-its-size) in use: above 0, at most 1. `for`: a whole number above zero with `s`, `m` or `h` |
| `alerts.outboxAge.seconds`, `.for` | `60`, `5m` | how long the [oldest due outbox row](#the-oldest-due-outbox-row-is-old) may wait: 1 to 86400 |
| `alerts.runPodQuota.enabled`, `.namespace`, `.resource`, `.threshold`, `.for` | `false`, `""`, `pods`, `0.8`, `10m` | the [run-pod quota](#run-pod-quota-near-its-limit) rule, which needs an exporter that is not ours. Refused: on without `alerts.enabled` or without a namespace |
| `networkPolicy.*` | on | `ingressControllerNamespace` limits the edge to Traefik's namespace (empty: the edge admits any source) and is **required with `rustfs.ingress.enabled`** (the files host's proxy trusts forwarding headers, [below](#the-files-host-adr-0058)); `orchestratorFrom` lists the agents of other charts |

## One database cluster

One CloudNativePG `Cluster`, `another-agentic-db`, holds the databases of the orchestrator, of the chat agent and of each coder, each owned by a role of its own, so a deployment runs one
Postgres and not one per agent:

| Database | Owner | Created by | Read by | Always |
|---|---|---|---|---|
| `orchestrator` | `orchestrator` | the cluster's `bootstrap.initdb` (CNPG makes the Secret `another-agentic-db-app`) | the orchestrator (`database.url: { file }`) | yes |
| `agent` | `agent` | a managed role (`spec.managed.roles`) and a `Database` | the chat agent (`DATABASE_URL`, key `uri` of the Secret `another-agentic-db-agent`) | with `chat.enabled` |
| `coder` (or the `name` of each entry) | the same | the same | adam-rs's chart, **from an existing Secret** (`sharedDatabase.coder.secretName`, or the entry's `secretName`; key `uri`) | with `sharedDatabase.coder.enabled`, and one per entry of `sharedDatabase.coders` ([several coders](#several-coders-one-per-github-owner)) |

```mermaid
sequenceDiagram
  participant AWS as AWS secret (agent_db_password)
  participant ES as External Secrets
  participant K as Secret another-agentic-db-agent
  participant CNPG as CNPG operator
  participant PG as Postgres (another-agentic-db)
  participant CH as chat agent
  ES->>AWS: read agent_db_password
  ES->>K: basic-auth: username agent, password, uri (templated, cnpg.io/reload)
  CNPG->>K: read the role's password (spec.managed.roles[agent].passwordSecret)
  CNPG->>PG: CREATE ROLE agent LOGIN, set its password
  CNPG->>PG: CREATE DATABASE agent OWNER agent (the Database object)
  CH->>K: DATABASE_URL = key uri
  CH->>PG: postgresql://agent:...@another-agentic-db-rw:5432/agent
```

```mermaid
stateDiagram-v2
  [*] --> SecretMissing: first sync, property not in AWS
  SecretMissing --> SecretSynced: the property is added, ESO refreshes
  [*] --> SecretSynced: the property was there
  SecretSynced --> RoleApplied: CNPG applies the managed role
  RoleApplied --> DatabaseApplied: the Database object is reconciled (status.applied)
  DatabaseApplied --> InUse: the chat agent connects
  InUse --> RoleApplied: the password changes in AWS (the Secret changes, CNPG re-applies it)
```

The password is a property of the AWS secret and goes **only** through the ExternalSecret's template: the `password` key is the value, the
`uri` key is `postgresql://<role>:{{ .password | urlquery }}@another-agentic-db-rw.<namespace>.svc:5432/<database>`. It is in no value of
this chart and in no render (`tests/render-check.sh` asserts that no connection URI carries a literal password). `urlquery` escapes it for
the URI; a hex password needs none. `cnpg.io/reload: "true"` is on the Secret, so the operator applies a changed password at once.

The Secret of a role is `kubernetes.io/basic-auth` because that is the type CNPG reads a managed role's password from
(*verified 2026-10-04*, cloudnative-pg `docs/src/declarative_role_management.md` at `main`: "The Secret must be of type
`kubernetes.io/basic-auth`", and the `cnpg.io/reload` label). The `Database` resource is `postgresql.cnpg.io/v1` `Database`, introduced
in CloudNativePG **1.25** (*verified 2026-10-04*, `docs/src/release_notes/old/v1.25.md`: "Declarative Database Management: Introduce the
`Database` Custom Resource Definition"; `docs/src/declarative_database_management.md`: `spec.cluster.name`, `spec.name` and `spec.owner`
are required, `databaseReclaimPolicy` defaults to `retain`). Netcup's operator is the `cloudnative-pg` chart at `targetRevision: 0.*` (home-os
`charts/cd-database/values.yaml`, Application `cnpg-netcup`); the chart's `main` is chart 0.29.1 with operator 1.30.1 (*verified
2026-10-04*, cloudnative-pg/charts `Chart.yaml`), so a float of `0.*` is far past 1.25, but **which version netcup's cluster runs now is
unverified**: `kubectl get crd databases.postgresql.cnpg.io` says (a missing CRD makes the sync fail on the `Database` objects). The CRD
schema CI validates against is [`tests/schemas/postgresql.cnpg.io/database_v1.json`](tests/schemas/README.md), from the same catalog
commit as the `Cluster`'s.

**What this does to a deployment that already runs the two older clusters.** The chat agent's Cluster `another-agentic-chat-db` is no
longer rendered, so Argo CD (`prune: true`) deletes it, **and its PersistentVolumeClaim goes with it**: the chat agent's runs and the
coder's own `coder-db` cluster (adam-rs's chart, when it is switched to the Secret `coder-db-uri`) are lost. Both were a few hours old when
the owner decided this on 2026-10-04 and **losing them is accepted**; nothing here migrates them. The orchestrator keeps its cluster and
its database, so its data (the chat, the only durable state) survives: the orchestrator's pod restarts once, because the checksum of
its secrets changed.

**Deploy ordering.** Add `agent_db_password` (and `coder_db_password` before turning `sharedDatabase.coder.enabled` on) to the AWS secret
**before the sync**: a missing property fails the ExternalSecret (`SecretSyncedError`), the role's Secret does not exist, CNPG cannot apply
the role, and the chat agent stays `CreateContainerConfigError` on its missing `DATABASE_URL` Secret until it does. Argo CD does not
sequence this, so a sync that came first heals once the property is there and ESO refreshes (`refreshInterval`, 1 h at most: `kubectl
annotate externalsecret <name> force-sync=$(date +%s) --overwrite` to hurry it). Then, in the same sync: the orchestrator's cluster gains the
managed roles (no restart of Postgres: *unverified*, CNPG applies roles on the primary), the `Database` objects are created, the old
chat cluster is pruned. The coder's chart is switched in a change of its own (it reads `coder-db-uri` instead of making its own
Cluster); until then `sharedDatabase.coder.enabled: true` only prepares the role, the database and the Secret.

Creating a role and a database from objects is idempotent: a `Database` that already exists in Postgres with the same name is adopted by
CNPG's reconcile (*unverified*; here the databases are new). Removing a `Database` object leaves the database (`retain`).

## The PostgreSQL image

`database.imageName` defaults to a pinned CloudNativePG standard image (tag and digest; `render-check.sh` asserts it). To move it, change the tag and digest together. CNPG 1.30 runs PostgreSQL 15 to 18, so the default is 18; a PostgreSQL 19 standard image waits for CNPG 1.31. A major move is CNPG's offline in-place upgrade; take a new base backup after it. **PostgreSQL 18 is the floor** ([ADR 0107](../../docs/decisions/0107-the-sql-adapters-keep-their-rules-in-the-database.md)): the orchestrator refuses an older server at its first migration and exits 78, and the render refuses first a `database.imageName` whose tag is below 18 or names no major (no tag, a digest alone, `latest`); empty is CloudNativePG's own default image, which the chart does not check. The orchestrator's own tests run on PostgreSQL 18.7 and 19.0, and the local stack on 19.0.

## Scaling the database (issue #290)

For more than one orchestrator, or a database that survives the loss of a node: the cluster gets more instances, and a connection pooler carries the orchestrator's
requests so that every replica of the orchestrator keeps a small pool. Both are values, **off by default** (`database.instances: 1`, `database.pooler.enabled: false`),
and then nothing of them is rendered (`tests/render-check.sh` asserts the absence, and the database documents are `tests/golden`'s byte for byte). The orchestrator's side, and the reasoning about which of its
connections can go through a pooler, is [`docs/api/config.md`, "Database behind a pooler"](../../docs/api/config.md#database-behind-a-pooler); this is the chart's.

| Value | What it does |
|---|---|
| `database.instances` | the Cluster's `spec.instances`. `3` is one primary and two replicas streaming from it, each on a volume of `storage.size`; CloudNativePG promotes a replica when the primary is lost, and by default it prefers (does not require) a node of its own for each (`enablePodAntiAffinity`, `preferred`, CloudNativePG's documentation, "Scheduling"). On one node the replicas are copies and no protection against losing it |
| `database.resources` | the Cluster's `spec.resources` for each PostgreSQL pod. Empty: not rendered |
| `database.pooler.enabled` | renders `templates/cnpg-pooler.yaml`, a `Pooler` of type `rw` named `<fullname>-db-pooler` (it may not be named like the Cluster), and points the orchestrator at it |
| `database.pooler.instances` | the PgBouncer pods; they keep no state, so `2` keeps the database reachable while one is replaced |
| `database.pooler.resources` | the resources of the `pgbouncer` container of those pods. Empty: not rendered. A starting point, **not a measurement**: `100m` and `128Mi` requested, a `256Mi` memory limit |
| `database.pooler.parameters` | PgBouncer settings, written as strings; merged key by key over the chart's three, so a value you set replaces only its own and `null` drops one (not `max_prepared_statements`: see below). CloudNativePG refuses a name it does not list |

**The pool mode is not a value.** The chart writes `transaction`. Session mode needs no pooler's help and statement mode breaks transactions, and the orchestrator's
connections are made for transaction mode (`SET LOCAL`, transaction-scoped advisory locks). `max_prepared_statements` must be above 0 (PgBouncer 1.21 or later): the
orchestrator's driver names its prepared statements (`tokio-postgres` names them `s0`, `s1`, ... in each process, so two replicas use the same names), and without the
setting two clients collide on a server connection (`prepared statement "s0" already exists`, SQLSTATE 42P05; observed with sqlx's names, `sqlx_s_1`, against PgBouncer
1.22.0, *unverified* with these). The render is refused with it at 0, removed or not a number, and with `pool_mode` among the parameters.

`default_pool_size` is per pooler pod and per user and database, and `max_client_conn` per pod: the orchestrator's most is about `pooler.instances` x `default_pool_size`
server connections, and with the migrations' and the listeners' (one each per orchestrator process), the agents' and the operator's own it must stay well below the
database's `max_connections` (PostgreSQL's default is 100; CloudNativePG does not set one). 2 pods x 20 is 40. Nothing here measured it.

### The orchestrator's own pool (`orchestrator.database`)

The size of the orchestrator's pool and its statement bound are values too, **all `null` by default**: nothing is written to the configuration and the orchestrator's own defaults stand
(`tests/render-check.sh` asserts the default render has no `pool` and no `statementTimeoutMs`, so the pinned image need not know them). Each value that is set is written under
`database.pool` (or `database.statementTimeoutMs`) of the orchestrator's configuration file, [`docs/api/config.md`, "The pool"](../../docs/api/config.md#the-pool); a number out of its range
is refused at render, with the key.

| Value | Range | What it does |
|---|---|---|
| `orchestrator.database.pool.maxConnections` | 2 to 1000 (10) | the most connections one orchestrator process holds on `database.url`. Replicas x this is what reaches the database or the pooler |
| `orchestrator.database.pool.minConnections` | 0 to the size (0) | connections kept open when idle |
| `orchestrator.database.pool.acquireTimeoutMs` | 1 to 3600000 (30000) | how long a call waits for a connection before it fails |
| `orchestrator.database.pool.idleTimeoutMs` | 0 to 86400000 (0, never) | an idle connection above the minimum is closed after this |
| `orchestrator.database.pool.maxLifetimeMs` | 0 to 604800000 (0, never) | an idle connection this old is replaced |
| `orchestrator.database.statementTimeoutMs` | 0 to 3600000 (30000; 0 is none) | how long one statement of a request may run (`SET LOCAL statement_timeout`) |

### What it costs

With `instances: 3` and the pooler on with two pods, the starting resources above come to five pods where the default render has one, with
**1.7 CPU and 3.25Gi requested** (3 x 500m + 2 x 100m, 3 x 1Gi + 2 x 128Mi) and a memory limit of 6.5Gi, and **two more volumes of `storage.size`** (30Gi in all with the default 10Gi, on `longhorn`). The CloudNativePG operator is
not the chart's. These are the numbers of a starting point; a database that holds the chat of a few people is not known to need them, and a smaller one is a value.

### What stays on the database itself, and the agents

The orchestrator's `database.url` is the pooler's Service and its `database.directUrl` is the cluster's `-rw` Service. Direct: the migrations at boot (the migrator holds sqlx's
**session** advisory lock across its statements) and the `LISTEN` connection of the wakeup (`LISTEN` is session state), and the commands that open the database. Everything else goes through
the pooler: the request pool, the dispatcher, the inbox, the purge and sweep workers and the `NOTIFY`s. Why, and what was observed against PgBouncer 1.22.0, is in
[`docs/api/config.md`](../../docs/api/config.md#database-behind-a-pooler). **The agents' own databases (the chat's, the browser's, each coder's) are never pooled**: their URIs
are on the `-rw` Service as before, with the pooler on or off, and this change did not look at whether adam's run store could use a pooler. No NetworkPolicy changes: the chart's policies
do not restrict the databases ([Not in v0](#not-in-v0)), so the orchestrator reaches the pooler and the pooler reaches the primary.

### How the two URLs are built, and why that is safe

The orchestrator takes a URL as one secret (`{ env }` or `{ file }`), and a pooler is another host. The `uri` key of the app Secret names the cluster's own host, so with the pooler on
the Deployment does not mount it. It builds the two URLs instead, from the same Secret's `username`, `password` and `dbname`:

```yaml
- { name: ORCH_DB_USER,     valueFrom: { secretKeyRef: { name: another-agentic-db-app, key: username } } }
- { name: ORCH_DB_PASSWORD, valueFrom: { secretKeyRef: { name: another-agentic-db-app, key: password } } }
- { name: ORCH_DB_NAME,     valueFrom: { secretKeyRef: { name: another-agentic-db-app, key: dbname } } }
- name: ORCH_DB_POOLED_URL      # database.url:       { env: ORCH_DB_POOLED_URL }
  value: "postgresql://$(ORCH_DB_USER):$(ORCH_DB_PASSWORD)@another-agentic-db-pooler.<namespace>.svc:5432/$(ORCH_DB_NAME)"
- name: ORCH_DB_DIRECT_URL      # database.directUrl: { env: ORCH_DB_DIRECT_URL }
  value: "postgresql://$(ORCH_DB_USER):$(ORCH_DB_PASSWORD)@another-agentic-db-rw.<namespace>.svc:5432/$(ORCH_DB_NAME)"
```

* **No secret is in a ConfigMap or in the Deployment.** The ConfigMap holds two references (`url: { env: ... }`), and the Deployment holds `$(...)` references, which the kubelet fills
  in when it starts the container. `$(NAME)` is expanded from the variables declared above it, including those that come from a `secretKeyRef`, so the three Secret keys come first
  (*verified 2026-10-28* in the kubelet's `makeEnvironmentVariables`, Kubernetes v1.35.0; a reference to an undefined variable stays as the text `$(NAME)` and would fail to log in, which
  `pooler-e2e` would show). The password is then in the container's environment, as the agents' bearers already are, and in no mounted file.
* **The password needs no escaping.** CloudNativePG generates it with `password.Generate(64, 10, 0, false, true)`: 64 characters, no symbols, so only `a-z`, `A-Z` and `0-9`
  (*verified 2026-10-28* in CloudNativePG v1.30.1, `internal/controller/cluster_create.go`, and go-password v0.4.0). A URL carries those as they are, where the `uri` key
  escapes (`url.UserPassword`). A password you put in the app Secret yourself (the chart does not offer it) must be as plain, or the URL breaks; the render cannot see it. The e2e asserts that the generated one is.
* **The Secret keys** are `username`, `user`, `password`, `dbname`, `host`, `port`, `pgpass`, `uri`, `jdbc-uri`, `fqdn-uri` and `fqdn-jdbc-uri` (`pkg/specs/secrets.go`, v1.30.1); none is for a pooler, and `host` is always the `-rw` Service.
* The pooler authenticates the orchestrator's role by the role's own password through the `auth_query` CloudNativePG sets up for it, so no second credential exists.

An orchestrator that took the host apart from the credential (a `database.host`, say) would need none of this; that is a change to the orchestrator, not made here.

### Turn it on

1. `orchestrator.image.tag` at or after the commit that introduced `database.directUrl` (an older image refuses the key, exit 78). `deploy.yml` reads the pooler render through the pinned image once it is,
   and says so until then; `pooler-e2e` refuses to start before.
2. The CloudNativePG operator must know the `Pooler` kind (it is older than the `Database` kind, so any release this chart already needs has it: *unverified* below 1.30.1, which is the end-to-end's and the vendored schema's) and its default PgBouncer image must be 1.21 or later (1.25.2 in 1.30.1; *verified 2026-10-28*). A pinned `spec.pgbouncer.image` is not a value here: the operator's own choice is the one CloudNativePG tests.
3. `database.instances: 3` first, if you want replicas, and let the cluster settle (`kubectl get cluster`): CloudNativePG adds two instances and two volumes and does not restart the primary (*unverified* on netcup).
4. Then `database.pooler.enabled: true`. In one sync the Pooler, the new ConfigMap and the Deployment arrive together; the orchestrator may start before the Pooler's Service has an endpoint, fail to connect, and
   restart until it does (*unverified* on netcup). Turning it off again is the same change the other way: the orchestrator reads `uri` as before.

### The pooler's end-to-end on kind

[`tests/pooler-e2e`](tests/pooler-e2e/README.md) (`pooler-e2e.yml`) applies the chart's own objects to a kind cluster: three instances with the resources above and a pooler of two pods, then the orchestrator
image the chart pins, with the chart's configuration, a mock issuer and a mock agent. It asserts what the database and the pooler say about who connected. **It had not run when this was written.**

## An external database

The orchestrator's database may live on a PostgreSQL this chart does not make, such as one cluster shared by several services. Set `database.external.enabled: true` and
name a Secret of the release's namespace; **off by default**, and then nothing of it is rendered (the default render is `tests/golden`'s byte for byte).

| Value | What it does |
|---|---|
| `database.external.enabled` | renders no CloudNativePG `Cluster`, no `Database`, no managed role and no `Pooler`: `templates/cnpg-clusters.yaml` renders nothing |
| `database.external.existingSecret` | required: the Secret the orchestrator reads its connection string from. The deployer's own (an `ExternalSecret` of its own, say): no Secret of this chart is made or named for it |
| `database.external.uriKey` | the key of that Secret that holds the URI, default `uri`. It is mounted at the file the orchestrator has always read (`/run/secrets/db/uri`, `database.url: { file: ... }`), so the configuration is the same |
| `database.external.directUriKey` | optional: another key of the same Secret that holds the URI of the database **itself**. Empty (the default): no pooler, everything uses `uriKey`. Set: `uriKey` is the **pooled** URI (a PgBouncer, a CloudNativePG `Pooler` of another release, a managed pooler: the chart makes none), and the orchestrator reads the direct one from `/run/secrets/db/direct-uri` as `database.directUrl: { file: ... }`, so the migrations, the `LISTEN` connection and the commands go to the database and the requests to the pooler ([`docs/api/config.md`, "Database behind a pooler"](../../docs/api/config.md#database-behind-a-pooler); the pooler must be in transaction mode with `max_prepared_statements` above 0). The two keys must differ, and the orchestrator refuses two equal URLs at start. *Proven on renders only* |

The URI is `postgresql://<role>:<password>@<host>:5432/<database>`, with the password URL-escaped. The role must own its database and be able to create what the migrations make (the orchestrator
migrates at start). PostgreSQL 18 is the floor ([ADR 0107](../../docs/decisions/0107-the-sql-adapters-keep-their-rules-in-the-database.md)); the chart cannot check the external server's version,
and the orchestrator refuses an older one at its first migration (exit 78).

**Refused with it** (the render stops, `_validate.tpl`): `database.pooler.enabled` (a `Pooler` is a CloudNativePG object over a cluster of this release; put a pooler in front of the external
database and name it with `uriKey` and `directUriKey`), `backup.enabled` (back up the external database where it is made), `chat.enabled` and `browser.enabled` (their database `agent` and its role are made in the
release's own cluster), and `sharedDatabase.coders` or `sharedDatabase.coder` (the same; a coder reads its own database through its chart's `database.existingSecret`). `database.instances`,
`name`, `owner`, `storage`, `imageName` and `resources` are then not read. The chart's NetworkPolicies do not restrict the database ([Not in v0](#not-in-v0)); a policy of the cluster that
holds the database must admit this release's pods on 5432. *Proven on renders only* (`tests/render-check.sh`, "external:"); no external database was connected to.

## Backups

Continuous backups of the one database cluster, **off by default** (`backup.enabled: false`; the render is then exactly what it was without them, asserted by
`tests/render-check.sh`). They are the barman-cloud plugin of CloudNativePG (the in-tree `barmanObjectStore` is deprecated from CloudNativePG 1.26): the
Cluster archives its WAL to an S3 bucket as it is written and takes a base backup every day, and a restore makes a **new** cluster from them. Issue #151; the
decision is [ADR 0041](../../docs/decisions/0041-deployed-with-helm-on-kubernetes-secrets-by-externalsecret.md) (amended 2026-10-17). What it keeps, for how
long, and what it does not erase: [`docs/tester-note.md`](../../docs/tester-note.md), a draft for the owner.

| Object | What |
|---|---|
| `ObjectStore` `<fullname>-db` | `barmancloud.cnpg.io/v1`, the cluster's own name: `s3://<bucket>[/<prefix>]`, the endpoint when there is one, the credentials as references to the Secret below, `retentionPolicy: <backup.retention>`, the sidecar's `AWS_DEFAULT_REGION` and its other non-secret environment and resources |
| `ScheduledBackup` `<fullname>-db` | `method: plugin`, `backupOwnerReference: self`, `schedule: <backup.schedule.cron>` (**six fields, seconds first**), `immediate: <backup.schedule.immediate>` |
| `Cluster` `<fullname>-db` | gains `spec.plugins: [{ name: barman-cloud.cloudnative-pg.io, isWALArchiver: true, parameters: { barmanObjectName: <fullname>-db } }]` and nothing else; with `backup.serverName` set, `serverName: <that>` is in `parameters` too |
| `ExternalSecret` `<fullname>-db-backup` | two properties of `prod/another-agentic/env`, [`backup_s3_access_key_id` and `backup_s3_secret_access_key`](#the-aws-secret), into the Secret of the same name (keys `ACCESS_KEY_ID`, `ACCESS_SECRET_KEY`, label `cnpg.io/reload`, which a rotated key does not need: the sidecar re-reads the Secret at each call, [verified](#facts-and-where-they-come-from)). **In a file of its own, not `externalsecrets.yaml`**: the orchestrator's, the chat's, oauth2-proxy's and the search pod's pods carry a checksum of that file, so turning backups on restarts none of them (asserted: every other document of the render is the default's, byte for byte) |

```mermaid
sequenceDiagram
  participant AWS as AWS secret (backup_s3_*)
  participant ES as External Secrets
  participant K as Secret another-agentic-db-backup
  participant OP as CNPG operator and plugin
  participant PG as database pod (Postgres + plugin sidecar)
  participant S3 as S3 bucket
  ES->>AWS: read the two properties
  ES->>K: ACCESS_KEY_ID, ACCESS_SECRET_KEY
  OP->>PG: Cluster spec.plugins names the ObjectStore: the sidecar is added (the pod rolls)
  PG->>K: the sidecar reads the keys the ObjectStore names
  PG->>S3: every WAL segment, as it is written
  OP->>PG: ScheduledBackup: a base backup at once, then on the cron
  PG->>S3: base backup
  PG->>S3: every 30 minutes, delete what is older than the recovery window
  Note over OP,S3: restore: a NEW Cluster, bootstrap.recovery, reads the same store (examples/restore-cluster.yaml)
```

```mermaid
stateDiagram-v2
  [*] --> Off: backup.enabled false (the default)
  Off --> Rolling: enabled and synced, the Cluster gets the plugin
  Rolling --> Archiving: ContinuousArchiving is True
  Archiving --> Protected: the first base backup completes (LastBackupSucceeded True)
  Protected --> Protected: a base backup each day, the retention sweep
  Protected --> Failing: archiving or a backup fails
  Failing --> Protected: fixed, the next backup completes
  Protected --> Off: enabled false, archiving stops and the bucket is left as it is
```

### What the owner does, in this order

1. **The plugin and cert-manager are in the cluster.** The plugin needs CloudNativePG 1.26 or later (1.27 or later recommended), cert-manager, and must be installed in the
   **operator's namespace**; its Helm chart is `plugin-barman-cloud` (0.8.1, plugin v0.15.1 on 2026-10-17). `kubectl get crd objectstores.barmancloud.cnpg.io` says. Without it the
   sync fails on the `ObjectStore` (and the render of a deployment that does not turn backups on is untouched). Which CloudNativePG version netcup runs is *unverified*.
2. **A bucket of its own and an IAM user for it** (AWS S3, `eu-central-1`; a preview RustFS in the cluster is the other tested shape). The user may list, read, write and delete under the prefix and do
   nothing else; **it must not be the artifacts' user**: the orchestrator's pod reads those keys, and these can delete the backups (the chart refuses the same property names). The exact action list is
   *unverified* (barman-cloud's documentation has it; AWS was not used). Bucket lifecycle: if the bucket is versioned, a version that barman deletes survives as a non-current version until a rule expires it,
   so **set that rule so no version outlives the retention you tell testers** (the plugin's page suggests expiring current versions a few days after the window and non-current ones later: choose the numbers
   against [the tester note](../../docs/tester-note.md)).
3. **Add the two properties to the AWS secret** `prod/another-agentic/env` *before the sync*: `backup_s3_access_key_id` and `backup_s3_secret_access_key`. The ExternalSecret is the backups' own, so a missing
   property fails only that Secret, but the archiver then cannot sign, and **a Postgres whose archiver keeps failing keeps its WAL on the 10Gi volume** (PostgreSQL's behaviour; *unverified* here): watch `ContinuousArchiving`.
4. **Set the values** (the Application's `helm.valuesObject`), e.g. [`tests/backup-aws.values.yaml`](tests/backup-aws.values.yaml):
   ```yaml
   backup:
     enabled: true
     s3: { bucket: <the bucket>, region: eu-central-1 }   # + endpoint: <url> for an S3-compatible server
   ```
5. **Sync, and expect the database pod to roll once**: the Cluster gains a sidecar, so its pod is replaced; with `database.instances: 1` that is a short outage of everything that reads the database (*unverified*: it
   is how a changed pod spec is rolled, not something this chart has seen on netcup). The plugin puts `s3.region`, `sidecar.env` and `sidecar.resources` into the pod spec **when the pod is created** (*verified 2026-10-17*,
   [Facts](#facts-and-where-they-come-from)): a later change to one of them reaches the sidecar only at the pod's next restart, which the change itself may not cause (*unverified*), so restart the pod after it.
   `sidecar.resources` is empty by default, so the sidecar has **no requests or limits**: a namespace with a ResourceQuota or a LimitRange that asks for them on every container refuses the pod until they are set
   (the Kubernetes rule, *unverified* here; the netcup namespace was not checked).
6. **Look.** The first base backup is taken at once (`immediate`):
   ```sh
   kubectl -n another-agentic-system get scheduledbackup,backup
   kubectl -n another-agentic-system get cluster another-agentic-db -o jsonpath='{range .status.conditions[*]}{.type}={.status}{"\n"}{end}'   # ContinuousArchiving, LastBackupSucceeded
   kubectl -n another-agentic-system get objectstore another-agentic-db -o jsonpath='{.status.serverRecoveryWindow}'   # the first recoverability point and the last good backup
   kubectl cnpg status another-agentic-db -n another-agentic-system   # the kubectl plugin, if installed
   ```
   If the first backup ran while the pod was still rolling and failed (*unverified* that it can), take one by hand, the plugin's documented command:
   `kubectl cnpg backup another-agentic-db -n another-agentic-system --method=plugin --plugin-name=barman-cloud.cloudnative-pg.io`; WAL without a base backup restores nothing.
7. **Restore once, before relying on it** ([below](#restore)). A backup nobody has restored is a guess.

### The values

| Key | Default | What |
|---|---|---|
| `backup.enabled` | `false` | everything above; off, none of it is rendered and the settings below are not read. Refused: a string or a number |
| `backup.s3.bucket`, `.region` | `""`, `""` (both **required** when on) | the bucket (3 to 63 of `a-z`, `0-9`, `-`, `.`; without an endpoint no dot, the rule of the artifacts' bucket, stricter than boto3 may need: *unverified*) and its region (the sidecar's `AWS_DEFAULT_REGION`; `us-east-1` for a server that has none) |
| `backup.s3.endpoint`, `.prefix` | `""`, `""` | empty endpoint is AWS S3; another server is its http(s) URL (no credentials, query, fragment, white space or quote). The prefix is a folder (`A-Z a-z 0-9 . _ - /`, at most 128, no `..`, no segment that is only a dot): the plugin adds the server name below it |
| `backup.serverName` | `""` | the server name the cluster archives under, below the prefix; **empty: the cluster's own name**, which is right until a restore. After [replacing a lost cluster](#replace-a-lost-cluster) set a **new** one (lower-case letters, digits and `-`, a letter or a digit at both ends, at most 63; a string, so `--set-string` for digits): rendered as `parameters.serverName` of the Cluster's plugin entry only when set (*verified 2026-10-17*: the plugin reads it there, [Facts](#facts-and-where-they-come-from)). The `ObjectStore` never gets one |
| `backup.retention` | `28d` | a recovery window, `<n>d` or `<n>w`, **at most 28 days** (`28d`, `4w`). Refused: `29d`, `30d`, `5w`, the unit `m`, 0, no unit. Why 28 and not 30: [below](#how-long-a-deleted-thread-stays-in-the-backups) |
| `backup.schedule.cron`, `.immediate` | `0 17 3 * * *`, `true` | **six fields, seconds first** (CloudNativePG's cron); every day at 03:17:00 UTC. A Unix line of five fields is refused. The chart checks the count and the characters only: CloudNativePG parses the schedule when the `ScheduledBackup` is applied and refuses one that does not parse (*verified 2026-10-17*, `internal/webhook/v1/scheduledbackup_webhook.go`), so a wrong range fails the sync of that object |
| `backup.wal.compression`, `backup.data.compression` | `gzip`, `gzip` | bzip2, gzip, lz4, snappy, xz, zstd for the WAL; bzip2, gzip, snappy for the base backup (the catalog schema's lists) |
| `backup.sidecar.env`, `.resources` | `[]`, `{}` | non-secret `{ name, value }` for the backup sidecar (a name with SECRET, KEY, TOKEN or PASSWORD is refused, and `AWS_DEFAULT_REGION`, which `s3.region` sets), and `requests`/`limits` (none by default: see step 5 of the list above). They are injected when the pod is created, so a change needs a restart of the pod. An S3-compatible server that fails with an `x-amz-content-sha256` error wants `AWS_REQUEST_CHECKSUM_CALCULATION` and `AWS_RESPONSE_CHECKSUM_VALIDATION` set to `when_required` ([plugin issue #393](https://github.com/cloudnative-pg/plugin-barman-cloud/issues/393)) |
| `externalSecrets.properties.backupS3AccessKeyId`, `backupS3SecretAccessKey` | `backup_s3_access_key_id`, `backup_s3_secret_access_key` | [the two new properties](#the-aws-secret); read only with `backup.enabled`. Refused: empty (with ExternalSecrets on), equal to each other, or the artifacts' properties |

With `externalSecrets.enabled: false` no ExternalSecret is rendered and the Secret `<fullname>-db-backup` (keys `ACCESS_KEY_ID`, `ACCESS_SECRET_KEY`) is the deployment's own.

### How long a deleted thread stays in the backups

The retention is a **recovery window**: the plugin keeps every backup and WAL needed to restore to any moment in the last `backup.retention`, which includes the newest base backup older than the window, and it
deletes an obsolete backup only "after the next backup completes", as its page says. So with a daily backup a window of W days keeps data for about **W+1 days**, and up to W+2 if a deletion waits for the next
backup (*unverified* in a cluster; the sidecar's sweep runs every 30 minutes). With the default `28d` a thread that was deleted today is gone from the bucket after about **29 days**, and within 30. That is why the
chart accepts **a window of at most 28 days** (`28d` or `4w`; `29d`, `30d` and `5w` are refused) and testers are told "within about 30 days": a ceiling of 30 days would keep data for 31 or 32. A longer keep is a decision
about people's threads, not a value. Switching backups off does **not** erase the bucket and the sweep stops with the sidecar: the data stays until someone deletes it.

The sweep is **per server name** (the plugin deletes by policy under the server name of the Cluster's plugin entry only: *verified 2026-10-17*, [Facts](#facts-and-where-they-come-from)), so after [a cutover to a new server
name](#replace-a-lost-cluster) the old server's files **no longer expire by themselves**: delete them, or give their prefix a lifecycle rule of the bucket, once the new cluster is proven, inside the time you told testers.
`docs/tester-note.md` says all of this to testers. The stored secrets' key is in the AWS secret and not in the database ([the key](#the-key-of-the-stored-secrets-adr-0046-slice-3)): a restored database
holds only sealed envelopes, so **keep the AWS secret's history as you keep the backups**, or every stored credential is lost.

### Restore

CloudNativePG restores into a **new** cluster, never in place. There are two examples, for two situations:

| | [`examples/restore-cluster.yaml`](examples/restore-cluster.yaml) | [`examples/restore-cutover.yaml`](examples/restore-cutover.yaml) |
|---|---|---|
| For | trying the backups, beside the running cluster | replacing a cluster that is **lost** |
| Cluster | `another-agentic-db-restore` | `another-agentic-db`, the name the applications use |
| Archives afterwards | no: it has no `plugins` entry on purpose (a restored cluster that archived would write into the bucket beside the source) | yes, under a **new server name** (`backup.serverName`) |
| Reads from | the ObjectStore `another-agentic-db` and the server name `another-agentic-db` (the cluster's own, or its `backup.serverName`; a different name finds nothing) | the same |

Both must have `storage.size`, `storage.storageClass` and the image equal to the deployment's `database.storage.size`, `database.storage.storageClass` and `database.imageName` (empty: the operator's default image): a smaller
volume cannot hold the data and another Postgres major cannot read it. Neither names a `secret`, so **CloudNativePG generates the restored cluster's app Secret** (`another-agentic-db-restore-app`, or `another-agentic-db-app`) **with a new random
password for the owner `orchestrator`** (`recovery.md`, "Configure the application database"; *verified 2026-10-17*): it matters at a cutover, below. A point in time is `recoveryTarget.targetTime` (the examples show where).

#### Try a restore

```sh
kubectl -n another-agentic-system get objectstore another-agentic-db -o jsonpath='{.status.serverRecoveryWindow}'   # what can be restored
kubectl -n another-agentic-system apply -f deploy/chart/examples/restore-cluster.yaml
kubectl -n another-agentic-system get cluster another-agentic-db-restore -w                                          # wait for "Cluster in healthy state"
kubectl -n another-agentic-system exec another-agentic-db-restore-1 -c postgres -- psql -d orchestrator -c 'select count(*) from threads'
kubectl -n another-agentic-system delete cluster another-agentic-db-restore                                          # the test is over (its volume goes with it)
```

The database and its owner (`orchestrator`) are named in the examples because they are not CloudNativePG's default `app`; the roles of the other agents come back with the data, and their passwords are the Secrets
that already exist (the operator does not back up Secrets).

#### Replace a lost cluster

Only when `another-agentic-db` is gone for good: if it is merely unhealthy, repair it. A restore returns the data up to the last archived WAL segment, so the minutes before the loss are not in it. The restored cluster keeps the
name the applications use, so the Service `another-agentic-db-rw` and the Secret `another-agentic-db-app` are its. It archives under a **new server name**, because CloudNativePG refuses to archive into a path that already holds
another server's files (the check fails with `WAL archive check failed for server …: Expected empty archive`, and the pod stays in `Setting up primary`: *verified 2026-10-17*, cloudnative-pg `docs/src/recovery.md`), and the old
name's path does. Nothing below has run on a cluster: rehearse it in a scratch namespace first if you can, and keep the old server's files until it has worked.

1. **Stop Argo CD's sync of the Application** (its automated sync is set in home-os). With it on, Argo creates an empty `another-agentic-db` (`initdb`) as soon as the lost one is gone; that cluster cannot archive into the
   old path, and it holds the name.
2. **Remove the lost Cluster**, or the empty one Argo made, from the namespace: `kubectl -n another-agentic-system delete cluster another-agentic-db`. Never a cluster whose volume still holds the data.
3. **Choose a new server name** with no folder in the bucket (`aws s3 ls s3://<bucket>/<prefix>/` lists the servers'), for example `another-agentic-db-2`, and write it in a copy of `examples/restore-cutover.yaml` under
   `plugins[].parameters.serverName`. In the same file `externalClusters[].plugin.parameters.serverName` is the **old** one: the lost cluster's name, or the `backup.serverName` it had. Set `storage` and the image as above.
4. **Have the ObjectStore and the credentials in the namespace.** They are there if the namespace survived and Argo had not pruned them
   (`kubectl -n another-agentic-system get objectstore another-agentic-db` and `get secret another-agentic-db-backup`). If not, render the chart's file that makes them with the deployment's values (the Application's
   `helm.valuesObject`, saved as `values.yaml`) and apply it by hand while the sync is stopped:
   ```sh
   helm template another-agentic-system deploy/chart -n another-agentic-system -f values.yaml -s templates/cnpg-backup.yaml | kubectl -n another-agentic-system apply -f -
   ```
   The file holds the ObjectStore, the ScheduledBackup (it has no Cluster to back up until step 5; what `immediate` does meanwhile is *unverified*, and step 9 takes a backup by hand) and, with `externalSecrets.enabled`, the
   ExternalSecret that makes the Secret from the AWS secret (External Secrets Operator and the two AWS properties must be there). With `externalSecrets.enabled: false` the Secret `another-agentic-db-backup` (keys
   `ACCESS_KEY_ID` and `ACCESS_SECRET_KEY`) is yours to create.
5. **Restore**: `kubectl -n another-agentic-system apply -f restore-cutover.yaml` (your copy), then `kubectl -n another-agentic-system get cluster another-agentic-db -w` until `Cluster in healthy state`. If the pod's log
   says `Expected empty archive`, the new server name was not new.
6. **Make the live Cluster one the chart can take over.** Argo renders this Cluster with `bootstrap.initdb`, the restored one has `bootstrap.recovery`, and CloudNativePG's webhook refuses two bootstrap methods
   (`Only one bootstrap method can be specified at a time`: *verified 2026-10-17*, cloudnative-pg `internal/webhook/v1/cluster_webhook.go`), which is what a sync would ask for. Remove the recovery and its source from the live object:
   ```sh
   kubectl -n another-agentic-system patch cluster another-agentic-db --type=json -p '[{"op":"remove","path":"/spec/bootstrap"},{"op":"remove","path":"/spec/externalClusters"}]'
   ```
   Nothing refuses a change of the bootstrap on a running Cluster, and `initdb` is the method when none is given (*verified 2026-10-17*, the same file and `api/v1/cluster_types.go`); that the operator then ignores the `initdb` that the sync adds to a running cluster is *unverified*.
7. **Put `backup.serverName: another-agentic-db-2` in the Application's values, commit it, and only then turn the sync back on.** In that order: a sync without the value would put the plugin entry back on the
   cluster's own name, which is the old path. The sync then adds the managed roles and the `Database` objects, which adopt the databases the restore brought back (*unverified*, like the adoption described under *One database cluster*).
8. **Restart the orchestrator**: `kubectl -n another-agentic-system rollout restart deployment/another-agentic-orchestrator`. CloudNativePG made `another-agentic-db-app` anew, with a new random password for `orchestrator`, and the
   orchestrator reads its connection string from that Secret as a file at start. The chat agent and the coders keep their roles' passwords (they are in the restored data and in their own Secrets: *unverified*); look at their logs.
9. **Take a base backup and look** (step 6 of [the list above](#what-the-owner-does-in-this-order)): the new server has none until one completes, and WAL without a base backup restores nothing.
   `kubectl cnpg backup another-agentic-db -n another-agentic-system --method=plugin --plugin-name=barman-cloud.cloudnative-pg.io`, then `ContinuousArchiving`, `LastBackupSucceeded` and `serverRecoveryWindow`.
10. **Deal with the old server's folder.** It stays in the bucket and no longer expires ([above](#how-long-a-deleted-thread-stays-in-the-backups)). Keep it until the new cluster has run well, then delete it or give its prefix a
    lifecycle rule: it holds people's threads.

The restore on netcup is the proof the chart does not have (see *Unverified*). The same restore on a kind cluster is what [the end-to-end below](#the-end-to-end-on-kind) does; it passed in CI (run 39008626108 at `0e017d3`, *verified 2026-10-17* in its log).

### The end-to-end on kind

[`.github/workflows/backup-e2e.yml`](../../.github/workflows/backup-e2e.yml) (job `backup-e2e`, 40 minutes at most; on a pull request that touches the database objects, `_validate.tpl`, the values, the two restore examples or
[`tests/backup-e2e/`](tests/backup-e2e), weekly, and on demand; **required by nothing**) runs [`tests/backup-e2e/backup-e2e.sh`](tests/backup-e2e/backup-e2e.sh) on a fresh kind cluster. It installs cert-manager, the CloudNativePG operator
and the barman-cloud plugin from their charts, each pinned by version and SHA-256 with its sources ([`UPSTREAM`](tests/backup-e2e/UPSTREAM)), and a RustFS (the image of `compose.yaml`) as the S3 server. It then applies **the chart's own
objects**, `helm template -s templates/cnpg-clusters.yaml -s templates/cnpg-backup.yaml` with [`tests/backup-e2e/values.yaml`](tests/backup-e2e/values.yaml) over `examples/netcup.values.yaml` (backups on, no chat agent, ExternalSecrets off so that the
Secret `another-agentic-db-backup` is the test's, a cron of every minute, the checksum workaround of [`sidecar.env`](#the-values) set because RustFS is an S3-compatible server and the failure it guards against would hide the rest), and
[`examples/restore-cluster.yaml`](examples/restore-cluster.yaml) **as it is written**: the kind cluster is given a StorageClass named `longhorn`, the chart's default and the example's, with the provisioner of `standard`.

```mermaid
sequenceDiagram
  participant T as backup-e2e.sh
  participant K as kind cluster (operator, plugin, cert-manager)
  participant PG as database pod (Postgres + sidecar)
  participant S3 as RustFS
  T->>K: install the three charts (pinned, checksummed), RustFS and its bucket
  T->>K: apply the chart's Cluster, ObjectStore and ScheduledBackup
  T->>PG: the orchestrator's migrations as the owner, thread A, switch the WAL segment
  PG->>S3: WAL segment (the plugin's sidecar)
  K->>S3: a base backup that started after thread A (the ScheduledBackup, every minute)
  T->>K: suspend the schedule, wait for no backup to run
  T->>PG: thread B, switch the WAL segment
  PG->>S3: the segment that holds B (waited for in pg_stat_archiver and in the bucket)
  T->>K: apply examples/restore-cluster.yaml
  K->>S3: read the newest base backup and the WAL
  T->>K: SELECT title FROM threads on the restored cluster returns A (base backup) and B (WAL)
  T->>S3: still one server folder (the restored cluster archives nothing)
```

```mermaid
stateDiagram-v2
  [*] --> Guarded: a kind-* context, no CRDs of the three, no namespace of its names
  Guarded --> Installed: charts downloaded and checksummed, three Helm releases, RustFS, bucket
  Installed --> Archiving: Cluster Ready, ContinuousArchiving True
  Archiving --> BackedUp: a Backup made by the plugin after thread A is completed, base backup and WAL in the bucket
  BackedUp --> WalOnly: schedule suspended, thread B archived in the WAL
  WalOnly --> Restored: restore-cluster.yaml Ready, both titles returned
  Restored --> Clean: no new server folder, no credential in a log
  Clean --> [*]: schedule, clusters, releases, namespaces, CRDs and StorageClass removed
  Guarded --> [*]: refused
  Installed --> [*]: failed, state printed, removed
  Archiving --> [*]: failed, state printed, removed
  BackedUp --> [*]: failed, state printed, removed
  WalOnly --> [*]: failed, state printed, removed
  Restored --> [*]: failed, state printed, removed
```

What it asserts: the Cluster has the plugin's sidecar and its condition `ContinuousArchiving` becomes True (the instance manager sets it after each `wal-archive` run that does not fail; here the run is the plugin's upload, and the WAL objects in the bucket prove it); a `Backup` of the `ScheduledBackup`, made **after** thread A was written, is `completed`, with
`method: plugin` and a backup id, and `LastBackupSucceeded` is True and the `ObjectStore`'s `status.serverRecoveryWindow` names a first recoverability point and a last good backup (the checks of step 6 of [the list](#what-the-owner-does-in-this-order));
the bucket holds `<prefix>/another-agentic-db/base/<backup id>/backup.info` and WAL under `wals/`; with the schedule suspended, a second thread is written, its segment is switched and waited for in `pg_stat_archiver` and in the bucket, so **only the WAL has it**;
the restored cluster is Ready, `SELECT title FROM threads` as the owner `orchestrator` returns both titles, with the source's tables, and the bucket still holds one server folder after a WAL switch of the restored cluster. No credential of the run is in a log or in an object. It
installs only on a cluster that is `kind-*` (`BACKUP_E2E_ALLOW_ANY_CONTEXT=1` for another throwaway one) that has none of the three CRDs, and removes what it made. Locally, on a cluster of its own:

```sh
kind create cluster --name backup-e2e --image "$(sed -n 's/^kind_node_image=//p' deploy/chart/tests/backup-e2e/UPSTREAM)"
sh deploy/chart/tests/backup-e2e/backup-e2e.sh            # about 6 minutes in CI (run 39008626108), most of it image pulls
sh deploy/chart/tests/backup-e2e/backup-e2e.sh render     # helm only: the objects it would apply
kind delete cluster --name backup-e2e
```

What it does **not** prove: netcup (its CloudNativePG version, Argo CD, storage class, the pod rolling when the Cluster gains the plugin, an AWS bucket and its IAM user), the ExternalSecret that makes the credentials, the retention (nothing here ages a backup), the cutover of
[*Replace a lost cluster*](#replace-a-lost-cluster), a point in time, or a database with the chat agent's and the coders' roles. **Status: written on 2026-10-17 where no container daemon runs.** The script was walked end to end against a fake `kubectl` with a real RustFS (the
pinned image, run as a process), a real PostgreSQL 16 (the migrations, the inserts, `pg_stat_archiver`) and the real `helm template`, and the objects it applies were validated against the vendored CRD schemas; the cluster half, the three charts, the operator, the plugin, a
base backup, WAL archiving through the plugin and the restore, **is unverified until the first run of the job**. It runs the operator's default PostgreSQL image (18.6 at CloudNativePG 1.30.1), the orchestrator's own tests PostgreSQL 16.

### Facts and where they come from

*Verified 2026-10-17*, by reading, against these (a path below is under the base named first in its bullet; the module proxy serves the tagged sources, so what was read is the code that ships):
[plugin docs and API](https://raw.githubusercontent.com/cloudnative-pg/plugin-barman-cloud/main/) (`main`), [CloudNativePG docs and API](https://raw.githubusercontent.com/cloudnative-pg/cloudnative-pg/main/) (`main`),
[the charts](https://raw.githubusercontent.com/cloudnative-pg/charts/main/charts/) (`main`), [the plugin v0.15.1](https://proxy.golang.org/github.com/cloudnative-pg/plugin-barman-cloud/@v/v0.15.1.zip) and
[barman-cloud v0.6.0](https://proxy.golang.org/github.com/cloudnative-pg/barman-cloud/@v/v0.6.0.zip) (module zips), and [external-secrets](https://raw.githubusercontent.com/external-secrets/external-secrets/main/pkg/controllers/externalsecret/externalsecret_controller_template.go) (`main`).

- The plugin needs CloudNativePG 1.26 or later (1.27 recommended) and cert-manager; it is installed in the operator's namespace (cloudnative-pg/plugin-barman-cloud, `web/docs/intro.md`, `web/docs/installation.mdx`). Charts `main`: `cloudnative-pg` 0.29.1 (operator 1.30.1), `plugin-barman-cloud` 0.8.1 (plugin v0.15.1) (cloudnative-pg/charts, both `Chart.yaml`).
- `ObjectStore` (`barmancloud.cnpg.io/v1`): `spec.configuration.destinationPath`, `endpointURL`, `s3Credentials` as `{ name, key }` Secret references, `wal`/`data.compression`; `spec.retentionPolicy` matches `^[1-9][0-9]*[dwm]$` (months allowed by the plugin, refused by this chart); `spec.instanceSidecarConfiguration.env`, `.resources`, `.retentionPolicyIntervalSeconds` (default 1800); `serverName` must stay empty (`api/v1/objectstore_types.go`, `web/docs/usage.md`).
- `Cluster.spec.plugins`, the `ScheduledBackup` with `method: plugin` and `pluginConfiguration.name`, and the restore through `bootstrap.recovery.source` and `externalClusters[].plugin` with `barmanObjectName` and `serverName` (`web/docs/usage.md`, `web/docs/concepts.md`); the schedule has six fields, seconds first (cloudnative-pg `docs/src/backup.md`, "Cron Schedule"); `bootstrap.recovery.database` and `.owner` for a non-default database (`docs/src/recovery.md`); the operator does not back up the Secrets (`docs/src/backup.md`, `docs/src/recovery.md`).
- Retention is a recovery window enforced with `barman-cloud-backup-delete --retention-policy "RECOVERY WINDOW OF n …"`; the first valid backup is the newest completed before the window; older ones go "after the next backup completes" (`web/docs/retention.md`). The sidecar sweeps on the primary only, every `retentionPolicyIntervalSeconds` (plugin v0.15.1, `internal/cnpgi/instance/retention.go`), and **per server name**: it calls `DeleteBackupsByPolicy` with the server name of the Cluster's plugin entry, so the files of another server name are never swept (same file).
- `serverName` is a parameter of the Cluster's plugin entry (`web/docs/parameters.md`, `web/docs/usage.md`: "use the `serverName` plugin parameter in the Cluster configuration"). Plugin v0.15.1 reads `plugin.Parameters["serverName"]` of the enabled entry named `barman-cloud.cloudnative-pg.io` and defaults to the cluster's name (`internal/cnpgi/operator/config/config.go`, `NewFromCluster`); that name is used to archive WAL, to take backups and to sweep (`internal/cnpgi/common/wal.go`, `instance/backup.go`, `instance/retention.go`). A recovery source's `serverName` defaults to the cluster's name too (same function).
- The sidecar reads the S3 keys from the Secret **at each call**: archiving (`internal/cnpgi/common/wal.go`), the base backup (`instance/backup.go`) and the sweep (`instance/retention.go`) each call barman-cloud's `EnvSetCloudCredentialsAndCertificates`, which does a `client.Get` of the Secret (barman-cloud v0.6.0 `pkg/credentials/env.go`, `extractValueFromSecret`; plugin v0.15.1 `go.mod` requires v0.6.0). A rotated key is used by the next call, with no restart and no `cnpg.io/reload`; that label's text in the plugin's `object_stores.md` is about the endpoint CA Secret and carries a TODO about whether it applies to the plugin.
- `instanceSidecarConfiguration.env` and `.resources` are copied into the pod spec by the lifecycle hook when the operator creates the pod (plugin v0.15.1 `internal/cnpgi/operator/lifecycle.go`, `reconcilePod` and `reconcilePodSpec`; `lifecycle_envs.go`; `lifecycle_resources.go`): the sidecar's environment is the pod's, and `resources` is empty when the ObjectStore sets none. That the operator rolls a pod by itself when the ObjectStore's env or resources change is *unverified*.
- CloudNativePG (`main`): a Cluster with two bootstrap methods is refused with "Only one bootstrap method can be specified at a time", and the bootstrap is not among the checks on a changed Cluster, nor does its type carry an immutability rule on it, and `initdb` is the method when none is given (`internal/webhook/v1/cluster_webhook.go`, `validateBootstrapMethod`, `validateClusterChanges`; `api/v1/cluster_types.go`); a `ScheduledBackup`'s schedule is parsed with a cron parser and refused if it does not parse (`internal/webhook/v1/scheduledbackup_webhook.go`); a recovery without a named `secret` gets an app Secret with a random password, and a cluster whose archive path already holds files stays in `Setting up primary` with `Expected empty archive` (`docs/src/recovery.md`, "Configure the application database", "Restoring into a Cluster with a Backup Section").
- `s3Credentials.region` is a Secret reference that becomes `AWS_DEFAULT_REGION` for barman-cloud (cloudnative-pg/barman-cloud v0.6.0, `pkg/credentials/env.go`); the commands run with the sidecar's own environment as their base (plugin v0.15.1, `internal/cnpgi/instance/retention.go`, `…/restore/restore.go`, `os.Environ()`), so `instanceSidecarConfiguration.env` reaches them, and the sidecar of a recovery source gets its store's `env` (`internal/cnpgi/operator/lifecycle_envs.go`). That the restore job does see it is *unverified* (the code path was read, not run).
- The plugin makes a `Role` that reads exactly the Secrets the ObjectStore names (`internal/cnpgi/operator/specs/role.go`); the Cluster's conditions are `ContinuousArchiving` and `LastBackupSucceeded` (cloudnative-pg `api/v1/cluster_types.go`); `status.serverRecoveryWindow` holds `firstRecoverabilityPoint` and `lastSuccessfulBackupTime` (`objectstore_types.go`).
- The conditions and objects the end-to-end reads (*verified 2026-10-17* by reading CloudNativePG v1.30.1 and plugin v0.15.1 from the module proxy; none of it run): the instance manager's `wal-archive` command, PostgreSQL's `archive_command`, sets `ContinuousArchiving` True after each run that does not fail, through the plugin or not, and the plugin sets no condition of its own; for a cluster with no archiver configured (a restored cluster with no `plugins` entry) the run does nothing and succeeds, so the condition is True there and proves nothing (`internal/cmd/manager/walarchive/cmd.go`, `pkg/management/postgres/archiver/archiver.go`, `pkg/management/postgres/webserver/local.go`; the first run of the end-to-end showed it: the restored cluster said True and wrote nothing to the bucket). With backups on, a failing upload makes it False, so it is still the health signal of the live cluster; a plugin backup sets `LastBackupSucceeded` (`pkg/management/postgres/webserver/plugin_backup.go`); a `Backup` that a `ScheduledBackup` makes carries the label `cnpg.io/scheduled-backup=<its name>`, and its phases are pending, started, running, finalizing, completed, failed and walArchivingFailing (`api/v1`); the plugin writes `status.serverRecoveryWindow` after each backup (`internal/cnpgi/instance/recovery_window.go`). The plugin's sidecar is a native sidecar, an init container named `plugin-barman-cloud` with `restartPolicy: Always`, and for a cluster that only recovers from a store (`restore-cluster.yaml`) it is in the pod until the cluster has a primary, after which CloudNativePG rolls the pod to drop it (`internal/cnpgi/operator/lifecycle.go`, `shouldInjectBarmanSidecar`): the restored cluster may restart once after it was first Ready. The layout barman-cloud writes into the bucket (`<server>/base/<backup id>/backup.info`, `<server>/wals/<16 hex>/<segment>[.gz]`) is from barman's documentation, not from a file read here.
- A target Secret of an ExternalSecret whose template has only metadata keeps the keys of `data` (external-secrets `externalsecret_controller_template.go`: no data template means the fetched keys are included).
- The CRD schemas CI validates against are the datree catalog's at the commit the other CNPG schemas come from ([tests/schemas](tests/schemas/README.md)).

*Unverified* (the owner's first sync and the restore show it): the plugin and cert-manager on netcup, and the CloudNativePG version there; that the pod rolls once and how long it is away; the first base backup and the WAL in the bucket; a restore; the cutover of *Replace a lost cluster* as a whole (the patch that removes the bootstrap, the sync that follows, the roles' passwords, `immediate` before the Cluster exists); that
the restore job gets the region; that a change to `s3.region`, `sidecar.env` or `sidecar.resources` rolls the pod by itself; the sidecar's resources in a namespace with a ResourceQuota or a LimitRange; the bucket policy's exact actions and S3 versioning's effect on the stated retention;
that the sidecar runs under the namespace's Pod Security `restricted` level; the database pods have **no NetworkPolicy** (see *Not in v0*), so their egress to S3 is open, and one added later must allow it.

## Sharing a thread

A person can share a thread by a revocable link ([ADR 0040](../../docs/decisions/0040-thread-sharing-by-revocable-link.md); `sharing` of
[the configuration](../../docs/api/config.md#sharing); the web's dialog and the page `/s/<token>`). The chart enables it with one value,
`sharing.mode`, **`disabled` by default**: the render then has no `sharing` key in the configuration, no `thread.share` in any role, no extra
route in the edge and no extra file in the orchestrator's Secret, so a deployment that never turns it on sees no difference (asserted by
`tests/render-check.sh`).

| `sharing.mode` | Who reads a link | The chart writes |
|---|---|---|
| `disabled` | nobody (a link already made answers 404) | nothing |
| `internal` | a signed-in person with a role that holds `thread.read`, who has the link | `sharing: { mode: internal, secret: { file } }`; `thread.share` is added to the roles of `sharing.roles`; the ExternalSecret reads `sharing_secret`. **No edge change**: `/s/<token>` is behind sign-in like the rest, and a person with no session is sent to sign in and back to the link |
| `public` | anybody with the link, signed in or not | the same, with `public: { stepIo, files }` (both `false`: a public reader sees step labels, not their input and output, and cannot open the thread's files), **and the edge's public routes** |

**The edge's public routes (`public` only)** are exactly these, each GET and HEAD only, each before the route it would otherwise fall into,
none behind oauth2-proxy, each dropping the client's `Authorization` and `X-Auth-Request-Email` before the request goes on:

| Path | To | Why |
|---|---|---|
| `/api/public/shared/*` | orchestrator | the shared view and its files (`GET /api/public/shared/{token}`, `.../artifacts/{sha256}`) |
| `/agui/public/shared/*` | orchestrator | the replay and follow stream of the shared thread (`GET /agui/public/shared/{token}/connect`) |
| `/s/*`, `/_next/static/*`, `/favicon.ico`, `/icon.svg`, `/apple-icon.png`, `/manifest.webmanifest`, `/brand/*` | web | the page and what it is made of; the page holds no data, it asks the two routes above for it |

These are the paths the web uses (`web/src/features/sharing`: `sharedPath` is `/s/<token>`, the reader calls `GET /api/shared/{token}` and, on a
401, `GET /api/public/shared/{token}`, and streams `/agui/shared/{token}/connect` or `/agui/public/shared/{token}/connect`; its static files
are Next's `/_next/static` and the icons of `web/src/app` and `web/public/brand`), narrower than ADR 0040's `/api/public/*` and
`/agui/public/*`: the orchestrator mounts nothing else under `public`, and a route added there later stays behind sign-in until it is listed in
[`files/Caddyfile`](files/Caddyfile). Everything else is unchanged, fail closed: `/api/shared/*` and `/agui/shared/*` (the signed-in readers) answer
401 without a session, `/`, `/threads/*` and anything unlisted redirect to sign in (but `/config.json`, the web's runtime configuration, which the page reads with no credentials before anything else and which holds no secret: it is public with or without sharing), `/thread-tools/*` is 404, and a POST, PUT or DELETE to a
public path is routed as before (401). The orchestrator's own rate limit (per link and in all, ADR 0040 section 10) is what limits the public
routes: it is per process and the numbers are the ADR's, *unverified* under load. A limit per client address at the Ingress is [an option of the chart, off by default](#a-limit-per-client-at-the-edge) (issue #284); it does not replace that one.

```mermaid
sequenceDiagram
  participant R as Reader (no session)
  participant E as edge (Caddy)
  participant P as oauth2-proxy
  participant W as web
  participant O as orchestrator
  R->>E: GET /s/token
  E->>W: page (no sign-in, identity headers dropped)
  W-->>R: the page
  R->>E: GET /api/shared/token
  E->>P: forward_auth
  P-->>E: 401
  E-->>R: 401
  R->>E: GET /api/public/shared/token
  E->>O: no sign-in, Authorization dropped
  O-->>R: the shared view, or the one 404
  R->>E: GET /agui/public/shared/token/connect
  E->>O: stream
```

```mermaid
stateDiagram-v2
  [*] --> Private: every thread starts so
  Private --> Shared: the owner shares (needs thread.share)
  Shared --> Shared: widen, narrow, new link
  Shared --> Private: the owner stops sharing (needs only ownership)
  Shared --> Private: the thread is deleted (ADR 0043)
  Shared --> Capped: the deployment lowers sharing.mode
  Capped --> Shared: the deployment raises it again
```

Roles: `thread.share` is a permission, so a role needs it to make a link (revoking one needs only ownership). The chart adds it to the roles
named in `sharing.roles` (default `user` and `admin`) when sharing is on, so the deployment's `auth.roles` need not repeat it; a role you
write yourself and leave out of `sharing.roles` cannot share. The key is `sharing_secret`, a `{ file }` reference like every other secret.
Turning it on is the value, the AWS property (add it **before** the sync, or the orchestrator's whole ExternalSecret fails and the pod does not
start) and an orchestrator image that has the `sharing` section: the pinned tag has it (*verified 2026-10-04*: `sha-50bc46c` is after `4d9abeb`,
the backend of ADR 0040, and the chart's CI reads the public render through the pinned image with `--print-config`). Start with `internal`; the
ADR's order is `public` only after the limiter, which the orchestrator always builds with `public`. **Before `public`, check whether the
Traefik ingress logs request paths** (a link is a capability in the path): *unverified*, ADR 0040 section 11 says to check it first.

## A limit per client at the edge

The chart can limit how fast one client address may call the host: a Traefik [`RateLimit`](https://doc.traefik.io/traefik/reference/routing-configuration/http/middlewares/ratelimit/)
middleware (`traefik.io/v1alpha1`, a custom resource of the cluster's Traefik) that the chart renders and names on its own `Ingress` with the annotation
`traefik.ingress.kubernetes.io/router.middlewares: <namespace>-<name>@kubernetescrd` (issue #284; [ADR 0040](../../docs/decisions/0040-thread-sharing-by-revocable-link.md) section 10,
amended 2026-10-28). It is **off by default**, and this section says why and how to turn it on.

| Value | Default | What |
|---|---|---|
| `ingress.rateLimit.enabled` | `false` | renders the `Middleware` and names it on the Ingress; refused without `ingress.enabled` |
| `ingress.rateLimit.average` | `20` | requests allowed per `period` for one client address (a whole number, 1 to 1000000: Traefik reads 0 as "no limit", so the chart refuses it) |
| `ingress.rateLimit.period` | `1s` | the period of `average`: a whole number above zero and `ms`, `s`, `m` or `h` |
| `ingress.rateLimit.burst` | `50` | requests one address may make at once (the bucket's size; a whole number, 1 to 1000000) |
| `ingress.rateLimit.sourceDepth` | `0` | which address is the client's: `0` is the peer that connected to Traefik; `1` to `5` is that entry counted from the **right** of `X-Forwarded-For` (`sourceCriterion.ipStrategy.depth`) |

The numbers are checked whether or not the limit is on, so a wrong one is found when it is written and not the day it is turned on.

**What it does.** Traefik keeps a token bucket for each client address: it holds `burst` requests at once and gains `average` per `period`. A request that finds the
bucket empty is answered by Traefik's own `429` (with `Retry-After`), and nothing else: the chart adds no access log and no body of its own. (A request that would have to wait less than half the interval between two tokens, 25 ms at 20 a second, is held that long instead of refused: Traefik's own smoothing.) The middleware runs first in the
router's chain, so a `router.middlewares` the deployment already sets in `ingress.annotations` is kept, after ours, in the same comma-separated value. It covers every path
of the host (the web, the API, the streams, the public share routes), not [the files host](#the-files-host-adr-0058), which has its own Ingress. A request is counted when it
arrives, so **an SSE stream counts once, at connect**, and costs no more for the time it stays open (read in Traefik's source, *not run*). The buckets are in each Traefik
pod's memory: two Traefik replicas give a client twice the rate, and a restart empties them.

**The starting point** is `average: 20`, `period: 1s`, `burst: 50` for each address (*unverified* under real traffic). A page load of the web asks for the shell, a few dozen
static files, the thread list and a stream; the burst is meant to hold one, and the rate is meant to be far above what a person does and far below what a script does. Measure
before you tighten it. The orchestrator's own limit (per process, per link, [ADR 0040 section 10](../../docs/decisions/0040-thread-sharing-by-revocable-link.md)) is the other layer
and stays: it does not depend on the address.

```mermaid
sequenceDiagram
  participant C as client
  participant T as Traefik
  participant E as edge (Caddy)
  C->>T: request (X-Forwarded-For: maybe)
  Note over T: entrypoint: a peer not in forwardedHeaders.trustedIPs loses its X-Forwarded-*
  Note over T: the rate limit: source = peer address (depth 0) or the N-th entry from the right of X-Forwarded-For
  alt the source's bucket has a token
    T->>E: the deployer's middlewares, then the Ingress's backend
    E-->>C: the answer
  else empty
    T-->>C: 429 with Retry-After
  end
```

```mermaid
stateDiagram-v2
  [*] --> Full: a new address, burst tokens
  Full --> Draining: requests (one token each)
  Draining --> Draining: requests, and average per period back
  Draining --> Refused: no token left (429)
  Refused --> Draining: a token has come back
  Draining --> Full: quiet long enough
```

### Why it is off

The limit is only as good as the address it counts. **With the wrong address it throttles everybody together**, which is worse than no limit: the site goes down for every
person at the rate one client could use. The two ways to get it wrong, both reproduced by `tests/ratelimit-e2e`:

- **Depth 0 behind a proxy.** The peer that connects to Traefik is then the load balancer's or the node's address (a Service with `externalTrafficPolicy: Cluster`
  hides the client's address behind the node's), the same for every client: one bucket for all of them.
- **Depth 1 or more with a proxy Traefik does not trust.** A peer that is not in the entrypoint's `forwardedHeaders.trustedIPs` has its `X-Forwarded-*` headers deleted before
  any middleware runs, so no request has a source (`""`), and every request without one shares one bucket. The same happens when the header has fewer entries than `sourceDepth`.

Nothing in this repository can say which case the netcup ingress is ([open question 51](../../docs/open-questions.md), still open), so the chart leaves the limit off and the
decision is the deployment's.

### Turn it on, after looking at the address

1. **Find out what Traefik sees.** In Traefik's own configuration (the cluster's, not this chart's), turn the access log on for a few minutes and keep the forwarded header
   and drop the query (a link's token and an OAuth `code` travel in paths and queries; see [the files host](#the-files-host-adr-0058) and the callback's note above):
   `--accesslog=true --accesslog.format=json --accesslog.fields.headers.names.X-Forwarded-For=keep --accesslog.fields.queryparameters.defaultmode=drop`
   (Traefik v3's reference, *read 2026-10-28*, not run on the netcup version; headers are dropped by default). Make one request from a machine whose public address you know
   and read the line: `ClientAddr` is the **peer** Traefik saw (what depth 0 counts), `request_X-Forwarded-For` the list a proxy in front appended to (what depth N counts). (`ClientHost` is the whole forwarded header when there is one and the peer's host when there is none, *read 2026-10-28* in Traefik's `accesslog/logger.go`: it does not tell the two apart.)
   Turn the access log off again unless the cluster keeps it.
2. **Choose `sourceDepth`.** `0` when `ClientAddr` is the client. `N` when N proxies you trust stand in front and the N-th entry from the right of the header is the client
   (a load balancer that appends the client's address: `1`; a CDN that appends the client and a load balancer that appends the CDN's edge: `2`). Never more than the proxies you trust:
   an entry further left is written by the client.
3. **Tell Traefik to trust that proxy**, for any `sourceDepth` above 0: the entrypoints' `forwardedHeaders.trustedIPs` (the chart of Traefik: `ports.websecure.forwardedHeaders.trustedIPs`)
   holds the proxy's addresses. This is the cluster's configuration; without it the case above happens.
4. **Check which Traefik it is**: its version, and whether `providers.kubernetesCRD.safeNaming` is on (`kubectl -n <traefik namespace> get deployment traefik -o yaml | grep -i safenaming`).
   With `safeNaming` the name Traefik gives the middleware is `<namespace>_<name>@kubernetescrd` and the form this chart writes (`<namespace>-<name>@kubernetescrd`, the form before
   `safeNaming`) **is not resolved: Traefik does not create the router, and the host is not served** (*verified 2026-10-28*, Traefik's v3 migration notes). If it is on, leave the limit off
   and say so in the issue; the chart has no value for the other form yet.
5. **Set the values** in the deployment (`enabled: true`, the numbers, `sourceDepth`), sync, and look: `kubectl -n <namespace> get middleware.traefik.io`, then call the host from two places
   and watch one of them refused (`curl -s -o /dev/null -w '%{http_code} ' https://<host>/` in a loop gets `429` after the burst). If the host answers `404` instead, the annotation does
   not name a middleware Traefik has: turn the value off and read Traefik's log.

To take it off again, set `enabled: false`: the `Middleware` goes and the annotation with it.

### What is proven

`tests/render-check.sh` holds the render: off, nothing (no `Middleware`, no annotation, the Ingress as it was); on, the `Middleware` with the numbers and the annotation naming it in
the release's namespace, ours before the deployer's, the deployer's other annotations kept, and every refusal above (each check was broken on purpose once). The `Middleware` is
validated against the vendored CRD schema by `deploy.yml`. [`tests/ratelimit-e2e`](tests/ratelimit-e2e/README.md) runs a real Traefik on kind (`ratelimit-e2e.yml`): one client refused at depth 0 while
another is served, depth 1 on `X-Forwarded-For` (two forwarded addresses from one pod are two clients), and the two failures above; the control with the limit off is all 200.
**That job is unverified until CI has run it**: its scenario was run against the pinned Traefik image under Docker with the same `Middleware` fields, not on a cluster.
Not proven: the netcup Traefik, its address, its `safeNaming`, the starting numbers under real traffic.

## Alert rules

Four example alerts for "running out" (ANR-339). **They are examples, and every threshold is a starting point, not a measurement**: no load test and no
production traffic chose one. Watch the expression on your own traffic before anybody is paged by it. All four are `severity: warning`.

**The form is a `PrometheusRule` template, off by default** (`alerts.enabled`), rather than a file under `examples/`. Off, it renders nothing, so the chart
still assumes no monitoring stack. As a template, its thresholds are values with refusals, and `tests/render-check.sh` can hold the rules to the
orchestrator's metric names. On, it needs the Prometheus Operator's CRD (`monitoring.coreos.com/v1`): without it the sync fails on an unknown kind.
Without the operator, `helm template -s templates/prometheus-rules.yaml` with `alerts.enabled=true` prints the object, and its `spec.groups` is a plain
Prometheus rule file.

**Turning the value on does not make Prometheus see anything.** Three things are the deployment's:

1. **The scrape.** The chart renders no `ServiceMonitor` or `PodMonitor`. Every orchestrator process serves `GET /metrics` on port 8080 with no
   identity ([observability](../../docs/orchestrator.md#observability-and-scaling)); scrape the pods, not the public host.
2. **The NetworkPolicy.** With `networkPolicy.enabled`, the orchestrator admits only the pods it names. `networkPolicy.orchestratorFrom` is a pod
   selector, so it reaches a Prometheus in the release's namespace only. One in another namespace needs a `NetworkPolicy` of the deployment's own
   (policies add up). Either way the pods admitted reach the whole of port 8080, where the API still asks for sign-in.
3. **The selection.** A Prometheus Operator loads the rules its `ruleSelector` and `ruleNamespaceSelector` match; put the label it wants in `alerts.labels`.

The rules group by the label `namespace`, which the operator's scrape objects add. With a scrape that adds none, everything groups as one. The metric
names of the first three rules carry no release name, so a Prometheus that scrapes two releases **in one namespace**, or another program that uses the
names `db_pool_connections` or `dispatcher_slots_in_use` there, would be added in.

**A rule on a missing series does not fire.** If the scrape breaks, or `/metrics` answers 503 because the store is unavailable (it does, for every
sample), all of the first three go quiet. Alert on the target being down (`up == 0` for your scrape job) beside them; the chart cannot, as it does not
know the job's name.

| Rule | Metrics | Starting point | Values |
|---|---|---|---|
| `AgenticDispatcherSlotsNearLimit` | `dispatcher_slots_in_use`, `dispatcher_slots_configured` | 0.9 for 10m | `alerts.dispatcherSlots` |
| `AgenticOutboxOldestDueTooOld` | `orch_outbox_oldest_due_age_seconds` | over 60 s for 5m | `alerts.outboxAge` |
| `AgenticDbPoolNearSize` | `db_pool_connections`, `db_pool_max_connections` | 0.9 for 10m | `alerts.dbPool` |
| `AgenticRunPodQuotaNearLimit` | `kube_resourcequota` (**not the orchestrator's**) | 0.8 for 10m | `alerts.runPodQuota` (its own switch) |

### Dispatcher slots near the limit

```promql
sum by (namespace) (dispatcher_slots_in_use)
  / (sum by (namespace) (dispatcher_slots_configured) > 0)
  >= 0.9
```

The gauges are each process's own, so they are summed over the replicas. A process with no dispatcher reports 0 of 0.

**Why this number.** A slot is busy with one outbox row, so with all of them busy the next row waits. At the default of 32 slots, 0.9 means 29 or more
busy: late enough that a short burst does not reach it, early enough that a few are still free. `for: 10m` asks for it at every evaluation for ten
minutes, so one dip starts the clock again. Neither number was measured.

**When it fires.** Look at `orch_outbox_oldest_due_age_seconds`: if it is rising, work is waiting. Slots held by long agent runs call for more capacity
(more processes, or a higher `dispatcher.concurrency`, which is the orchestrator's key and not a value of this chart; this chart runs one process).
Slots held because an agent or a model answers slowly are not helped by more slots: look at that endpoint first. Check the database pool before adding
slots, since more of them ask more of it.

### The oldest due outbox row is old

```promql
max by (namespace) (orch_outbox_oldest_due_age_seconds) > 60
```

Every replica reads this from the store and reports the same queue, so it is `max`; a `sum` would multiply it by the replicas. It is `0` when nothing is
due. A row waiting out a retry backoff is not due and does not count; a row whose worker's lease lapsed does.

**Why this number.** A dispatcher with a free slot is meant to take a due row at once, so a minute is far from its normal behaviour, and `for: 5m` lets a
restart or a rollout pass. What age is normal under your load was not measured: with long runs and every slot busy, rows wait without anything being broken.

**When it fires.** Check that a process with a dispatcher is running and ready, then the slots (the rule above) and the pool (the rule below), then the
orchestrator's log for rows that fail or lose their lease. `orch_outbox_rows` by `state` says how long the queue is.

### Database pool near its size

```promql
sum by (namespace, pool) (db_pool_connections{state="in_use"})
  / (sum by (namespace, pool) (db_pool_max_connections) > 0)
  >= 0.9
```

The gauges are each process's own, so they are summed over the replicas; `pool` is a fixed name the binary chooses (`thread-store`). **A sum hides one full
replica among idle ones**: with several processes, also look at `db_pool_waiting` and at the same ratio without the `sum`.

**Why this number.** With the default `database.maxConnections` of 10 (the orchestrator's key), 0.9 means 9 or 10 in use. A pool that is briefly full is
how a pool works; one that stays full for ten minutes is where callers start to queue, and a wait past 30 s fails the call. Not measured.

**When it fires.** Look at `db_pool_waiting`: above `0` for long, the pool is the bottleneck. Find out why connections are held (a slow database, a long
query) before making the pool larger. A larger pool, or more processes, takes more of PostgreSQL's `max_connections`: see
[Scaling the database](#scaling-the-database-issue-290).

### Run-pod quota near its limit

```promql
max by (namespace, resourcequota, resource) (kube_resourcequota{namespace="<ns>", resource="pods", type="used"})
  / (max by (namespace, resourcequota, resource) (kube_resourcequota{namespace="<ns>", resource="pods", type="hard"}) > 0)
  >= 0.8
```

**The orchestrator has no metric for this**, and does not talk to the cluster. The quota is a `ResourceQuota` of the coder's chart, and the series is the
cluster's ([observability](../../docs/orchestrator.md#observability-and-scaling)). *Unverified:* that your cluster exports `kube_resourcequota`
(kube-state-metrics is the exporter that name comes from; none was run here, and this chart installs none), its labels (`resourcequota`, `resource`,
`type`), and the quota's `resource` names, which depend on what it sets: list them with `kube_resourcequota{type="hard"}`. For that reason the rule has a
switch of its own, `alerts.runPodQuota.enabled`, off even with `alerts.enabled`, and without the series **it never fires and says nothing**. It asks for
`namespace`, so that it does not watch every quota of the cluster. One resource per render: the default is `pods`.

**Why this number.** 0.8 is lower than the other two because a full quota does not queue a pod, it refuses it, and the room left is what a person has to
act in. How fast your quota fills was not measured; with a small quota one pod is a large step, so set the threshold to match its size.

**When it fires.** See what holds the quota (`kubectl -n <ns> describe resourcequota`, `kubectl -n <ns> get pods`): run pods that should have ended, or
real demand. Raise the quota (the coder chart's `runPods.quota`) only if the cluster has the room.

### What is proven about the alert rules

`tests/render-check.sh`: off, nothing is rendered; on, the three rules, the fourth only by its switch, the values in their places, the refusals, and
**every metric a rule reads has a `# TYPE` line in `orchestrator/crates/api/src/metrics.rs`** above its tests (`kube_resourcequota` is the one named
exception), so a metric renamed on either side fails it; `deploy.yml` runs it when that file changes too, and validates the object against the vendored
CRD schema. **Not proven:** the PromQL itself (no `promtool` ran and no Prometheus evaluated a rule), that any alert fires or resolves, any threshold,
the Prometheus Operator's selection of the object, and everything about `kube_resourcequota`.

## Tokens in the browser (ADR 0054)

[ADR 0054](../../docs/decisions/0054-the-web-holds-its-own-tokens-dpop-bound-in-indexeddb.md): the web is a public OAuth client
(`another-agentic-web`) that signs in at Keycloak itself and holds its tokens in IndexedDB, DPoP-bound to a key the browser cannot export,
with an offline refresh token that is used (and rotated) once by one tab. **`auth.browser.enabled` is `false` by default**, and then the
render is byte for byte the one of a chart that has never heard of it (`tests/render-check.sh` asserts it). With `true`:

| Where | What changes |
|---|---|
| orchestrator ConfigMap | `auth.dpop: { publicOrigins: [https://<host>], maxAgeSeconds: 60, futureSkewSeconds: 5 }` (the orchestrator verifies the proof itself) and `auth.browser: { clientId, scope }`, which `GET /api/public/auth` answers with `{issuer, clientId, scope}` |
| edge ([`files/Caddyfile`](files/Caddyfile)) | `GET /api/public/auth` is routed with no sign-in (`Authorization` and `X-Auth-Request-Email` removed); a request to `/api/*` or `/agui/*` whose `Authorization` starts with `DPoP ` goes **straight to the orchestrator** with its `Authorization` and `DPoP` and **without** `X-Auth-Request-Email` (oauth2-proxy has no DPoP and would take a DPoP-bound token sent as `Bearer` for a plain one); **every other request to `/api` and `/agui` still goes through `forward_auth`**, so a cookie session of before keeps working until it ends; the web's pages, `/auth/callback` and `/_next/*` are served with no `forward_auth` |
| web Deployment | `WEB_CSP_CONNECT_SRC` is the issuer's origin (`https://auth.verif.fyi`, derived from `auth.issuer`), which the web's content security policy lets the page connect to (read by Caddy when the pod starts, written into the header as it is: the chart refuses an issuer whose origin is not one `https://host[:port]`) |
| NetworkPolicies | **nothing**: edge to web and edge to orchestrator are already allowed, and the browser's calls to the issuer are the browser's own |

```mermaid
sequenceDiagram
  participant B as Browser
  participant E as edge (Caddy)
  participant P as oauth2-proxy
  participant O as orchestrator
  participant K as Keycloak
  B->>E: GET / and /auth/callback (no sign-in)
  E-->>B: the web's pages
  B->>E: GET /api/public/auth
  E->>O: no Authorization, no X-Auth-Request-Email
  O-->>B: issuer, clientId, scope
  B->>K: authorization code with PKCE, then token with a DPoP proof
  K-->>B: access token and offline refresh token, both bound to the key
  B->>E: GET /api/me with Authorization DPoP and a DPoP proof
  E->>O: Authorization and DPoP kept, X-Auth-Request-Email removed
  O-->>B: 200 for the token's person
  B->>E: GET /api/me with a session cookie (before)
  E->>P: forward_auth
  P-->>E: 202 and Authorization Bearer, or 401
  E->>O: the Bearer ID token
```

```mermaid
stateDiagram-v2
  [*] --> Cookie: auth.browser.enabled false
  Cookie --> ClientImported: import client-another-agentic-web.json
  ClientImported --> Browser: auth.browser.enabled true in home-os
  Browser --> Rotated: 12 h later, Revoke Refresh Token on, reuse 0
  Browser --> Cookie: set it back to false
  Rotated --> Cookie: Revoke Refresh Token off, then set it back to false
```

**Rollout order** (each step is the owner's; nothing changes in production until the last):

1. **Import the client** `another-agentic-web` ([`deploy/keycloak/client-another-agentic-web.json`](../keycloak/client-another-agentic-web.json),
   [`deploy/keycloak/README.md`](../keycloak/README.md)).
2. **Set `auth.browser.enabled: true`** in home-os (`helm.valuesObject`, under `auth.browser`), with an orchestrator image and a web image that have
   ADR 0054 (`orchestrator.image.tag` and `web.image.tag` at or after the commits that landed it: with the older orchestrator the configuration is refused at
   startup, exit 78, because `auth.dpop` and `auth.browser` are unknown keys).
3. **Only then, and after `oauth2Proxy.cookieExpire` (12 h) has passed, set the realm**: *Realm settings → Tokens → Revoke Refresh Token* on, *Refresh Token Max
   Reuse* `0` (same README). Never before step 2: with `oauth2Proxy.sessionStore: cookie` oauth2-proxy redeems the **same** refresh token on every request after
   `cookieRefresh` (see `values.yaml`), so with rotation on the second redemption counts as a reuse and Keycloak ends that person's session. A cookie of before
   step 2 lives at most `cookieExpire`; after it, nobody refreshes through oauth2-proxy any more.

To go back, turn *Revoke Refresh Token* off first, then set `auth.browser.enabled: false`: the web is gated by oauth2-proxy again.

**What home-os sets** (Application `another-agentic-system`, `helm.valuesObject`), once the client is imported; `clientId` and `scope` keep their defaults
(`another-agentic-web`, `openid email profile offline_access`):

```yaml
auth:
  issuer: https://auth.verif.fyi/realms/vymalo   # already there
  browser:
    enabled: true
```

Rendered on 2026-10-09 with Helm 3.19 from home-os's values plus these lines: the render differs from today's only in the edge's three routes and its
catch-all, the orchestrator's `auth.dpop` (`publicOrigins: ["https://agentic.servers.segning.pro"]`) and `auth.browser`, the web's `WEB_CSP_CONNECT_SRC`
(`https://auth.verif.fyi`) and the two config checksums. The pinned images have ADR 0054.

### Calls from the desktop and mobile apps

`orchestrator.cors.allowedOrigins` lists the origins whose pages call the API from elsewhere: `tauri://localhost` is the macOS, Linux and iOS
webview origin, while `http://tauri.localhost` is the Windows and Android origin (`apps/tauri/README.md`). With an entry, and only in browser mode
(the app sends DPoP-bound tokens), the orchestrator answers CORS for exactly those origins, never with credentials (`server.cors`,
[`docs/api/config.md`](../../docs/api/config.md)), and the edge passes a **preflight** (`OPTIONS` of `/api/*` or `/agui/*` with `Origin` and
`Access-Control-Request-Method`) to the orchestrator without oauth2-proxy, which would answer it 401; the app's calls themselves are DPoP
requests, routed as above. Routing checked on 2026-10-09 against the rendered Caddyfile in Caddy 2.11.4: a preflight reaches the orchestrator,
an `OPTIONS` without those headers still meets `forward_auth`. Needs an orchestrator image that has `server.cors` (this repository after
ADR 0047's slice 2): with an older one the configuration is refused at startup (exit 78).

For mobile, `mobileAppLinks` is also required and live by default. It makes the edge expose only `/.well-known/assetlinks.json` and
`/.well-known/apple-app-site-association` without sign-in and sends them to the web static server. Helm refuses a render without correctly shaped Android
release-certificate SHA-256 fingerprint(s), the Apple Team ID plus `com.vymalo.agentic`, and both origins above. The chart cannot prove their ownership:
the chart test values are deliberately non-deployable format fixtures. Set the real values in home-os before
the first mobile release; see [`deploy/keycloak`](../keycloak/README.md#the-mobile-clients-another-agentic-android-and-another-agentic-ios-adr-0047).

### Signing out

The web's account menu (and its no-access screen) signs out in both modes. In browser mode the web revokes its refresh token and ends Keycloak's session
itself. With the edge it goes to oauth2-proxy's `/oauth2/sign_out?rd=/`, and oauth2-proxy has `--backend-logout-url=<issuer>/protocol/openid-connect/logout?id_token_hint={id_token}`:
it calls Keycloak's end-session endpoint with the session's ID token, which ends that session with no page to confirm. Without it the cookie is cleared but
Keycloak's session is not, and the start page signs the person straight back in (*verified 2026-10-09* with oauth2-proxy v7.15.5 and Keycloak 26.6.1, both
ways; the flag is in `pkg/apis/options/legacy_options.go` of v7.15.5, and Keycloak's `LogoutEndpoint` checks the hint's signature, not its expiry).

`tests/render-check.sh` covers both modes (the DPoP matcher only when on; the web's catch-all with no `forward_auth` only when on;
`X-Auth-Request-Email` removed on every route that skips oauth2-proxy; `auth.dpop` and the CSP variable rendered). The Caddyfile's behaviour was
run on Caddy 2.11.4 against stub backends (2026-10-07): a `DPoP ` request to `/api` and `/agui` reaches the orchestrator with `Authorization` and `DPoP` and no
`X-Auth-Request-Email`; `Bearer` with no cookie is 401, with a cookie it is the proxy's token; `/api/public/auth` with a `Bearer` token arrives with no `Authorization`;
the pages need no sign-in. *Unverified:* the whole against a real Keycloak 26.6.1, a real orchestrator and a real browser (the orchestrator's `auth.dpop` and the web's
sign-in are built in parallel branches; `deploy.yml` reads the default render with the pinned orchestrator image and does not read this one).

## The BFF-only shape (the web and the edge off)

A deployment can put its own BFF (the API its pages call) in front of the orchestrator and turn this chart's two public surfaces
off: `web.enabled: false` and `edge.enabled: false`. Then

- the web's Deployment, Service and mobile-app-links ConfigMap, the edge's Deployment, ConfigMap and Service, oauth2-proxy and
  its ExternalSecret, the edge's Ingress and the `web`/`oauth2-proxy` NetworkPolicies render nothing;
- the orchestrator's NetworkPolicy admits `networkPolicy.bff` — a namespace and the labels of the BFF's pods — and the chat
  agent and `networkPolicy.orchestratorFrom` only if their own values say so;
- `auth` is the BFF's own token: `userClaim: sub`, `audiences: [orchestrator]` (the audience the deployment's identity provider issues for this API),
  and `rolesClaim` as before (`agentic_roles`). The person is the token's subject; the token rules are those of
  [ADR 0033](../../docs/decisions/0033-the-orchestrator-is-an-oauth2-resource-server.md), amended 2026-11-24 for this case;
- `ingress.enabled` and `auth.browser.enabled` must be off with the edge, `mobileAppLinks.enabled` with the web, and
  `oauth2Proxy.sessionStore` must be `cookie`. Each is refused by name ([`templates/_validate.tpl`](templates/_validate.tpl)), and
  so is `networkPolicy.enabled` with the edge off and no `networkPolicy.bff`: an orchestrator no pod may call is broken, not
  quiet.

[`tests/bff-only.values.yaml`](tests/bff-only.values.yaml) is the shape `render-check.sh` asserts (the absences, the single peer,
the rendered `auth.jwt`) and that `deploy.yml` has the pinned orchestrator image read with `--print-config`. The `orchestrator`
audience itself is the deployment's identity provider's to issue (card F9); this chart only names the value.

## Web search and Context7

Two tools a person can attach to a conversation ([ADR 0024](../../docs/decisions/0024-mcp-tools-attached-per-conversation.md);
`toolServers` of [the configuration](../../docs/api/config.md#toolservers)), **off by default**. The orchestrator relays the calls
and holds both keys; an agent is told the names of the attached servers and a per-thread endpoint, and never sees a key.

```mermaid
sequenceDiagram
  participant P as Person (web)
  participant O as orchestrator
  participant A as agent (chat, coder)
  participant S as websearch (our pod)
  participant B as Brave API
  participant C as Context7 (hosted)
  P->>O: attach "Web search" and "Context7" to the thread
  O->>A: the thread's endpoint and token, the names of the servers
  A->>O: websearch__web_search {query} (thread token)
  O->>S: POST /mcp, Authorization: Bearer search_mcp_token
  S->>B: GET /res/v1/web/search, X-Subscription-Token: brave_api_key
  B-->>S: results
  S-->>O: titles, links, snippets
  O-->>A: the result (one step, with the server's icon)
  A->>O: context7__query-docs {libraryId, query}
  O->>C: POST https://mcp.context7.com/mcp, Authorization: Bearer context7_api_key
  C-->>O: documentation
  O-->>A: the result
```

```mermaid
stateDiagram-v2
  [*] --> Off: default
  Off --> PodOn: webSearch.enabled, a built image tag, brave_api_key, search_mcp_token
  PodOn --> Attachable: orchestrator.toolServers.websearch.enabled
  Off --> Attachable: orchestrator.toolServers.context7.enabled, context7_api_key
  Attachable --> Off: the values go back
```

### What a deployment sets

```yaml
# 1. the search pod (after the first build of the image: see "The image")
webSearch:
  enabled: true
  image: { tag: sha-xxxxxxx }          # CI bumps this in the chart's values.yaml; a value here only pins another build
  # allowFrom: [{ podSelector: { matchLabels: { app.kubernetes.io/instance: coder } } }]   # the default
orchestrator:
  toolServers:
    # 2. offered to people: our search pod, over its Service, bearer search_mcp_token
    websearch: { enabled: true }       # agents: [chat, coder] to narrow it; tools: [web_search] to withhold `fetch`
    # 3. offered to people: Context7 directly, bearer context7_api_key
    context7: { enabled: true }
```

The pieces are independent except that `websearch` needs the pod (`webSearch.enabled`) **or a URL** (below), which the chart enforces.

**An MCP search server of your own, by URL** ([ADR 0114](../../docs/decisions/0114-a-search-server-that-is-not-our-pod-is-attached-by-url.md)). Set `orchestrator.toolServers.websearch.url` to its MCP endpoint and the orchestrator attaches that server instead of the pod: no pod, Service, policy or Brave key is rendered, the id (`websearch`), the relayed names and the bearer (the AWS property `externalSecrets.properties.searchMcpToken`, which you point at that server's token) stay. Any server that speaks MCP over Streamable HTTP with a bearer and a `web_search` tool works; foundya is one. The URL has a host and no user name, password, query or fragment, and is refused together with `webSearch.enabled`. A server without `fetch` needs `tools: [web_search]`. The chart's own chat agent takes its researcher's search from the pod only.

```yaml
orchestrator:
  toolServers:
    websearch:
      enabled: true
      url: http://foundya.my-namespace.svc:8080/mcp
      tools: [web_search]
externalSecrets:
  properties:
    searchMcpToken: foundya_token        # the AWS property that holds that server's bearer
```

**The MCP revision of a server.** `orchestrator.toolServers.websearch.protocol` and `.context7.protocol` are the `protocol` of the entry in `toolServers` (`docs/api/config.md`): empty (the default) leaves the key out, so the orchestrator opens with `initialize` (`legacy`) and an image from before the key still starts; `"2026-07-28"` opens with `server/discover` and sends the revision with every request. **foundya speaks only `2026-07-28`**: its `initialize` is refused (`-32022 Unsupported protocol version`) and a call without the `MCP-Protocol-Version` header is refused (`-32020`), so attaching it by `url` needs `protocol: "2026-07-28"` (quote it). Any other value is refused at render. *Verified 2026-11-29* on the render (`tests/render-check.sh`); the orchestrator side is `crates/tools-mcp`'s `a_server_that_speaks_only_the_new_revision_refuses_the_old_handshake`.

```yaml
orchestrator:
  toolServers:
    websearch:
      enabled: true
      url: http://foundya.my-namespace.svc:8080/mcp
      tools: [web_search]
      protocol: "2026-07-28"
```
 The AWS secret
needs `search_mcp_token` for the pod (and `brave_api_key` with `provider: brave`), `search_mcp_token` for `websearch`, `context7_api_key` for `context7`.
With none enabled the rendered configuration has **no `toolServers` key**, and the render is the one of a chart without this section.

**Order of operations.** (1) Put the property in the AWS secret first (`search_mcp_token`, `context7_api_key`, and `brave_api_key` only with `provider: brave`, as
needed). (2) Only then enable the server in the Application's values. (3) Watch the ExternalSecrets go to `SecretSynced`
(`kubectl -n another-agentic-system get externalsecret`). The orchestrator's own ExternalSecret reads the new key: a property that
does not exist in AWS makes that whole ExternalSecret fail, its Secret is not updated, and the orchestrator, one replica with
`Recreate`, cannot start the new pod that mounts the missing key and stays down until the property exists. Enabling first and
creating the property after is the outage; the other order is not.

The chart also refuses, at render time, what the orchestrator would refuse at startup (an `agents` id that is not in `agents`, a
`timeoutSecs` outside 1 to 600, a blank name, a tool name or icon the relay cannot use), so such a value is a failed sync of the
chart and not a crashed orchestrator. A plain-`http://` URL with a credential is not refused by the orchestrator, only noted: at
startup it logs a warning that names the server (`websearch`: the bearer travels over in-cluster plain http to our own pod, which
is the design here, and the warning is expected; Context7 is https and has none).

### The search pod

`dev/searxng-mcp` (the dev stack's search server; provider `searxng` by default: `webSearch.searxngUrl` is our own SearXNG, `webSearch.searxngTo` the peers its egress may reach on `searxngPort`, both required; `webSearch.provider: brave` keeps the Brave API possible, with the key in `BRAVE_API_KEY`). **Where the coder calls it:**
`http://another-agentic-websearch.<namespace>.svc:8080/mcp` (Service `another-agentic-websearch`, port 8080, path `/mcp`,
MCP over Streamable HTTP, plain request and JSON answer, no session), header `Authorization: Bearer <search_mcp_token>`. Its tools
are `web_search {query, limit?}` and `fetch {url}`. `/healthz` (the probes) needs no token; `/mcp` without it is 401, and the server
refuses to start without `SEARCH_MCP_TOKEN`. The coder's chart is to read the same property for its own bearer (added by [vymalo/another-adam-rs#84](https://github.com/vymalo/another-adam-rs/pull/84), not merged when this was written).

`fetch` is the dangerous tool (the server fetches a URL a model chose): it refuses loopback, private, link-local (the metadata
address) and reserved addresses, on the address it connects to, and reads at most 2 MiB of text. The chart's NetworkPolicy adds a
second wall:

| Direction | Allowed |
|---|---|
| In | the orchestrator's pods, the chat agent's (its researcher sub-agent, with `chat.enabled`), and `webSearch.allowFrom` (default: pods with `app.kubernetes.io/instance: coder` in this namespace; any `NetworkPolicyPeer`, so a `namespaceSelector` works for another one), TCP 8080 |
| Out | DNS (53), and TCP 443 and 80 to the public internet **except** `webSearch.egressExcept` (default `10/8`, `100.64/10`, `127/8`, `169.254/16`, `172.16/12`, `192.0.0/24`, `192.168/16`, `198.18/15`) and `egressExceptV6` (`fc00::/7`, `fe80::/10`, the NAT64 prefixes `64:ff9b::/96` and `64:ff9b:1::/48`, and 6to4 `2002::/16`; not the IPv4-mapped `::ffff:0:0/96`, which the API server refuses in an `ipBlock` and which leaves the pod as IPv4 anyway): not the cluster's pods and services when they sit in those ranges, not the metadata address |

A NetworkPolicy cannot name a host, so "only `api.search.brave.com`" cannot be written: `fetch` has to reach any public page.
**The node addresses are not excluded by default**, and netcup's nodes are reported to have public IPs (*unverified* here), so the pod could reach a node's public
address on 443 or 80: add the nodes' addresses (and any other public range of the cluster) to `webSearch.egressExcept`, repeating
the defaults (a list is replaced as a whole). Whether the cluster's CNI enforces egress policy, and whether DNS on port 53 is the
cluster's only resolver path, is *unverified* here.

`allowFrom` selects the coder by **instance** (`app.kubernetes.io/instance: coder`), while `networkPolicy.orchestratorFrom` selects it by
**name** (`app.kubernetes.io/name: coder`). In adam-rs's chart a single-pod coder has name `coder` and instance `coder`; in the split
topology the workers keep the name `coder` and the front pods are named `coder-front`, all with instance `coder`. The thread tools are
called by the pod named `coder` only, so that rule stays narrow; the search is offered to the release's every pod, so a front pod that
runs a tool is not locked out. (Labels read in `deploy/coder/templates/_helpers.tpl` of adam-rs, 2026-10-04.)

### The image

`ghcr.io/vymalo/another-agentic-system/searxng-mcp`, built from `dev/searxng-mcp` by
[`searxng-mcp.yml`](../../.github/workflows/searxng-mcp.yml): `node --test`, a build smoke-tested before it is pushed (uid 1000,
`/healthz`, `/mcp` refused with no bearer, both tools listed, no start without a token), then on `main` the tags `sha-<7>` and
`latest`, and the bump of `webSearch.image.tag` (`bump-tag.sh <values> webSearch <tag>`) as `orchestrator.yml` and `web.yml` do for
theirs. **The first tag exists when this change is merged to `main`** (the workflow runs on its own file); until then
`webSearch.image.tag` is `sha-0000000`, which the chart refuses to render with `enabled: true`, so Argo CD at `HEAD` stays valid with
the section off, and cannot be pointed at an image that does not exist. A new GHCR package is private until its visibility is set:
check an anonymous pull (the command of [`another-agentic-images`](https://github.com/vymalo/another-agentic-images)'s guide) before enabling.

### Context7

Reached directly, over https, from the orchestrator. *Verified 2026-10-04* (Context7's README, <https://github.com/upstash/context7>,
and its client guide, <https://context7.com/docs/resources/all-clients>): the remote MCP endpoint is `https://mcp.context7.com/mcp`,
the API key goes in the header `Authorization: Bearer <key>` (the same pages name an OAuth endpoint, `https://mcp.context7.com/mcp/oauth`,
which this chart does not use), and the server exposes two tools, `resolve-library-id` (a library name to a Context7 id) and
`query-docs` (documentation for a library id and a question): those are the `tools` allow-list. The orchestrator sends the
key from `toolServers[context7].bearer`, a `{ file }` reference; the chart refuses a non-https URL for it. *Unverified*: the
orchestrator's MCP client against the live hosted endpoint (the relay is tested against a local MCP server), and the quota of the
key.

### The pinned orchestrator image

The chart check renders the configuration and has the orchestrator image pinned in `values.yaml` read it
(`tests/print-config.sh`, [`deploy.yml`](../../.github/workflows/deploy.yml)). `toolServers` has been in the configuration since
slice 8 ([ADR 0024](../../docs/decisions/0024-mcp-tools-attached-per-conversation.md#status-note-2026-10-02-the-relay-is-built)), and
the tag pinned in `values.yaml` (`orchestrator.image.tag`) contains it (that commit is a descendant of the one that introduced the key,
*verified 2026-10-04* in the repository's history; a bump only moves forward); the image has the relay (`tool-relay` is a default feature of the binary and the Dockerfile builds the defaults). Still,
the default render carries no `toolServers`, and CI reads the key through the pinned image with both servers on, so a later chart
change cannot write a key an older image refuses unnoticed. The same check guards `thread.delete` in the roles: the pinned image has
read it since `sha-5a0c152` ([ADR 0043](../../docs/decisions/0043-deleting-a-thread-erases-it.md)), and an older one refuses it.

`ui.history` and `server.history` (the history read, [ADR 0059](../../docs/decisions/0059-a-thread-opens-at-its-end-and-older-turns-load-on-scroll-up.md))
are written only when `orchestrator.history` is not the orchestrator's own default, so the default render stays readable by an image built before them;
`render-check.sh` asserts that, the keys when they are set, and the refusals. Until the pinned tag is at or after the merge commit of that change
(*unverified*: not recorded here yet), setting any of them makes the image refuse the configuration at startup (exit 78).

`orchestrator.languages` follows the same rule for the same reason: `ui.languages` (the interface languages the picker offers, ADR 0085) is
written only when the operator names its own list, so the default render carries no `languages` and an image built before the picker reads it.
`render-check.sh` asserts that, the list when it is set, and the refusals.

The one thing the pinned image **cannot** read is `model.baseUrlFromSecret: true`, which writes `baseUrl: { file }`: the key accepts
only text in an image built before that change. So the option is off by default, `deploy.yml` lints, templates and kubeconforms it
(and `render-check.sh` asserts it), and it is turned on only once the tag is at or after the change's merge commit
([how](#the-gateways-address-from-the-aws-secret)). `deploy.yml` reads the option's render (`tests/model-secret.values.yaml`) through the
pinned image **by itself**, as soon as the tag is at or after the commit that introduced `UrlRef`; until then it prints a notice
saying so. **The first `sha-<7>` that reads `baseUrl: { file }` is not known yet: it is recorded here once the bump after this
change's merge lands** (*unverified* until then).

The `secrets` section (`orchestrator.userSecrets.enabled`, [above](#the-key-of-the-stored-secrets-adr-0046-slice-3)) is another key the pinned image may not read: it is written only when the option is on, so the default render stays readable, `render-check.sh` asserts both
renders, and `deploy.yml` reads the render with the keys on (two keys, the rotation shape) through the pinned image **by itself**, as soon as the tag is at or after the commit that introduced `UserSecrets`; until then it prints a notice saying so. A deployment turns the option on only after that bump
(*unverified* until then: the first `sha-<7>` that reads `secrets` is recorded here once the bump after slice 3's merge lands).

The migration Job (`orchestrator.artifacts.migrate.enabled`, [below](#moving-the-files-of-the-directory-store-to-the-bucket-adr-0058-a54)) is the other thing the pinned image **cannot** do: its command, `artifacts migrate`, is the binary's first subcommand,
and an image built before it exits 2 on the first argument (and one built before `--allow-empty`, on that flag). The configurations the Job and the orchestrator read are keys the pinned image knows (the orchestrator's is byte for byte the one without the Job, asserted by `render-check.sh`; the Job's is the same file with `artifacts` set to the bucket), so `deploy.yml` reads both through the pinned image whatever the tag. The Job's **command** is run in the pinned image
(`tests/print-config.sh <values> docker <image> job`: the rendered arguments, the Job's own rendered configuration, dummy files for the two S3 credentials and nothing else, an empty directory for the claim; it must exit 66 with `"empty":true,"complete":false`, and with `tests/migrate-allow-empty.values.yaml` layered exit 0 with `"complete":true`, in both orders) **by itself** as soon as the tag is at or after the commit that introduced
`pub allow_empty` in `orchestrator/bin/orchestrator/src/migrate.rs`, and until then it prints a notice and runs nothing. A deployment turns `migrate.enabled` on only after that bump.

### The gateway's address from the AWS secret

Owner decision (2026-10-04): the production gateway's address is kept in AWS Secrets Manager, next to its key, and not written in git.
`model.baseUrlFromSecret: true` (with `model.baseUrl` left empty) does that:

```mermaid
sequenceDiagram
  participant AWS as AWS Secrets Manager
  participant ESO as External Secrets
  participant O as orchestrator pod
  participant C as chat pod
  AWS->>ESO: model_base_url, model_api_key
  ESO->>O: Secret another-agentic-orchestrator (files model-base-url, model-api-key)
  ESO->>C: Secret another-agentic-chat (MODEL_BASE_URL, MODEL_API_KEY)
  O->>O: config.yaml baseUrl: { file }, read and checked as http(s) at startup
  C->>C: env MODEL_BASE_URL from secretKeyRef
```

```mermaid
stateDiagram-v2
  [*] --> Written: baseUrlFromSecret false (the default)
  Written --> FromSecret: the pinned image reads baseUrl { file }, then the flag goes true
  FromSecret --> Written: the flag goes false, baseUrl set again
  FromSecret --> Refused: baseUrl also set, no property name, or not a boolean
  Written --> Refused: the same
```

The orchestrator's configuration then reads `baseUrl: { file: /run/secrets/orchestrator/model-base-url }`
([`config.md`](../../docs/api/config.md), [ADR 0035](../../docs/decisions/0035-utility-model-tasks.md)): the value read is checked as
`http(s)` at startup (exit 78 naming `models.endpoints.default.baseUrl` otherwise, never the value), and a log line and `--print-config`
show the reference, not the address. The chat agent gets `MODEL_BASE_URL` by `secretKeyRef` from its own Secret, which the chat
ExternalSecret fills from the same property, so the two sides cannot differ. Add the property to the AWS secret **before** the flag:
an ExternalSecret whose property is missing does not sync, and the pods wait for the Secret. `hasModel` (titles, descriptions, the chat
agent) is true when either `model.baseUrl` or the flag is set. With `externalSecrets.enabled: false` the Secrets must carry the keys
`model-base-url` (orchestrator) and `MODEL_BASE_URL` (chat).

**Deploy ordering.** Argo CD deploys this chart at `HEAD` and the orchestrator image is pinned by `orchestrator.image.tag`. An image
older than the commit that made `baseUrl` accept `{ file }` reads it as a string, refuses the configuration at startup (exit 78) and,
with `Recreate`, takes the orchestrator down. So: **turn the option on only once `orchestrator.image.tag` is at or after the merge commit
of the change that added it** (the image workflow bumps the tag after it pushes that commit's image; check `git merge-base --is-ancestor
<that commit> <the commit the tag names>`). The option is off by default. CI does the same check by itself: its `--print-config` step reads
the option's render through the pinned image only when the tag is at or after the commit that introduced `UrlRef` (found with
`git log -S`), and prints a notice until then, so nothing needs editing at the bump. See also [the pinned orchestrator image](#the-pinned-orchestrator-image).

## Sessions in Redis

oauth2-proxy keeps a person's session (the ID, access and refresh tokens) in the browser's cookie by default
(`oauth2Proxy.sessionStore: cookie`). With `sessionStore: redis` the cookie is only a ticket and the session is in a small Redis of this release.
**Turn it on when people are signed out after a while for no reason you can see**: that is the failure below.

**Why the cookie store loses a refresh here.** The edge asks oauth2-proxy about every request (`forward_auth` to `/oauth2/auth`).
Once the session is older than `oauth2Proxy.cookieRefresh` (10 minutes), oauth2-proxy refreshes the tokens during that subrequest and saves the
renewed session by writing it as a `Set-Cookie` on the subrequest's response. Caddy's `forward_auth` does not pass that response on when it is
a 2xx: it copies only the headers named by `copy_headers` (here `Authorization`) onto the request that goes on, so the browser never receives the
new cookie and keeps the old one. Every request after the refresh period redeems the **same** refresh token again, with no lock (the cookie
store has none), and when Keycloak rotates refresh tokens, or when the first one expires, the second redemption fails and the person is
signed out. With the Redis store a refresh is saved in Redis, under a lock, whether or not the browser's cookie changes, and the ticket in
the cookie stays valid.

```mermaid
sequenceDiagram
  participant B as Browser
  participant E as edge (Caddy)
  participant P as oauth2-proxy
  participant R as Redis
  participant K as Keycloak
  B->>E: GET /api/... (cookie: the ticket)
  E->>P: forward_auth /oauth2/auth
  P->>R: load the session by the ticket
  P->>R: obtain the refresh lock (2 s, retried)
  P->>R: load it again (another request may have refreshed it)
  P->>K: redeem the refresh token
  K-->>P: new tokens
  P->>R: save the session under the same ticket
  P->>R: release the lock
  P-->>E: 202, Authorization: Bearer ID token (and a Set-Cookie of the same ticket)
  E-->>B: the response (the Set-Cookie of the subrequest is dropped: nothing is lost)
```

```mermaid
stateDiagram-v2
  [*] --> Signed_in: callback: session saved in Redis, ticket in the cookie
  Signed_in --> Signed_in: older than cookieRefresh: refreshed under a lock, saved in Redis
  Signed_in --> Signed_out: cookieExpire passes, or the refresh token is refused (the session is cleared)
  Signed_in --> Signed_out: Redis restarts without persistence (the ticket finds no session)
  Signed_in --> Signed_out: Redis drops it at maxmemory (least recently used)
  Signed_out --> Signed_in: the person signs in again
```

What it renders (all of it only with `sessionStore: redis`): oauth2-proxy gets `--session-store-type=redis`,
`--redis-connection-url=redis://another-agentic-oauth2-redis.<namespace>.svc:6379` (no credential in the URL) and the password as the
environment variable `OAUTH2_PROXY_REDIS_PASSWORD` from its own Secret, never a flag. The Redis is one pod
([`templates/oauth2-redis.yaml`](templates/oauth2-redis.yaml)): `redis:8.8.3-alpine` by tag and digest, uid 999, read-only root, all capabilities
dropped, probes, resources, one replica, `Recreate`; `requirepass` is written at startup to a file in memory that its configuration reads
with `include`, so the password is on no command line and in no ConfigMap; a NetworkPolicy lets **only oauth2-proxy's pods** reach it, on 6379.
The data directory is an `emptyDir`, and Redis keeps no snapshot and no append-only file: **a restart of the Redis pod loses every session and
everybody signs in again** (set `oauth2Proxy.redis.persistence.enabled: true` for a volume and an append-only file; it is not kept when the release
goes). Memory is bounded by `oauth2Proxy.redis.maxMemory` with `volatile-lru`: at the limit the least recently used session is dropped (its person
signs in again). While Redis is down no session can be loaded, so nobody is let through (*unverified*: the exact answer, a 401 or a 5xx, was not observed),
and oauth2-proxy **exits at startup** when it cannot reach Redis with the right password (verified, below: it writes and deletes a key),
so on a first sync it restarts until Redis is up.

**What a deployment sets** (home-os `helm.valuesObject`): `oauth2Proxy.sessionStore: redis`, and nothing else is required (the Redis' image,
size and persistence have defaults).

**Deploy ordering.** Add the property **`oauth2_redis_password`** to the AWS secret `prod/another-agentic/env` (`openssl rand -hex 32`)
**before** the sync that sets `sessionStore: redis`: a missing property fails the two ExternalSecrets (`SecretSyncedError`), and then neither the
Redis nor oauth2-proxy can start (`CreateContainerConfigError` on the missing Secret), which is **no sign-in at all** until ESO syncs
(`kubectl annotate externalsecret <name> force-sync=$(date +%s) --overwrite` to hurry it). The chart refuses to render `redis` without the
property's **name** (a value), not without its presence in AWS. Turning it on is expected to sign everybody out once (a cookie of the cookie store is not a
ticket, so no session is found for it; *unverified*); turning it off the same. A change of `oauth2_redis_password` needs a restart of the Redis and of oauth2-proxy
(`kubectl rollout restart deploy/another-agentic-oauth2-redis deploy/another-agentic-oauth2-proxy`) and signs everybody out. With
`externalSecrets.enabled: false` the deployment's own Secrets are `another-agentic-oauth2-proxy` (key `OAUTH2_PROXY_REDIS_PASSWORD`) and
`another-agentic-oauth2-redis` (key `REDIS_PASSWORD`), the same value.

*Verified 2026-10-04*, against the sources and the binary of oauth2-proxy **v7.15.5** (the pinned image's version; the binary of the release
tarball): `--session-store-type`, `--redis-connection-url` and `--redis-password` exist in `--help`, and `OAUTH2_PROXY_REDIS_PASSWORD` is read
(run against a local Redis with a password: with the right one it starts, with a wrong one or none it exits with `WRONGPASS` or `NOAUTH`; the
`OAUTH2_PROXY_` prefix and the flag's name in upper case is `pkg/apis/options/load.go`); the refresh runs under `ObtainLock` and the Redis
store returns a real lock (`pkg/middleware/stored_session.go`, `pkg/sessions/redis/lock.go`) while the cookie store sets none, so
`SessionState.ObtainLock` falls back to `NoOpLock` (`pkg/apis/sessions/session_state.go`, `pkg/sessions/cookie/session_store.go`); the save
reuses the ticket of the request's cookie (`pkg/sessions/persistence/manager.go`); Caddy's `forward_auth` on a 2xx copies only the
`copy_headers` headers onto the request, and no response header to the client (`modules/caddyhttp/reverseproxy/forwardauth/caddyfile.go` at
**v2.11.4**, the pinned one); the image has a `redis` user of uid 999 and gid 1000 and runs as root by default, its entrypoint dropping to that user, which this
chart replaces by setting the uid itself (`redis/docker-library-redis`, `release/8.8`, `alpine/Dockerfile`; `docker-library/redis` `docker-entrypoint.sh`), and the
digest is the image index of `8.8.3-alpine` (Docker Hub registry API); the configuration (`include` of a file written with `printf`, `bind * -::*`,
`maxmemory 64mb`, `volatile-lru`, `appendonly yes`) loads and a password in `REDISCLI_AUTH` makes `redis-cli ping` answer `PONG`, which exits 0
**also when it is refused** (hence the probes read `PONG`): all run on a local **Redis 7.0.15**, not the pinned 8.8.3 image.
*Unverified:* that the pod runs as written on netcup (no cluster and no container runtime were available: a read-only root with `emptyDir`s at
`/data` and in memory at `/run/redis-auth`, `fsGroup` 1000, the probes through `sh -c` and `grep`, Pod Security `restricted`); the sizes (starting points); that **Keycloak rotates refresh tokens** in the realm `vymalo`
(this is the symptom's likely cause, not a verified one: `deploy/keycloak` does not set "Revoke Refresh Token"); that a session with the
three tokens fits in the default `maxmemory` for the number of people invited (a few kilobytes each, *unverified*).

## Releases

Production runs **fixed versions**: a release `vX.Y.Z` publishes the two images and this chart at `X.Y.Z`, and a deployment pins
those, not a `sha-<7>` from `main` ([ADR 0106](../../docs/decisions/0106-a-release-tag-publishes-the-images-and-the-chart-at-one-version.md)).

| What | Where | Tags |
|---|---|---|
| The orchestrator | `ghcr.io/vymalo/another-agentic-system/orchestrator` | `X.Y.Z`, `X.Y` (the highest patch of its minor); never `latest` |
| The web | `ghcr.io/vymalo/another-agentic-system/web` | the same |
| This chart | `oci://ghcr.io/vymalo/another-agentic-system/charts/another-agentic-system` | `X.Y.Z`, with both images pinned to `X.Y.Z` **and their digests** |

```mermaid
sequenceDiagram
  participant M as main
  participant CI as orchestrator.yml, web.yml
  participant RP as release-please.yml
  participant R as release.yml
  participant G as ghcr.io
  M->>CI: a commit that changes their paths
  CI->>G: sha-<7>, after the checks pass
  CI->>M: bump-tag.sh writes values.yaml (sha-<7>)
  RP->>M: the release PR merges: vX.Y.Z (changelog, Chart.yaml, the Tauri app)
  M->>R: the tag
  R->>R: the newest commit at the tag that changed each workflow's paths
  R->>G: wait for its sha-<7>, check the revision label (and the web's inlined commit)
  R->>G: copy by digest to X.Y.Z and X.Y, sign, SBOM and provenance
  R->>G: the chart X.Y.Z, its copy pinned by version and digest, signed
```

```mermaid
stateDiagram-v2
  [*] --> Tagged: release PR merged
  Tagged --> Waiting: images job
  Waiting --> Refused: the run of that commit failed, or a label is wrong
  Waiting --> Copied: sha-7 present, revision checked
  Refused --> Waiting: re-run its failed jobs, then workflow_dispatch with the tag
  Copied --> Published: chart pushed (never over a published version), all signed
  Published --> [*]
```

- **Nothing is rebuilt.** A release commit changes only the changelog and the version files, which are in neither image
  workflow's paths, so `release.yml` takes, for each image, the newest commit at or before the tag that changed that workflow's
  `on.push.paths` ([`tools/release-source.sh`](../../tools/release-source.sh) reads them from the workflow itself): the same tree, under
  those paths, as the tag. It waits for that commit's `sha-<7>` (pushed only after its checks passed), refuses an image whose
  `org.opencontainers.image.revision` label is another commit, and for the web also one whose export does not inline that commit
  and `/oauth2/start` (`NEXT_PUBLIC_SIGN_IN_PATH`, the one build-time value this chart needs). Then it copies the image **by digest**.
- **Signed and attested.** Each image digest and the chart get a cosign keyless signature from this workflow; each image an SPDX
  SBOM and a provenance attestation (of the publishing run; the summary names the run that built it). Check one before you pin it:

  ```sh
  cosign verify ghcr.io/vymalo/another-agentic-system/orchestrator:X.Y.Z \
    --certificate-oidc-issuer https://token.actions.githubusercontent.com \
    --certificate-identity-regexp '^https://github\.com/vymalo/another-agentic-system/\.github/workflows/release\.yml@refs/(tags/v|heads/main$)'
  gh attestation verify oci://ghcr.io/vymalo/another-agentic-system/orchestrator:X.Y.Z -R vymalo/another-agentic-system
  ```

- **Git keeps `sha-<7>`.** The packaged chart is a copy whose `orchestrator.image` and `web.image` are set to `X.Y.Z` and their
  digests by [`release-pin.sh`](release-pin.sh), which refuses the file git tracks: on `main`, `bump-tag.sh` stays the only writer of
  those tags, so a render from git and the published chart are told apart by their tags. `_validate.tpl` accepts a first-party tag
  `X.Y.Z` only with its digest, and never `X.Y` or `latest`.
- **Versions are release-please's.** `Chart.yaml`'s `version` and `appVersion` carry `# x-release-please-version` and are in the
  config's `extra-files`, beside the Tauri app's three files; [`tools/check-release-version.sh`](../../tools/check-release-version.sh)
  holds them, and a tag whose files disagree publishes nothing. The chart said 0.2.0 when the manifest said 0.8.0: the first release
  after the markers makes them one version. A new version changes the labels `helm.sh/chart` and `app.kubernetes.io/version`, and
  the checksums of the configuration and the Secrets include them, so **a release rolls those pods once** even when nothing else moved.
- **A re-run never overwrites.** An image tag `X.Y.Z` that exists must already be the same digest; a published chart version must
  have the same `values.yaml`, and is then only signed again. A failed publish is re-run with `workflow_dispatch` and the tag, from `main`.
- **A dry run on pull requests** that touch the chart, the release config or the scripts: the markers, the commit each workflow
  would give, the pin, the lint and the package, with placeholder digests; nothing is pushed or signed.
- **The first time**, GHCR makes the chart's package (`charts/another-agentic-system`) private: make it public in the package's
  settings, then check an anonymous pull.

A deployment that pins a release sets the chart's version and leaves the image values alone (they are the package's). *Unverified
until a tag runs it*: the whole of `release.yml` outside its dry run (waiting, the copy by digest, cosign, the attestations, the OCI
push and its "not found" answer with Helm 4), and that release-please moves the two marked lines of `Chart.yaml` as it moves the
Tauri app's `Cargo.toml`.

## What the owner does

1. **Create the AWS secret** `prod/another-agentic/env` with the [properties above](#the-aws-secret) (the GitHub App's PEM
   too, for the coder). The model's key is the gateway's; its address (`model_base_url`) goes there too when
   [`model.baseUrlFromSecret`](#the-gateways-address-from-the-aws-secret) is on.
2. **Keycloak** (admin console, realm `vymalo`): follow [`deploy/keycloak/README.md`](../keycloak/README.md): the client, its
   roles, the groups, the users (Email verified on); copy the client's secret into `oauth2_client_secret`.
3. **DNS**: a record for `host` (`agentic.servers.segning.pro`) to the netcup node IPs that serve Traefik's host port 443,
   DNS only (grey cloud) at first, so long streams are not subject to a proxy's timeouts (*unverified*). `cert-cloudflare`
   answers a DNS-01 challenge with its Cloudflare token: whether that token can edit the zone `segning.pro` is *unverified*;
   if not, give it the zone, or name another issuer in `ingress.clusterIssuer`.
4. **Verify that netcup serves a public port 443**: no public hostname has ever been served from it, and the nodes' IPs
   may be in NetBird's range. `kubectl --context admin@netcup get nodes -o wide` for the addresses, then from outside the
   cluster's network `curl -kI https://<node ip>/` (Traefik answers 404 for an unknown host), and look at the provider's
   firewall. If it fails: a `cloudflared` tunnel in the namespace (no inbound port), or the edge on another cluster.
5. **home-os** (a PR there, not here): an AppProject that lets this repository and adam-rs's deploy to `netcup-k8s`'s
   namespace `another-agentic-system`, and the Applications `another-agentic-coder` (adam-rs `deploy/coder`) and
   `another-agentic-system` (this chart, `HEAD`, `path: deploy/chart`, the values of
   [`examples/netcup.values.yaml`](examples/netcup.values.yaml) with the real model), `CreateNamespace=true`,
   `ServerSideApply=true`, the namespace labelled for Pod Security `restricted` (the coder may need `baseline`).

### The first sync

Expect, in this order: the ExternalSecrets `SecretSynced` (else the AWS secret or one property is missing: the event
names it); the CNPG Clusters healthy; the orchestrator `Ready` (its log says a refused configuration, exit 78, with the key; `/readyz` stays 503
until Keycloak's keys are fetched); the certificate issued; `https://<host>/` redirecting to Keycloak. Then
[the live checks of the plan](../../docs/decisions/0041-deployed-with-helm-on-kubernetes-secrets-by-externalsecret.md#verified-and-unverified)
(sign in, `GET /api/me`, a second person cannot open the first one's thread, a chat message, the coder).

## The chat agent's helpers

The chat agent's folder has three sub-agents ([ADR 0050](../../docs/decisions/0050-the-chat-has-sub-agents.md)): `planner` and `writer` (files of the ConfigMap, no tools) and `researcher`. A sub-agent inherits nothing, not even the conversation's tools, so the researcher's web search is its **own**: with `webSearch.enabled` its `mcp.json` is rendered to name the search pod's Service on `/mcp` with `Authorization: Bearer ${SEARCH_MCP_TOKEN}` (the chat pod has that variable from its Secret, the AWS property `search_mcp_token`, and the search pod's NetworkPolicy lets the chat pod in). Without the search pod the researcher is rendered without `tools:` and without an `mcp.json`, and says it cannot search. The files are `files/chat/` (equal to `dev/agents/chat/agent/` by a CI check; the ConfigMap keys are `instructions.md`, `subagent-*` and `mode-*`, mapped to `subagents/…` and `modes/…` by the volume's `items`; its modes are `direct` (the default) and `plan`, which add their words to the instructions and narrow nothing, the chat having no tools).

## Several orchestrator replicas

`orchestrator.replicas` (default `1`, so the default render is unchanged: one pod, `Recreate`, no budget). The owner's decision of 2026-11-28 is two replicas and **no HPA**: the chart renders none.
With `2` or more it renders a `RollingUpdate` (`maxUnavailable: 0`, `maxSurge: 1`) and a `PodDisruptionBudget` (`maxUnavailable: 1`).

```yaml
orchestrator:
  replicas: 2
  artifacts:
    store: s3          # required
```

**Why it is safe** (read in `docs/architecture.md`, `docs/orchestrator.md`, `docs/api/config.md`, ADR 0001 and ADR 0015, not run on a cluster here): every process runs the same binary with role `all`, the log is in Postgres, the dispatcher's
work is claimed rows with leases (a replica that dies is resumed by another when the lease lapses), the wakeups are `LISTEN/NOTIFY` that every process hears, any replica serves any stream because streams read the log, the migrations
take an advisory lock, and the locks taken per request are transaction-scoped. The thread-tools tokens are HMAC-verified by any replica from the same secret. *Unverified:* two replicas under load on a real cluster.

**What the chart refuses** (`templates/_validate.tpl`):

| Refused | Why |
|---|---|
| `replicas` above 1 with `artifacts.store: fs` | the directory store is one ReadWriteOnce volume (`orchestrator-pvc.yaml`) a second pod cannot mount; the claim is only rendered with `fs` |
| `replicas` above 1 with `auth.browser.enabled: true` | DPoP replay memory (`jti`) is per process, so a replayed proof would be accepted once per replica (`docs/api/config.md`) |
| `replicas` not a whole number from 1 to 10 | |

**What stays per process, and is allowed:** the limits on the public routes of a shared thread (`sharing.rateLimit.*`), so each replica counts for itself and the real limit is `replicas` times the value; and the metrics, which describe one process (aggregate gauges with `max`, never `sum`).

## Artifacts in S3 and RustFS

The files agents hand over ([ADR 0032](../../docs/decisions/0032-files-from-agents-live-in-an-artifact-store.md), amended
2026-10-09) are a directory on one volume by default, which ties the orchestrator to one pod. `orchestrator.artifacts.store: s3` keeps
them in an S3 bucket instead: AWS S3, any S3-compatible server at `orchestrator.artifacts.s3.endpoint`, or the RustFS of this release
(`rustfs.enabled`). With an endpoint (and with RustFS) the store uses path-style addressing (`<endpoint>/<bucket>/<key>`); without one,
on AWS, the bucket is the host name, so a bucket name with a dot is refused there (AWS's certificate does not cover it). It sends no
request checksum header; its credentials are the two AWS properties above, as files.

```yaml
orchestrator:
  artifacts:
    store: s3
    # s3: { bucket: my-bucket, endpoint: https://s3.example.org, prefix: agentic }   # another server; omit with RustFS
rustfs:
  enabled: true          # a RustFS of this release, bucket `artifacts`, a longhorn claim of 10Gi
```

RustFS (1.0.1-preview.17, a preview release) is a StatefulSet of one on a single drive: no erasure coding, no redundancy beyond the
volume's, no backup. Its console is off, its root credentials are the orchestrator's S3 credentials, a hook Job creates the bucket the
orchestrator writes to (`orchestrator.artifacts.s3.bucket`, else `rustfs.bucket`) after each sync, and its NetworkPolicy lets in the orchestrator and that Job only (and the files host's proxy, when [that is on](#the-files-host-adr-0058)), and out DNS only (its version check at startup, which no
setting of this release turns off, is also sent to a proxy port nobody listens on).

**Switching an existing deployment from `fs` to `s3`**: the volume of the directory store is no longer rendered but is kept (never
pruned), and its files are not copied to the bucket by the switch, so the files of earlier threads would read as gone (404). **Copy them first**:
[a Job does it](#moving-the-files-of-the-directory-store-to-the-bucket-adr-0058-a54) (`orchestrator.artifacts.migrate.enabled`), in a sync
**before** the one that sets `store: s3` (the orchestrator keeps serving from the volume meanwhile), and once more, for the delta, in the sync that sets it.
Add the two AWS properties before the first sync.

## The files host (ADR 0058)

A presigned URL works only at the host it was signed for (SigV4 signs the `Host`), and the bucket's Service is not reachable from outside the
cluster. So an agent that uploads, and a browser that downloads with `artifacts.s3.downloads: redirect`, need the RustFS of this release at a
name of its own. [ADR 0058](../../docs/decisions/0058-large-files-go-up-through-a-presigned-url-the-orchestrator-gives-the-agent.md) (A2, A5; the amendment
of 2026-10-14, step 6c) decides it; the contract is [`docs/api/uploads-v1.md`](../../docs/api/uploads-v1.md). **Off by default**: with `rustfs.ingress.enabled`
false nothing of it is rendered, and the render is the RustFS-only one byte for byte.

```mermaid
sequenceDiagram
  autonumber
  participant A as Agent (PUT) or browser (GET)
  participant T as Traefik (Ingress, TLS)
  participant F as Files proxy (Caddy)
  participant S as RustFS (the bucket)
  A->>T: https://files-host/bucket/threads/uuid/sha256?X-Amz-Signature=...
  T->>F: the same request, Host as signed
  F->>F: the path is an artifact key (no %), the method is served, the query is a signed one, the body is within its limit
  F->>S: the same path and query, Host as signed, no Authorization, no forwarded host or cookie
  S->>S: SigV4 over the Host, the path, the query and the signed headers
  S-->>F: the bytes, or 403
  F-->>T: plus nosniff, the sandbox policy, no-referrer (no Server, no Via), and CORS for a listed origin
  T-->>A: the answer
```

```mermaid
stateDiagram-v2
  [*] --> NotFound: the path is not an artifact key, or has a % in it (404, any method)
  [*] --> Routed: /bucket/prefix/threads/uuid/sha256
  Routed --> Preflight: OPTIONS
  Routed --> MethodRefused: a method that is not served (405)
  Routed --> Unsigned: no 64-digit signature, or a member the presigner does not write (403)
  Routed --> TooLarge: a PUT that declares a length over upload.maxBytes (413)
  Routed --> Forwarded: GET, HEAD, and PUT with uploads on
  Preflight --> Answered: 204, CORS only for a listed origin, and never PUT
  Forwarded --> Cut: a body over its limit (413): a GET or HEAD over 1 byte, a chunked PUT over upload.maxBytes
  Forwarded --> RustFS: Authorization and the forwarding headers dropped, Host kept
  RustFS --> [*]: it checks the signature (403, 400) or answers
  NotFound --> [*]
  MethodRefused --> [*]
  Unsigned --> [*]
  Answered --> [*]
  TooLarge --> [*]: nothing reached RustFS
  Cut --> [*]: at most the limit reached RustFS
```

**What the chart renders** (`templates/files-host.yaml`, [`files/files-host/Caddyfile`](files/files-host/Caddyfile), `templates/networkpolicy.yaml`):

- an `Ingress` for `rustfs.ingress.host` on Traefik (an Ingress, never an HTTPRoute), TLS from `rustfs.ingress.clusterIssuer` (else `ingress.clusterIssuer`);
- a `Deployment` of one Caddy pod, the **edge's image** (`edge.image`, tag and digest: no second pin to keep), a `Service` on 8080 and the Caddyfile in a `ConfigMap`; the pod is the edge's
  shape (uid 65532, read-only root, no capability but `NET_BIND_SERVICE`, small `emptyDir`s, no service account token, no secret). Its probes are **TCP**: a health path would be routed on the public host, and
  everything but the artifact keys is a 404;
- a `NetworkPolicy` for it (in: the ingress controller's namespace, `networkPolicy.ingressControllerNamespace`, on 8080; out: DNS and RustFS on 9000, nothing else), and RustFS's own policy
  admits the proxy beside the orchestrator and the bucket Job. **Agents need no rule**: they come in through the public host. **Unlike the edge's, the namespace is required** (the render is refused
  without it while `networkPolicy.enabled`): the proxy trusts the forwarding headers of the private ranges (`trusted_proxies static private_ranges`, Traefik's), so a policy that admits any source
  would let any pod of the cluster present itself as Traefik. `networkPolicy.enabled=false` renders without it and leaves the guarantee to the cluster. `examples/netcup.values.yaml` does not set the namespace,
  because it is not known in this repository: **home-os must set `networkPolicy.ingressControllerNamespace`** (Traefik's namespace on netcup, the owner's to say) together with `rustfs.ingress`;
  `tests/files-host.values.yaml` sets `traefik` as a test value.

**What the proxy does**, each line asserted on the render by `tests/render-check.sh`, run in the pinned image against a stub upstream by `tests/files-host-ci.sh` (in CI) and against a real RustFS by `tests/files-host-proof.sh` (by hand):

| | |
|---|---|
| Routes | only `/<bucket>/[<prefix>/]threads/<uuid>/<sha256>` as the orchestrator's store writes it (the prefix as the store joins it). The path is matched **decoded once, not cleaned** (`vars_regexp`, not `path_regexp`: `//` and `/../` stay what they are and match nothing), and **a path with any `%` in it is refused**: the presigner never encodes this path (a bucket and a prefix are of `A-Za-z0-9._/-`), and `%2F`, `%61` or `%2d` would match decoded while RustFS is sent the encoded string. A `%` in the query is fine (`X-Amz-Credential` carries `%2F`). Everything else (`/`, the console, the admin paths, a bucket, a listing) is a 404, whatever the method |
| Methods | `GET`, `HEAD` and `OPTIONS`; `PUT` only with `orchestrator.artifacts.upload.enabled`. Any other is a 405 that says which are served. An `OPTIONS` is answered by the proxy in every shape (a preflight of a listed origin, any other) and **never reaches RustFS**. A `PUT` is limited to `upload.maxBytes` (413): the bucket binds the bytes to the signed checksum but not to a size, because `content-length` cannot be signed (6a), so this is a ceiling the bucket does not have. **What holds exactly:** a *declared* length over the limit is refused (413) before anything reaches RustFS and before a `100 Continue`; a *chunked* body, which declares none, is cut by `request_body` and refused (413) after **at most `maxBytes`** has reached RustFS. A `GET` or `HEAD` has no body: `request_body` allows one byte (`max_size 0` would be no limit) and refuses more with 413 after **at most that byte** has reached RustFS |
| Signed requests only | a query with no 64-digit `X-Amz-Signature` is a 403 in the proxy's words; so is a query with a member the presigner does not write (only `X-Amz-*` and the three `response-*` it signs are let through), which keeps S3 subresources out (`?uploads`, `?tagging`: RustFS 1.0.1-preview.17 answers a signed `GET key?uploads=` with the object). `Authorization` is dropped, so a header-signed request cannot get through . A member the query has **twice** (a valid signed `GET` with `response-content-type=text/html` appended to the signed one) is not refused by the proxy: RustFS refuses it with `403 SignatureDoesNotMatch` (its canonical query has both members; a repeated `X-Amz-Expires` is a `400 AuthorizationQueryParametersError`), *verified 2026-10-14* against 1.0.1-preview.17 by `tests/files-host-proof.sh`, which is why the proxy has no rule for it; a RustFS that ignored the repeat would need one, and the proof would fail |
| `Host` | passed to RustFS as it came, port and all (Caddy's `reverse_proxy` does this by default; the Caddyfile never rewrites it, and a check keeps it so) |
| What a hop adds | not passed on: `X-Forwarded-Host`, `-Proto`, `-Port`, `-Server`, `Forwarded`, `X-Real-Ip`, `Via` and the `Cookie` (RustFS needs none of them: the proof runs with them dropped, `X-Forwarded-Proto` included). `X-Forwarded-For` is kept, with Caddy's peer added, for RustFS's own log. No compression is added or undone (`compression off`), so the bytes are exact |
| Headers | `X-Content-Type-Options: nosniff`, `Content-Security-Policy: default-src 'none'; sandbox` and `Referrer-Policy: no-referrer`, set once (RustFS adds none of them), and no `Server` or `Via`. They are on every answer a route gives, and, through `handle_errors`, on the answers Caddy gives itself when a handler fails (the 413 of a body over its limit, the 502 of a RustFS that is down). **Two answers cannot carry them**, because Go's HTTP server gives them before Caddy sees the request: the 400 to a request it cannot parse (a malformed request line or header), and the 200 to `OPTIONS *`. Neither reaches RustFS |
| CORS | from this layer only: RustFS's own `Access-Control-*` are dropped. For exactly the origins of `rustfs.ingress.corsOrigins`, each by its own exact matcher: `Access-Control-Allow-Origin` is that origin (never `*`), `Vary: Origin`, methods `GET, HEAD, OPTIONS` (never `PUT`: uploads come from agents), headers `DPoP, Range`, `Content-Disposition, Content-Length, Content-Range` exposed. A preflight is answered by the proxy (204) and never reaches RustFS. With no origin, no CORS header at all . **`tauri://localhost` (the desktop app) is listed in `tests/files-host-uploads.values.yaml` but is *unverified*, and is not claimed as supported:** per the Fetch standard a cross-origin redirect (the file route's `302` to this host, with `downloads: redirect`) can taint the request's origin to `null`, and the proxy never answers `Origin: null`. Nobody has run the app through a redirect; until that is tried, the origin list works for the web and a preflight, and the app through a redirect may fail |
| Logs | **the query string is not logged**: the access log and the default log (runtime, errors) run through Caddy's `filter` encoder, which empties `request>uri`'s query and drops the `Referer`; `Authorization` is Caddy's `REDACTED`. A presigned URL is a working link until it expires, so a log that kept it would keep a credential. (An access log with the query removed, not no access log: who read what, and the refusals, are what an operator needs.) |

**Why a proxy and not a Traefik middleware** (a departure from the ADR's "the controller's headers middleware", [its 6c amendment](../../docs/decisions/0058-large-files-go-up-through-a-presigned-url-the-orchestrator-gives-the-agent.md)):
a plain Ingress cannot limit methods or require a query member; a headers middleware cannot answer a preflight, match the origin exactly or drop RustFS's CORS; Traefik's access log is the cluster's, not
the chart's; and a Caddyfile can be run on a laptop against the real server, which the proof script does.

### What home-os sets, and the rollout (ADR 0058, A5)

```yaml
# the Application's valuesObject, beside examples/netcup.values.yaml
orchestrator:
  artifacts:
    store: s3
rustfs:
  enabled: true
  ingress:
    enabled: true
    host: agentic-files.servers.segning.pro        # the owner's choice (ADR 0058); not a default of the chart
    corsOrigins: []                                # later: https://agentic.servers.segning.pro, with the web's policy (A3)
# `orchestrator.artifacts.s3.publicEndpoint` is NOT set: it is https://<rustfs.ingress.host>. (A5 had home-os set it; the chart derives it
# so the two cannot differ, and refuses a different one.)
networkPolicy:
  ingressControllerNamespace: <Traefik's namespace on netcup>   # required with rustfs.ingress.enabled (the render is refused without it); the owner's to say, not in examples/netcup.values.yaml
```

1. **The owner adds the AWS properties** `artifacts_s3_access_key_id` and `artifacts_s3_secret_access_key` ([above](#the-aws-secret)). They exist in the chart's contract; the deployment has not set them.
2. **This chart's step ships** with nothing changed: every key is off.
3. **DNS** for `rustfs.ingress.host` to the nodes that serve Traefik's port 443 (as the app's, [step 3](#what-the-owner-does)); `cert-cloudflare` answers a DNS-01 challenge for it, which needs the zone of the name to be editable by its token (*unverified* for `servers.segning.pro`, as for the app's host).
4. **home-os sets the values above.** The RustFS comes up, the bucket Job creates the bucket, the orchestrator signs for `https://<host>` and the proxy answers there. Check from outside the cluster, with no credential: `curl -i https://<host>/` is a 404,
   `curl -i https://<host>/<bucket>/` is a 404, a key with no signature is a 403 in the words `a signed URL is required`.
   **Moving an existing deployment from `fs` to `s3` leaves the files of earlier threads unreadable (404) unless `orchestrator artifacts migrate --from fs --to s3` (A5.4) has copied them first.** The chart runs it as a Job, on request, and the order is: a sync that turns the S3 target and the Job on while `store` is still `fs`,
   read its report, a sync that sets `store: s3` with the Job still on (the delta), a sync that turns the Job off, then delete the claim by hand: [the steps](#the-steps).
5. **Later, and each its own change**: `orchestrator.artifacts.upload` (with `maxPerJobBytes`) once a bucket quota or the orphan sweep exists, and an agent whose card lists `uploads/v1`; `orchestrator.artifacts.s3.downloads: redirect` and `corsOrigins` once the web's policy names the files host
   (`WEB_CSP_FILES_SRC`, A3, which the owner stopped on 2026-10-13). **`downloads: redirect` for the stock web breaks every file in it.**

**The pinned orchestrator image.** `publicEndpoint`, `maxPerJobBytes` and `upload` are read by the image pinned in `values.yaml` since 6a (`sha-312ad2a`; *verified 2026-10-14*: `deploy.yml`'s `print-config.sh` step reads the files host's render through it).
`downloads` and `presignTtlSecs` are **not**: the pinned image answers `artifacts.s3.downloads: unknown key` (exit 78, *verified 2026-10-14* by running that image). So the chart writes `downloads` only for `redirect` and `presignTtlSecs` only when set, and a deployment sets them
only once `orchestrator.image.tag` is at or after `1dc6c21`, the merge of 6b. `deploy.yml` reads that render through the pinned image by itself as soon as the tag is at or after that commit (the step is the one of `baseUrl: { file }`).

**Owner actions in the cluster, which the chart cannot take** (*unverified* for netcup):

- **Traefik's own access log**, if it is on, is the cluster's configuration, and its request line carries the query string (the signature) unless the field is dropped; Traefik v3's reference lists `accesslog.fields.queryParameters.defaultMode` (`keep` or `drop`, default `keep`; *read 2026-10-14*, not run on the netcup version). Drop it, or log nothing for this host.
- **Traefik's entrypoint timeouts**: v3's `transport.respondingTimeouts.readTimeout` defaults to 60 s and `writeTimeout` to 0 (*read 2026-10-14*). If the netcup Traefik is v3 and keeps those, a request that takes more than 60 s to arrive, a large `PUT` on a slow link, is cut at Traefik, not at the proxy. Raise the entrypoint's `readTimeout` for uploads of gigabytes.
- **A read-only credential for the signer** (the 6b review): the key that signs the public `GET`s is the read/write one that `put`, `delete` and the presigned `PUT`s need. A signer for downloads only would be a second key, and RustFS's IAM is not provisioned by this chart. Not built; the owner's decision.
- **Reaching the public name from inside the cluster** (an agent in a pod uploads to `https://<host>`, which resolves to the node's public address): *unverified* on netcup.

**Checking it.** Three layers, each catching what the one before cannot:

- `sh deploy/chart/tests/render-check.sh` asserts the render (the text of the Caddyfile, block by block, and the goldens `tests/golden/files-host.Caddyfile` and `files-host-uploads.Caddyfile`; `UPDATE_GOLDEN=1` rewrites them, so read the diff). A text can be wrong in a way no line shows.
- `sh deploy/chart/tests/files-host-ci.sh` **runs** the Caddyfile, in CI (`deploy.yml`, job `files host`): `caddy validate` of each shape in the chart's pinned image, then the image as the chart runs it in front of a stub upstream
  (`tests/files-host-stub.py`) that logs what reaches it, and a matrix of 328 requests over three shapes (default; uploads and CORS; a bucket with a dot and a prefix), 447 checks: each answer's status, whether it reached the upstream, and the three security headers on it. It needs
  docker, helm, python3 and curl, no RustFS, takes about half a minute, and fails when a `respond 204` is deleted from the preflight block (the goldens regenerated over it stay green). `FILES_CI_CHART` points it at a changed copy of the chart.
- `sh deploy/chart/tests/files-host-proof.sh` runs that Caddyfile in front of the dev stack's RustFS (`docker compose --profile s3`), with URLs signed by `tests/presign.mjs` (which first signs `object_store` 0.14.2's own test vectors, `node tests/presign.mjs selftest`)
  for a public host name; it needs docker, helm, node, curl and openssl, takes about a minute the first time (RustFS and Caddy, about 500 MB), 139 checks, and is **not in CI** (it needs RustFS, which `deploy.yml` does not start).

## Moving the files of the directory store to the bucket (ADR 0058, A5.4)

With `orchestrator.artifacts.store: s3` the chart stops rendering the claim of the directory store (`another-agentic-artifacts`) but **keeps it** (`helm.sh/resource-policy: keep`, and Argo CD's `Prune=false`, `Delete=false`):
it holds today's files, and a store that points at the bucket does not read them, so every file of an earlier thread is a 404. `orchestrator.artifacts.migrate.enabled: true` renders a Job that copies them,
`orchestrator artifacts migrate --from fs --to s3 --fs-root /var/lib/orchestrator/artifacts`, under the **same keys**, so the references in the event log stay valid. Off by default: nothing of it is rendered. The command is
documented in [`orchestrator/bin/orchestrator/README.md`](../../orchestrator/bin/orchestrator/README.md#the-command-artifacts-migrate), the library in [`orch-artifacts-fs`](../../orchestrator/crates/artifacts-fs/README.md).

**Enable it only if this release ever used `store: fs`: check `kubectl -n another-agentic-system get pvc` first.** A fresh install with `store: s3` has no `another-agentic-artifacts` claim; the Job would stay `Pending` until its deadline (30 minutes by default) and then fail the sync.

**Copy first, then switch.** The order is the point, and the chart allows it: `migrate.enabled` works while `store` is still `fs`, as long as the S3 target is configured (`rustfs.enabled`, or `orchestrator.artifacts.s3.bucket` with its `endpoint` and `region`). The orchestrator keeps serving from the claim
while the Job copies everything, so **no file is ever a 404**, and a fork or a delete made meanwhile finds its files. Only after the report is clean is `store` flipped, and the Job then runs once more for the **delta**: what was written between the two syncs.
(The first version of this Job only ran after the flip, with the orchestrator already on the bucket: every file of an earlier thread was a 404 until the Job finished, a fork made in that time permanently lost the files it inherits (`copy_files_to_fork` skips a source that is not there), and a thread deleted while the Job stayed on had its files put back from the read-only claim on the next sync, against
[ADR 0043](../../docs/decisions/0043-deleting-a-thread-erases-it.md).)

```mermaid
sequenceDiagram
  autonumber
  participant O as Owner (home-os values)
  participant A as Argo CD (or helm upgrade)
  participant D as Orchestrator Deployment
  participant M as Migration Job
  participant V as Claim (read-only for the Job)
  participant S as Bucket (RustFS or S3)
  Note over O,S: Sync 1: store fs, the S3 target on, migrate.enabled true
  O->>A: sync
  A->>S: RustFS and its bucket Job (or your own bucket)
  A->>M: PostSync, wave 10, on the node of the orchestrator's pod
  D->>V: keeps serving: reads and writes the claim
  M->>V: scan threads/uuid/sha256 + meta (read-only)
  loop each file
    M->>M: read, hash, ArtifactMeta::check
    M->>S: HEAD (and a read-back when it names no checksum)
    alt not there, or another size or other bytes
      M->>S: PUT under the same key, then HEAD or a read-back: the content
    end
  end
  M-->>O: stdout: one JSON line, exit 0 only when every file is in the bucket
  Note over O,S: Sync 2: store s3, migrate.enabled still true
  O->>A: sync
  A->>D: restarts on the bucket, the claim no longer mounted
  A->>M: PostSync: copies the delta, what was written since sync 1
  M-->>O: the second report
  Note over O,S: Sync 3: migrate.enabled false, at the very next sync
  O->>A: sync
  O->>V: kubectl delete pvc, by hand: the chart never prunes it
```

```mermaid
stateDiagram-v2
  [*] --> Listed: threads/uuid/sha256 with its meta beside it
  [*] --> Ignored: a temporary file, bytes with no meta, a meta with no bytes, a name the store never writes
  [*] --> Unreadable: a link, or a directory where a file belongs
  Listed --> Failed: unreadable, damaged (bytes not its key's, size not its meta's), a meta the store refuses, over maxFileBytes
  Listed --> Vetted: the bytes hash to the key and the meta passes
  Vetted --> Skipped: the bucket holds it (right size, and the key's hash)
  Vetted --> WouldUpload: not there or different, on a dry run
  Vetted --> Uploaded: put, and the bucket holds the right content afterwards
  Vetted --> Failed: the bucket failed, or does not hold the content after the put
  Skipped --> [*]
  Uploaded --> [*]
  WouldUpload --> [*]
  Failed --> [*]: exit 65 (a file) or 69 (the bucket)
  Unreadable --> [*]: named by path, the run is not complete, exit 65
  Ignored --> [*]: counted and named, never a failure
```

**What the Job is** (`templates/artifacts-migrate.yaml`, `templates/artifacts-migrate-externalsecret.yaml`, asserted on the render by `tests/render-check.sh`):

| | |
|---|---|
| Kind | a Helm hook Job (`post-install,post-upgrade`, weight 10; Argo CD runs it as PostSync, wave 10: the bucket Job is wave 0), recreated at every sync (`before-hook-creation`). **Not a plain Job**: a Job's pod template is immutable, so a plain Job could not be synced again after the next image bump; and the bucket must exist first. Kept after it finishes (no `hook-succeeded` deletion) so its report can be read in its logs, and removed by `ttlSecondsAfterFinished` after a week. Two retries (`backoffLimit: 2`: up to three pods, **read the last one**, [below](#the-steps)), and `activeDeadlineSeconds` (**1800**, `migrate.activeDeadlineSeconds`): a claim that is not there, or an orchestrator pod to be scheduled beside that is not running, fails the sync after half an hour and not never. 1800 and not the first version's 3600 because the claim is 5Gi by default and one file at a time is a few minutes' work, so an hour only made a Job that cannot start take longer to say so; raise it, and `helm upgrade --timeout`, for a larger volume. *Verified 2026-10-14 (argo-cd.readthedocs.io, the Helm and sync-waves pages)*: Argo CD maps `post-install` and `post-upgrade` to PostSync, treats `helm.sh/hook-weight` as the equivalent of a sync-wave, runs PostSync after all resources are Healthy, and a failed hook fails the sync. The Job also carries `argocd.argoproj.io/sync-wave` itself. *Unverified*: all of it on netcup's Argo CD |
| Image, command | the orchestrator's pinned image (`orchestrator.image`), `args: artifacts migrate --from fs --to s3 --fs-root /var/lib/orchestrator/artifacts`, then `--dry-run` with `migrate.dryRun` and `--allow-empty` with `migrate.allowEmpty` |
| Configuration | **its own ConfigMap** (`another-agentic-artifacts-migrate`), written by the template from the orchestrator's: the same file with `artifacts` replaced by the bucket (`store: s3` and the S3 settings the switch will write: one template, `agentic.artifactsS3.settings`, serves both) and **without `secrets`** (with `orchestrator.userSecrets` on, that section names key files the Job does not mount; `render-check.sh` asserts it for both orders). Before the switch the orchestrator's says `fs` and the Job's says `s3`; after it they are the same. The command checks the file's shape whole and reads **only `artifacts`** and `log` of it. The orchestrator's ConfigMap is not changed by the Job (asserted byte for byte) |
| The claim | `another-agentic-artifacts`, by its existing name, mounted **read-only** twice (the volume and the mount). Nothing is written to it and nothing is deleted from it. Before the switch the orchestrator holds it read-write at that moment; it is `ReadWriteOnce`, attached to one node, so the Job is scheduled by a **required pod affinity** to the orchestrator's pod on `kubernetes.io/hostname` (beside the release's own `affinity`, `nodeSelector` and `tolerations`). After the switch nothing holds it and the Job has no affinity |
| Secrets | **its own Secret** `another-agentic-artifacts-migrate`, filled by its own `ExternalSecret` from the same two AWS properties as the orchestrator's S3 credentials (`artifactsS3AccessKeyId`, `artifactsS3SecretAccessKey`; **they must exist in the AWS secret** whichever store the orchestrator is on, [the two properties](#the-aws-secret)), mounted as the two files `artifacts-s3-access-key-id` and `-secret-access-key` and nothing else: no database URL, no thread-tools key, no model key, no agent token. Its own, and in its own template file, so that turning the Job on or off neither adds a key to the orchestrator's Secret nor changes the checksum that restarts the pod that holds the volume. With `externalSecrets.enabled: false` the deployment's own Secret of that name carries the two keys |
| Pod | the orchestrator's: uid 65532, non-root, `RuntimeDefault`, read-only root, no capability, no service account token; resources 50m/128Mi and a 512Mi limit (it holds one file at a time, at most the orchestrator's 10 MiB `artifacts.maxFileBytes`, which this chart does not change) |
| Network | no policy of its own (it opens no port; egress is not restricted for any pod of this release). With `rustfs.enabled` and the policies on, RustFS's policy admits its pods beside the orchestrator and the bucket Job, on 9000. Another S3 server needs nothing |

### The steps

In this order. The images are in `values.yaml`; the properties are in the AWS secret.

1. **Before anything.** The two AWS properties are in the secret ([above](#the-aws-secret)), `kubectl get pvc` shows `another-agentic-artifacts` (the release used `fs`), and `orchestrator.image.tag` is at or after the commit that built the subcommand **and `--allow-empty`** (an older image exits 2 on the first argument or the flag;
   `deploy.yml` runs the Job's command in the pinned image by itself from that tag on, and says so until then; *the first `sha-<7>` that has it is unknown until the bump after this change's merge lands*). **Optional, now possible: a plan first.** A sync with the S3 target and `migrate.enabled: true` beside `migrate.dryRun: true` writes nothing; read its report (`wouldUpload` equals `files`), then turn `dryRun` off.
2. **Sync 1: copy, with `store: fs` still.** Set the S3 target (`rustfs.enabled: true`, or `orchestrator.artifacts.s3.bucket` with its `endpoint`, `region` and, if any, `prefix`) and `migrate.enabled: true` (the values of [`tests/migrate-before.values.yaml`](tests/migrate-before.values.yaml) beside the rest). The orchestrator keeps serving from the claim; the Job copies every file. With RustFS, turning it on restarts the orchestrator once (its pod's `checksum/secrets` hashes the whole ExternalSecrets file, which RustFS's ExternalSecret joins); with another S3 server nothing of the orchestrator changes (asserted).
   **`helm upgrade` waits for a hook Job and its default `--timeout` is 5 minutes**: pass `--timeout 30m` (or what the volume needs). Argo CD has no such default.
3. **Read the report**, before anything else changes. The Job's pods are one to three (`backoffLimit: 2`); the log to read is the **last** pod's:
   `kubectl -n another-agentic-system get pods -l job-name=another-agentic-artifacts-migrate --sort-by=.metadata.creationTimestamp -o name | tail -n 1 | xargs kubectl -n another-agentic-system logs | grep '^{"dryRun"' | jq .`
   (logs are on stderr, the report is the one JSON line of stdout.) The Job is `Complete` only if the exit was 0. Check `"complete": true`, **`"empty": false` and that `files` is the number you expect**, `failed`, `unreadable` and `notAttempted` of 0, and that `uploaded + skipped` is `files`. `ignored` lists what the directory holds that is not a file of the store (leftovers of a crashed write, mostly); `unreadable` lists links and other entries the migration does not follow, by path: a person decides.
4. **Sync 2: switch, with `migrate.enabled` still on.** Set `orchestrator.artifacts.store: s3` (and the rest the switch needs: [the files host](#the-files-host-adr-0058), uploads, ...). The orchestrator restarts on the bucket with the claim no longer mounted, and the Job (PostSync, after it is healthy) copies **only the delta**: what was written to the claim between the two syncs. Read its report the same way; `uploaded` is the delta, `skipped` is everything sync 1 copied.
5. **Sync 3: turn `migrate.enabled` off at the very next sync**, before anyone can delete a thread. A Job that stays on runs again at every sync and puts back, from a volume nobody writes to any more, the files of a thread that was deleted since the switch (the bucket's copy is erased by the delete; the volume's is not).
6. **Optional proof**, once the Job is off: a sync with `migrate.enabled: true` and `migrate.dryRun: true` writes nothing, so it cannot bring anything back; its report says `skipped` equals `files`. A thread deleted since the switch shows as `wouldUpload`: that is its erased copy, expected, and nothing to do. Turn it off again.
7. **Delete the claim by hand**, once the report is clean and the Job is off: `kubectl -n another-agentic-system delete pvc another-agentic-artifacts`. The chart never prunes it, and nothing here deletes it. What happens to the volume behind it is the storage class's reclaim policy (longhorn's default is *unverified* here).

**The residual window, and what it costs.** With the order above the only files that can be missing from the bucket are the **delta**: those written to the claim after sync 1's scan and before the orchestrator stopped serving from it, which sync 2's Job copies. From the restart of sync 2 until that second report is read, they read as 404. Two things go wrong in that window and in no other:

- **A fork** made then, of a thread with files not yet copied, silently loses them (`copy_files_to_fork` skips a source that is not there). It stays lost.
- **A delete** made then erases the bucket's objects of the thread; the claim still has its files, so a Job that runs after the delete (sync 2's, if it is late, or any later sync with `migrate.enabled` on) puts them back. That is also why step 5 is the very next sync, not "when convenient".

Two more facts, which are not in the window: the **volume keeps copies of the files of every thread deleted after the switch** until the claim is deleted (the orchestrator no longer reaches it), so [ADR 0043](../../docs/decisions/0043-deleting-a-thread-erases-it.md)'s erasure is complete for the bucket and not for the claim; delete the claim promptly (step 7). And a thread deleted **between sync 1 and sync 2**, while the orchestrator was still on the claim, loses its files from the claim but not the copies sync 1 put in the bucket: orphans nobody references. Keep the two syncs close, delete no thread between them, or remove `threads/<uuid>/` under the prefix by hand.
*Not built, named so it is not forgotten:* the orchestrator could refuse forks (and deletes) while a migration is pending, which would close the window instead of describing it.

**If it does not finish** (the exit code is in the Job's status and the report names each file):

| Exit | Meaning | What to do |
|---|---|---|
| 0 | every file is in the bucket, proven by its content (on a dry run: nothing failed), and there was at least one file (or `allowEmpty`) | go on |
| 65 | a file is damaged or cannot be migrated: its bytes are not its key's, its size is not its meta's, its meta is refused, it cannot be read, or it is over `artifacts.maxFileBytes`; or an entry is a link (or a directory where a file belongs) that the migration does not follow | the report names the key or the path and the reason. The file is **not** uploaded; the others were. A person decides (replace a link by what it points to, then run it again) |
| 66 | the claim cannot be read, **or it holds no file of a directory store** (`"empty":true`, `"complete":false`) | the mount is wrong or the volume is not the directory store's: an empty or wrongly mounted claim looks exactly like a store with nothing in it, so it is a failure. If the store really has no file, set `migrate.allowEmpty: true` |
| 69 | the bucket failed on a file and on nothing else (unreachable, refused credentials, an object it cannot describe, not holding the content after a put) | after five files in a row the run stops (`notAttempted`). Fix the endpoint or the credentials, then run it again: it skips what is there |
| 78 | the configuration: no file, a store that is not `s3`, a credential that does not resolve, an `artifacts` rule the orchestrator would refuse too (a redirect with no public endpoint, an `http` public endpoint in production) | the Job's log names the key |
| 2 | a usage error | the image has no such command, or no `--allow-empty`: the tag is older than the change |

**What it does not do.** It deletes nothing, from the claim or from the bucket. It copies one file at a time, so a large volume takes as long as its files do. It overwrites an object of another size or other bytes under a key (`replaced` in the report). It proves what it put by content: the bucket's checksum when it says one and otherwise a read-back, streamed and hashed (RustFS does not say one for an object a plain `put` wrote, so a second run reads each object once more, and so does each upload). It makes no archive and no backup of either side.
*Unverified*: the pod affinity and the `ReadWriteOnce` claim shared by the orchestrator (read-write) and the Job (read-only) on the same node under longhorn; the chart's render and the command are proven on stubs, RustFS and a throwaway directory, not in a cluster.

## The key of the stored secrets (ADR 0046, slice 3)

People will add their own MCP servers, with their own tokens and keys ([ADR 0046](../../docs/decisions/0046-people-add-their-own-mcp-servers-secrets-in-a-credential-broker.md)).
Those credentials are kept in a table of the orchestrator's own Postgres, **sealed** with AES-256-GCM, and the key that seals them is a property of the AWS secret, read as
a file, like every other secret of the chart. This chart renders the key and names it in the orchestrator's configuration (`secrets.pg`); **the routes that use the store (slice 4b, `/api/user-tool-servers`) are
in the image, but this chart has no `userToolServers` key yet and renders none, so the feature stays off and the routes are 404**: turning the key on today changes what is mounted and nothing a person sees.
When the chart gets that switch, the permission **`tools.user.add` stays off by default** (the built-in `user` and `admin` do not hold it, and `admin` does not imply it): an operator grants it by listing it in
the `permissions` of the roles they choose (`auth.roles.<role>.permissions: [..., tools.user.add]`, values `auth.roles`; a role that lists permissions gets none by itself), and in Keycloak by giving those people the role (a client role a composite can bundle). `orchestrator.userSecrets.enabled` is **off by default**, and
the default render has no trace of it (`render-check.sh` asserts that, byte for byte).

**The permission `prompts.share` ([ADR 0070](../../docs/decisions/0070-a-persons-prompt-library.md)) stays off by default too, and the chart does not list it for any role**: the built-in `user` and `admin` do not hold it and `admin` does not imply it,
so nobody can share a prompt with a role until an operator lists it in the `permissions` of the roles they choose (`auth.roles.<role>.permissions: [..., prompts.share]`, values `auth.roles`; a role that lists permissions gets none by itself) and, in Keycloak, gives those people the role. The prompt library itself has no switch
(it is in the image and always on: saving, rendering and deleting one's own prompts need no permission). Its value is not in `values.yaml` on purpose: the chart's check reads the rendered configuration through the *pinned* orchestrator image, which refuses a permission it does not know, so the permission is listed here only once a release that
has it is pinned.

**Authorizing an OAuth server (slice 4c): in the image, and half-way in this chart.** The orchestrator now serves `POST /api/user-tool-servers/{id}/authorize`, the callback the person's browser comes back to
(`GET /api/user-tool-servers/oauth/callback`) and, when a URL is named, its Client ID Metadata Document. **The chart has no `userToolServers` key yet**, so the feature is off and none of it can work in a cluster until the rollout slice does the rest of these (step 2 is done, since 2026-11-14), in this order (ADR 0046, "Amended 2026-10-15, slice 4c", "What the rollout must do"):

1. **Values for `userToolServers`** (`enabled`, the `egress` lists, `oauth.clientName`) rendered into the orchestrator's configuration, next to `secrets`. With credentials kept (`secrets` set) the orchestrator **refuses to start** unless it knows where the
   browser comes back to: `server.publicUrl` (the chart's public origin, already the address a shared link is shown under) or `userToolServers.oauth.callbackUrl`. The default callback is `<publicUrl>/api/user-tool-servers/oauth/callback`, an `https` URL
   in production (`http` is refused there). `callbackUrl` may name another origin, **never another path**: the orchestrator serves the callback at that one path and exits 78 for any other.
2. **Done 2026-11-14.** The edge's Caddyfile has the `@oauthCallback` handle, whatever the values (there are none for the feature yet; with the feature off the orchestrator answers the path 404, so the open path leaks nothing). **When step 1 lands, make the handle conditional on `userToolServers.enabled`**, as the sharing handles are on `sharing.mode`, and move its checks in `render-check.sh` with it. `render-check.sh` asserts it: the matcher is exactly `method GET` and the one path, the block drops both identity headers and asks no sign-in, it comes before `/api/*`, no other path under `/api/user-tool-servers` is public, and `dev/Caddyfile` has the same block line for line. **The edge lets exactly one more path through with no sign-in** (`files/Caddyfile`, `deploy/chart/tests/render-check.sh` to assert it): `GET /api/user-tool-servers/oauth/callback`, its own `handle` **before** `handle /api/*`, with
   `header_up -Authorization -X-Auth-Request-Email`, as the public share routes are, and `GET` only (HEAD must not reach it). The browser that comes back is the system browser on the desktop and the in-app tab on mobile, so it has no cookie and no token
   (ADR 0047). Without this the person lands on the sign-in page and the authorization never finishes. **Only the edge's Caddyfile changes**: in this chart the Ingress (`templates/ingress.yaml`) sends the whole host to the edge and carries no Traefik middleware, and
   oauth2-proxy is reached only by the edge itself, through `forward_auth` and `handle /oauth2/*`, and has no `skip_auth_routes`, so there is nothing to exempt in the Ingress or in oauth2-proxy's flags (a deployment that adds its own authentication
   middleware through `ingress.annotations` is outside the chart and must let the path through there too). Write the handle as `dev/Caddyfile`'s `@oauthCallback` (a `method GET` and the exact `path`), and know what "exact" is: Caddy's `path` matcher ignores case, merges `//`, decodes `%2F`
   and resolves `..`, and the request goes on as it came. That is fail closed, because the orchestrator's router matches exactly and answers a near miss with the identity layer's 401 (the comment of that handle; `dev/user-tools-e2e.sh` asserts it through the dev edge). `render-check.sh` should assert the handle
   and that no other method or path of `/api/user-tool-servers` is public.
3. **If `userToolServers.oauth.clientMetadataUrl` is set** (an `https` URL with a path on the same origin as the callback, such as `https://<host>/oauth/client-metadata.json`, never under `/api`, `/agui`, `/mcp`, `/thread-tools`, `/webhooks`, `/healthz`, `/readyz`, `/metrics`, `/oauth2` (the orchestrator and oauth2-proxy), `/edge-healthz`, `/.well-known` (the edge), `/config.json`, `/s`, `/auth`, `/signed-in`, `/threads`, `/usage`, `/tools`, `/_next`, `/_not-found`, `/brand`, `/404.html`, `/index.html`, `/favicon.ico`, `/icon.svg`, `/apple-icon.png`, `/manifest.webmanifest` (the web)): one more `handle` for `GET` of that exact path to the orchestrator, with no sign-in, since the one who fetches it is an authorization server. Without it the orchestrator falls back to registering a client at each
   authorization server (dynamic registration, RFC 7591), which works but leaves a registration at every authorization server a person uses (a client it registered is used again for an hour).
4. **Grant `tools.user.add`** to the roles that may add servers (`auth.roles.<role>.permissions`), and in Keycloak give those people the role, as above. It stays off by default.
5. **Egress.** The orchestrator connects, from its pod, to the person's MCP server, to the authorization server it names and to that server's token endpoint: a `NetworkPolicy` that restricts the orchestrator's egress must allow https to the
   internet, and the deployment's own `userToolServers.egress` lists (not this policy) are what keep it off private addresses. **Name the hosts you trust** in `userToolServers.egress.allow` (the authorization servers and the MCP hosts), where you can: `tools.user.add` lets a person point the
   orchestrator at a server of their choosing, and anybody who holds it can send somebody else the link to authorize it (consent phishing: ADR 0046, "Amended 2026-10-15, slice 4c review", departure 125). Keep `tools.user.add` to roles you trust, and set `userToolServers.oauth.clientName` to what the orchestrator is
   (it is the name on the consent page).
6. **Keep the query of the callback out of the access logs.** The callback's URL carries the `code` and the `state` of a flow in its query, and the `state` is a bearer value until it is used once (a `code` is single use as well). The orchestrator never logs the query of this path, but Traefik's and Caddy's access logs may record it (*unverified* for the versions this chart
   pins: Caddy logs no request unless the Caddyfile has a `log` directive, and the chart's has none; Traefik's access log, if the cluster turns it on, has a `RequestPath` that may include the query): the operator should keep the query of `/api/user-tool-servers/oauth/callback` out of those logs (a field filter or a redaction at the logger), and out of any log shipper, trace or analytics that sees the URL.
7. **A per-IP limit at the edge.** The orchestrator limits the callback and the document per route and per process (`oauth-callback` and `oauth-client-metadata`, beside the share links, one bucket of 100 requests a second for all public routes), not per client: one anonymous client can still push the callback into 429 (a page that says "try again") for everybody for as long as it keeps at it.
   A per-IP limit in front, at the Ingress, keeps one client from doing it: the chart renders a Traefik `RateLimit` middleware for it, [`ingress.rateLimit`](#a-limit-per-client-at-the-edge), **off by default** and *unverified* on netcup; the client address is trustworthy only behind the trusted proxy the edge already configures.

**Why a step of yours, in this order.** An ExternalSecret that asks for a property the AWS secret lacks stops the **whole** Secret syncing, the thread tools' key and the agents' bearers with it. So:

1. **Make the key** and add it to the AWS secret `prod/another-agentic/env` as the property `user_secrets_key`: `openssl rand -hex 32` (64 hexadecimal characters; the orchestrator refuses anything else, naming the key and never what it read).
2. **Wait for an orchestrator image that reads the section**: `orchestrator.image.tag` at or after the merge of slice 3 ([the pinned image](#the-pinned-orchestrator-image)). An older image refuses the `secrets` key at startup (exit 78).
3. **Turn it on**: `orchestrator.userSecrets.enabled: true`. The default is one key, id `k1`, from `user_secrets_key`, current. The sync adds the file to the orchestrator's Secret and the section to its configuration, and the pod restarts (both checksums change).

```yaml
orchestrator:
  userSecrets:
    enabled: true
    # keys:                                  # the default
    #   - { id: k1, property: user_secrets_key }
    # current: k1
```

**Back up the key, not only the database.** The database holds envelopes and nothing it can read: **a backup of the database does not restore the secrets without the key**, and losing every key loses every stored credential
(people authorize their servers again). Keep the AWS secret's history as you keep the database's. The key is never in a value, a ConfigMap, a log or an error of this chart or of the orchestrator.

### Rotating the key

A key is named by its `id`, which the orchestrator writes beside every secret it seals. Rotating is adding a key, making it current, re-sealing, and removing the old one; nothing is lost on the way and no person is asked to authorize again.

1. Make a second key and add it to the AWS secret under **another** property, say `user_secrets_key_2` (`openssl rand -hex 32`). Two ids that read one property are refused, because a rotation to the same key rotates nothing.
   **Never change the bytes behind an id: add a new id.** Do not overwrite the property of `k1` with another key, and do not remove `k1` and later add a different key under the name `k1`. A secret says only which id sealed it, so every secret sealed under the old bytes stops opening (its server is unavailable), and `rewrap` reports them as failed (exit `65`) even under the current key. Put the old bytes back under their id to get them back.
2. In the values, add it and make it current, then sync (the pod restarts holding both keys; new secrets are sealed under `k2`, and `k1` still opens what it sealed):

   ```yaml
   orchestrator:
     userSecrets:
       enabled: true
       keys:
         - { id: k1, property: user_secrets_key }
         - { id: k2, property: user_secrets_key_2 }
       current: k2
   ```
3. **Wait until the rollout is complete and no pod runs the old configuration**, then **re-seal what is under `k1`**. `kubectl -n another-agentic-system rollout status deploy/another-agentic-orchestrator` waits for the rollout; look at `kubectl get pods` as well (one ReplicaSet, every pod new), because a pod still on the old configuration has `k1` as its current key and seals every secret it writes under it, after the run as well as before it. The run's exit `75` (a secret changed under it) and a second run that reports everything current are the proof, which is why `k1` is removed only after a run that exits `0`. Run it as a one-off command in the running pod, which has the configuration, both keys and the database URL mounted:

   ```sh
   kubectl -n another-agentic-system exec deploy/another-agentic-orchestrator -- /orchestrator secrets rewrap
   ```

   It prints one line of JSON and exits `0` when every secret is under `k2` and opens with it ([the exit codes](../../orchestrator/bin/orchestrator/README.md#the-command-secrets-rewrap)); `75` means a secret was written while it ran, so run it again; `65` that one could not be re-sealed or does not open (its key is not listed, or the bytes behind its id are not the ones that sealed it); `69` that the database failed or a secret's lock was held for more than two seconds, so run it again.
   It keeps every secret's version, so it can run while people use the service. Run it a second time: it must report every secret as `alreadyCurrent`. (No Job for it is rendered in this slice.)
4. Remove `k1` from `keys` and sync (the pod restarts holding `k2` only), and remove the old property from the AWS secret when you like. **Remove `k1` only after a run that exited `0` and a second one that did too**, both after the rollout of step 2 was complete: a secret that is still under a key the file does not list cannot be read, and that person's server is unavailable until the key is put back.

`kubectl exec` runs in the orchestrator's pod, so it reads the pod's own configuration (`ORCH_CONFIG_FILE` is in its environment) and needs nothing else. To see how far a rotation is, from the database:
`SELECT kid, count(*) FROM user_secrets GROUP BY kid;`.

*Unverified:* that `kubectl exec` of the image's entrypoint (`/orchestrator`, a distroless image with no shell) works as written on netcup; the command was run as a process against a Postgres in CI (`orchestrator/bin/orchestrator/tests/secrets.rs`), not in a pod.

## The usage ledger: run the backfill once (ADR 0065)

The release that brings [ADR 0065](../../docs/decisions/0065-a-usage-ledger-per-person.md)'s usage ledger (migration `0023`, which every replica applies at start) starts with an
empty ledger for the threads that already exist. A thread that someone writes to is caught up by its next commit; the rest are folded in by one command, run once after the
rollout is complete:

```sh
kubectl -n another-agentic-system exec deploy/another-agentic-orchestrator -- /orchestrator usage backfill
```

It reads only `database.url` of the pod's own configuration, goes through the threads in pages (one transaction each, under the thread's lock, which it waits for at most
5 seconds), prints one line of JSON (`{"complete":true,"pages":…,"threads":…,"events":…,"skipped":0,"detached":0}`) and exits `0` ([the exit codes](../../orchestrator/bin/orchestrator/README.md#the-command-usage-backfill)).
It can run while people use the service, and a second run reports zero threads. **If it exits `75`** (`"complete":false`), `skipped` threads were locked by a commit or a stuck
transaction for more than 5 seconds and were left alone: run it again, the same command takes them (the commit that holds a thread's lock catches it up when it ends, so a skipped thread is
not lost, only not yet counted). `detached` is how many rows of the ledger it made to name no thread, because a build from before the ledger had erased the thread; the usage stays.
Run it soon: the usage of a thread that is erased before it runs is not in the log any more and is not recovered. (No Job for it is rendered in this slice, and the chart changes
nothing else for the ledger: the price table, the route and the retention are the next pull request.)
*Unverified:* the command on netcup, and its duration on a database with many threads.

## The run routes (ADR 0084, cards ANR-378 and ANR-578)

The credential broker's **run routes** are the orchestrator's binding of a run and the injector's lease of the deployment's model
key for it ([ADR 0084](../../docs/decisions/0084-the-run-lease-the-broker-binds-a-run-and-lends-its-model-credential.md)):

| Route | Caller | Answer |
|---|---|---|
| `POST /internal/runs` | the orchestrator (its own token) | `204`; `409 run_already_bound` for a different binding of one run |
| `DELETE /internal/runs/{run}` | the orchestrator (its own token) | `204`, idempotent |
| `GET /internal/runs/{run}/lease` | the orchestrator or the injector — never an agent, its own run included | `200 {"token","accountId","expiresAt"}` (`accountId` is the person's identity-provider `sub`, an id of the closed alphabet `[A-Za-z0-9._:/-]{1,128}` and never an e-mail address — [ADR 0108](../../docs/decisions/0108-a-run-is-charged-to-the-identity-providers-sub-and-an-ended-run-is-still-answered-to-the-meter.md); in no log line, refusal, error or message to an agent — ADR 0084 amended 2026-11-24), `Cache-Control: no-store`; `422 account_not_opaque` when the person is not one |
| `GET /internal/runs/{run}/account` | the operator's meter alone (`orchestrator.internal.meter`) | `200 {"accountId"}` (the same `sub`), also for 24 hours after the run ended; `404 run_not_bound` for any other caller and past that bound; `422 account_not_opaque` |

They are served on a **second port**, `orchestrator.internal.port`, that no Ingress and no edge route names, and that serves **the
broker's router and nothing else**: no surface, no `/healthz`, no resource API. Refusals are the ruled slugs (`run_not_bound`,
`lease_expired`, `account_not_opaque`, `unavailable`, `unauthenticated`, `not_allowed`), and a model the deployment has **no key for** is `unavailable`,
never an empty `Authorization` header.

**Off by default.** Turning it on takes three values plus the injector's, and an `orchestrator.image.tag` at or after the run
routes' merge commit (an older image refuses the unknown `server.internal` key at startup):

```yaml
orchestrator:
  internal:
    enabled: true
    port: 8081
    tokenProperty: internal_orchestrator_token   # AWS property of the orchestrator's own token
    agents:
      coder: internal_coder_token                # agent id -> AWS property of that agent's token
    injector:
      enabled: true
      namespace: agent-router                    # the injector's namespace and labels: it may look a lease up
      matchLabels:
        app.kubernetes.io/name: agent-router
```

**The meter** ([ADR 0108](../../docs/decisions/0108-a-run-is-charged-to-the-identity-providers-sub-and-an-ended-run-is-still-answered-to-the-meter.md))
is the operator's pod-minute meter, another chart's. It asks which account a run pod is charged to, and the answer is the person's
`sub`, so it only works where the deployment reads `sub` (`auth.userClaim: sub`, as the [BFF-only shape](#the-bff-only-shape-the-web-and-the-edge-off) does).
The default `auth.userClaim: email` and the meter together are refused, in the chart and by the orchestrator (exit 78 naming
`server.internal.meter`):

```yaml
auth:
  userClaim: sub
orchestrator:
  internal:
    meter:
      enabled: true
      tokenProperty: internal_meter_token        # AWS property of the meter's token
      namespace: operator                        # the meter's namespace and labels: its pods may reach the port
      matchLabels:
        app.kubernetes.io/name: pod-minute-meter
```

The pod's `adam.vymalo.com/run-id` annotation is the run id the meter sends (the label `adam.vymalo.com/run` is a hash the broker does
not know). `tests/meter.values.yaml` is the fixture the render checks layer. *Verified 2026-11-27:* `render-check.sh` exits 0 under Helm v4.3.2 (CI's pin), the meter checks and the injector refusals among its 1333 ok; *unverified* on a cluster. Only an identity provider whose `sub` is lower-case ASCII of the alphabet is supported for the meter and the injector's account (another-idp's CUID2 and Keycloak's UUIDs are): the account is the `UserId`, the `sub` trimmed and lower-cased, so a mixed-case `sub` does not join billing, and a `sub` with `|` (Auth0's `auth0|…`) passes the configuration check and is refused `422 account_not_opaque` on every call. The injector (`injector.enabled`, `orchestrator.internal.injector.enabled`) is refused with any claim but `sub` for the same reason.

Each token is a property of the ExternalSecret's AWS secret (`externalSecrets.key`), at least 32 bytes, mounted as a file and read
as `server.internal.token` and `server.internal.agents.<id>`. **No two callers may name one property**: the door compares the
orchestrator's token first, so a shared one would answer an agent as the orchestrator — the chart refuses that render, and the
orchestrator refuses that configuration at startup. The values also render the container port, the Service port and the
NetworkPolicy rule (the orchestrator's own pods for the bind, the injector's for the lookup) that `tests/golden/internal-listener.yaml`
holds byte for byte.

What this does not cover is S9: today's caller authentication is one static token per caller (`SharedTokens`), not Authorino's
TokenReview or mTLS; the model keys are the deployment's own configuration, not OpenBao; and the injector itself (Agent Router,
Authorino) is another chart's. A deployment that turns the port on but lists no key for a run's model answers `unavailable` to the
lease, and one that lists no agent token admits no lookup at all (`401 unauthenticated`). *Verified 2026-11-24:* on renders only
(`sh deploy/chart/tests/render-check.sh`); *unverified* on a cluster.

## The model-credential injector (S9)

The injector is the half of [ADR 0084](../../docs/decisions/0084-the-run-lease-the-broker-binds-a-run-and-lends-its-model-credential.md)
that keeps the deployment's model key out of every agent. It is a second, **internal** path to the model, rendered by this
chart and **off by default**. The header contract — who may set `Authorization` and `x-account-id`, what is checked, what
is refused, and what the header does not authorise — is [`docs/api/model-injector.md`](../../docs/api/model-injector.md).

In one picture:
```
agent ──Authorization: its own (or none)──▶ Gateway (Agent Router, ClusterIP)
                                              │  ext-authz gRPC
                                              ▼
                                          Authorino ── TokenReview ──▶ the agent's identity
                                              │  GET /internal/runs/{X-Run-Id}/lease
                                              ▼
                                          the broker's internal listener
                                              │  {token, accountId, expiresAt}
                                              ▼
                                          ok_response: Authorization = Bearer <token>
                                                       x-account-id  = <accountId>
                                              │
                                              ▼
                                          the model endpoint
```

What the chart renders when `injector.enabled` is true (values.yaml, `injector`):

| Object | What it is |
|---|---|
| `Gateway` + `EnvoyProxy` | Agent Router's Gateway, and the EnvoyProxy that pins its Service name and makes it `ClusterIP`. The Service lives in Envoy Gateway's namespace; **the Gateway has no Ingress and no edge route.** |
| `ClientTrafficPolicy` | `bufferLimit` (`50Mi`): a model answer is larger than Envoy's default 32 KiB. |
| `Backend`, `BackendTLSPolicy`, `AIServiceBackend`, `AIGatewayRoute` | the upstream from `injector.upstream.url`, and the route that selects it by `injector.modelHeader: injector.model`. With an `https` upstream the policy validates it against the system CA. |
| `Authorino`, `AuthConfig` | the authorizer: a `kubernetesTokenReview` of the agent's service-account token, the broker lookup keyed by `X-Run-Id` and cached per run for at most `broker.cacheTtlSecs` (≤ 30 s, the lease), and `Authorization: Bearer {auth.metadata.lease.token}` plus `x-account-id: {auth.metadata.lease.accountId}` in `response.success.headers`. A lease with no token or no account id is denied, so a refused lookup never forwards an empty `Bearer` or an empty `x-account-id`. |
| `SecurityPolicy` | `extAuth.grpc` to Authorino's Service, scoped to the **`HTTPRoute` Agent Router generates** from the `AIGatewayRoute` (same name), not to the whole Gateway. |
| `ExternalSecret` | the injector's own broker token, from `injector.broker.tokenProperty` of the AWS secret. A property name, never a value. The orchestrator's own `ExternalSecret` reads the same property as `internal-injector-token`, which the configuration names as `server.internal.injector`. |

`Authorization` and `x-account-id` are `plain.selector`s, never `plain.value`: Authorino v0.26.4 emits a static `plain.value` as
a Go struct dump, not a string (*verified 2026-11-24* on v0.26.4), and the real case needs the lease's values anyway. Envoy
Gateway applies the ok_response headers to the upstream request and **replaces** a client-sent `Authorization`: exactly one
header arrives at the model (*verified 2026-11-24*, Envoy Gateway v1.10.0 with Agent Router v1.3.0; `dev/agent-router-spike/`).
`x-account-id` is the lease's `accountId`: the person's `sub` as an `AccountId` of the closed alphabet (ADR 0108; the `UserId`, trimmed and lower-cased, never an e-mail address), never a
provider account and never the client's claim, because it is read from the lease and not from the request.

**Spike result (ANR-662, 2026-11-24): an injected header reaches the model gateway through Agent Router + Authorino, and
the injector needs no service of our own.** In kind, WireMock's request journal shows exactly one `Authorization` (the
leased key) and `x-account-id: acct-<run>` for a valid run; a request with no `X-Run-Id` is `403` with no gateway
request; a run whose lease the broker refuses (`410 lease_expired` or `404 run_not_bound`) is `403` with no gateway
request. The scenario found the fail-open the `authorization.lease` rule now closes: a refused lookup leaves the metadata
unset and Authorino still applies the ok_response headers, so the gateway would have received `Authorization: Bearer`
with an empty token (unusable, but a header). It is refused at the authorizer now. WireMock is practical in kind and is
what the scenario uses, not an echo pod.

Turning it on takes the controllers (Envoy Gateway, Agent Router's CRDs and controller, the Authorino operator — none is
this chart's) and these values:

```yaml
injector:
  enabled: true
  gatewayClassName: eg                        # the GatewayClass of the Envoy Gateway installation
  upstream:
    url: http://model-gateway.ai.svc:8080     # the real endpoint, with the OpenAI path's /v1 base
  model: deploy-model                         # the name the agents send in x-ai-eg-model
  broker:
    tokenProperty: injector_broker_token      # AWS property of the injector's own token
  budget:                                     # optional: leave `url` empty for no balance read
    url: http://ledger.ledger.svc:8201          # the usage ledger's budget listener (a READ, never a debit)
    tokenProperty: injector_budget_token      # AWS property of the ledger's shared secret
orchestrator:
  internal:
    enabled: true                             # the run-lease listener the AuthConfig queries
    tokenProperty: internal_orchestrator_token
```

**The balance (ANR-669), optional since the bridge.** With `budget.url` set, every model call reads the person's balance from the ledger's budget read for the lease's account (`GET <budget.url>/budget/v1/remaining?account_id=…`).
Authorino caches it per account for `budget.cacheTtlSecs`. That is 10 s by default, from 1 to 30. A longer time is refused, because a stale balance lets a person overspend.
A balance the ledger could not answer is a `403`. A zero or negative balance, or an account the ledger does not know, is a `402` with `{"error":"model_locked"}`.
An `EnvoyExtensionPolicy` Lua filter on the generated route gives the `402`, not an Authorino rule.
Authorino v0.26.4 has one denial status for the whole authorization phase.
[`docs/api/model-injector.md`](../../docs/api/model-injector.md) says why, and `dev/agent-router-spike/` proves it.
**The deployment's EnvoyGateway resource must set `extensionApis.enableLua: true`** when the balance is on. Envoy Gateway v1.10 ships Lua policies disabled and reports the policy as `Invalid` otherwise.
With `budget.url` empty none of this renders: no lookup, no filter, no balance header and no ledger secret. The model gateway's own limiter is then the one check.
The injector adds no debit route and moves no money. The ledger settles what was spent, and the injector can only refuse.

The agents then point at the injector, not at the model: `model.baseUrl` (and each agent's `MODEL_BASE_URL`) is
`http://<fullname>-injector-envoy.<Envoy Gateway namespace>.svc/v1`. The Service name is pinned by `injector.envoyServiceName`
(empty: `<gatewayName>-envoy`), because Envoy Gateway otherwise autogenerates it. The run-lease NetworkPolicy admits
Authorino's pods automatically (`authorino-resource: <authorino name>`, the label its operator sets); **Authorino's own
ingress** from Envoy Gateway's namespace is not rendered, so a cluster with a default-deny policy needs one rule there.

**Fail closed.** With `injector.enabled` false nothing of this section renders, and the render is byte-identical to before (`tests/render-check.sh`).
With it true, the render is refused when any of these is missing:

* `gatewayClassName`, `upstream.url` and `model`;
* the broker URL (or `orchestrator.internal.enabled`);
* the token properties, with `externalSecrets.enabled`;
* a positive replica count.

It is refused when a `cacheTtlSecs` is above 30, broker or budget.
It is refused when the upstream or ledger URL is not an `http` or `https` URL.
It is refused when the ledger URL carries a path, query or credential.

**The bridge (ADR 0101, amended 2026-11-30).** The injector is the short path to the signed one.
Three values make it fit a gateway that already limits spending:

| Value | Default | What it does |
|---|---|---|
| `injector.agentIdentity.mode` | `tokenReview` | `anonymous` asks no token. The agent sends `X-Run-Id` and no `Authorization`, as adam's `MODEL_AUTH=injector` does (adam-rs ADR 0067). |
| `injector.agentIdentity.anonymous.namespace`, `.matchLabels` | `""`, `{}` | With `anonymous`: the namespace (and optionally the pod labels) of the agents. A `NetworkPolicy` in `injector.envoyNamespace` admits only them to the injector's Envoy pods, on container port 10080. An empty namespace is refused. |
| `injector.accountHeader` | `x-account-id` | The header that carries the lease's account id upstream. A production gateway strips `x-account-id` from clients, so set another name there, such as `x-injected-account`. |
| `injector.budget.url` | `""` | Empty: no balance read, no 402 filter, no ledger secret. The model gateway's limiter is the one check. |

In `anonymous` mode the run id alone names the lease, and the network is the only identity.
Any pod of the admitted namespace can name any run id it knows, so admit the agents' namespace and nothing else.
The orchestrator's own model calls carry no run id, so they do not go through the injector in this mode. Its `model.baseUrl` stays its own.
The chart's `Authorino` instance reads only the `AuthConfig`s that carry the label `agentic.vymalo.com/authorino=<its name>`.
Every other Authorino instance in the cluster must set its own `authConfigLabelSelectors` that leaves that label out, for example `!agentic.vymalo.com/authorino`. Without one it reads this chart's `AuthConfig` too.

**What this does not cover yet, stated plainly.** None of it is run on a cluster by this chart's tests — only rendered
(`tests/golden/injector.yaml`); the transport is proven separately by `dev/agent-router-spike/`, and its spike result above
recorded header pass-through for the key and the account id, and the refusal with no lease; ANR-669 added the balance
read and its `402` there. TLS on the ext-auth hop is not
rendered (Envoy Gateway v1.10's `extAuth.grpc` has no TLS field, *verified 2026-11-24*); TLS on the agent-to-Gateway hop
is not rendered either. And the broker's injector token is the seam `SharedTokens::with_injector` (*in the broker crate*),
which the orchestrator binary does not yet pass and `orchestrator.internal` does not yet name: until that wiring lands,
the AuthConfig's lookup answers `401 unauthenticated`, and every model call through the injector fails closed. The
ledger side has a gap of its own: the deployment's budget listener reads its secret from `x-lightbridge-budget-token`,
while Authorino's `sharedSecretRef` can only send `Authorization: Bearer`, so the listener must accept the bearer (or a
rewriter must stand between them) before the read works in production (*verified 2026-11-25* in the source of the
ledger's budget read).

## The browser agent (ADR 0057)

[ADR 0057](../../docs/decisions/0057-a-browser-agent-an-adam-folder-with-obscura-as-its-sidecar.md) has the diagrams. One pod: the
agent (`adam-agent` over `files/browser/`, equal to `dev/agents/browser/agent/` by a CI check) and obscura, a headless browser, as a native
sidecar (Kubernetes 1.29 or later) whose MCP server listens on the pod's loopback (`127.0.0.1:9223`) and requires the bearer
`obscura_mcp_token`; nothing outside the pod reaches it. obscura refuses private, loopback, link-local, CGNAT and metadata addresses by
itself, stealth is off, and the pod's NetworkPolicy lets it out to DNS, the public internet on 80 and 443 except the private ranges, its
database and the orchestrator's thread tools. obscura shares the pod's network, so for the database and the orchestrator its own refusal
is the only wall (the ADR says what it checks). One replica, one worker, `Recreate`: one browser per task (the ADR says what that does not
cover). Its runs are in the database `agent`, beside the chat's, so the database and its role exist when either agent is on.

What a deployment sets (home-os), after adding `browser_a2a_token` and `obscura_mcp_token` to the AWS secret:

```yaml
browser:
  enabled: true
  # model: a model's name at model.baseUrl; empty: chat.model
  # extraEgress: a rule for the model gateway, when it is on a private address (the default egress reaches the public internet only)
```

The orchestrator then lists it (`browser`, "Browser"): a person may address it, or mention `@browser` to the chat, whose model asks it.
Its `mcp.json` gives obscura `"files": true` (adam-rs ADR 0033, in the pinned image since `sha-0bfea49`), so a screenshot or a PDF is a
file of the browser's run: a person who talks to the browser gets it in the thread, as any shared file (stored by
`orchestrator.artifacts`). A mention names the file but does not hand it over (the orchestrator keeps no byte of an asked agent's file).

**The chat's own browser** (`browser.chatSubagent: true`, off by default): the chat's folder gets `subagents/browser.md`, a remote
sub-agent at the browser's Service (`a2a:` its card, `auth: bearer:BROWSER_A2A_TOKEN`, `files: true`), so the chat's model calls
`browser` without a mention and the screenshot comes back as a file of the chat's run, which the person gets. The Service is plain
http: the chat gets `A2A_ALLOW_INSECURE_REMOTES=true` (and the browser's bearer, `browser_a2a_token`), and the browser's NetworkPolicy
admits the orchestrator and the chat, nobody else, on its port. It needs `browser.enabled`, `chat.enabled` and
`externalSecrets.agentTokens.BROWSER_A2A_TOKEN`; without one the render fails. The chat looks at the browser's task every 60 s
(adam's default), so its answer comes about a minute after it asks.

```yaml
browser:
  enabled: true
  chatSubagent: true
```

Nobody else may call it by default (`browser.allowFrom`); who else may ask it, and what is not built yet: the ADR.

## The coder

Deployed by adam-rs's chart as the Application `another-agentic-coder`, release `coder`, so its Service is
`coder.<namespace>.svc:8080`, which the default `agents` entry names. What its values set for this deployment:

```yaml
externalSecrets:
  key: prod/another-agentic/env
  properties: { modelApiKey: model_api_key, githubToken: null, a2aBearerTokens: coder_a2a_token }
github:
  auth: app
  app: { id: "<app id>", owners: ["<account>", "<account>"], privateKeySecret: coder-github-app }
config:
  modelBaseUrl: <the gateway, with /v1>
  model: <alias>
  opencodeModel: <alias>
  prDraft: true
  extraEnv: { MCP_ALLOW_INSECURE: "true" }   # the thread tools are plain http inside the cluster
```

The model's context window, for the web's token ring, is `config.modelContextWindow` (adam-rs PR 100): adam-rs's chart refuses it
beside `config.extraEnv.MODEL_CONTEXT_WINDOW` (*verified 2026-10-09*, `deploy/coder/templates/_validate.tpl` at `0bfea49`), so set it
there, not in `extraEnv`. The values above set neither.

`owners` are the accounts (users and organisations) the coder may act for: with it the App is **not pinned** to an installation
and the coder finds the installation of each repository's owner with the App's key (adam-rs
[ADR 0017](https://github.com/vymalo/another-adam-rs/blob/main/docs/decisions/0017-a-github-app-works-on-every-account-it-is-installed-on.md)),
so one deployment works on several accounts. Exactly one of `owners` and `installationId` (a pin: one installation serves every
repository) is set: both, or neither, and adam-rs's chart fails to render. There is no default list, because a public App can be installed
by anyone; for an account other than the App owner's, the App has to be **public** (a private App can be installed only on its owner's
account: GitHub's documented behaviour, *unverified* here). The coder reads GitHub through the GitHub MCP server as a **sidecar** of its pod, over http, with no credential
of its own (the coder sends the token of each call); the sidecar is a Kubernetes native sidecar (an init container with
`restartPolicy: Always`), so the cluster needs **Kubernetes 1.29 or later** (*unverified*, from adam-rs's chart README: native
sidecars are beta and on by default from 1.29). The Secret `coder-github-app` (key `private-key.pem` from the AWS property `github_app_private_key`) is not made by either
chart: an ExternalSecret in home-os next to the Application (the ARC pools' `rawResources` pattern), or a small optional
ExternalSecret added to adam-rs's chart. Its NetworkPolicy already allows the namespace `another-agentic-system`; this
chart's `networkPolicy.orchestratorFrom` lets the coder's pods (`app.kubernetes.io/name: coder`) call the thread tools.

One coder per GitHub owner, each with its own token, database and the roles that reach it: [several coders](#several-coders-one-per-github-owner).

## Several coders, one per GitHub owner

One coder per GitHub owner (for example `vymalo` and `stephane`), each reached only by the people whose roles name it. A coder is a release of
adam-rs's chart, so this chart needs three things for each: its **agent** (`agents`), its **token** (`externalSecrets.agentTokens`) and,
if it keeps its runs in the shared Postgres, its **database** (`sharedDatabase.coders`). Who may reach it is the orchestrator's own `auth.roles[].agents`
([`docs/api/config.md`](../../docs/api/config.md#roles-and-permissions)): roles are unioned, and a role's `agents` limit only the agent permissions that role holds.
Nothing in the chart is specific to two: `agents` and `externalSecrets.agentTokens` were already lists (each agent has its own `tokenEnv`, and each
`tokenEnv` its own AWS property), and the databases are now a list too, so a third coder is three more entries and no template change.
The values below are [`tests/coders.values.yaml`](tests/coders.values.yaml), which CI renders.

```yaml
# This chart's values (home-os, Application another-agentic-system).
sharedDatabase:
  coders:                                   # each: a role, a Database and the Secret the coder's chart reads (key uri)
    - name: codervymalo                     # the database and its role: lower-case letters and digits (no hyphen, no underscore)
      secretName: coder-vymalo-db-uri       # default <name>-db-uri
      passwordProperty: coder_vymalo_db_password
    - name: coderstephane
      secretName: coder-stephane-db-uri
      passwordProperty: coder_stephane_db_password

agents:                                     # replaced as a whole: list every agent. The first is the default one: chat, which everybody reaches
  - id: chat
    name: Chat
    cardUrl: "http://{{ include \"agentic.fullname\" . }}-chat.{{ .Release.Namespace }}.svc:8080/.well-known/agent-card.json"
    tokenEnv: CHAT_A2A_TOKEN
  - id: coder-vymalo
    name: Coder (vymalo)
    cardUrl: "http://coder-vymalo.{{ .Release.Namespace }}.svc:8080/.well-known/agent-card.json"   # <release>.<namespace>.svc
    tokenEnv: CODER_VYMALO_A2A_TOKEN
    gate: { require: [agent-checks] }
  - id: coder-stephane
    name: Coder (stephane)
    cardUrl: "http://coder-stephane.{{ .Release.Namespace }}.svc:8080/.well-known/agent-card.json"
    tokenEnv: CODER_STEPHANE_A2A_TOKEN
    gate: { require: [agent-checks] }

externalSecrets:
  agentTokens:                              # tokenEnv -> the AWS property of that agent's token
    CHAT_A2A_TOKEN: chat_a2a_token
    CODER_VYMALO_A2A_TOKEN: coder_vymalo_a2a_token
    CODER_STEPHANE_A2A_TOKEN: coder_stephane_a2a_token

auth:
  roles:                                    # maps merge by key: these add to the defaults (admin is unchanged)
    user:                                   # every signed-in person: chat and researcher only, no coder
      permissions: [agent.read, agent.invoke, thread.read, thread.write, thread.delete, artifact.read]
      scope: own
      agents: [chat, researcher]            # an id no agent has matches nothing
    coder-vymalo:                           # added to `user`: the permissions are unioned, the agents of each role limit that role's
      permissions: [agent.read, agent.invoke]
      agents: [coder-vymalo]
    coder-stephane:
      permissions: [agent.read, agent.invoke]
      agents: [coder-stephane]
```

| A person with the roles | Reaches |
|---|---|
| `user` | `chat` (and `researcher` where there is one) |
| `user`, `coder-vymalo` | the above and `coder-vymalo` |
| `user`, `coder-stephane` | the above and `coder-stephane` |
| `user`, `coder-vymalo`, `coder-stephane` | both coders |
| `admin` (the default `admin`, `agents: ["*"]`) | **every** agent, both coders: give `admin` an explicit list too if administrators must not |

The roles come from the token's `agentic_roles` claim, so they are **client roles of the Keycloak client `another-agentic`** with exactly these names
(`coder-vymalo`, `coder-stephane`), held next to `user` (which oauth2-proxy's `--allowed-role` needs to give a session at all): see
[`deploy/keycloak`](../keycloak/README.md), whose export has the roles and a group for each. A role the realm gives and `auth.roles` does not name grants nothing,
and the other way round: a name in `auth.roles` that no person holds is a coder nobody reaches. The orchestrator **refuses a request** for an agent the
person's roles do not name (`403 forbidden`, and it is left out of `GET /api/agents`); that is the whole of the access control, because the A2A token only
authenticates the orchestrator to the coder.

**The AWS secret** (`prod/another-agentic/env`) needs, for each coder added, two properties of random values (`openssl rand -hex 32`; the password goes into a
URI, so hex or URL-safe), **added before the sync** ([the deploy ordering](#one-database-cluster)):

| Property (the names are values) | For |
|---|---|
| `coder_vymalo_a2a_token`, `coder_stephane_a2a_token` | the A2A bearer: the orchestrator sends it, and that coder's chart accepts it (`externalSecrets.properties.a2aBearerTokens`) |
| `coder_vymalo_db_password`, `coder_stephane_db_password` | the password of that coder's database role (`passwordProperty`) |

A coder's token must differ from the other coders': that is what makes a token that leaks reach one coder only.

**Each coder is its own release of adam-rs's chart**, [`deploy/coder`](https://github.com/vymalo/another-adam-rs/tree/main/deploy/coder) (`deploy/coder` of
`vymalo/another-adam-rs`; not changed by this), installed once per coder in this chart's namespace, with its own Application in home-os. The release name is
the host of its card URL (`coder-vymalo` is `coder-vymalo.<namespace>.svc:8080`), and each release sets, for its owner:

```yaml
# Application another-agentic-coder-vymalo (adam-rs deploy/coder, release coder-vymalo); the other: coder-stephane, owners [stephane]
externalSecrets:
  key: prod/another-agentic/env
  properties: { modelApiKey: model_api_key, githubToken: null, a2aBearerTokens: coder_vymalo_a2a_token }   # its own token
github:
  auth: app
  app: { id: "<app id>", owners: [vymalo], privateKeySecret: coder-github-app }    # its own owner(s); the App's key can be shared
database:
  enabled: false                             # no Cluster of its own: this chart's
  existingSecret: { name: coder-vymalo-db-uri }   # sharedDatabase.coders[].secretName, key uri
```

(`github.app.owners` and `database.existingSecret.name`: adam-rs's `deploy/coder/values.yaml`, read at the revision the Application pins; the rest of its values are
[the coder's](#the-coder).) Two things in this chart that name a coder by label need a line each when there is more than one release:
`networkPolicy.orchestratorFrom` selects the pods named `coder` (`app.kubernetes.io/name`, the chart's name, which every release has, so the default
already lets every coder reach the thread tools), and `webSearch.allowFrom`, with `webSearch.enabled`, selects by **instance**, so it lists each release
(`app.kubernetes.io/instance: coder-vymalo`, `coder-stephane`). The coder's own NetworkPolicy lets the namespace in, so the orchestrator reaches each.
*Unverified:* a live run with two coders (the checks render the chart and the orchestrator image reads the configuration; no cluster or second coder was used).

Moving from one coder: the entry named `coder` is what `sharedDatabase.coder.enabled: true` makes, with the same Secret and the same property, so
`sharedDatabase.coders: [{ name: coder }]` renders the same thing (`tests/render-check.sh` compares the two renders) and a deployment moves by changing the key,
with no change to its database. The two keys at once are refused.

## Not in v0

A restore that is automated, and a cutover of the deployment to a restored cluster that is more than [steps by hand](#replace-a-lost-cluster), which have not run on a cluster (the backups themselves are an option now, [`backup.enabled`](#backups),
**off by default**, and recommended before inviting more than a handful of people); a NetworkPolicy for
the databases (CloudNativePG's operator and instances talk to each other, and the operator's namespace was not verified);
a split into a control plane and workers (S3 for the artifacts is [an option now](#artifacts-in-s3-and-rustfs)); the MCP surface and the CI webhooks (they need keys, a
route that skips sign-in and a decision on the edge); the researcher and its search; a metrics stack and a scrape (netcup has no Prometheus; the logs are JSON on stdout; the [alert rules](#alert-rules) are off by default and add no scrape); a deletion of
a person's threads (open question 28 and 46); Redis for oauth2-proxy's sessions is an option now
([`oauth2Proxy.sessionStore: redis`](#sessions-in-redis)), **off by default**: the cookie store is used (which splits large cookies; the size
with three tokens is *unverified*) and loses a refresh behind the edge; a Redis that is highly available (Sentinel or a cluster) is not here.

## Unverified

Marked here because nothing in CI can show it on the cluster: that `web` runs with a read-only root filesystem and one `emptyDir` at `/tmp`
(run so on 2026-10-09 with Docker, `--read-only --tmpfs /tmp --user 1000:1000`, against the Caddy 2.11.4 the image pins); that the adam image's `adam-agent` takes `LISTEN_ADDR` and `PUBLIC_URL` as the coder does (its README
and compose say so); the resource sizes (starting points, not measurements); that Traefik's `X-Forwarded-Proto` reaches
oauth2-proxy through Caddy as `trusted_proxies static private_ranges` intends; that oauth2-proxy's `--allowed-role` reads the
client role from the access token Keycloak's `roles` scope fills (the realm's scopes may differ); that `main` accepts the
bump's push from `github-actions`; that the pinned CNPG operator is 1.25 or later on netcup (the `Database` CRD); that ESO's template engine
renders `{{ .password | urlquery }}` (a Go builtin, but not run against ESO here; the template is the documented `{{ .key }}` form); that the public
sharing routes, with a real browser, load the page with no sign-in (the Caddyfile was run against stub backends with Caddy 2.11.4 and the
routes behave as the table says, but no real web, orchestrator or Traefik was behind it); whether Traefik logs paths. With `ingress.rateLimit.enabled`: [the five things about the netcup ingress](#turn-it-on-after-looking-at-the-address) (the address it sees, the order of `X-Forwarded-For`, whether it trusts the proxy in front, what its access log holds, its version and `safeNaming`) and the job `ratelimit-e2e`, which had not run when this was written. With `rustfs.enabled`: RustFS on netcup (the claim, the hook Job under Argo CD's PostSync, the NetworkPolicy under Cilium) and an upgrade
across preview releases with data on the volume. With `rustfs.ingress.enabled`: the files host on netcup (Traefik's TLS, its entrypoint timeouts and access log, the proxy's NetworkPolicy under Cilium, an agent reaching the public name from a pod, a real browser's CORS and `DPoP` preflight). With `browser.enabled`: that the native sidecar starts before the agent on netcup's Kubernetes, that obscura runs there with a read-only root
(it did under Docker), the browser's egress rules under Cilium (an `ipBlock` there matches traffic that leaves the cluster) and the sizes.
With `orchestrator.artifacts.migrate.enabled`: the Job on netcup (Argo CD's reading of the hook, which *was verified 2026-10-14 against argo-cd.readthedocs.io*: `post-install`/`post-upgrade` are PostSync, `helm.sh/hook-weight` is a sync-wave, PostSync runs after all resources are Healthy, a failed hook fails the sync, and which is *unverified on netcup's own Argo CD*; that the required pod affinity puts the Job on the node where longhorn has attached the `ReadWriteOnce` claim the orchestrator holds, and that a read-only mount of it beside the orchestrator's read-write one works there; the NetworkPolicy under Cilium; and what the storage class does with the volume when the claim is deleted); the command itself ran against RustFS 1.0.1-preview.17 and the in-process S3 stub, not against AWS S3.
With `orchestrator.userSecrets.enabled`: that the ExternalSecret syncs the extra properties on netcup (it does for the others), and that `kubectl exec ... /orchestrator secrets rewrap` runs as written in the pod (it runs as a process in CI). With `backup.enabled`: everything on netcup ([the list](#facts-and-where-they-come-from)): the plugin, a backup, the WAL, a restore; and, anywhere, the [kind end-to-end](#the-end-to-end-on-kind) until CI has run it once.
With `alerts.enabled`: everything beyond the render ([what is proven](#what-is-proven-about-the-alert-rules)): no Prometheus, `promtool` or kube-state-metrics has seen the rules, and the thresholds are starting points.
With `database.instances` above 1 and `database.pooler.enabled`: everything on netcup ([the list](#turn-it-on)), the resource sizes (starting points), PgBouncer 1.25.2 with the orchestrator (the orchestrator's CI ran 1.26.1 and 1.22.0), a failover under load, and the [kind end-to-end](#the-poolers-end-to-end-on-kind) until CI has run it once.
With `oauth2Proxy.sessionStore: redis`: that the Redis pod runs as written on netcup, that Keycloak rotates refresh tokens in the realm, and what oauth2-proxy answers while Redis is down ([the list](#sessions-in-redis)).
