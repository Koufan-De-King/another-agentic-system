{{/* Names and labels. Every object is named <fullname>-<component>. */}}
{{- define "agentic.name" -}}
{{- default .Chart.Name .Values.nameOverride | trunc 63 | trimSuffix "-" -}}
{{- end -}}

{{- define "agentic.fullname" -}}
{{- if .Values.fullnameOverride -}}
{{- .Values.fullnameOverride | trunc 63 | trimSuffix "-" -}}
{{- else -}}
{{- $name := default .Chart.Name .Values.nameOverride -}}
{{- if contains $name .Release.Name -}}
{{- .Release.Name | trunc 63 | trimSuffix "-" -}}
{{- else -}}
{{- printf "%s-%s" .Release.Name $name | trunc 63 | trimSuffix "-" -}}
{{- end -}}
{{- end -}}
{{- end -}}

{{/* <fullname>-<component>; call with (dict "root" $ "component" "web"). */}}
{{- define "agentic.component" -}}
{{- printf "%s-%s" (include "agentic.fullname" .root) .component | trunc 63 | trimSuffix "-" -}}
{{- end -}}

{{/* Selector labels of one component; the same dict. */}}
{{- define "agentic.selectorLabels" -}}
app.kubernetes.io/name: {{ include "agentic.name" .root }}
app.kubernetes.io/instance: {{ .root.Release.Name }}
app.kubernetes.io/component: {{ .component }}
{{- end -}}

{{- define "agentic.labels" -}}
{{ include "agentic.selectorLabels" . }}
app.kubernetes.io/version: {{ .root.Chart.AppVersion | quote }}
app.kubernetes.io/managed-by: {{ .root.Release.Service }}
app.kubernetes.io/part-of: another-agentic-system
helm.sh/chart: {{ printf "%s-%s" .root.Chart.Name .root.Chart.Version | replace "+" "_" | trunc 63 | trimSuffix "-" }}
{{- end -}}

{{/* repository:tag, plus @digest when there is one. Call with the image map. */}}
{{- define "agentic.image" -}}
{{- $tag := required "an image needs a tag" .tag -}}
{{- if .digest -}}
{{- printf "%s:%s@%s" (required "an image needs a repository" .repository) $tag .digest -}}
{{- else -}}
{{- printf "%s:%s" (required "an image needs a repository" .repository) $tag -}}
{{- end -}}
{{- end -}}

{{/* The in-cluster host of a component's Service: <name>.<namespace>.svc */}}
{{- define "agentic.svcHost" -}}
{{- printf "%s.%s.svc" (include "agentic.component" .) .root.Release.Namespace -}}
{{- end -}}

{{/* The audiences of the tokens: auth.audiences, else the client id. */}}
{{- define "agentic.audiences" -}}
{{- if .Values.auth.audiences -}}{{- toYaml .Values.auth.audiences -}}{{- else -}}{{- toYaml (list .Values.auth.clientId) -}}{{- end -}}
{{- end -}}

{{/* Names of the Secrets the ExternalSecrets create. */}}
{{- define "agentic.secret.orchestrator" -}}{{- include "agentic.component" (dict "root" . "component" "orchestrator") -}}{{- end -}}
{{- define "agentic.secret.oauth2" -}}{{- include "agentic.component" (dict "root" . "component" "oauth2-proxy") -}}{{- end -}}
{{- define "agentic.secret.chat" -}}{{- include "agentic.component" (dict "root" . "component" "chat") -}}{{- end -}}
{{- define "agentic.secret.websearch" -}}{{- include "agentic.component" (dict "root" . "component" "websearch") -}}{{- end -}}
{{- define "agentic.secret.oauth2redis" -}}{{- include "agentic.component" (dict "root" . "component" "oauth2-redis") -}}{{- end -}}
{{- define "agentic.secret.browser" -}}{{- include "agentic.component" (dict "root" . "component" "browser") -}}{{- end -}}

{{/* The model-credential injector's names (values.yaml, `injector`): the Gateway, the Service Envoy Gateway pins for
it, and the Authorino instance and its gRPC authorization Service. */}}
{{- define "agentic.injector.gatewayName" -}}
{{- default (printf "%s-injector" (include "agentic.fullname" .)) .Values.injector.gatewayName -}}
{{- end -}}
{{- define "agentic.injector.envoyServiceName" -}}
{{- default (printf "%s-envoy" (include "agentic.injector.gatewayName" .)) .Values.injector.envoyServiceName -}}
{{- end -}}
{{- define "agentic.injector.authorinoName" -}}
{{- default (printf "%s-authorino" (include "agentic.fullname" .)) .Values.injector.authorino.name -}}
{{- end -}}
{{/* The Authorino operator names every instance's authorization Service <CR name>-authorino-authorization. */}}
{{- define "agentic.injector.authorinoService" -}}
{{- printf "%s-authorino-authorization" (include "agentic.injector.authorinoName" .) -}}
{{- end -}}
{{/* The audience the orchestrator's own model calls present: a projected service-account token this chart mounts, so
Authorino's TokenReview admits the orchestrator's pod beside the agents'. */}}
{{- define "agentic.injector.orchestratorAudience" -}}
{{- default (printf "%s-orchestrator" (include "agentic.fullname" .)) .Values.injector.authorino.orchestratorAudience -}}
{{- end -}}
{{/* The Secret holding the injector's own broker token; its content comes from AWS, never from this chart. */}}
{{- define "agentic.injector.secret" -}}
{{- printf "%s-injector-broker" (include "agentic.fullname" .) -}}
{{- end -}}
{{/* The broker's run-lease base URL: a value, else the orchestrator's internal listener. */}}
{{- define "agentic.injector.brokerUrl" -}}
{{- if .Values.injector.broker.url -}}
{{- .Values.injector.broker.url -}}
{{- else -}}
{{- printf "http://%s.%s.svc:%v" (include "agentic.component" (dict "root" . "component" "orchestrator")) .Release.Namespace (int .Values.orchestrator.internal.port) -}}
{{- end -}}
{{- end -}}
{{/* The Secret holding the shared secret of the ledger's budget read; its content comes from AWS, never from this chart. */}}
{{- define "agentic.injector.budgetSecret" -}}
{{- printf "%s-injector-budget" (include "agentic.fullname" .) -}}
{{- end -}}
{{/* "true" or nothing: whether the injector reads the person's balance (`injector.budget.url` set). */}}
{{- define "agentic.injector.budgetOn" -}}{{- if and .Values.injector.enabled .Values.injector.budget.url -}}true{{- end -}}{{- end -}}
{{/* "true" or nothing: whether the injector authenticates a pod by a TokenReview (`injector.agentIdentity.mode: tokenReview`). */}}
{{- define "agentic.injector.tokenReview" -}}{{- if and .Values.injector.enabled (eq (toString .Values.injector.agentIdentity.mode) "tokenReview") -}}true{{- end -}}{{- end -}}
{{/* The label that ties this chart's AuthConfig to this chart's Authorino instance, and the selector the instance reads. */}}
{{- define "agentic.injector.authConfigLabelKey" -}}agentic.vymalo.com/authorino{{- end -}}
{{- define "agentic.injector.authConfigSelector" -}}{{ include "agentic.injector.authConfigLabelKey" . }}={{ include "agentic.injector.authorinoName" . }}{{- end -}}
{{/* The ledger's budget read: the deployment's listener, then its one route and the account it is asked about. */}}
{{- define "agentic.injector.budgetUrl" -}}
{{- printf "%s/budget/v1/remaining?account_id={auth.metadata.lease.accountId}" (trimSuffix "/" (toString .Values.injector.budget.url)) -}}
{{- end -}}

{{/* "true" or nothing: whether oauth2-proxy keeps its sessions in the Redis of this release (`oauth2Proxy.sessionStore: redis`). */}}
{{- define "agentic.oauth2Redis" -}}{{- if eq (toString .Values.oauth2Proxy.sessionStore) "redis" -}}true{{- end -}}{{- end -}}

{{/* "true" or nothing: whether the BFF peer is set (`networkPolicy.bff`: a namespace and the labels of its pods). */}}
{{- define "agentic.bff" -}}
{{- $b := .Values.networkPolicy.bff -}}
{{- if and $b $b.namespace $b.matchLabels -}}true{{- end -}}
{{- end -}}

{{/* CNPG Clusters; CNPG makes the Secret <cluster>-app, whose key `uri` is the connection string. */}}
{{- define "agentic.db.orchestrator" -}}{{- include "agentic.component" (dict "root" . "component" "db") -}}{{- end -}}

{{/*
One cluster, the databases of the orchestrator (`orchestrator`, the cluster's bootstrap database), of the chat agent (`agent`) and of
each coder (`sharedDatabase.coders`, or with `sharedDatabase.coder.enabled` the one database `coder`: its run store, read by
adam-rs's chart from an existing Secret). Each of the last two has a role of its own (CNPG managed roles) whose Secret an
ExternalSecret fills: `username`, `password` and `uri`.
*/}}
{{/* The Secret and the key the orchestrator reads its connection string from: the CNPG app Secret `<cluster>-app`, key `uri`, or, with
database.external.enabled, the deployer's own (README.md, "An external database"). */}}
{{- define "agentic.db.uriSecret" -}}{{- if .Values.database.external.enabled -}}{{- .Values.database.external.existingSecret -}}{{- else -}}{{- include "agentic.db.orchestrator" . -}}-app{{- end -}}{{- end -}}
{{- define "agentic.db.uriKey" -}}{{- if .Values.database.external.enabled -}}{{- .Values.database.external.uriKey -}}{{- else -}}uri{{- end -}}{{- end -}}
{{/* The key of the external Secret that holds the URL of the database itself, behind a pooler of the deployer's own: its name, or nothing. Only with `database.external`. */}}
{{- define "agentic.db.directUriKey" -}}{{- if .Values.database.external.enabled -}}{{- index .Values.database.external "directUriKey" | default "" -}}{{- end -}}{{- end -}}
{{- define "agentic.db.host" -}}{{- printf "%s-rw.%s.svc" (include "agentic.db.orchestrator" .) .Release.Namespace -}}{{- end -}}

{{/*
The connection pooler in front of the cluster's primary (`database.pooler.enabled`): "true" or nothing; the name of the Pooler, which is also the name of the Service
CloudNativePG makes for it (a Pooler may not have the name of a Cluster: `<fullname>-db-pooler` is not `<fullname>-db`); and its host. Only the ORCHESTRATOR is
pointed at it: the agents' databases (`agentic.db.host`, templates/externalsecrets.yaml) stay direct.
*/}}
{{- define "agentic.db.pooler" -}}{{- if .Values.database.pooler.enabled -}}true{{- end -}}{{- end -}}
{{- define "agentic.db.pooler.name" -}}{{- include "agentic.component" (dict "root" . "component" "db-pooler") -}}{{- end -}}
{{/* A PgBouncer setting as the Pooler's string: a whole number written out (a float64 from a values file would print 1000000 as 1e+06), anything else as it is. */}}
{{- define "agentic.db.pooler.value" -}}
{{- if and (kindIs "float64" .) (eq (floor .) .) -}}{{- printf "%d" (int64 .) -}}{{- else -}}{{- toString . -}}{{- end -}}
{{- end -}}
{{- define "agentic.db.pooler.host" -}}{{- printf "%s.%s.svc" (include "agentic.db.pooler.name" .) .Release.Namespace -}}{{- end -}}
{{- define "agentic.secret.db.agent" -}}{{- include "agentic.component" (dict "root" . "component" "db-agent") -}}{{- end -}}

{{/*
Backups of the cluster to S3 by the barman-cloud plugin (`backup.enabled`, issue #151): "true" or nothing; the name of the ObjectStore and of
the ScheduledBackup (the cluster's own: one object store per cluster); the Secret of the S3 credentials (an ExternalSecret fills it, or the
deployment makes it with `externalSecrets.enabled: false`; keys ACCESS_KEY_ID and ACCESS_SECRET_KEY, the plugin's documented names); and the
destination `s3://<bucket>/<prefix>`, the prefix's non-empty parts joined by "/" (the cluster's name is added below it by the plugin).
*/}}
{{- define "agentic.backup" -}}{{- if .Values.backup.enabled -}}true{{- end -}}{{- end -}}
{{- define "agentic.backup.objectStore" -}}{{- include "agentic.db.orchestrator" . -}}{{- end -}}
{{- define "agentic.secret.dbBackup" -}}{{- include "agentic.component" (dict "root" . "component" "db-backup") -}}{{- end -}}
{{- define "agentic.backup.destinationPath" -}}
{{- $parts := list -}}
{{- range (splitList "/" (toString .Values.backup.s3.prefix)) -}}{{- if . -}}{{- $parts = append $parts . -}}{{- end -}}{{- end -}}
{{- printf "s3://%s/%s" (toString .Values.backup.s3.bucket) (join "/" $parts) -}}
{{- end -}}

{{/*
The coders' databases, as a YAML list of {name, secretName, passwordProperty}, in order; `[]` when there are none. It is the one
place that reads `sharedDatabase`, and it refuses what cannot work, so every template that includes it is checked.
  * `sharedDatabase.coders`: one entry per coder (the database and role `name`, the Secret `secretName`, default `<name>-db-uri`,
    the AWS property `passwordProperty`, required except for the name `coder`, whose default is `externalSecrets.properties.coderDbPassword`).
  * `sharedDatabase.coder.enabled` (the older key, kept so values written for it render as before) is the one-element list
    {coder, coder.secretName, externalSecrets.properties.coderDbPassword}. Both keys at once are refused.
A name is a Postgres identifier (the role and the database) and a DNS label (it is part of the name of the `Database` object), so it
is lower-case letters and digits, starting with a letter: no hyphen (not an identifier without quotes), no underscore (not a label).
*/}}
{{- define "agentic.db.coders" -}}
{{- $out := list -}}
{{- $list := .Values.sharedDatabase.coders | default list -}}
{{- if not (kindIs "slice" $list) -}}
{{- fail "sharedDatabase.coders must be a list of {name, secretName, passwordProperty}" -}}
{{- end -}}
{{- if not (kindIs "bool" .Values.sharedDatabase.coder.enabled) -}}
{{- fail (printf "sharedDatabase.coder.enabled must be true or false, got %v" .Values.sharedDatabase.coder.enabled) -}}
{{- end -}}
{{- if .Values.sharedDatabase.coder.enabled -}}
{{- if and .Values.externalSecrets.enabled (not .Values.externalSecrets.properties.coderDbPassword) -}}
{{- fail "sharedDatabase.coder.enabled needs externalSecrets.properties.coderDbPassword: the property of the AWS secret that holds the password of the database role `coder` (coder_db_password)" -}}
{{- end -}}
{{- if $list -}}
{{- fail "sharedDatabase.coder.enabled and sharedDatabase.coders are both set: list the coders in sharedDatabase.coders (the entry named coder is what coder.enabled makes) and leave sharedDatabase.coder off" -}}
{{- end -}}
{{- $out = append $out (dict "name" "coder" "secretName" (required "sharedDatabase.coder.secretName is required" .Values.sharedDatabase.coder.secretName) "passwordProperty" (toString .Values.externalSecrets.properties.coderDbPassword)) -}}
{{- end -}}
{{- $names := dict -}}
{{- $secrets := dict -}}
{{- $props := dict -}}
{{- $fullname := include "agentic.fullname" . -}}
{{- $agentSecret := include "agentic.secret.db.agent" . -}}
{{- range $i, $c := $list -}}
{{- $at := printf "sharedDatabase.coders[%d]" $i -}}
{{- if not (kindIs "map" $c) -}}{{- fail (printf "%s must be a map with name, secretName and passwordProperty" $at) -}}{{- end -}}
{{- range $k, $_v := $c -}}
{{- if not (has $k (list "name" "secretName" "passwordProperty")) -}}
{{- fail (printf "%s: %q is not a key (name, secretName and passwordProperty are)" $at $k) -}}
{{- end -}}
{{- end -}}
{{- $name := toString (default "" $c.name) -}}
{{- if not $name -}}{{- fail (printf "%s.name is required: the database and its role" $at) -}}{{- end -}}
{{- $at = printf "sharedDatabase.coders[%d] (%s)" $i $name -}}
{{- if not (regexMatch "^[a-z][a-z0-9]*$" $name) -}}
{{- fail (printf "%s: the name must be a Postgres identifier and a DNS label: lower-case letters and digits, starting with a letter (no hyphen, no underscore)" $at) -}}
{{- end -}}
{{- if gt (len (printf "%s-db-%s" $fullname $name)) 63 -}}
{{- fail (printf "%s: the name is too long: the Database object %s-db-%s must be at most 63 characters" $at $fullname $name) -}}
{{- end -}}
{{- if has $name (list "agent" "postgres" "template0" "template1" (toString $.Values.database.name) (toString $.Values.database.owner)) -}}
{{- fail (printf "%s: the name is taken: `agent` is the chat agent's database and role, `%s` is the orchestrator's, `postgres` and the templates are PostgreSQL's" $at $.Values.database.name) -}}
{{- end -}}
{{- if hasKey $names $name -}}{{- fail (printf "%s: the name is listed twice" $at) -}}{{- end -}}
{{- $_ := set $names $name true -}}
{{- $secretName := toString (default (printf "%s-db-uri" $name) $c.secretName) -}}
{{- if not (regexMatch "^[a-z0-9]([a-z0-9.-]*[a-z0-9])?$" $secretName) -}}
{{- fail (printf "%s.secretName must be a Kubernetes Secret name (lower-case letters, digits, - and .), got %q" $at $secretName) -}}
{{- end -}}
{{- if gt (len $secretName) 253 -}}{{- fail (printf "%s.secretName must be at most 253 characters" $at) -}}{{- end -}}
{{- if or (eq $secretName $agentSecret) (hasKey $secrets $secretName) -}}
{{- fail (printf "%s.secretName: %q is used by another database role (each role has a Secret of its own)" $at $secretName) -}}
{{- end -}}
{{- $_ := set $secrets $secretName true -}}
{{- $prop := toString (default "" $c.passwordProperty) -}}
{{- if and (not $prop) (eq $name "coder") -}}{{- $prop = toString $.Values.externalSecrets.properties.coderDbPassword -}}{{- end -}}
{{- /* The property is only read by the ExternalSecrets: with `externalSecrets.enabled: false` the Secrets are the deployment's own. */ -}}
{{- if and $.Values.externalSecrets.enabled (not $prop) -}}
{{- fail (printf "%s.passwordProperty is required: the property of the AWS secret that holds the password of the database role %s (for example %s_db_password)" $at $name $name) -}}
{{- end -}}
{{- if $prop -}}
{{- if or (hasKey $props $prop) (eq $prop (toString $.Values.externalSecrets.properties.agentDbPassword)) -}}
{{- fail (printf "%s.passwordProperty: %q is used by another database role (each role has a password of its own)" $at $prop) -}}
{{- end -}}
{{- $_ := set $props $prop true -}}
{{- end -}}
{{- $out = append $out (dict "name" $name "secretName" $secretName "passwordProperty" $prop) -}}
{{- end -}}
{{- toYaml $out -}}
{{- end -}}

{{/* "true" or nothing: whether the orchestrator has a model endpoint (its address a value, or a property of the AWS secret). */}}
{{- define "agentic.hasModel" -}}{{- if or .Values.model.baseUrl .Values.model.baseUrlFromSecret -}}true{{- end -}}{{- end -}}

{{/* "true" or nothing: whether the model's address is read from the AWS secret (`model.baseUrlFromSecret`). */}}
{{- define "agentic.modelBaseUrlFromSecret" -}}{{- if .Values.model.baseUrlFromSecret -}}true{{- end -}}{{- end -}}

{{/*
The agents of the orchestrator's agents file, as a YAML list: `agents`, and with `browser.enabled` the browser agent after them (id
`browser`, by its Service's card), unless `agents` already lists that id. `cardUrl` is still a template here.
*/}}
{{- define "agentic.agents" -}}
{{- $agents := deepCopy .Values.agents -}}
{{- if .Values.browser.enabled -}}
{{- $listed := false -}}
{{- range .Values.agents -}}{{- if eq (toString .id) "browser" -}}{{- $listed = true -}}{{- end -}}{{- end -}}
{{- if not $listed -}}
{{- $card := printf "http://%s:8080/.well-known/agent-card.json" (include "agentic.svcHost" (dict "root" . "component" "browser")) -}}
{{- $agents = append $agents (dict "id" "browser" "name" "Browser" "cardUrl" $card "tokenEnv" .Values.browser.tokenEnv) -}}
{{- end -}}
{{- end -}}
{{- toYaml $agents -}}
{{- end -}}

{{/* The distinct environment variables the agents file names as `tokenEnv`, one per line, in order. */}}
{{- define "agentic.tokenEnvs" -}}
{{- $seen := dict -}}
{{- range (include "agentic.agents" . | fromYamlArray) -}}
{{- if and .tokenEnv (not (hasKey $seen .tokenEnv)) -}}
{{- $_ := set $seen .tokenEnv true -}}
{{ .tokenEnv }}
{{ end -}}
{{- end -}}
{{- end -}}

{{/* Pod placement, shared by every component. */}}
{{- define "agentic.placement" -}}
{{- with .Values.nodeSelector }}
nodeSelector:
  {{- toYaml . | nindent 2 }}
{{- end }}
{{- with .Values.affinity }}
affinity:
  {{- toYaml . | nindent 2 }}
{{- end }}
{{- with .Values.tolerations }}
tolerations:
  {{- toYaml . | nindent 2 }}
{{- end }}
{{- end -}}

{{/* Pod placement plus a REQUIRED pod affinity: the pod lands on the node of the pods that `labels` selects (topologyKey
     kubernetes.io/hostname), beside whatever `affinity` already says. Call with (dict "root" $ "labels" <selector labels as a dict>). For a
     pod that mounts a ReadWriteOnce volume another pod holds: the volume is attached to one node. */}}
{{- define "agentic.placement.beside" -}}
{{- $root := .root -}}
{{- $aff := deepCopy ($root.Values.affinity | default dict) -}}
{{- $pod := $aff.podAffinity | default dict -}}
{{- $required := $pod.requiredDuringSchedulingIgnoredDuringExecution | default list -}}
{{- $required = append $required (dict "labelSelector" (dict "matchLabels" .labels) "topologyKey" "kubernetes.io/hostname") -}}
{{- $_ := set $pod "requiredDuringSchedulingIgnoredDuringExecution" $required -}}
{{- $_ := set $aff "podAffinity" $pod -}}
{{- with $root.Values.nodeSelector }}
nodeSelector:
  {{- toYaml . | nindent 2 }}
{{- end }}
affinity:
  {{- toYaml $aff | nindent 2 }}
{{- with $root.Values.tolerations }}
tolerations:
  {{- toYaml . | nindent 2 }}
{{- end }}
{{- end -}}

{{/* "true" or nothing: whether the orchestrator is given the search pod / Context7 as a tool server (and so a key). */}}
{{/* The `mcp.json` of the chat's researcher sub-agent (ADR 0050): the search pod, over its Service, the bearer named by variable.
     Only with webSearch.enabled. The folder's own copy of this file (dev/agents/chat/agent/subagents/researcher/mcp.json) names the
     compose mock instead. */}}
{{- define "agentic.chat.researcherMcp" -}}
{{- $server := dict "type" "http" "url" (printf "http://%s:8080/mcp" (include "agentic.svcHost" (dict "root" . "component" "websearch"))) "headers" (dict "Authorization" "Bearer ${SEARCH_MCP_TOKEN}") "tools" (list "web_search" "fetch") -}}
{{- dict "mcpServers" (dict "search" $server) | toPrettyJson -}}
{{- end -}}

{{/* The browser's mcp.json: files/browser/mcp.json, which names the sidecar on the dev stack's port (9223), with `browser.obscura.port`
     instead. A file that no longer names that URL fails the render rather than pointing the agent at nothing (exit 69). */}}
{{- define "agentic.browserAgent.mcpJson" -}}
{{- $file := .Files.Get "files/browser/mcp.json" -}}
{{- if not (contains "\"http://127.0.0.1:9223/mcp\"" $file) -}}
{{- fail "files/browser/mcp.json must name the sidecar as \"http://127.0.0.1:9223/mcp\": the chart puts browser.obscura.port in its place" -}}
{{- end -}}
{{- $file | replace "\"http://127.0.0.1:9223/mcp\"" (printf "\"http://127.0.0.1:%d/mcp\"" (int .Values.browser.obscura.port)) -}}
{{- end -}}

{{/* The chat's remote sub-agent `browser` (`browser.chatSubagent`): files/browser/chat-subagent.md, whose card URL is the dev stack's
     (http://browser:8080/...) and becomes the browser's Service here. A file that no longer names that URL fails the render rather
     than pointing the chat at another host. */}}
{{- define "agentic.browserAgent.chatSubagent" -}}
{{- $file := .Files.Get "files/browser/chat-subagent.md" -}}
{{- if not (contains "\na2a: http://browser:8080/.well-known/agent-card.json\n" $file) -}}
{{- fail "files/browser/chat-subagent.md must name the card as `a2a: http://browser:8080/.well-known/agent-card.json`: the chart puts the browser's Service in its place" -}}
{{- end -}}
{{- $file | replace "http://browser:8080/" (printf "http://%s:8080/" (include "agentic.svcHost" (dict "root" . "component" "browser"))) -}}
{{- end -}}

{{- define "agentic.toolServer.websearch" -}}{{- if .Values.orchestrator.toolServers.websearch.enabled -}}true{{- end -}}{{- end -}}
{{- define "agentic.toolServer.context7" -}}{{- if .Values.orchestrator.toolServers.context7.enabled -}}true{{- end -}}{{- end -}}

{{/*
The `toolServers` list of the orchestrator's configuration, as YAML; nothing at all when no server is enabled, so the
default render has no `toolServers` key (an orchestrator image from before the key refuses it). A key is a `{ file }`
reference to what the orchestrator's ExternalSecret mounts, never a value.
*/}}
{{- define "agentic.toolServers" -}}
{{- $list := list -}}
{{- $ws := .Values.orchestrator.toolServers.websearch -}}
{{- if $ws.enabled -}}
{{- $s := dict "id" "websearch" "name" $ws.name "url" (default (printf "http://%s:8080/mcp" (include "agentic.svcHost" (dict "root" . "component" "websearch"))) $ws.url) "bearer" (dict "file" "/run/secrets/orchestrator/search-mcp-token") -}}
{{- with $ws.description }}{{- $_ := set $s "description" . -}}{{- end -}}
{{- with $ws.icon }}{{- $_ := set $s "icon" . -}}{{- end -}}
{{- with $ws.tools }}{{- $_ := set $s "tools" . -}}{{- end -}}
{{- with $ws.agents }}{{- $_ := set $s "agents" . -}}{{- end -}}
{{- with $ws.protocol }}{{- $_ := set $s "protocol" (toString .) -}}{{- end -}}
{{- if hasKey $ws "timeoutSecs" }}{{- $_ := set $s "timeoutSecs" (int $ws.timeoutSecs) -}}{{- end -}}
{{- $list = append $list $s -}}
{{- end -}}
{{- $c7 := .Values.orchestrator.toolServers.context7 -}}
{{- if $c7.enabled -}}
{{- $s := dict "id" "context7" "name" $c7.name "url" (required "orchestrator.toolServers.context7.url is required" $c7.url) "bearer" (dict "file" "/run/secrets/orchestrator/context7-api-key") -}}
{{- with $c7.description }}{{- $_ := set $s "description" . -}}{{- end -}}
{{- with $c7.icon }}{{- $_ := set $s "icon" . -}}{{- end -}}
{{- with $c7.tools }}{{- $_ := set $s "tools" . -}}{{- end -}}
{{- with $c7.agents }}{{- $_ := set $s "agents" . -}}{{- end -}}
{{- with $c7.protocol }}{{- $_ := set $s "protocol" (toString .) -}}{{- end -}}
{{- if hasKey $c7 "timeoutSecs" }}{{- $_ := set $s "timeoutSecs" (int $c7.timeoutSecs) -}}{{- end -}}
{{- $list = append $list $s -}}
{{- end -}}
{{- if $list -}}{{- toYaml $list -}}{{- end -}}
{{- end -}}

{{/* "true" or nothing: whether the web keeps its own tokens (`auth.browser.enabled`, ADR 0054), and the origin of the issuer (scheme and host), which the web's CSP lets the page connect to. */}}
{{- define "agentic.browser" -}}{{- if .Values.auth.browser.enabled -}}true{{- end -}}{{- end -}}
{{/* "true" or nothing: whether pages of other origins may call the API (`orchestrator.cors.allowedOrigins`, ADR 0047). */}}
{{- define "agentic.cors" -}}{{- if .Values.orchestrator.cors.allowedOrigins -}}true{{- end -}}{{- end -}}
{{- define "agentic.issuerOrigin" -}}{{- regexFind "^https://[^/]+" (toString .Values.auth.issuer) -}}{{- end -}}

{{/* "true" or nothing: whether sharing is on (`sharing.mode` other than disabled), and whether the public link is. */}}
{{- define "agentic.sharing" -}}{{- if ne (toString .Values.sharing.mode) "disabled" -}}true{{- end -}}{{- end -}}
{{- define "agentic.sharing.public" -}}{{- if eq (toString .Values.sharing.mode) "public" -}}true{{- end -}}{{- end -}}

{{/*
`auth.roles` of the orchestrator's configuration, as YAML. With sharing on, the roles of `sharing.roles` also hold `thread.share`;
with it off this is `auth.roles` as written.
*/}}
{{- define "agentic.roles" -}}
{{- $roles := deepCopy .Values.auth.roles -}}
{{- if include "agentic.sharing" . -}}
{{- range $name := .Values.sharing.roles -}}
{{- $role := get $roles (toString $name) -}}
{{- if not (has "thread.share" ($role.permissions | default list)) -}}
{{- $_ := set $role "permissions" (append ($role.permissions | default list) "thread.share") -}}
{{- end -}}
{{- end -}}
{{- end -}}
{{- toYaml $roles -}}
{{- end -}}

{{/*
redis.conf of the session Redis (`oauth2Proxy.sessionStore: redis`). The password is not here: it is written to a file in memory at
startup and read with `include`, so it is in no ConfigMap, no render and no command line. A session key always has a lifetime
(`cookieExpire`), so `volatile-lru` drops only sessions. No persistence unless `oauth2Proxy.redis.persistence.enabled`.
*/}}
{{- define "agentic.oauth2Redis.conf" -}}
bind * -::*
port 6379
protected-mode yes
include /run/redis-auth/auth.conf
dir /data
maxmemory {{ .Values.oauth2Proxy.redis.maxMemory }}
maxmemory-policy volatile-lru
save ""
{{- if .Values.oauth2Proxy.redis.persistence.enabled }}
appendonly yes
appendfsync everysec
{{- else }}
appendonly no
{{- end }}
{{- end -}}

{{/* "true" or nothing: whether the keys of the stored secrets are on (`orchestrator.userSecrets.enabled`, ADR 0046, slice 3), and the name of
     the Secret key and the file one of them is: `user-secrets-key-<id>`. */}}
{{- define "agentic.userSecrets" -}}{{- if .Values.orchestrator.userSecrets.enabled -}}true{{- end -}}{{- end -}}
{{- define "agentic.userSecrets.file" -}}{{- printf "user-secrets-key-%s" . -}}{{- end -}}

{{/* "true" or nothing: whether the provisioner (a person's own agents on the platform) is on, i.e. `orchestrator.provisioner.url` is set. The pod then
     runs as its own service account and mounts one projected token for OpenBao's Kubernetes auth (ANR-810); with it off none of that is rendered. */}}
{{- define "agentic.provisioner" -}}{{- if .Values.orchestrator.provisioner.url -}}true{{- end -}}{{- end -}}
{{/* The file the projected token is mounted at; `credentials.serviceAccountTokenFile` is set to it by the chart. */}}
{{- define "agentic.provisioner.tokenFile" -}}/var/run/secrets/provisioner-openbao/token{{- end -}}
{{/* The volume of the i-th `caBundles` entry. */}}
{{- define "agentic.provisioner.caVolume" -}}provisioner-ca-{{ .i }}{{- end -}}

{{/* "true" or nothing: whether a person's own credentials are kept in OpenBao (`orchestrator.secrets.store: openbao`, ADR 0046) and not in
     Postgres. The token is the Secret key `openbao-token` (an AWS property, mounted as a file); the CA, when there is one, is the key `ca.crt`
     of the Secret `orchestrator.secrets.openbao.caSecret`, mounted at `/run/secrets/openbao-ca`. */}}
{{- define "agentic.secrets.openbao" -}}{{- if eq (toString .Values.orchestrator.secrets.store) "openbao" -}}true{{- end -}}{{- end -}}

{{/* The S3 artifact store (`orchestrator.artifacts.store: s3`): "true" or nothing; its bucket; its endpoint (the RustFS Service of
     this release with `rustfs.enabled` and no endpoint of its own). */}}
{{- define "agentic.artifactsS3" -}}{{- if eq (toString .Values.orchestrator.artifacts.store) "s3" -}}true{{- end -}}{{- end -}}
{{/* "true" or nothing: whether the Job that moves the directory store's files into the bucket is on (`orchestrator.artifacts.migrate.enabled`,
     ADR 0058 A5.4), and the name of the Secret and the ConfigMap it has of its own. With `store: fs` it is the S3 target that makes the bucket
     (RustFS, or `orchestrator.artifacts.s3`) needed while the orchestrator still serves from the directory. */}}
{{- define "agentic.artifactsMigrate" -}}{{- if .Values.orchestrator.artifacts.migrate.enabled -}}true{{- end -}}{{- end -}}
{{- define "agentic.secret.artifactsMigrate" -}}{{- include "agentic.component" (dict "root" . "component" "artifacts-migrate") -}}{{- end -}}
{{/* The S3 settings of `artifacts.s3` as YAML, the same for the orchestrator (`store: s3`) and for the Job that copies into that bucket
     before the orchestrator is switched to it: the bucket, the region, the endpoint and the prefix when there is one, the two credentials
     as files, the timeout. The keys the orchestrator writes only for itself (`publicEndpoint`, `downloads`, `presignTtlSecs`) are not here. */}}
{{- define "agentic.artifactsS3.settings" -}}
bucket: {{ include "agentic.artifactsS3.bucket" . | quote }}
region: {{ .Values.orchestrator.artifacts.s3.region | quote }}
{{- with (include "agentic.artifactsS3.endpoint" .) }}
endpoint: {{ . | quote }}
{{- end }}
{{- with .Values.orchestrator.artifacts.s3.prefix }}
prefix: {{ . | quote }}
{{- end }}
accessKeyId: { file: /run/secrets/orchestrator/artifacts-s3-access-key-id }
secretAccessKey: { file: /run/secrets/orchestrator/artifacts-s3-secret-access-key }
timeoutSecs: {{ int .Values.orchestrator.artifacts.s3.timeoutSecs }}
{{- end -}}
{{- define "agentic.artifactsS3.bucket" -}}
{{- .Values.orchestrator.artifacts.s3.bucket | default (ternary .Values.rustfs.bucket "" (and .Values.rustfs.enabled true)) -}}
{{- end -}}
{{- define "agentic.artifactsS3.endpoint" -}}
{{- if .Values.orchestrator.artifacts.s3.endpoint -}}
{{- .Values.orchestrator.artifacts.s3.endpoint -}}
{{- else if .Values.rustfs.enabled -}}
{{- printf "http://%s:9000" (include "agentic.svcHost" (dict "root" . "component" "rustfs")) -}}
{{- end -}}
{{- end -}}
{{- define "agentic.secret.rustfs" -}}{{- include "agentic.component" (dict "root" . "component" "rustfs") -}}{{- end -}}

{{/*
The public files host (ADR 0058, A5.2; `rustfs.ingress.enabled`): "true" or nothing, and its name. With it the orchestrator signs presigned
URLs for https://<name> (`artifacts.s3.publicEndpoint`), unless the deployment names that itself (then it must be the same: _validate.tpl).
*/}}
{{- define "agentic.filesHost" -}}{{- if .Values.rustfs.ingress.enabled -}}true{{- end -}}{{- end -}}
{{- define "agentic.filesHost.name" -}}{{- toString .Values.rustfs.ingress.host -}}{{- end -}}
{{- define "agentic.artifactsS3.publicEndpoint" -}}
{{- if .Values.orchestrator.artifacts.s3.publicEndpoint -}}
{{- .Values.orchestrator.artifacts.s3.publicEndpoint -}}
{{- else if include "agentic.filesHost" . -}}
{{- printf "https://%s" (include "agentic.filesHost.name" .) -}}
{{- end -}}
{{- end -}}
{{/* The prefix of the keys as the store joins it: its non-empty parts joined by "/" (`/a//b/` is `a/b`), or nothing. */}}
{{- define "agentic.artifactsS3.prefixPath" -}}
{{- $parts := list -}}
{{- range (splitList "/" (toString .Values.orchestrator.artifacts.s3.prefix)) -}}{{- if . -}}{{- $parts = append $parts . -}}{{- end -}}{{- end -}}
{{- join "/" $parts -}}
{{- end -}}
{{/* "true" or nothing: whether large files go up by a presigned URL (`orchestrator.artifacts.upload.enabled`). */}}
{{- define "agentic.uploads" -}}{{- if .Values.orchestrator.artifacts.upload.enabled -}}true{{- end -}}{{- end -}}

{{/* The limit per client address at the Ingress (ingress.rateLimit, issue #284): the Middleware's name, and the entry the Ingress's router.middlewares annotation
     holds for it. Traefik names a Middleware of the CRD provider <namespace>-<name>@kubernetescrd (the form before `providers.kubernetesCRD.safeNaming`). */}}
{{- define "agentic.rateLimit.name" -}}{{- include "agentic.component" (dict "root" . "component" "ratelimit") -}}{{- end -}}
{{- define "agentic.rateLimit.ref" -}}{{- printf "%s-%s@kubernetescrd" .Release.Namespace (include "agentic.rateLimit.name" .) -}}{{- end -}}
