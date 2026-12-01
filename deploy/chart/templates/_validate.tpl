{{/*
Value checks that must stop a render, not surface as a broken rollout or, worse, a quietly open one.
Included from orchestrator-configmap.yaml, which every render contains, so they always run.
*/}}
{{- define "agentic.validate" -}}
{{- /* The surfaces a deployment may turn off (card ANR-655). A value that removes a component removes what exists for it only,
       and refuses the settings that would then point at nothing: the render is a deployment, not a half of one. */ -}}
{{- if not (kindIs "bool" .Values.web.enabled) -}}
{{- fail (printf "web.enabled must be true or false, got %v" .Values.web.enabled) -}}
{{- end -}}
{{- if not (kindIs "bool" .Values.edge.enabled) -}}
{{- fail (printf "edge.enabled must be true or false, got %v" .Values.edge.enabled) -}}
{{- end -}}
{{- if not .Values.edge.enabled -}}
{{- if .Values.ingress.enabled -}}
{{- fail "edge.enabled: false needs ingress.enabled: false: the Ingress sends the host to the edge, which is not rendered, so the host would answer nothing" -}}
{{- end -}}
{{- if .Values.auth.browser.enabled -}}
{{- fail "edge.enabled: false needs auth.browser.enabled: false: the browser's tokens are obtained at the edge's routes (ADR 0054), which are not rendered without it" -}}
{{- end -}}
{{- if include "agentic.oauth2Redis" . -}}
{{- fail "edge.enabled: false needs oauth2Proxy.sessionStore: cookie: the Redis holds oauth2-proxy's sessions, and oauth2-proxy is not rendered without the edge" -}}
{{- end -}}
{{- end -}}
{{- if and .Values.edge.enabled (not .Values.web.enabled) -}}
{{- fail "web.enabled: false needs edge.enabled: false: the edge's catch-all routes the browser to this chart's web Service, which is not rendered without it" -}}
{{- end -}}
{{- if and (not .Values.web.enabled) .Values.mobileAppLinks.enabled -}}
{{- fail "web.enabled: false needs mobileAppLinks.enabled: false: the association documents are a ConfigMap of the web and are served by the edge, neither of which is rendered" -}}
{{- end -}}
{{- /* The BFF peer of the orchestrator's policy: a namespace and the labels of its pods, or nothing at all. A namespace without
       labels (or labels without one) is refused: an empty selector admits every pod of the namespace. With the edge off and the
       policies on it is required, because the BFF is then the only caller the deployment names. */ -}}
{{- $bff := default dict .Values.networkPolicy.bff -}}
{{- if not (kindIs "map" $bff) -}}
{{- fail (printf "networkPolicy.bff must be a map with namespace and matchLabels, got %s" (kindOf $bff)) -}}
{{- end -}}
{{- $bffNS := toString (default "" $bff.namespace) -}}
{{- $bffLabels := default dict $bff.matchLabels -}}
{{- if not (kindIs "map" $bffLabels) -}}
{{- fail (printf "networkPolicy.bff.matchLabels must be a map of labels selecting the BFF's pods, got %s" (kindOf $bffLabels)) -}}
{{- end -}}
{{- if and $bffNS (not $bffLabels) -}}
{{- fail "networkPolicy.bff.namespace needs networkPolicy.bff.matchLabels: a peer with no pod selector admits every pod of the namespace" -}}
{{- end -}}
{{- if and $bffLabels (not $bffNS) -}}
{{- fail "networkPolicy.bff.matchLabels needs networkPolicy.bff.namespace: name the namespace the BFF's pods run in" -}}
{{- end -}}
{{- if and $bffNS (not (regexMatch "^[a-z0-9]([-a-z0-9]*[a-z0-9])?$" $bffNS)) -}}
{{- fail (printf "networkPolicy.bff.namespace must be a Kubernetes namespace name (lower-case letters, digits and -, a letter or a digit at both ends), got %q" $bffNS) -}}
{{- end -}}
{{- if and .Values.networkPolicy.enabled (not .Values.edge.enabled) (not (include "agentic.bff" .)) -}}
{{- fail "edge.enabled: false with networkPolicy.enabled needs networkPolicy.bff (its namespace and matchLabels): the orchestrator would then admit no caller at all, and the BFF is what calls it" -}}
{{- end -}}
{{- /* The example alert rules (ANR-339): closed booleans, thresholds that can fire and are not always firing, and a `for` that is above zero (a rule on one
       sample is not "for a while"). The numbers are checked whether or not the rules are on, as the rate limit's are. */ -}}
{{- include "agentic.validateAlerts" . -}}
{{- /* The model-credential injector (ADR 0084, S9): every value it needs, so a half-configured injector stops the
render instead of producing a route that forwards the client's own Authorization. */ -}}
{{- if not (kindIs "bool" .Values.injector.enabled) -}}
{{- fail (printf "injector.enabled must be true or false, got %v" .Values.injector.enabled) -}}
{{- end -}}
{{- if .Values.injector.enabled -}}
{{- /* ADR 0108: the lease's account is the person's `sub`; with any other claim every lease is 422 account_not_opaque. */ -}}
{{- if ne (toString .Values.auth.userClaim) "sub" -}}
{{- fail (printf "injector.enabled needs auth.userClaim: sub, got %q: the lease names the person's sub as the account, and an e-mail address is refused (422 account_not_opaque) on every call (ADR 0108)" (toString .Values.auth.userClaim)) -}}
{{- end -}}
{{- if not (and (kindIs "string" .Values.injector.gatewayClassName) .Values.injector.gatewayClassName) -}}
{{- fail "injector.gatewayClassName is required when the injector is on: the GatewayClass of the Envoy Gateway installation" -}}
{{- end -}}
{{- if not (and (kindIs "string" .Values.injector.upstream.url) .Values.injector.upstream.url) -}}
{{- fail "injector.upstream.url is required when the injector is on: the OpenAI-compatible endpoint it fronts" -}}
{{- end -}}
{{- $upstream := urlParse .Values.injector.upstream.url -}}
{{- if not (and (has $upstream.scheme (list "http" "https")) $upstream.hostname) -}}
{{- fail (printf "injector.upstream.url must be an http or https URL with a host, got %q" .Values.injector.upstream.url) -}}
{{- end -}}
{{- $port := regexFind ":[0-9]+$" $upstream.host | trimPrefix ":" -}}
{{- if and $port (or (lt (int $port) 1) (gt (int $port) 65535)) -}}
{{- fail (printf "injector.upstream.url has a port outside 1-65535: %q" $port) -}}
{{- end -}}
{{- if not (and (kindIs "string" .Values.injector.model) .Values.injector.model) -}}
{{- fail "injector.model is required when the injector is on: the model name the route selects" -}}
{{- end -}}
{{- if not (and (kindIs "string" .Values.injector.modelHeader) .Values.injector.modelHeader) -}}
{{- fail "injector.modelHeader is required when the injector is on" -}}
{{- end -}}
{{- if not (regexMatch "^[A-Za-z0-9!#$%&'*+.^_`|~-]+$" .Values.injector.modelHeader) -}}
{{- fail (printf "injector.modelHeader is not an HTTP header name: %q" .Values.injector.modelHeader) -}}
{{- end -}}
{{- if and (not .Values.injector.broker.url) (not .Values.orchestrator.internal.enabled) -}}
{{- fail "injector needs the broker's run-lease route: set injector.broker.url, or turn on orchestrator.internal (the default address is its listener)" -}}
{{- end -}}
{{- $broker := include "agentic.injector.brokerUrl" . -}}
{{- $brokerURL := urlParse $broker -}}
{{- if not (and (has $brokerURL.scheme (list "http" "https")) $brokerURL.host) -}}
{{- fail (printf "the injector's broker URL must be an http or https URL with a host, got %q" $broker) -}}
{{- end -}}
{{- if and .Values.externalSecrets.enabled (not (and (kindIs "string" .Values.injector.broker.tokenProperty) .Values.injector.broker.tokenProperty)) -}}
{{- fail "injector.broker.tokenProperty is required with externalSecrets.enabled: the AWS property of the injector's own token" -}}
{{- end -}}
{{- if not (and (kindIs "float64" .Values.injector.broker.cacheTtlSecs) (ge (int .Values.injector.broker.cacheTtlSecs) 1) (le (int .Values.injector.broker.cacheTtlSecs) 30)) -}}
{{- fail (printf "injector.broker.cacheTtlSecs must be a number between 1 and 30 (the lease is at most 30 s), got %v" .Values.injector.broker.cacheTtlSecs) -}}
{{- end -}}
{{- /* The person's balance (ADR 0084 decision 7) is optional since the bridge of ADR 0101 (amended 2026-11-30): with no URL
nothing reads it and the model gateway's own limiter is the one check. Set, every part of it is validated. */ -}}
{{- $budget := .Values.injector.budget -}}
{{- if not (kindIs "string" $budget.url) -}}
{{- fail (printf "injector.budget.url must be a string, got %v" $budget.url) -}}
{{- end -}}
{{- if $budget.url -}}
{{- if not (regexMatch "^https?://[^/@?#\\s]+/?$" $budget.url) -}}
{{- fail (printf "injector.budget.url must be an http or https URL with a host, no credential, path, query or fragment (the route is appended), got %q" $budget.url) -}}
{{- end -}}
{{- if and .Values.externalSecrets.enabled (not (and (kindIs "string" $budget.tokenProperty) $budget.tokenProperty)) -}}
{{- fail "injector.budget.tokenProperty is required with externalSecrets.enabled: the AWS property of the ledger's shared secret" -}}
{{- end -}}
{{- if not (and (kindIs "float64" $budget.cacheTtlSecs) (ge (int $budget.cacheTtlSecs) 1) (le (int $budget.cacheTtlSecs) 30)) -}}
{{- fail (printf "injector.budget.cacheTtlSecs must be a number between 1 and 30 (a stale balance lets a person overspend), got %v" $budget.cacheTtlSecs) -}}
{{- end -}}
{{- end -}}
{{- /* The header the account id travels in, upstream only. */ -}}
{{- $acct := .Values.injector.accountHeader -}}
{{- if not (and (kindIs "string" $acct) (regexMatch "^[a-z0-9][a-z0-9-]*$" $acct)) -}}
{{- fail (printf "injector.accountHeader must be a lower-case HTTP header name (letters, digits and -), got %v" $acct) -}}
{{- end -}}
{{- if has $acct (list "authorization" "host" "content-type" "content-length" "x-run-id" "x-budget-remaining" "x-forwarded-for") -}}
{{- fail (printf "injector.accountHeader must not be %q: the injector or the proxy owns that header" $acct) -}}
{{- end -}}
{{- /* Who may call the injector. */ -}}
{{- $mode := toString .Values.injector.agentIdentity.mode -}}
{{- if not (has $mode (list "tokenReview" "anonymous")) -}}
{{- fail (printf "injector.agentIdentity.mode must be tokenReview or anonymous, got %q" $mode) -}}
{{- end -}}
{{- if eq $mode "anonymous" -}}
{{- $anon := .Values.injector.agentIdentity.anonymous -}}
{{- if not (and (kindIs "string" $anon.namespace) (regexMatch "^[a-z0-9]([a-z0-9-]*[a-z0-9])?$" $anon.namespace)) -}}
{{- fail "injector.agentIdentity.anonymous.namespace is required with the anonymous mode and is a namespace name: the NetworkPolicy admits the agents' namespace only, and an empty selector would admit every pod" -}}
{{- end -}}
{{- if not (kindIs "map" $anon.matchLabels) -}}
{{- fail "injector.agentIdentity.anonymous.matchLabels must be a map of pod labels" -}}
{{- end -}}
{{- if not (regexMatch "^[a-z0-9]([a-z0-9-]*[a-z0-9])?$" (toString .Values.injector.envoyNamespace)) -}}
{{- fail "injector.envoyNamespace must be a namespace name: the namespace of the injector Gateway's proxy pods" -}}
{{- end -}}
{{- end -}}
{{- if not (and (kindIs "float64" .Values.injector.authorino.replicas) (ge (int .Values.injector.authorino.replicas) 1)) -}}
{{- fail (printf "injector.authorino.replicas must be a positive number, got %v" .Values.injector.authorino.replicas) -}}
{{- end -}}
{{- if not (kindIs "slice" .Values.injector.authorino.audiences) -}}
{{- fail "injector.authorino.audiences must be a list of audiences for the agent's service-account token" -}}
{{- end -}}
{{- range .Values.injector.authorino.audiences -}}
{{- if not (kindIs "string" .) -}}
{{- fail (printf "injector.authorino.audiences must be strings, got %v" .) -}}
{{- end -}}
{{- end -}}
{{- end -}}
{{- /* The platform's agent registry (ANR-685): a URL the binary accepts and a token that is a reference, the two together. */ -}}
{{- $reg := .Values.orchestrator.agents.registry -}}
{{- if not (and (kindIs "string" $reg.url) (kindIs "string" $reg.tokenProperty)) -}}
{{- fail "orchestrator.agents.registry.url and orchestrator.agents.registry.tokenProperty must be strings (the token is the AWS property's name, never a value)" -}}
{{- end -}}
{{- if and $reg.url (not $reg.tokenProperty) -}}
{{- fail "orchestrator.agents.registry.url needs orchestrator.agents.registry.tokenProperty: the AWS property of the registry's bearer" -}}
{{- end -}}
{{- if and $reg.tokenProperty (not $reg.url) -}}
{{- fail "orchestrator.agents.registry.tokenProperty needs orchestrator.agents.registry.url: a token for a registry nobody reads" -}}
{{- end -}}
{{- if $reg.url -}}
{{- if not (regexMatch "^https?://[^/@?#\\s]+(/[^?#\\s]*)?$" $reg.url) -}}
{{- fail (printf "orchestrator.agents.registry.url must be an http or https URL with a host, no credential, query or fragment, got %q" $reg.url) -}}
{{- end -}}
{{- end -}}
{{- /* A person's own agents on the platform (ADR 0022, ANR-806, ANR-1655): the two halves go together, the kinds are the closed set the
       orchestrator compiles, every kind has exactly one form, and the credential is the deployment's workload certificate. */ -}}
{{- $prov := .Values.orchestrator.provisioner -}}
{{- if not (kindIs "map" $prov) -}}
{{- fail "orchestrator.provisioner must be a map" -}}
{{- end -}}
{{- if not (kindIs "string" $prov.url) -}}
{{- fail "orchestrator.provisioner.url must be a string (empty: off)" -}}
{{- end -}}
{{- if not (kindIs "slice" $prov.kinds) -}}
{{- fail "orchestrator.provisioner.kinds must be a list of coder" -}}
{{- end -}}
{{- if not (kindIs "map" $prov.forms) -}}
{{- fail "orchestrator.provisioner.forms must map each kind to its agent form" -}}
{{- end -}}
{{- if not (kindIs "map" $prov.credentials) -}}
{{- fail "orchestrator.provisioner.credentials must be a map" -}}
{{- end -}}
{{- if $prov.url -}}
{{- if not (regexMatch "^https://[^/@?#\\s]+(/[^?#\\s]*)?$" $prov.url) -}}
{{- fail (printf "orchestrator.provisioner.url must be an https URL with a host, no credential, query or fragment: the workload certificate is presented on a TLS connection, got %q" $prov.url) -}}
{{- end -}}
{{- if ne (toString .Values.auth.userClaim) "sub" -}}
{{- fail "orchestrator.provisioner needs auth.userClaim: sub: an agent's account is the person's sub, and a deployment keyed by e-mail has none" -}}
{{- end -}}
{{- if not $prov.kinds -}}
{{- fail "orchestrator.provisioner.kinds is empty: name coder" -}}
{{- end -}}
{{- $known := list "coder" -}}
{{- $seen := list -}}
{{- range $prov.kinds -}}
{{- $kind := toString . -}}
{{- if not (has $kind $known) -}}
{{- fail (printf "orchestrator.provisioner.kinds has %q, which is not coder" $kind) -}}
{{- end -}}
{{- if has $kind $seen -}}
{{- fail (printf "orchestrator.provisioner.kinds names %q twice: one agent of a kind per person" $kind) -}}
{{- end -}}
{{- $seen = append $seen $kind -}}
{{- end -}}
{{- range $kind := $prov.kinds -}}
{{- if not (hasKey $prov.forms (toString $kind)) -}}
{{- fail (printf "orchestrator.provisioner.forms has no form for %q: every kind in kinds needs one" (toString $kind)) -}}
{{- end -}}
{{- end -}}
{{- range $kind, $_ := $prov.forms -}}
{{- if not (has (toString $kind) $seen) -}}
{{- fail (printf "orchestrator.provisioner.forms has a form for %q, which is not in kinds" (toString $kind)) -}}
{{- end -}}
{{- end -}}
{{- /* A message to an agent whose id or alias is the kind's prefix is the only thing that makes that person's agent. */ -}}
{{- range $kind := $prov.kinds -}}
{{- $named := false -}}
{{- range $.Values.agents -}}
{{- if or (eq (toString .id) (toString $kind)) (has (toString $kind) (.aliases | default list)) -}}
{{- $named = true -}}
{{- end -}}
{{- end -}}
{{- if not $named -}}
{{- fail (printf "orchestrator.provisioner.kinds names %q, but no agent in agents has the id or alias %q: a message to that name is what makes one" (toString $kind) (toString $kind)) -}}
{{- end -}}
{{- end -}}
{{- $cred := $prov.credentials -}}
{{- if ne (toString $cred.type) "openbao-pki" -}}
{{- fail (printf "orchestrator.provisioner.credentials.type must be openbao-pki in a deployment, got %q (dev-oidc is the development adapter)" (toString $cred.type)) -}}
{{- end -}}
{{- if not (regexMatch "^https://[^/@?#\\s]+(/[^?#\\s]*)?$" (toString $cred.address)) -}}
{{- fail (printf "orchestrator.provisioner.credentials.address must be an https URL (the workload certificate is presented on a TLS connection), got %q" (toString $cred.address)) -}}
{{- end -}}
{{- range $key := list "authRole" "pkiRole" "spiffeId" -}}
{{- if not (index $cred $key) -}}
{{- fail (printf "orchestrator.provisioner.credentials.%s is required: the workload certificate has no default" $key) -}}
{{- end -}}
{{- end -}}
{{- /* The pod's identity for OpenBao's Kubernetes auth (ANR-810): the chart owns the token file, so a value of the deployer's would name a
       file that is not mounted. */ -}}
{{- if hasKey $cred "serviceAccountTokenFile" -}}
{{- fail "orchestrator.provisioner.credentials.serviceAccountTokenFile is set by the chart (the projected token it mounts): remove it, and set orchestrator.provisioner.token.audience for the audience" -}}
{{- end -}}
{{- $sa := $prov.serviceAccount -}}
{{- $tok := $prov.token -}}
{{- if not (and (kindIs "map" $sa) (kindIs "map" $tok)) -}}
{{- fail "orchestrator.provisioner.serviceAccount and .token must be maps" -}}
{{- end -}}
{{- if not (and (kindIs "string" $sa.name) (regexMatch "^[a-z0-9]([-a-z0-9.]{0,251}[a-z0-9])?$" $sa.name)) -}}
{{- fail (printf "orchestrator.provisioner.serviceAccount.name must be a DNS-1123 name (lower-case letters, digits, '-' and '.'), got %q" (toString $sa.name)) -}}
{{- end -}}
{{- if not (kindIs "bool" $sa.create) -}}
{{- fail "orchestrator.provisioner.serviceAccount.create must be true or false" -}}
{{- end -}}
{{- if not (and (kindIs "string" $tok.audience) (regexMatch "^[^\\s]{1,253}$" $tok.audience)) -}}
{{- fail (printf "orchestrator.provisioner.token.audience must be one word of 1 to 253 characters (the audience of OpenBao's Kubernetes auth role), got %q" (toString $tok.audience)) -}}
{{- end -}}
{{- $exp := int64 $tok.expirationSeconds -}}
{{- if or (lt $exp 600) (gt $exp 86400) -}}
{{- fail (printf "orchestrator.provisioner.token.expirationSeconds must be 600 to 86400 (a projected token's bounds), got %v" $tok.expirationSeconds) -}}
{{- end -}}
{{- /* CA bundles: each file the configuration names must be mounted, and each mount must be a file the configuration names. */ -}}
{{- if not (kindIs "slice" $prov.caBundles) -}}
{{- fail "orchestrator.provisioner.caBundles must be a list of { configMap or secret, key, path }" -}}
{{- end -}}
{{- $paths := list -}}
{{- range $i, $b := $prov.caBundles -}}
{{- if not (kindIs "map" $b) -}}
{{- fail (printf "orchestrator.provisioner.caBundles[%d] must be a map of configMap or secret, key and path" $i) -}}
{{- end -}}
{{- if not (ne (empty $b.configMap) (empty $b.secret)) -}}
{{- fail (printf "orchestrator.provisioner.caBundles[%d] needs exactly one of configMap and secret (the name of the object to mount)" $i) -}}
{{- end -}}
{{- range $src := list "configMap" "secret" -}}
{{- $n := index $b $src -}}
{{- if and $n (not (and (kindIs "string" $n) (regexMatch "^[a-z0-9]([-a-z0-9.]{0,251}[a-z0-9])?$" $n))) -}}
{{- fail (printf "orchestrator.provisioner.caBundles[%d].%s must be a DNS-1123 name, got %q" $i $src (toString $n)) -}}
{{- end -}}
{{- end -}}
{{- if not (and (kindIs "string" $b.key) (regexMatch "^[-._a-zA-Z0-9]{1,253}$" $b.key) (ne $b.key ".") (ne $b.key "..")) -}}
{{- fail (printf "orchestrator.provisioner.caBundles[%d].key must be a key of the object (letters, digits, '-', '_' and '.'), got %q" $i (toString $b.key)) -}}
{{- end -}}
{{- if not (and (kindIs "string" $b.path) (regexMatch "^/([-._a-zA-Z0-9]+/)*[-_a-zA-Z0-9][-._a-zA-Z0-9]*$" $b.path)) -}}
{{- fail (printf "orchestrator.provisioner.caBundles[%d].path must be an absolute path to a file (no '..', no trailing '/'), got %q" $i (toString $b.path)) -}}
{{- end -}}
{{- if or (has "." (splitList "/" $b.path)) (has ".." (splitList "/" $b.path)) -}}
{{- fail (printf "orchestrator.provisioner.caBundles[%d].path must not contain a '.' or '..' part, got %q" $i $b.path) -}}
{{- end -}}
{{- range $taken := list "/etc/orchestrator" "/run/secrets/orchestrator" "/run/secrets/db" "/run/secrets/openbao-ca" "/run/secrets/model-injector" "/var/run/secrets" "/var/lib/orchestrator" "/tmp" -}}
{{- if or (eq $b.path $taken) (hasPrefix (printf "%s/" $taken) $b.path) -}}
{{- fail (printf "orchestrator.provisioner.caBundles[%d].path %q is inside %s, which the orchestrator pod mounts for something else: pick another directory (e.g. /etc/orchestrator-ca/)" $i $b.path $taken) -}}
{{- end -}}
{{- end -}}
{{- if has $b.path $paths -}}
{{- fail (printf "orchestrator.provisioner.caBundles names the path %q twice" $b.path) -}}
{{- end -}}
{{- $paths = append $paths $b.path -}}
{{- end -}}
{{- $named := list -}}
{{- range $key := list "caFile" "serverCaFile" -}}
{{- $f := index $cred $key -}}
{{- if $f -}}
{{- if not (kindIs "string" $f) -}}
{{- fail (printf "orchestrator.provisioner.credentials.%s must be a path" $key) -}}
{{- end -}}
{{- if not (has $f $paths) -}}
{{- fail (printf "orchestrator.provisioner.credentials.%s is %q, but no orchestrator.provisioner.caBundles entry mounts a file there: the pod would have no such file and the orchestrator exits 78 reading it" $key $f) -}}
{{- end -}}
{{- $named = append $named $f -}}
{{- end -}}
{{- end -}}
{{- range $paths -}}
{{- if not (has . $named) -}}
{{- fail (printf "orchestrator.provisioner.caBundles mounts %q, which neither credentials.caFile nor credentials.serverCaFile names: nothing would read it" .) -}}
{{- end -}}
{{- end -}}
{{- else -}}
{{- if or $prov.kinds (not (empty $prov.forms)) -}}
{{- fail "orchestrator.provisioner.url is empty but kinds or forms are set: nothing is provisioned without a platform to ask" -}}
{{- end -}}
{{- if $prov.caBundles -}}
{{- fail "orchestrator.provisioner.url is empty but caBundles are set: nothing reads them without a platform to ask" -}}
{{- end -}}
{{- end -}}
{{- /* Where a person's own credentials are kept (ADR 0046): `postgres` (what `userSecrets` turns on) or `openbao`. With `openbao` the address is https (the token
       is sent with every call), the token is an AWS property and not a value, the mount is a path the orchestrator accepts, and `userSecrets` is off (two
       stores for one question). Values for OpenBao beside `postgres` would be ignored silently, so they are refused. */ -}}
{{- $st := .Values.orchestrator.secrets -}}
{{- if not (has (toString $st.store) (list "postgres" "openbao")) -}}
{{- fail (printf "orchestrator.secrets.store must be postgres or openbao, got %q" (toString $st.store)) -}}
{{- end -}}
{{- $bao := $st.openbao -}}
{{- if not (and (kindIs "string" $bao.address) (kindIs "string" $bao.mount) (kindIs "string" $bao.tokenProperty) (kindIs "string" $bao.caSecret)) -}}
{{- fail "orchestrator.secrets.openbao.address, .mount, .tokenProperty and .caSecret must be strings (the token is the AWS property's name, never a value)" -}}
{{- end -}}
{{- if eq (toString $st.store) "openbao" -}}
{{- if not $bao.address -}}
{{- fail "orchestrator.secrets.store openbao needs orchestrator.secrets.openbao.address: the https address of the OpenBao server" -}}
{{- end -}}
{{- if not (regexMatch "^https://[^/@?#\\s]+(/[^?#\\s]*)?$" $bao.address) -}}
{{- fail (printf "orchestrator.secrets.openbao.address must be an https URL with a host, no credential, query or fragment (the token is sent with every call), got %q" $bao.address) -}}
{{- end -}}
{{- if not $bao.tokenProperty -}}
{{- fail "orchestrator.secrets.store openbao needs orchestrator.secrets.openbao.tokenProperty: the AWS property of the OpenBao token" -}}
{{- end -}}
{{- if or (gt (len $bao.mount) 128) (not (regexMatch "^[A-Za-z0-9._-]+(/[A-Za-z0-9._-]+)*$" $bao.mount)) (has "." (splitList "/" $bao.mount)) (has ".." (splitList "/" $bao.mount)) -}}
{{- fail (printf "orchestrator.secrets.openbao.mount must be 1 to 128 characters of A-Z a-z 0-9 . _ - and / between names (no leading or trailing slash, no . or .. name), got %q" $bao.mount) -}}
{{- end -}}
{{- if and $bao.caSecret (not (regexMatch "^[a-z0-9]([-a-z0-9.]{0,251}[a-z0-9])?$" $bao.caSecret)) -}}
{{- fail (printf "orchestrator.secrets.openbao.caSecret must be the name of a Secret of this namespace (lower case letters, digits, - and .), got %q" $bao.caSecret) -}}
{{- end -}}
{{- if .Values.orchestrator.userSecrets.enabled -}}
{{- fail "orchestrator.secrets.store openbao and orchestrator.userSecrets.enabled are two stores for one question: turn userSecrets off (the keys seal the Postgres store, which OpenBao replaces)" -}}
{{- end -}}
{{- else if or $bao.address $bao.tokenProperty $bao.caSecret -}}
{{- fail "orchestrator.secrets.openbao.* is set and orchestrator.secrets.store is postgres: set the store to openbao, or clear them (they would be ignored)" -}}
{{- end -}}
{{- /* The internal listener of the run routes (ADR 0084 decision 5, card ANR-378): a port a deployment can prepare, and a
policy that never admits the whole namespace by accident. */ -}}
{{- if not (kindIs "bool" .Values.orchestrator.internal.enabled) -}}
{{- fail (printf "orchestrator.internal.enabled must be true or false, got %v" .Values.orchestrator.internal.enabled) -}}
{{- end -}}
{{- if .Values.orchestrator.internal.enabled -}}
{{- if not (and (kindIs "float64" .Values.orchestrator.internal.port) (gt (int .Values.orchestrator.internal.port) 1024) (lt (int .Values.orchestrator.internal.port) 65536)) -}}
{{- fail (printf "orchestrator.internal.port must be a number between 1025 and 65535, got %v" .Values.orchestrator.internal.port) -}}
{{- end -}}
{{- if eq (int .Values.orchestrator.internal.port) 8080 -}}
{{- fail "orchestrator.internal.port must differ from 8080, the public listener" -}}
{{- end -}}
{{- if not (and (kindIs "string" .Values.orchestrator.internal.tokenProperty) .Values.orchestrator.internal.tokenProperty) -}}
{{- fail "orchestrator.internal.tokenProperty is required when the run routes are on: the AWS property of the orchestrator's own token" -}}
{{- end -}}
{{- if not (kindIs "map" .Values.orchestrator.internal.agents) -}}
{{- fail "orchestrator.internal.agents must map an agent id to the AWS property of its token" -}}
{{- end -}}
{{- $seen := list (toString .Values.orchestrator.internal.tokenProperty) -}}
{{- range $agent, $property := .Values.orchestrator.internal.agents -}}
{{- if not (regexMatch "^[a-z0-9][a-z0-9-]{0,62}$" (toString $agent)) -}}
{{- fail (printf "orchestrator.internal.agents has the key %q, which is not an agent id" (toString $agent)) -}}
{{- end -}}
{{- if not (and (kindIs "string" $property) $property) -}}
{{- fail (printf "orchestrator.internal.agents.%s must be the AWS property of the agent's token" (toString $agent)) -}}
{{- end -}}
{{- if has (toString $property) $seen -}}
{{- fail (printf "orchestrator.internal.agents.%s names a token another caller of the run routes already has: each caller has its own" (toString $agent)) -}}
{{- end -}}
{{- $seen = append $seen (toString $property) -}}
{{- end -}}
{{- /* The operator's meter (ADR 0108): answered the person's `sub`, so only a deployment that reads `sub` may run it. */ -}}
{{- if not (kindIs "bool" .Values.orchestrator.internal.meter.enabled) -}}
{{- fail (printf "orchestrator.internal.meter.enabled must be true or false, got %v" .Values.orchestrator.internal.meter.enabled) -}}
{{- end -}}
{{- if .Values.orchestrator.internal.meter.enabled -}}
{{- if ne (toString .Values.auth.userClaim) "sub" -}}
{{- fail (printf "orchestrator.internal.meter.enabled needs auth.userClaim: sub, got %q: the meter is answered the identity provider's sub, never an e-mail address (ADR 0108)" (toString .Values.auth.userClaim)) -}}
{{- end -}}
{{- if not (and (kindIs "string" .Values.orchestrator.internal.meter.tokenProperty) .Values.orchestrator.internal.meter.tokenProperty) -}}
{{- fail "orchestrator.internal.meter.tokenProperty is required when the meter may ask: the AWS property of its token" -}}
{{- end -}}
{{- if has (toString .Values.orchestrator.internal.meter.tokenProperty) $seen -}}
{{- fail "orchestrator.internal.meter.tokenProperty names a token another caller of the run routes already has: each caller has its own" -}}
{{- end -}}
{{- if not (regexMatch "^[a-z0-9]([a-z0-9-]*[a-z0-9])?$" (toString .Values.orchestrator.internal.meter.namespace)) -}}
{{- fail "orchestrator.internal.meter.namespace is required when the meter may reach the run routes, and is a namespace name" -}}
{{- end -}}
{{- if not (kindIs "map" .Values.orchestrator.internal.meter.matchLabels) -}}
{{- fail "orchestrator.internal.meter.matchLabels must be a map of labels" -}}
{{- end -}}
{{- if not .Values.orchestrator.internal.meter.matchLabels -}}
{{- fail "orchestrator.internal.meter.matchLabels is required when the meter may reach the run routes: an empty selector admits every pod of the namespace" -}}
{{- end -}}
{{- end -}}
{{- if .Values.orchestrator.internal.injector.enabled -}}
{{- if ne (toString .Values.auth.userClaim) "sub" -}}
{{- fail (printf "orchestrator.internal.injector.enabled needs auth.userClaim: sub, got %q: the lease names the person's sub as the account, and an e-mail address is refused (422 account_not_opaque) on every call (ADR 0108)" (toString .Values.auth.userClaim)) -}}
{{- end -}}
{{- if not (regexMatch "^[a-z0-9]([a-z0-9-]*[a-z0-9])?$" (toString .Values.orchestrator.internal.injector.namespace)) -}}
{{- fail "orchestrator.internal.injector.namespace is required when the injector may reach the run routes, and is a namespace name" -}}
{{- end -}}
{{- if not (kindIs "map" .Values.orchestrator.internal.injector.matchLabels) -}}
{{- fail "orchestrator.internal.injector.matchLabels must be a map of labels" -}}
{{- end -}}
{{- if not .Values.orchestrator.internal.injector.matchLabels -}}
{{- fail "orchestrator.internal.injector.matchLabels is required when the injector may reach the run routes: an empty selector admits every pod of the namespace" -}}
{{- end -}}
{{- end -}}
{{- else if .Values.orchestrator.internal.injector.enabled -}}
{{- fail "orchestrator.internal.injector.enabled needs orchestrator.internal.enabled" -}}
{{- else if .Values.orchestrator.internal.meter.enabled -}}
{{- fail "orchestrator.internal.meter.enabled needs orchestrator.internal.enabled" -}}
{{- end -}}
{{- /* The deployment's own values: no defaults, so a forgotten one is an error. */ -}}
{{- if not .Values.host -}}
{{- fail "host is required: the public hostname, no scheme (for example agentic.servers.segning.pro)" -}}
{{- end -}}
{{- if not (regexMatch "^[a-z0-9]([a-z0-9-]*[a-z0-9])?(\\.[a-z0-9]([a-z0-9-]*[a-z0-9])?)+$" (toString .Values.host)) -}}
{{- fail (printf "host must be a lower-case DNS name with no scheme, port or path, got %q" (toString .Values.host)) -}}
{{- end -}}
{{- /* Android App Links and iOS Universal Links (ADR 0047). These files bind a public hostname to the production app, so a
missing identity must fail the render rather than silently serve a link another app could claim. */ -}}
{{- if not (kindIs "bool" .Values.mobileAppLinks.enabled) -}}
{{- fail (printf "mobileAppLinks.enabled must be true or false, got %v" .Values.mobileAppLinks.enabled) -}}
{{- end -}}
{{- if .Values.mobileAppLinks.enabled -}}
{{- if not (kindIs "slice" .Values.mobileAppLinks.android.sha256CertFingerprints) -}}
{{- fail "mobileAppLinks.android.sha256CertFingerprints must be a non-empty list of SHA-256 certificate fingerprints" -}}
{{- end -}}
{{- if not .Values.mobileAppLinks.android.sha256CertFingerprints -}}
{{- fail "mobileAppLinks.enabled needs at least one Android release certificate fingerprint" -}}
{{- end -}}
{{- range .Values.mobileAppLinks.android.sha256CertFingerprints -}}
{{- if or (not (kindIs "string" .)) (not (regexMatch "^[A-F0-9]{2}(:[A-F0-9]{2}){31}$" .)) -}}
{{- fail (printf "mobileAppLinks.android.sha256CertFingerprints: %v must be 32 upper-case hexadecimal bytes separated by colons" .) -}}
{{- end -}}
{{- end -}}
{{- if or (not (kindIs "string" .Values.mobileAppLinks.ios.appId)) (not (regexMatch "^[A-Z0-9]{10}\\.com\\.vymalo\\.agentic$" .Values.mobileAppLinks.ios.appId)) -}}
{{- fail "mobileAppLinks.ios.appId must be the ten-character Apple Team ID followed by .com.vymalo.agentic" -}}
{{- end -}}
{{- if not .Values.auth.browser.enabled -}}
{{- fail "mobileAppLinks.enabled needs auth.browser.enabled: mobile apps send DPoP-bound tokens" -}}
{{- end -}}
{{- if not (has "http://tauri.localhost" .Values.orchestrator.cors.allowedOrigins) -}}
{{- fail "mobileAppLinks.enabled needs http://tauri.localhost in orchestrator.cors.allowedOrigins for Android" -}}
{{- end -}}
{{- if not (has "tauri://localhost" .Values.orchestrator.cors.allowedOrigins) -}}
{{- fail "mobileAppLinks.enabled needs tauri://localhost in orchestrator.cors.allowedOrigins for iOS" -}}
{{- end -}}
{{- end -}}
{{- if not .Values.auth.issuer -}}
{{- fail "auth.issuer is required: the OpenID Connect issuer of the realm, for example https://auth.verif.fyi/realms/vymalo" -}}
{{- end -}}
{{- if not (hasPrefix "https://" (toString .Values.auth.issuer)) -}}
{{- fail "auth.issuer must be https: the orchestrator runs in production and refuses a plain http issuer (ADR 0033)" -}}
{{- end -}}
{{- if hasSuffix "/" (toString .Values.auth.issuer) -}}
{{- fail "auth.issuer must not end with a slash: it is compared with `iss` exactly" -}}
{{- end -}}
{{- /* The keys that decide who is calling: https, or plain http to a cluster-local name (the orchestrator's own rule in production, docs/api/config.md). */ -}}
{{- if .Values.auth.jwksUrl -}}
{{- if not (kindIs "string" .Values.auth.jwksUrl) -}}
{{- fail "auth.jwksUrl must be a string" -}}
{{- end -}}
{{- if not (or (hasPrefix "https://" .Values.auth.jwksUrl) (regexMatch "^http://[a-z0-9-]+(\\.[a-z0-9-]+)+\\.svc(\\.cluster\\.local)?(:[0-9]{1,5})?(/[^?#@\\s]*)?$" .Values.auth.jwksUrl)) -}}
{{- fail "auth.jwksUrl must be https, or http to a cluster-local name (<service>.<namespace>.svc or .svc.cluster.local): the orchestrator runs in production and refuses any other plain http address for the issuer's keys" -}}
{{- end -}}
{{- end -}}
{{- if not .Values.auth.clientId -}}
{{- fail "auth.clientId is required: the Keycloak client of oauth2-proxy" -}}
{{- end -}}
{{- /* Calls from the apps (ADR 0047): exact origins, never a wildcard, and only with tokens in the browser (the apps send DPoP). */ -}}
{{- if not (kindIs "slice" .Values.orchestrator.cors.allowedOrigins) -}}
{{- fail "orchestrator.cors.allowedOrigins must be a list of origins" -}}
{{- end -}}
{{- range .Values.orchestrator.cors.allowedOrigins -}}
{{- if or (not (kindIs "string" .)) (not (regexMatch "^[a-z][a-z0-9+.-]*://[a-z0-9.-]+(:[0-9]{1,5})?$" .)) -}}
{{- fail (printf "orchestrator.cors.allowedOrigins: %v is not one exact origin (scheme://host[:port], lower case, no path, no trailing slash, never *)" .) -}}
{{- end -}}
{{- /* What the orchestrator refuses in production (exit 78): http:// off this machine, and a default port a browser never sends. */ -}}
{{- if and (hasPrefix "http://" .) (not (regexMatch "^http://(localhost|127\\.[0-9]{1,3}\\.[0-9]{1,3}\\.[0-9]{1,3}|[a-z0-9.-]+\\.localhost)(:[0-9]{1,5})?$" .)) -}}
{{- fail (printf "orchestrator.cors.allowedOrigins: %v is http:// off this machine; the orchestrator runs in production and takes http:// only for localhost, a loopback address or a name under .localhost (http://tauri.localhost)" .) -}}
{{- end -}}
{{- if or (regexMatch "^http://[^/]+:80$" .) (regexMatch "^https://[^/]+:443$" .) -}}
{{- fail (printf "orchestrator.cors.allowedOrigins: %v names its scheme's default port, which a browser leaves out of Origin: write it without the port" .) -}}
{{- end -}}
{{- end -}}
{{- if and .Values.orchestrator.cors.allowedOrigins (not .Values.auth.browser.enabled) -}}
{{- fail "orchestrator.cors.allowedOrigins needs auth.browser.enabled: the apps call the API with DPoP-bound tokens, which the orchestrator verifies only in browser mode" -}}
{{- end -}}
{{- /* Tokens in the browser (ADR 0054): a real boolean (the string false would be on), and what the web needs to sign in. */ -}}
{{- if not (kindIs "bool" .Values.auth.browser.enabled) -}}
{{- fail (printf "auth.browser.enabled must be true or false, got %v" .Values.auth.browser.enabled) -}}
{{- end -}}
{{- if .Values.auth.browser.enabled -}}
{{- if not .Values.auth.issuer -}}
{{- fail "auth.browser.enabled needs auth.issuer: the web signs in at it and its content security policy names its origin" -}}
{{- end -}}
{{- /* The issuer's origin goes into the web's policy header as it is (WEB_CSP_CONNECT_SRC, web/Caddyfile): one origin, nothing else. */ -}}
{{- if not (regexMatch "^https://[a-z0-9.-]+(:[0-9]{1,5})?$" (include "agentic.issuerOrigin" .)) -}}
{{- fail (printf "auth.issuer's origin %q goes into the web's content security policy (WEB_CSP_CONNECT_SRC): it must be https://host[:port], lower case, with no ;, quote or space" (include "agentic.issuerOrigin" .)) -}}
{{- end -}}
{{- if not .Values.auth.browser.clientId -}}
{{- fail "auth.browser.enabled needs auth.browser.clientId: the public Keycloak client of the web (another-agentic-web)" -}}
{{- end -}}
{{- if or (not (kindIs "string" .Values.auth.browser.scope)) (not (regexMatch "^[A-Za-z0-9_.:/-]+( [A-Za-z0-9_.:/-]+)*$" .Values.auth.browser.scope)) (not (has "openid" (splitList " " .Values.auth.browser.scope))) -}}
{{- fail "auth.browser.scope must be space-separated scope names that include openid, for example: openid email profile offline_access" -}}
{{- end -}}
{{- end -}}
{{- if not .Values.auth.rolesClaim -}}
{{- fail "auth.rolesClaim is required: without roles nobody has any permission" -}}
{{- end -}}
{{- /* Roles: nobody reads or acts on another person's thread (the in-review ADR 0039). */ -}}
{{- if not .Values.auth.roles -}}
{{- fail "auth.roles must name at least one role" -}}
{{- end -}}
{{- range $name, $role := .Values.auth.roles -}}
{{- $scope := $role.scope | default "own" -}}
{{- $any := false -}}
{{- if kindIs "string" $scope -}}
{{- if eq $scope "any" -}}{{- $any = true -}}{{- end -}}
{{- else -}}
{{- if or (eq (toString (get $scope "read")) "any") (eq (toString (get $scope "write")) "any") -}}{{- $any = true -}}{{- end -}}
{{- end -}}
{{- if $any -}}
{{- fail (printf "auth.roles.%s: a scope of `any` is refused: nobody reads or acts on another person's thread (ADR 0039); share it instead" $name) -}}
{{- end -}}
{{- end -}}
{{- /* Sharing: a closed set of modes, the roles it names exist, and a key that would do nothing is refused (as the orchestrator does). */ -}}
{{- if not (has (toString .Values.sharing.mode) (list "disabled" "internal" "public")) -}}
{{- fail (printf "sharing.mode must be disabled, internal or public, got %q" (toString .Values.sharing.mode)) -}}
{{- end -}}
{{- if include "agentic.sharing" . -}}
{{- if not .Values.sharing.roles -}}
{{- fail "sharing.roles must name at least one role of auth.roles: with none, nobody holds thread.share and nobody could make a link" -}}
{{- end -}}
{{- range $name := .Values.sharing.roles -}}
{{- if not (hasKey $.Values.auth.roles (toString $name)) -}}
{{- fail (printf "sharing.roles: %q is not a role of auth.roles" (toString $name)) -}}
{{- end -}}
{{- end -}}
{{- if and .Values.externalSecrets.enabled (not .Values.externalSecrets.properties.sharingSecret) -}}
{{- fail "sharing.mode needs externalSecrets.properties.sharingSecret: the property of the AWS secret that holds the HMAC key of the share links (sharing_secret)" -}}
{{- end -}}
{{- end -}}
{{- if and (not (include "agentic.sharing.public" .)) (or .Values.sharing.public.stepIo .Values.sharing.public.files) -}}
{{- fail "sharing.public.stepIo and sharing.public.files only apply with sharing.mode public (the orchestrator refuses a key that does nothing)" -}}
{{- end -}}
{{- /* The limit per client address at the Ingress (issue #284): a closed boolean, an Ingress to name the middleware on, and numbers Traefik would take
       but that mean nothing here (0 is "no limit" to Traefik, which would leave the key on and the limit off). The numbers are checked whether or not the
       limit is on, so a wrong one is found when it is written and not the day it is turned on. */ -}}
{{- $rl := .Values.ingress.rateLimit -}}
{{- if not (kindIs "bool" $rl.enabled) -}}
{{- fail (printf "ingress.rateLimit.enabled must be true or false, got %v" $rl.enabled) -}}
{{- end -}}
{{- include "agentic.checkWhole" (dict "name" "ingress.rateLimit.average" "value" $rl.average "min" 1 "max" 1000000) -}}
{{- include "agentic.checkWhole" (dict "name" "ingress.rateLimit.burst" "value" $rl.burst "min" 1 "max" 1000000) -}}
{{- include "agentic.checkWhole" (dict "name" "ingress.rateLimit.sourceDepth" "value" $rl.sourceDepth "min" 0 "max" 5) -}}
{{- if or (not (kindIs "string" $rl.period)) (not (regexMatch "^[0-9]+(ms|s|m|h)$" $rl.period)) (regexMatch "^0+[a-z]+$" $rl.period) -}}
{{- fail (printf "ingress.rateLimit.period must be a whole number above zero and a unit (ms, s, m or h), for example 1s, 500ms or 1m, got %v" $rl.period) -}}
{{- end -}}
{{- if and $rl.enabled (not .Values.ingress.enabled) -}}
{{- fail "ingress.rateLimit.enabled needs ingress.enabled: the limit is a middleware named on the chart's own Ingress, and without the Ingress nothing would use it" -}}
{{- end -}}
{{- $mwKey := "traefik.ingress.kubernetes.io/router.middlewares" -}}
{{- if and $rl.enabled (hasKey (default dict .Values.ingress.annotations) $mwKey) (not (kindIs "string" (get .Values.ingress.annotations $mwKey))) -}}
{{- fail (printf "ingress.annotations: %s must be a string, a comma-separated list of <namespace>-<name>@kubernetescrd, got %s" $mwKey (kindOf (get .Values.ingress.annotations $mwKey))) -}}
{{- end -}}
{{- /* The keys of the stored secrets (ADR 0046, slice 3): a closed boolean, and when on a list of keys that the orchestrator would accept, each from a property of
       its own (a key read twice is a rotation that rotates nothing), with a current key that is one of them. The orchestrator checks the same, but at the first sync. */ -}}
{{- $us := .Values.orchestrator.userSecrets -}}
{{- if not (kindIs "bool" $us.enabled) -}}
{{- fail (printf "orchestrator.userSecrets.enabled must be true or false, got %q of type %s" (toString $us.enabled) (kindOf $us.enabled)) -}}
{{- end -}}
{{- if $us.enabled -}}
{{- if not (kindIs "slice" $us.keys) -}}
{{- fail "orchestrator.userSecrets.keys must be a list of { id, property }" -}}
{{- end -}}
{{- if not $us.keys -}}
{{- fail "orchestrator.userSecrets.keys must list at least one key: with none the orchestrator cannot seal a secret" -}}
{{- end -}}
{{- if gt (len $us.keys) 16 -}}
{{- fail "orchestrator.userSecrets.keys lists more than 16 keys: remove the ones whose secrets have been re-sealed (README.md, \"The key of the stored secrets\")" -}}
{{- end -}}
{{- $ids := list -}}
{{- $properties := list -}}
{{- range $i, $k := $us.keys -}}
{{- $id := toString (get $k "id") -}}
{{- if not (regexMatch "^[A-Za-z0-9._-]{1,64}$" $id) -}}
{{- fail (printf "orchestrator.userSecrets.keys[%d].id must be 1 to 64 characters of A-Z a-z 0-9 . _ -, got %q" $i $id) -}}
{{- end -}}
{{- if has $id $ids -}}
{{- fail (printf "orchestrator.userSecrets.keys[%d].id %q is used twice" $i $id) -}}
{{- end -}}
{{- $ids = append $ids $id -}}
{{- if and $.Values.externalSecrets.enabled (not (get $k "property")) -}}
{{- fail (printf "orchestrator.userSecrets.keys[%d].property must name the property of the AWS secret that holds the key %q (openssl rand -hex 32)" $i $id) -}}
{{- end -}}
{{- if get $k "property" -}}
{{- if has (toString (get $k "property")) $properties -}}
{{- fail (printf "orchestrator.userSecrets.keys[%d].property %q is read by another key: two ids for one key rotate nothing" $i (get $k "property")) -}}
{{- end -}}
{{- $properties = append $properties (toString (get $k "property")) -}}
{{- end -}}
{{- end -}}
{{- if not (has (toString $us.current) $ids) -}}
{{- fail (printf "orchestrator.userSecrets.current %q is not the id of one of orchestrator.userSecrets.keys (%s)" (toString $us.current) (join ", " $ids)) -}}
{{- end -}}
{{- end -}}
{{- /* Surfaces: the edge routes agui and the resource API; thread-tools is in-cluster. */ -}}
{{- range .Values.orchestrator.surfaces -}}
{{- if not (has . (list "agui" "thread-tools")) -}}
{{- fail (printf "orchestrator.surfaces: %q is not served by this chart: mcp and the webhooks need keys and routes of the edge it does not have yet (ADR 0041)" .) -}}
{{- end -}}
{{- end -}}
{{- if not (has "agui" .Values.orchestrator.surfaces) -}}
{{- fail "orchestrator.surfaces must include agui: it is what the web speaks" -}}
{{- end -}}
{{- /* The history read (ADR 0059): a switch, and counts the orchestrator would refuse at startup (exit 78) if they were out of range. */ -}}
{{- $history := .Values.orchestrator.history -}}
{{- if not (kindIs "bool" $history.windowed) -}}
{{- fail (printf "orchestrator.history.windowed must be true or false, got %v" $history.windowed) -}}
{{- end -}}
{{- range $key, $range := dict "initialTurns" (list 1 100) "pageTurns" (list 1 100) "maxTurns" (list 1 1000) "maxPageBytes" (list 65536 67108864) -}}
{{- /* `index`, not `get`: a key Helm dropped (a null in the values, which some Helm versions drop from the defaults too) is nil, where `get` says "" */ -}}
{{- $value := index $history $key -}}
{{- if not (kindIs "invalid" $value) -}}
{{- if or (not (or (kindIs "float64" $value) (kindIs "int64" $value) (kindIs "int" $value))) (lt (float64 $value) (float64 (index $range 0))) (gt (float64 $value) (float64 (index $range 1))) (ne (float64 (int64 $value)) (float64 $value)) -}}
{{- fail (printf "orchestrator.history.%s is an integer from %v to %v, or null (the orchestrator's default)" $key (index $range 0) (index $range 1)) -}}
{{- end -}}
{{- end -}}
{{- end -}}
{{- /* The orchestrator's pool and statement bound (docs/api/config.md, "The pool"): whole numbers in the ranges the orchestrator itself enforces at start (exit 78), or null. */ -}}
{{- $odb := .Values.orchestrator.database | default dict -}}
{{- $opool := $odb.pool | default dict -}}
{{- range $key, $range := dict "maxConnections" (list 2 1000) "minConnections" (list 0 1000) "acquireTimeoutMs" (list 1 3600000) "idleTimeoutMs" (list 0 86400000) "maxLifetimeMs" (list 0 604800000) -}}
{{- $value := index $opool $key -}}
{{- if not (kindIs "invalid" $value) -}}
{{- if or (not (or (kindIs "float64" $value) (kindIs "int64" $value) (kindIs "int" $value))) (lt (float64 $value) (float64 (index $range 0))) (gt (float64 $value) (float64 (index $range 1))) (ne (float64 (int64 $value)) (float64 $value)) -}}
{{- fail (printf "orchestrator.database.pool.%s is a whole number from %v to %v, or null (the orchestrator's default)" $key (index $range 0) (index $range 1)) -}}
{{- end -}}
{{- end -}}
{{- end -}}
{{- $stmt := index $odb "statementTimeoutMs" -}}
{{- if not (kindIs "invalid" $stmt) -}}
{{- if or (not (or (kindIs "float64" $stmt) (kindIs "int64" $stmt) (kindIs "int" $stmt))) (lt (float64 $stmt) 0.0) (gt (float64 $stmt) 3600000.0) (ne (float64 (int64 $stmt)) (float64 $stmt)) -}}
{{- fail (printf "orchestrator.database.statementTimeoutMs is a whole number from 0 to 3600000, or null (the orchestrator's default), got %v" $stmt) -}}
{{- end -}}
{{- end -}}
{{- if not (kindIs "invalid" (index $opool "minConnections")) -}}
{{- $poolMax := 10.0 -}}
{{- if not (kindIs "invalid" (index $opool "maxConnections")) -}}{{- $poolMax = float64 (index $opool "maxConnections") -}}{{- end -}}
{{- if gt (float64 (index $opool "minConnections")) $poolMax -}}
{{- fail (printf "orchestrator.database.pool.minConnections (%v) must be at most the pool size, orchestrator.database.pool.maxConnections (%v; 10 when null)" (index $opool "minConnections") $poolMax) -}}
{{- end -}}
{{- end -}}
{{- $largest := 100.0 -}}
{{- if not (kindIs "invalid" $history.maxTurns) -}}
{{- $largest = float64 $history.maxTurns -}}
{{- end -}}
{{- range $key := list "initialTurns" "pageTurns" -}}
{{- $value := index $history $key -}}
{{- if and (not (kindIs "invalid" $value)) (gt (float64 $value) $largest) -}}
{{- fail (printf "orchestrator.history.%s is above orchestrator.history.maxTurns (default 100): the server would refuse the page the web asks for" $key) -}}
{{- end -}}
{{- end -}}
{{- /* The interface languages the deployment offers (ADR 0085, card ANR-957): each a BCP 47 tag, at most 32, none twice
       (case-insensitively). Empty is the orchestrator's own default, so nothing is written then. */ -}}
{{- $languages := .Values.orchestrator.languages -}}
{{- if not (kindIs "slice" $languages) -}}
{{- fail (printf "orchestrator.languages must be a list of BCP 47 tags, got %s" (kindOf $languages)) -}}
{{- end -}}
{{- if gt (len $languages) 32 -}}
{{- fail (printf "orchestrator.languages has %d entries: at most 32" (len $languages)) -}}
{{- end -}}
{{- $seen := list -}}
{{- range $language := $languages -}}
{{- if not (kindIs "string" $language) -}}
{{- fail (printf "orchestrator.languages entries must be strings, got %s" (kindOf $language)) -}}
{{- end -}}
{{- if or (gt (len $language) 35) (not (regexMatch "^[A-Za-z]{2,8}(-[A-Za-z]{4})?(-([A-Za-z]{2}|[0-9]{3}))?$" $language)) -}}
{{- fail (printf "orchestrator.languages entry %q is not a language tag an interface offers (a language, an optional script of 4 letters and an optional region of 2 letters or 3 digits, at most 35 bytes)" $language) -}}
{{- end -}}
{{- $folded := lower $language -}}
{{- if has $folded $seen -}}
{{- fail (printf "orchestrator.languages names %q twice (subtags are case-insensitive)" $language) -}}
{{- end -}}
{{- $seen = append $seen $folded -}}
{{- end -}}
{{- /* The model. */ -}}
{{- if and .Values.model.baseUrl (not (regexMatch "^https?://[^/]" (toString .Values.model.baseUrl))) -}}
{{- fail "model.baseUrl must be an http(s) URL" -}}
{{- end -}}
{{- /* The address from the AWS secret: a real boolean (`--set model.baseUrlFromSecret=false` is one; the string "false" would be on), never beside a written address, and with the name of its property. */ -}}
{{- if not (kindIs "bool" .Values.model.baseUrlFromSecret) -}}
{{- fail (printf "model.baseUrlFromSecret must be true or false, got %v" .Values.model.baseUrlFromSecret) -}}
{{- end -}}
{{- if and .Values.model.baseUrlFromSecret .Values.model.baseUrl -}}
{{- fail "model.baseUrl and model.baseUrlFromSecret are both set: the address is written in the values or kept in the AWS secret, not both" -}}
{{- end -}}
{{- /* The property is only read by the ExternalSecrets: with `externalSecrets.enabled: false` the Secrets are the deployment's own. */ -}}
{{- if and .Values.model.baseUrlFromSecret .Values.externalSecrets.enabled (not .Values.externalSecrets.properties.modelBaseUrl) -}}
{{- fail "model.baseUrlFromSecret needs externalSecrets.properties.modelBaseUrl: the property of the AWS secret that holds the address (model_base_url)" -}}
{{- end -}}
{{- if and (or .Values.orchestrator.tasks.title.model .Values.orchestrator.tasks.description.model) (not (include "agentic.hasModel" .)) -}}
{{- fail "orchestrator.tasks.title.model or description.model is set but model.baseUrl is empty: a task needs an endpoint" -}}
{{- end -}}
{{- if .Values.chat.enabled -}}
{{- if not (include "agentic.hasModel" .) -}}
{{- fail "chat.enabled needs model.baseUrl (or model.baseUrlFromSecret): the chat agent talks to a model" -}}
{{- end -}}
{{- if not .Values.chat.model -}}
{{- fail "chat.enabled needs chat.model: the model's name at model.baseUrl" -}}
{{- end -}}
{{- end -}}
{{- $window := .Values.chat.contextWindow -}}
{{- if not (kindIs "invalid" $window) -}}
{{- if not (or (kindIs "float64" $window) (kindIs "int64" $window) (kindIs "int" $window)) -}}
{{- fail "chat.contextWindow is a number of tokens (an integer from 1 to 9007199254740991), or null" -}}
{{- end -}}
{{- if or (lt (float64 $window) 1.0) (gt (float64 $window) 9007199254740991.0) (ne (float64 (int64 $window)) (float64 $window)) -}}
{{- fail "chat.contextWindow is a number of tokens (an integer from 1 to 9007199254740991), or null" -}}
{{- end -}}
{{- end -}}
{{- /* The agents. */ -}}
{{- if not .Values.agents -}}
{{- fail "agents must list at least one agent" -}}
{{- end -}}
{{- $ids := dict -}}
{{- range $i, $a := .Values.agents -}}
{{- if not $a.id -}}{{- fail (printf "agents[%d].id is required" $i) -}}{{- end -}}
{{- if not $a.name -}}{{- fail (printf "agents[%d] (%s): name is required" $i $a.id) -}}{{- end -}}
{{- if hasKey $ids $a.id -}}{{- fail (printf "agents: the id %q is listed twice" $a.id) -}}{{- end -}}
{{- $_ := set $ids $a.id true -}}
{{- if not (tpl (toString ($a.cardUrl | default "")) $) -}}{{- fail (printf "agents[%d] (%s): cardUrl is required" $i $a.id) -}}{{- end -}}
{{- if $a.tokenEnv -}}
{{- if not (hasKey $.Values.externalSecrets.agentTokens $a.tokenEnv) -}}
{{- fail (printf "agents[%d] (%s): tokenEnv %s has no property in externalSecrets.agentTokens" $i $a.id $a.tokenEnv) -}}
{{- end -}}
{{- end -}}
{{- end -}}
{{- /* Aliases (ADR 0049): other names of an agent. Not an id, not another agent's alias, as the orchestrator refuses at startup. */ -}}
{{- $names := deepCopy $ids -}}
{{- range $i, $a := .Values.agents -}}
{{- range $alias := ($a.aliases | default list) -}}
{{- if eq (toString $alias) $a.id -}}{{- fail (printf "agents[%d] (%s): the alias %q is the agent's own id" $i $a.id (toString $alias)) -}}{{- end -}}
{{- if hasKey $names (toString $alias) -}}{{- fail (printf "agents[%d] (%s): the alias %q is already an id or an alias of another agent" $i $a.id (toString $alias)) -}}{{- end -}}
{{- $_ := set $names (toString $alias) true -}}
{{- end -}}
{{- end -}}
{{- if and .Values.chat.enabled (not (hasKey $ids "chat")) -}}
{{- fail "chat.enabled is true but agents lists no agent with the id chat: the orchestrator would never call it" -}}
{{- end -}}
{{- if and .Values.chat.enabled (not (hasKey .Values.externalSecrets.agentTokens .Values.chat.tokenEnv)) -}}
{{- fail (printf "chat.tokenEnv %s has no property in externalSecrets.agentTokens" .Values.chat.tokenEnv) -}}
{{- end -}}
{{- /* The browser agent (ADR 0057). */ -}}
{{- if not (kindIs "bool" .Values.browser.enabled) -}}
{{- fail (printf "browser.enabled must be true or false, got %v" .Values.browser.enabled) -}}
{{- end -}}
{{- if not (kindIs "bool" .Values.browser.chatSubagent) -}}
{{- fail (printf "browser.chatSubagent must be true or false, got %v" .Values.browser.chatSubagent) -}}
{{- end -}}
{{- /* The chat's remote sub-agent (ADR 0057, amended 2026-10-09): the browser's Service, the chat that calls it and the bearer the call
       carries, or nothing. Without one of them the chat would call no Service, nobody would call, or the chat would stop at startup
       (adam-agent refuses an `auth: bearer:VAR` whose variable is empty, exit 78). */ -}}
{{- if .Values.browser.chatSubagent -}}
{{- if not .Values.browser.enabled -}}
{{- fail "browser.chatSubagent needs browser.enabled: the chat's sub-agent `browser` calls the browser agent's Service" -}}
{{- end -}}
{{- if not .Values.chat.enabled -}}
{{- fail "browser.chatSubagent needs chat.enabled: it is a sub-agent of the chat agent" -}}
{{- end -}}
{{- if not (get .Values.externalSecrets.agentTokens (toString .Values.browser.tokenEnv)) -}}
{{- fail (printf "browser.chatSubagent needs the browser's bearer: externalSecrets.agentTokens.%s names the AWS property the chat sends it from" (toString .Values.browser.tokenEnv)) -}}
{{- end -}}
{{- end -}}
{{- if .Values.browser.enabled -}}
{{- if not (include "agentic.hasModel" .) -}}
{{- fail "browser.enabled needs model.baseUrl (or model.baseUrlFromSecret): the browser agent talks to a model" -}}
{{- end -}}
{{- if not (.Values.browser.model | default .Values.chat.model) -}}
{{- fail "browser.enabled needs browser.model (or chat.model): the model's name at model.baseUrl" -}}
{{- end -}}
{{- if ne (toString .Values.browser.replicas) "1" -}}
{{- fail (printf "browser.replicas must be 1, got %v: one browser per task, and adam-agent at the pinned revision moves a run between workers at every step, so a second replica would open another pod's browser in the middle of a task (ADR 0057)" .Values.browser.replicas) -}}
{{- end -}}
{{- if not (hasKey .Values.externalSecrets.agentTokens .Values.browser.tokenEnv) -}}
{{- fail (printf "browser.tokenEnv %s has no property in externalSecrets.agentTokens" .Values.browser.tokenEnv) -}}
{{- end -}}
{{- $p := .Values.browser.obscura.port -}}
{{- if or (not (or (kindIs "float64" $p) (kindIs "int64" $p) (kindIs "int" $p))) (lt (float64 $p) 1.0) (gt (float64 $p) 65535.0) (eq (int $p) 8080) -}}
{{- fail "browser.obscura.port is the loopback port of the browser's MCP server: a number from 1 to 65535, not 8080 (the agent's)" -}}
{{- end -}}
{{- $window := .Values.browser.contextWindow -}}
{{- if not (kindIs "invalid" $window) -}}
{{- if or (not (or (kindIs "float64" $window) (kindIs "int64" $window) (kindIs "int" $window))) (lt (float64 $window) 1.0) (gt (float64 $window) 9007199254740991.0) (ne (float64 (int64 $window)) (float64 $window)) -}}
{{- fail "browser.contextWindow is a number of tokens (an integer from 1 to 9007199254740991), or null" -}}
{{- end -}}
{{- end -}}
{{- end -}}
{{- /* The artifact store (ADR 0032): a directory on a volume, or an S3 bucket (AWS, another server, or the RustFS of this release). */ -}}
{{- if not (has (toString .Values.orchestrator.artifacts.store) (list "fs" "s3")) -}}
{{- fail (printf "orchestrator.artifacts.store must be fs or s3, got %q" (toString .Values.orchestrator.artifacts.store)) -}}
{{- end -}}
{{- /* Several orchestrator processes (role `all` each): claims are rows with leases, the wakeups are LISTEN/NOTIFY every process hears, the migrations take an advisory lock,
       and any process serves any stream, so the log needs nothing of the pod (docs/architecture.md, ADR 0001, ADR 0015). What is per process is refused or named in the README. */ -}}
{{- $reps := .Values.orchestrator.replicas -}}
{{- if or (not (or (kindIs "float64" $reps) (kindIs "int64" $reps) (kindIs "int" $reps))) (lt (float64 $reps) 1.0) (gt (float64 $reps) 10.0) (ne (float64 (int64 $reps)) (float64 $reps)) -}}
{{- fail (printf "orchestrator.replicas must be a whole number from 1 to 10, got %v" $reps) -}}
{{- end -}}
{{- if gt (int $reps) 1 -}}
{{- if ne (toString .Values.orchestrator.artifacts.store) "s3" -}}
{{- fail (printf "orchestrator.replicas %v needs orchestrator.artifacts.store: s3: the directory store is one ReadWriteOnce volume that a second pod cannot mount, and two writers on it are not a store (ADR 0032)" $reps) -}}
{{- end -}}
{{- if include "agentic.browser" . -}}
{{- fail (printf "orchestrator.replicas %v needs auth.browser.enabled: false: the orchestrator remembers the jti of a DPoP proof in the memory of its process, so several processes would accept a replayed proof once each (docs/api/config.md, DPoP)" $reps) -}}
{{- end -}}
{{- end -}}
{{- if not (kindIs "bool" .Values.rustfs.enabled) -}}
{{- fail (printf "rustfs.enabled must be true or false, got %v" .Values.rustfs.enabled) -}}
{{- end -}}
{{- /* The Job that moves the directory store's files into the bucket (ADR 0058, A5.4). Its flags first: the rules below read them. */ -}}
{{- $mig := .Values.orchestrator.artifacts.migrate -}}
{{- if not (kindIs "bool" $mig.enabled) -}}
{{- fail (printf "orchestrator.artifacts.migrate.enabled must be true or false, got %v" $mig.enabled) -}}
{{- end -}}
{{- if not (kindIs "bool" $mig.dryRun) -}}
{{- fail (printf "orchestrator.artifacts.migrate.dryRun must be true or false, got %v" $mig.dryRun) -}}
{{- end -}}
{{- if not (kindIs "bool" $mig.allowEmpty) -}}
{{- fail (printf "orchestrator.artifacts.migrate.allowEmpty must be true or false, got %v" $mig.allowEmpty) -}}
{{- end -}}
{{- if and $mig.enabled (not (include "agentic.artifactsS3" .)) (not .Values.rustfs.enabled) (not .Values.orchestrator.artifacts.s3.bucket) -}}
{{- fail "orchestrator.artifacts.migrate.enabled needs a bucket to copy into: orchestrator.artifacts.store: s3, or (while the store is still fs, which is the order of the steps) the S3 target: orchestrator.artifacts.s3.bucket with its endpoint and region and the AWS properties, or rustfs.enabled" -}}
{{- end -}}
{{- if and .Values.rustfs.enabled (not (include "agentic.artifactsS3" .)) (not $mig.enabled) -}}
{{- fail "rustfs.enabled is the store of orchestrator.artifacts.store s3 (or, while the store is still fs, the bucket the migration Job copies into, orchestrator.artifacts.migrate.enabled): otherwise nothing would use it" -}}
{{- end -}}
{{- /* The S3 settings are checked when the orchestrator uses them, and when only the migration Job does (the order of the steps: copy, then switch). */ -}}
{{- if or (include "agentic.artifactsS3" .) $mig.enabled -}}
{{- $s3 := .Values.orchestrator.artifacts.s3 -}}
{{- $bucket := include "agentic.artifactsS3.bucket" . -}}
{{- if not (regexMatch "^[a-z0-9][a-z0-9.-]{1,61}[a-z0-9]$" $bucket) -}}
{{- fail (printf "orchestrator.artifacts.s3.bucket must be a bucket name (3 to 63 of a-z, 0-9, - and ., a letter or a digit at both ends), got %q; with rustfs.enabled it may be empty (rustfs.bucket)" $bucket) -}}
{{- end -}}
{{- /* Without an endpoint the store addresses AWS S3 in virtual-hosted style (`<bucket>.s3.<region>.amazonaws.com`), where a dot in the
       name breaks the certificate's match; with an endpoint (another server, or RustFS) it is path style. */ -}}
{{- if and (contains "." $bucket) (not (include "agentic.artifactsS3.endpoint" .)) -}}
{{- fail (printf "orchestrator.artifacts.s3.bucket %q has a dot: without an endpoint the store reaches AWS S3 in virtual-hosted style, where a dotted name breaks TLS; name the bucket without dots, or set orchestrator.artifacts.s3.endpoint" $bucket) -}}
{{- end -}}
{{- if and .Values.rustfs.enabled $s3.endpoint -}}
{{- fail "orchestrator.artifacts.s3.endpoint must be empty with rustfs.enabled: the endpoint is the RustFS Service of this release" -}}
{{- end -}}
{{- if and $s3.endpoint (not (regexMatch "^https?://[^/@?#]+(/[^@?#]*)?$" (toString $s3.endpoint))) -}}
{{- fail "orchestrator.artifacts.s3.endpoint must be an http(s) URL with a host and no credentials, query or fragment" -}}
{{- end -}}
{{- if and $s3.prefix (or (not (regexMatch "^[A-Za-z0-9._/-]{1,128}$" (toString $s3.prefix))) (contains ".." (toString $s3.prefix))) -}}
{{- fail "orchestrator.artifacts.s3.prefix is at most 128 of A-Z, a-z, 0-9, ., _, - and /, with no .." -}}
{{- end -}}
{{- if not (regexMatch "^[a-z0-9-]+$" (toString $s3.region)) -}}
{{- fail "orchestrator.artifacts.s3.region must be a region name (us-east-1)" -}}
{{- end -}}
{{- $t := $s3.timeoutSecs -}}
{{- if or (not (or (kindIs "float64" $t) (kindIs "int64" $t) (kindIs "int" $t))) (lt (float64 $t) 1.0) (gt (float64 $t) 3600.0) -}}
{{- fail "orchestrator.artifacts.s3.timeoutSecs is a number of seconds from 1 to 3600" -}}
{{- end -}}
{{- end -}}
{{- /* Large files and the public files host (ADR 0058). What the orchestrator refuses at startup (exit 78: orch-config's rules.rs, `uploads`
       and `downloads`) is refused here instead, with the key. A setting of something that is off (an `upload` that is not `enabled`) is not read. */ -}}
{{- $art := .Values.orchestrator.artifacts -}}
{{- $s3on := include "agentic.artifactsS3" . -}}
{{- if not (kindIs "bool" .Values.rustfs.ingress.enabled) -}}
{{- fail (printf "rustfs.ingress.enabled must be true or false, got %v" .Values.rustfs.ingress.enabled) -}}
{{- end -}}
{{- if not (kindIs "bool" $art.upload.enabled) -}}
{{- fail (printf "orchestrator.artifacts.upload.enabled must be true or false, got %v" $art.upload.enabled) -}}
{{- end -}}
{{- if .Values.rustfs.ingress.enabled -}}
{{- $fh := .Values.rustfs.ingress -}}
{{- if not .Values.rustfs.enabled -}}
{{- fail "rustfs.ingress.enabled puts the public files host in front of the RustFS of this release: it needs rustfs.enabled" -}}
{{- end -}}
{{- if not $fh.host -}}
{{- fail "rustfs.ingress.host is required with rustfs.ingress.enabled: the public files host, a DNS name with no scheme (the deployment's own value, for example agentic-files.servers.segning.pro)" -}}
{{- end -}}
{{- if not (regexMatch "^[a-z0-9]([a-z0-9-]*[a-z0-9])?(\\.[a-z0-9]([a-z0-9-]*[a-z0-9])?)+$" (toString $fh.host)) -}}
{{- fail (printf "rustfs.ingress.host must be a lower-case DNS name with no scheme, port or path, got %q" (toString $fh.host)) -}}
{{- end -}}
{{- if gt (len (toString $fh.host)) 253 -}}
{{- fail (printf "rustfs.ingress.host is %d characters, at most 253 (a DNS name)" (len (toString $fh.host))) -}}
{{- end -}}
{{- range (splitList "." (toString $fh.host)) -}}
{{- if gt (len .) 63 -}}
{{- fail (printf "rustfs.ingress.host: the label %q is %d characters, at most 63 (a DNS label)" . (len .)) -}}
{{- end -}}
{{- end -}}
{{- if eq (toString $fh.host) (toString .Values.host) -}}
{{- fail "rustfs.ingress.host must not be the app's host: the files host routes the bucket and nothing else, the app's host the app" -}}
{{- end -}}
{{- if and .Values.networkPolicy.enabled (not .Values.networkPolicy.ingressControllerNamespace) -}}
{{- fail "rustfs.ingress.enabled with networkPolicy.enabled needs networkPolicy.ingressControllerNamespace, the namespace of the ingress controller (Traefik): without it the proxy admits any source on its port, and the proxy trusts the forwarding headers of the private ranges, so any pod could send them. (networkPolicy.enabled=false is the other way, and is the cluster's to guarantee.)" -}}
{{- end -}}
{{- if not (or $fh.clusterIssuer .Values.ingress.clusterIssuer) -}}
{{- fail "rustfs.ingress.enabled needs a cert-manager ClusterIssuer: rustfs.ingress.clusterIssuer, or ingress.clusterIssuer" -}}
{{- end -}}
{{- include "agentic.checkOrigins" (dict "name" "rustfs.ingress.corsOrigins" "origins" $fh.corsOrigins) -}}
{{- include "agentic.checkWhole" (dict "name" "rustfs.ingress.proxy.replicas" "value" $fh.proxy.replicas "min" 1 "max" 10) -}}
{{- end -}}
{{- /* The public endpoint: the host of every presigned URL. */ -}}
{{- $public := include "agentic.artifactsS3.publicEndpoint" . -}}
{{- if not (kindIs "string" $art.s3.publicEndpoint) -}}
{{- fail "orchestrator.artifacts.s3.publicEndpoint must be a string: an https URL, or empty" -}}
{{- end -}}
{{- if $art.s3.publicEndpoint -}}
{{- if not $s3on -}}
{{- fail "orchestrator.artifacts.s3.publicEndpoint needs orchestrator.artifacts.store: s3: the directory store presigns nothing" -}}
{{- end -}}
{{- if hasPrefix "http://" (lower $public) -}}
{{- fail "orchestrator.artifacts.s3.publicEndpoint must be https: the orchestrator runs in production, and a presigned URL is a credential for its minutes and the files travel on it (an http one is exit 78)" -}}
{{- end -}}
{{- if not (regexMatch "^https://[^/@?#[:space:]]+(/[^@?#[:space:]]*)?$" $public) -}}
{{- fail "orchestrator.artifacts.s3.publicEndpoint must be an https URL with a host and no credentials, query or fragment" -}}
{{- end -}}
{{- if and .Values.rustfs.ingress.enabled (ne $public (printf "https://%s" (include "agentic.filesHost.name" .))) -}}
{{- fail (printf "orchestrator.artifacts.s3.publicEndpoint is %q, and the files host is https://%s: leave it empty (it is then the files host), or name exactly that URL; the proxy routes only the bucket's path, and SigV4 signs the host" $public (include "agentic.filesHost.name" .)) -}}
{{- end -}}
{{- end -}}
{{- /* Downloads. */ -}}
{{- if not (has (toString $art.s3.downloads) (list "stream" "redirect")) -}}
{{- fail (printf "orchestrator.artifacts.s3.downloads must be stream or redirect, got %q" (toString $art.s3.downloads)) -}}
{{- end -}}
{{- if eq (toString $art.s3.downloads) "redirect" -}}
{{- if not $s3on -}}
{{- fail "orchestrator.artifacts.s3.downloads: redirect needs orchestrator.artifacts.store: s3: the directory store cannot presign a URL" -}}
{{- end -}}
{{- if not $public -}}
{{- fail "orchestrator.artifacts.s3.downloads: redirect needs a public endpoint, the host the browser is sent to: rustfs.ingress.enabled (the files host), or orchestrator.artifacts.s3.publicEndpoint" -}}
{{- end -}}
{{- end -}}
{{- if not (kindIs "invalid" $art.s3.presignTtlSecs) -}}
{{- if not $s3on -}}
{{- fail "orchestrator.artifacts.s3.presignTtlSecs needs orchestrator.artifacts.store: s3" -}}
{{- end -}}
{{- include "agentic.checkWhole" (dict "name" "orchestrator.artifacts.s3.presignTtlSecs" "value" $art.s3.presignTtlSecs "min" 30 "max" 3600) -}}
{{- end -}}
{{- /* Uploads. */ -}}
{{- $perJob := int64 104857600 -}}
{{- if not (kindIs "invalid" $art.maxPerJobBytes) -}}
{{- include "agentic.checkWhole" (dict "name" "orchestrator.artifacts.maxPerJobBytes" "value" $art.maxPerJobBytes "min" 1 "max" 4294967296) -}}
{{- $perJob = int64 $art.maxPerJobBytes -}}
{{- end -}}
{{- if $art.upload.enabled -}}
{{- if not $s3on -}}
{{- fail "orchestrator.artifacts.upload.enabled needs orchestrator.artifacts.store: s3: the directory store cannot presign a URL" -}}
{{- end -}}
{{- if not $public -}}
{{- fail "orchestrator.artifacts.upload.enabled needs a public endpoint, the host of the presigned URLs an agent reaches the bucket at: rustfs.ingress.enabled (the files host), or orchestrator.artifacts.s3.publicEndpoint" -}}
{{- end -}}
{{- if not (has "thread-tools" .Values.orchestrator.surfaces) -}}
{{- fail "orchestrator.artifacts.upload.enabled needs the thread-tools surface in orchestrator.surfaces: request_upload is a tool of its endpoint (ADR 0058)" -}}
{{- end -}}
{{- if kindIs "invalid" $art.upload.maxBytes -}}
{{- fail "orchestrator.artifacts.upload.enabled needs orchestrator.artifacts.upload.maxBytes: the most one uploaded file may be, in bytes" -}}
{{- end -}}
{{- include "agentic.checkWhole" (dict "name" "orchestrator.artifacts.upload.maxBytes" "value" $art.upload.maxBytes "min" 1 "max" 5368709120) -}}
{{- if gt (int64 $art.upload.maxBytes) $perJob -}}
{{- fail (printf "orchestrator.artifacts.upload.maxBytes is more than the most bytes a job keeps (artifacts.maxPerJobBytes, %d): a file larger than a job may keep could never be kept; raise orchestrator.artifacts.maxPerJobBytes (up to 4294967296) or lower maxBytes" $perJob) -}}
{{- end -}}
{{- if not (kindIs "invalid" $art.upload.ttlSecs) -}}
{{- include "agentic.checkWhole" (dict "name" "orchestrator.artifacts.upload.ttlSecs" "value" $art.upload.ttlSecs "min" 30 "max" 3600) -}}
{{- end -}}
{{- end -}}
{{- /* The migration Job's own limits (its flags and its target are checked with the artifact store above). */ -}}
{{- if $mig.enabled -}}
{{- include "agentic.checkWhole" (dict "name" "orchestrator.artifacts.migrate.activeDeadlineSeconds" "value" $mig.activeDeadlineSeconds "min" 60 "max" 86400) -}}
{{- end -}}
{{- /* Secrets. */ -}}
{{- if not .Values.externalSecrets.key -}}
{{- fail "externalSecrets.key is required: the AWS Secrets Manager secret that holds every value" -}}
{{- end -}}
{{- /* oauth2-proxy's session store: a closed set. `redis` needs the password's property (read by oauth2-proxy and by its Redis) and a Redis that
       cannot be told something else by a value. */ -}}
{{- if not (has (toString .Values.oauth2Proxy.sessionStore) (list "cookie" "redis")) -}}
{{- fail (printf "oauth2Proxy.sessionStore must be cookie or redis, got %q" (toString .Values.oauth2Proxy.sessionStore)) -}}
{{- end -}}
{{- if include "agentic.oauth2Redis" . -}}
{{- if and .Values.externalSecrets.enabled (not .Values.externalSecrets.properties.oauth2RedisPassword) -}}
{{- fail "oauth2Proxy.sessionStore redis needs externalSecrets.properties.oauth2RedisPassword: the property of the AWS secret that holds the Redis password (oauth2_redis_password); add it to the AWS secret before turning this on" -}}
{{- end -}}
{{- if not (kindIs "bool" .Values.oauth2Proxy.redis.persistence.enabled) -}}
{{- fail (printf "oauth2Proxy.redis.persistence.enabled must be true or false, got %v" .Values.oauth2Proxy.redis.persistence.enabled) -}}
{{- end -}}
{{- if not (regexMatch "^[1-9][0-9]*(kb|mb|gb)?$" (toString .Values.oauth2Proxy.redis.maxMemory)) -}}
{{- fail (printf "oauth2Proxy.redis.maxMemory must be a number of bytes or one with kb, mb or gb (for example 64mb), got %q" (toString .Values.oauth2Proxy.redis.maxMemory)) -}}
{{- end -}}
{{- end -}}
{{- /* Images: first-party by an explicit commit tag, or by a release version and its digest (the packaged chart of a
       release, ADR 0106: release-pin.sh sets both); third-party by tag and digest. Never latest, never a moving X.Y. */ -}}
{{- $firstParty := list "orchestrator" "web" -}}
{{- if .Values.webSearch.enabled -}}{{- $firstParty = append $firstParty "webSearch" -}}{{- end -}}
{{- range $c := $firstParty -}}
{{- $img := (get $.Values $c).image -}}
{{- if regexMatch "^[0-9]+\\.[0-9]+\\.[0-9]+$" (toString $img.tag) -}}
{{- if not (regexMatch "^sha256:[0-9a-f]{64}$" (toString $img.digest)) -}}
{{- fail (printf "%s.image.tag %q is a release version, which needs %s.image.digest (sha256:<64 hex digits>): a release is pinned by version and digest" $c (toString $img.tag) $c) -}}
{{- end -}}
{{- else if not (regexMatch "^sha-[0-9a-f]{7}$" (toString $img.tag)) -}}
{{- fail (printf "%s.image.tag must be sha-<7 hex digits> (the commit that built it) or a release version X.Y.Z with its digest, got %q" $c (toString $img.tag)) -}}
{{- end -}}
{{- end -}}
{{- $pinned := list (dict "n" "oauth2Proxy" "i" .Values.oauth2Proxy.image) (dict "n" "edge" "i" .Values.edge.image) -}}
{{- if or .Values.chat.enabled .Values.browser.enabled -}}{{- $pinned = append $pinned (dict "n" "chat" "i" .Values.chat.image) -}}{{- end -}}
{{- if .Values.browser.enabled -}}{{- $pinned = append $pinned (dict "n" "browser.obscura" "i" .Values.browser.obscura.image) -}}{{- end -}}
{{- if .Values.rustfs.enabled -}}{{- $pinned = append $pinned (dict "n" "rustfs" "i" .Values.rustfs.image) -}}{{- end -}}
{{- if include "agentic.oauth2Redis" . -}}{{- $pinned = append $pinned (dict "n" "oauth2Proxy.redis" "i" .Values.oauth2Proxy.redis.image) -}}{{- end -}}
{{- range $p := $pinned -}}
{{- if not (regexMatch "^sha256:[0-9a-f]{64}$" (toString $p.i.digest)) -}}
{{- fail (printf "%s.image.digest must be sha256:<64 hex digits>: a third-party image is pinned by tag and digest" $p.n) -}}
{{- end -}}
{{- if eq (toString $p.i.tag) "latest" -}}{{- fail (printf "%s.image.tag must not be latest" $p.n) -}}{{- end -}}
{{- end -}}
{{- /* Web search and the tool servers. */ -}}
{{- if and .Values.webSearch.enabled (eq (toString .Values.webSearch.image.tag) "sha-0000000") -}}
{{- fail "webSearch.enabled needs webSearch.image.tag to name a built image: sha-0000000 is the placeholder, and the first build of .github/workflows/searxng-mcp.yml on main replaces it" -}}
{{- end -}}
{{- if .Values.webSearch.enabled -}}
{{- if not (has (toString .Values.webSearch.provider) (list "searxng" "brave")) -}}
{{- fail "webSearch.provider must be searxng or brave" -}}
{{- end -}}
{{- if eq (toString .Values.webSearch.provider) "searxng" -}}
{{- if not (regexMatch "^https?://[^/\\s]+" (toString .Values.webSearch.searxngUrl)) -}}
{{- fail "webSearch.provider: searxng needs webSearch.searxngUrl, the address of our SearXNG (http://<service>.<namespace>.svc:8080)" -}}
{{- end -}}
{{- if not .Values.webSearch.searxngTo -}}
{{- fail "webSearch.provider: searxng needs webSearch.searxngTo, the peers the pod's egress may reach on the SearXNG port: its egress to the internet excludes every private range" -}}
{{- end -}}
{{- end -}}
{{- end -}}
{{- if and .Values.orchestrator.toolServers.websearch.enabled (not .Values.webSearch.enabled) (not .Values.orchestrator.toolServers.websearch.url) -}}
{{- fail "orchestrator.toolServers.websearch.enabled points at the search pod, which webSearch.enabled=false does not deploy: enable the pod, or give orchestrator.toolServers.websearch.url, the MCP search server to attach instead" -}}
{{- end -}}
{{- with .Values.orchestrator.toolServers.websearch.url -}}
{{- if not (regexMatch "^https?://[^/@?#[:space:]]+(/[^?#[:space:]]*)?$" (toString .)) -}}
{{- fail "orchestrator.toolServers.websearch.url must be an http(s) URL with a host and no user name, password, query or fragment: the token goes in the bearer header, never in the URL" -}}
{{- end -}}
{{- if $.Values.webSearch.enabled -}}
{{- fail "orchestrator.toolServers.websearch.url attaches a search server that is not the pod, and webSearch.enabled deploys the pod: choose one source of search" -}}
{{- end -}}
{{- end -}}
{{- /* What the orchestrator image refuses at startup (exit 78, a full outage with `Recreate`) fails the render instead:
       the rules of `toolServers` in docs/api/config.md, orch-config's rules.rs and types.rs `ToolServer`. */ -}}
{{- range $id := list "websearch" "context7" -}}
{{- $t := get $.Values.orchestrator.toolServers $id -}}
{{- if $t.enabled -}}
{{- $at := printf "orchestrator.toolServers.%s" $id -}}
{{- $name := toString (default "" $t.name) -}}
{{- if or (regexMatch "^\\s*$" $name) (gt (len (splitList "" $name)) 80) (regexMatch "[[:cntrl:]]" $name) -}}
{{- fail (printf "%s.name must be 1 to 80 characters of one line, not blank (the picker shows it)" $at) -}}
{{- end -}}
{{- $desc := toString (default "" $t.description) -}}
{{- if or (gt (len (splitList "" $desc)) 500) (regexMatch "[[:cntrl:]]" $desc) -}}
{{- fail (printf "%s.description must be at most 500 characters of one line" $at) -}}
{{- end -}}
{{- /* timeoutSecs: 1 to 600, a whole number; 0 is refused, not dropped (hasKey, not `with`). */ -}}
{{- if hasKey $t "timeoutSecs" -}}
{{- $secs := $t.timeoutSecs -}}
{{- /* A values file gives a float64, `--set` an int64. */ -}}
{{- if not (or (kindIs "float64" $secs) (kindIs "int64" $secs) (kindIs "int" $secs)) -}}
{{- fail (printf "%s.timeoutSecs must be a whole number of seconds from 1 to 600, got %v" $at $secs) -}}
{{- end -}}
{{- $secs = float64 $secs -}}
{{- if or (ne (floor $secs) $secs) (lt $secs 1.0) (gt $secs 600.0) -}}
{{- fail (printf "%s.timeoutSecs must be a whole number of seconds from 1 to 600 (the orchestrator refuses anything else at startup), got %v" $at $secs) -}}
{{- end -}}
{{- end -}}
{{- /* protocol: the MCP revision the server speaks; empty is omitted, so an image from before the key still starts. */ -}}
{{- with $t.protocol -}}
{{- if not (has (toString .) (list "legacy" "2026-07-28")) -}}
{{- fail (printf "%s.protocol must be \"legacy\" or \"2026-07-28\" (quote it: an unquoted 2026-07-28 is a date in some YAML tools), got %v" $at .) -}}
{{- end -}}
{{- end -}}
{{- /* agents: ids of agents this chart lists. */ -}}
{{- if $t.agents -}}
{{- if not (kindIs "slice" $t.agents) -}}{{- fail (printf "%s.agents must be a list of agent ids" $at) -}}{{- end -}}
{{- $seenAgents := dict -}}
{{- range $a := $t.agents -}}
{{- if not (hasKey $names (toString $a)) -}}
{{- fail (printf "%s.agents: %q is not the id or an alias of an agent in `agents` (the orchestrator refuses it at startup)" $at (toString $a)) -}}
{{- end -}}
{{- if hasKey $seenAgents (toString $a) -}}{{- fail (printf "%s.agents: %q is listed twice" $at (toString $a)) -}}{{- end -}}
{{- $_ := set $seenAgents (toString $a) true -}}
{{- end -}}
{{- end -}}
{{- /* tools: the server's own tool names, `<id>__<tool>` at most 64 characters. */ -}}
{{- if $t.tools -}}
{{- if not (kindIs "slice" $t.tools) -}}{{- fail (printf "%s.tools must be a list of tool names" $at) -}}{{- end -}}
{{- $seenTools := dict -}}
{{- range $tool := $t.tools -}}
{{- if or (not (kindIs "string" $tool)) (not (regexMatch "^[A-Za-z0-9-][A-Za-z0-9_-]*$" $tool)) (gt (add (len $id) 2 (len $tool)) 64) -}}
{{- fail (printf "%s.tools: %v is not a tool name the relay can expose (A-Z a-z 0-9 _ -, not starting with _, and %s__<tool> at most 64 characters)" $at $tool $id) -}}
{{- end -}}
{{- if hasKey $seenTools $tool -}}{{- fail (printf "%s.tools: %q is listed twice" $at $tool) -}}{{- end -}}
{{- $_ := set $seenTools $tool true -}}
{{- end -}}
{{- end -}}
{{- /* icon: a small data URI. */ -}}
{{- with $t.icon -}}
{{- if or (not (regexMatch "^data:image/(svg\\+xml|png|webp);base64,[A-Za-z0-9+/=]+$" .)) (gt (len .) 8192) (ne (mod (len (regexReplaceAll "^data:image/[a-z+]+;base64," . "")) 4) 0) -}}
{{- fail (printf "%s.icon must be data:image/(svg+xml|png|webp);base64,... of at most 8 KiB (an icon at a URL is never fetched)" $at) -}}
{{- end -}}
{{- end -}}
{{- end -}}
{{- end -}}
{{- if .Values.orchestrator.toolServers.context7.enabled -}}
{{- if not (regexMatch "^https://[^/@?#[:space:]]+(/[^?#[:space:]]*)?$" (toString .Values.orchestrator.toolServers.context7.url)) -}}
{{- fail "orchestrator.toolServers.context7.url must be an https URL with a host and no user name, password, query or fragment: the key goes in the bearer header, never in the URL" -}}
{{- end -}}
{{- end -}}
{{- if or .Values.orchestrator.toolServers.websearch.enabled .Values.orchestrator.toolServers.context7.enabled -}}
{{- if not (has "thread-tools" .Values.orchestrator.surfaces) -}}
{{- fail "orchestrator.toolServers needs the thread-tools surface in orchestrator.surfaces: the relay is one of its providers (ADR 0024)" -}}
{{- end -}}
{{- end -}}
{{- /* The floor of the orchestrator's stores is PostgreSQL 18 (ADR 0107 decision 4): the orchestrator refuses an older server at its first
       migration and exits 78, so a render that names an older image is refused here first. The major is read from the tag of
       `database.imageName` (`postgresql:18.7-…`, a digest after it ignored); an image whose tag names no major is refused too, since nothing
       could hold it to the floor. Empty is CloudNativePG's own default image, which the chart does not choose. */ -}}
{{- with .Values.database.imageName -}}
{{- $ref := regexReplaceAll "@.*$" (toString .) "" -}}
{{- $name := regexReplaceAll "^.*/" $ref "" -}}
{{- $major := regexFind "^[0-9]+" (regexReplaceAll "^[^:]*:?" $name "") -}}
{{- if not (contains ":" $name) -}}
{{- fail (printf "database.imageName must name the PostgreSQL major in its tag (postgresql:18.7-...), got %q: the orchestrator needs PostgreSQL 18 or later (ADR 0107)" (toString .)) -}}
{{- else if not $major -}}
{{- fail (printf "database.imageName must name the PostgreSQL major in its tag (postgresql:18.7-...), got %q: the orchestrator needs PostgreSQL 18 or later (ADR 0107)" (toString .)) -}}
{{- else if lt (atoi $major) 18 -}}
{{- fail (printf "database.imageName is PostgreSQL %s, below the floor: the orchestrator needs PostgreSQL 18 or later (ADR 0107)" $major) -}}
{{- end -}}
{{- end -}}
{{- /* The databases. `instances` is a whole number (`int` would cut 1.5 to 1 and quietly run no replica) and so is the pooler's; both are checked whether or not the pooler is on, so a wrong
       value is found when it is written and not the day the pooler is turned on. The ceiling is a typo guard (a PVC per instance), not CloudNativePG's. */ -}}
{{- include "agentic.checkWhole" (dict "name" "database.instances" "value" .Values.database.instances "min" 1 "max" 20) -}}
{{- include "agentic.checkWhole" (dict "name" "database.pooler.instances" "value" .Values.database.pooler.instances "min" 1 "max" 20) -}}
{{- /* An external database (README.md, "An external database"): the Secret is named, and nothing that needs a cluster of this release is on. */ -}}
{{- $ext := .Values.database.external -}}
{{- if not (kindIs "bool" $ext.enabled) -}}
{{- fail (printf "database.external.enabled must be true or false, got %q of type %s" (toString $ext.enabled) (kindOf $ext.enabled)) -}}
{{- end -}}
{{- if $ext.enabled -}}
{{- if not (and (kindIs "string" $ext.existingSecret) (regexMatch "^[a-z0-9]([-a-z0-9.]*[a-z0-9])?$" $ext.existingSecret) (le (len $ext.existingSecret) 253)) -}}
{{- fail (printf "database.external.existingSecret must be the name of a Secret in the release's namespace (lower-case letters, digits, - and ., at most 253), got %q: it holds the orchestrator's connection string" (toString $ext.existingSecret)) -}}
{{- end -}}
{{- if not (and (kindIs "string" $ext.uriKey) (regexMatch "^[-._a-zA-Z0-9]+$" $ext.uriKey) (ne $ext.uriKey ".") (ne $ext.uriKey "..")) -}}
{{- fail (printf "database.external.uriKey must be a Secret key (letters, digits, - . _), got %q" (toString $ext.uriKey)) -}}
{{- end -}}
{{- $direct := index $ext "directUriKey" | default "" -}}
{{- if $direct -}}
{{- if not (and (kindIs "string" $direct) (regexMatch "^[-._a-zA-Z0-9]+$" $direct) (ne $direct ".") (ne $direct "..")) -}}
{{- fail (printf "database.external.directUriKey must be a Secret key (letters, digits, - . _) or empty, got %q" (toString $direct)) -}}
{{- end -}}
{{- if eq $direct $ext.uriKey -}}
{{- fail (printf "database.external.directUriKey must not be the key of database.external.uriKey (%q): the pooled URL and the URL of the database itself are two keys; leave directUriKey empty when there is no pooler" $ext.uriKey) -}}
{{- end -}}
{{- end -}}
{{- if .Values.database.pooler.enabled -}}
{{- fail "database.external.enabled needs database.pooler.enabled: false: the Pooler is a CloudNativePG object over a cluster of this release, and there is none; put a pooler in front of the external database and name it in the Secret's URI" -}}
{{- end -}}
{{- if .Values.backup.enabled -}}
{{- fail "database.external.enabled needs backup.enabled: false: the backups are of the cluster of this release, which is not rendered; back up the external database where it is made" -}}
{{- end -}}
{{- if or .Values.chat.enabled .Values.browser.enabled -}}
{{- fail "database.external.enabled needs chat.enabled: false and browser.enabled: false: their database `agent` and its role are made in the cluster of this release, which is not rendered" -}}
{{- end -}}
{{- if or .Values.sharedDatabase.coders .Values.sharedDatabase.coder.enabled -}}
{{- fail "database.external.enabled needs sharedDatabase.coders empty and sharedDatabase.coder.enabled: false: the coders' roles and databases are made in the cluster of this release, which is not rendered; a coder reads its own database through its own `database.existingSecret`" -}}
{{- end -}}
{{- end -}}
{{- if not (kindIs "bool" .Values.database.pooler.enabled) -}}
{{- fail (printf "database.pooler.enabled must be true or false, got %q of type %s" (toString .Values.database.pooler.enabled) (kindOf .Values.database.pooler.enabled)) -}}
{{- end -}}
{{- /* Resources are a map of requests, limits and claims (Kubernetes' ResourceRequirements); a typo such as `limit` would otherwise be an unknown field for the API server at the sync. */ -}}
{{- range $at, $res := dict "database.resources" .Values.database.resources "database.pooler.resources" .Values.database.pooler.resources -}}
{{- if not (kindIs "map" $res) -}}
{{- fail (printf "%s must be a map of requests and limits (empty for none), got %s" $at (kindOf $res)) -}}
{{- end -}}
{{- range $k := keys $res -}}
{{- if not (has $k (list "requests" "limits" "claims")) -}}
{{- fail (printf "%s: %q is not requests, limits or claims" $at $k) -}}
{{- end -}}
{{- end -}}
{{- end -}}
{{- /* The pooler's settings. The pool mode is NOT a value (templates/cnpg-pooler.yaml writes `transaction`), and `pool_mode` among the parameters is refused rather than
       overridden. `max_prepared_statements` above 0 is what the orchestrator's named prepared statements need in transaction mode (docs/api/config.md, "Database behind a pooler"): with 0, or
       with the key removed (`null` deletes a default), the first statements of two clients collide on a server connection and the orchestrator fails at boot or under load. */ -}}
{{- $pp := .Values.database.pooler.parameters -}}
{{- if not (kindIs "map" $pp) -}}
{{- fail (printf "database.pooler.parameters must be a map of PgBouncer settings, got %s" (kindOf $pp)) -}}
{{- end -}}
{{- if .Values.database.pooler.enabled -}}
{{- range $k, $v := $pp -}}
{{- if not (regexMatch "^[a-z][a-z0-9_]*$" $k) -}}
{{- fail (printf "database.pooler.parameters: %q is not a PgBouncer setting name (lower case letters, digits and _)" $k) -}}
{{- end -}}
{{- if has $k (list "pool_mode" "poolmode" "poolMode") -}}
{{- fail "database.pooler.parameters: the pool mode is not a value: it is transaction, which the orchestrator's connections are made for (statement mode breaks transactions, and session mode needs no pooler)" -}}
{{- end -}}
{{- if not (or (kindIs "string" $v) (kindIs "float64" $v) (kindIs "int64" $v) (kindIs "int" $v)) -}}
{{- fail (printf "database.pooler.parameters.%s must be a string or a number (a YAML on, off, yes or no is a boolean: write it as a string), got %s" $k (kindOf $v)) -}}
{{- end -}}
{{- end -}}
{{- if not (hasKey $pp "max_prepared_statements") -}}
{{- fail "database.pooler.enabled needs database.pooler.parameters.max_prepared_statements, above 0: the orchestrator's named prepared statements collide on a server connection in transaction mode without it" -}}
{{- end -}}
{{- if not (regexMatch "^[1-9][0-9]*$" (include "agentic.db.pooler.value" (get $pp "max_prepared_statements"))) -}}
{{- fail (printf "database.pooler.parameters.max_prepared_statements must be a whole number above 0 (PgBouncer 1.21 or later; the chart writes 200), got %q: 0 is refused because the orchestrator's named prepared statements then collide on a server connection in transaction mode" (include "agentic.db.pooler.value" (get $pp "max_prepared_statements"))) -}}
{{- end -}}
{{- end -}}
{{- /* The other databases live in that cluster, each with a role whose password is a property of the AWS secret. The coders' (the older
       `sharedDatabase.coder` and `sharedDatabase.coders`) are checked by the helper that reads them. */ -}}
{{- $_ := include "agentic.db.coders" . -}}
{{- if .Values.externalSecrets.enabled -}}
{{- if and .Values.chat.enabled (not .Values.externalSecrets.properties.agentDbPassword) -}}
{{- fail "chat.enabled needs externalSecrets.properties.agentDbPassword: the property of the AWS secret that holds the password of the database role `agent` (agent_db_password)" -}}
{{- end -}}
{{- end -}}
{{- if .Values.sharedDatabase.coder.enabled -}}
{{- if not (regexMatch "^[a-z0-9]([a-z0-9.-]*[a-z0-9])?$" (toString .Values.sharedDatabase.coder.secretName)) -}}
{{- fail "sharedDatabase.coder.secretName must be a Kubernetes Secret name (lower-case letters, digits, - and .)" -}}
{{- end -}}
{{- end -}}
{{- /* Backups of the database cluster to S3 (issue #151, README.md "Backups"). The flag is checked always; the rest is read when they are on. */ -}}
{{- $bk := .Values.backup -}}
{{- if not (kindIs "bool" $bk.enabled) -}}
{{- fail (printf "backup.enabled must be true or false, got %q of type %s" (toString $bk.enabled) (kindOf $bk.enabled)) -}}
{{- end -}}
{{- if $bk.enabled -}}
{{- if not (kindIs "bool" $bk.schedule.immediate) -}}
{{- fail (printf "backup.schedule.immediate must be true or false, got %q of type %s" (toString $bk.schedule.immediate) (kindOf $bk.schedule.immediate)) -}}
{{- end -}}
{{- $bucket := toString $bk.s3.bucket -}}
{{- if not (regexMatch "^[a-z0-9][a-z0-9.-]{1,61}[a-z0-9]$" $bucket) -}}
{{- fail (printf "backup.s3.bucket must be a bucket name of its own (3 to 63 of a-z, 0-9, - and ., a letter or a digit at both ends), got %q" $bucket) -}}
{{- end -}}
{{- /* The rule of orchestrator.artifacts.s3.bucket: on AWS, with no endpoint, a dot in the name breaks the certificate of the virtual-hosted style. Stricter than boto3 may need (unverified). */ -}}
{{- if and (contains "." $bucket) (not $bk.s3.endpoint) -}}
{{- fail (printf "backup.s3.bucket %q has a dot: without an endpoint the bucket is AWS S3's, whose virtual-hosted names do not take one; name the bucket without dots, or set backup.s3.endpoint" $bucket) -}}
{{- end -}}
{{- if and $bk.s3.endpoint (or (not (regexMatch "^https?://[^/@?#]+(/[^@?#]*)?$" (toString $bk.s3.endpoint))) (regexMatch "[\\s\"']" (toString $bk.s3.endpoint))) -}}
{{- fail "backup.s3.endpoint must be an http(s) URL with a host and no credentials, query, fragment, white space or quote, or empty (AWS S3)" -}}
{{- end -}}
{{- /* The prefix is a folder of the bucket's key space: a `.` or `..` segment is a path component that an S3-compatible server or a client may resolve (unverified), so it is refused. */ -}}
{{- if $bk.s3.prefix -}}
{{- if or (not (regexMatch "^[A-Za-z0-9._/-]{1,128}$" (toString $bk.s3.prefix))) (contains ".." (toString $bk.s3.prefix)) -}}
{{- fail "backup.s3.prefix is at most 128 of A-Z, a-z, 0-9, ., _, - and /, with no .. and no segment that is only a dot" -}}
{{- end -}}
{{- range $seg := splitList "/" (toString $bk.s3.prefix) -}}
{{- if eq $seg "." -}}
{{- fail "backup.s3.prefix is at most 128 of A-Z, a-z, 0-9, ., _, - and /, with no .. and no segment that is only a dot" -}}
{{- end -}}
{{- end -}}
{{- end -}}
{{- if not (regexMatch "^[a-z0-9-]+$" (toString $bk.s3.region)) -}}
{{- fail "backup.s3.region is required, a region name (eu-central-1; us-east-1 for a server that has none): the sidecar needs one to sign" -}}
{{- end -}}
{{- /* The server name the cluster archives under (`spec.plugins[].parameters.serverName` of the plugin): unset, the cluster's own name. A DNS label, as the cluster's own name is one. */ -}}
{{- if and (not (kindIs "invalid" $bk.serverName)) (not (kindIs "string" $bk.serverName)) -}}
{{- fail (printf "backup.serverName must be a string (empty: the cluster's own name), got %s" (kindOf $bk.serverName)) -}}
{{- end -}}
{{- if and $bk.serverName (not (regexMatch "^[a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?$" (toString $bk.serverName))) -}}
{{- fail (printf "backup.serverName must be a name of at most 63 lower-case letters, digits and -, a letter or a digit at both ends (empty: the cluster's own name), got %q" (toString $bk.serverName)) -}}
{{- end -}}
{{- /* A recovery window of at most 28 days, in days or weeks. The plugin accepts `m` (months) and more; a longer keep is a decision about the testers' data, not a value.
       Why 28: the plugin keeps the newest backup older than the window too and deletes an obsolete one after the next backup, so with a daily backup a window W keeps data
       for about W+1 days and up to W+2; 28 days is "within about 30 days", the sentence testers are given (docs/tester-note.md). */ -}}
{{- $ret := toString $bk.retention -}}
{{- if regexMatch "^[1-9][0-9]*m$" $ret -}}
{{- fail (printf "backup.retention %q: the unit m (months) is refused, a month is 30 or 31 days; write the days (28d) or the weeks (4w), at most 28 days" $ret) -}}
{{- end -}}
{{- if not (regexMatch "^[1-9][0-9]{0,2}[dw]$" $ret) -}}
{{- fail (printf "backup.retention must be a whole number of days or weeks, 1 or more, such as 28d or 4w (at most 28 days), got %q" $ret) -}}
{{- end -}}
{{- $n := int (trimSuffix "d" (trimSuffix "w" $ret)) -}}
{{- if gt (ternary $n (mul $n 7) (hasSuffix "d" $ret)) 28 -}}
{{- fail (printf "backup.retention %q is more than 28 days: the backups hold the people's threads, and with the daily backup the data leaves them within about 30 days, which the tester note promises (docs/tester-note.md); the window is at most 28 days" $ret) -}}
{{- end -}}
{{- /* CloudNativePG's schedule has SIX fields, seconds first; a Unix crontab line of five is not one. */ -}}
{{- $cron := toString $bk.schedule.cron -}}
{{- $fields := regexSplit "\\s+" (trim $cron) -1 -}}
{{- if ne (len $fields) 6 -}}
{{- fail (printf "backup.schedule.cron must have six fields, seconds first (\"0 17 3 * * *\" is 03:17:00 every day), got %d in %q" (len $fields) $cron) -}}
{{- end -}}
{{- range $f := $fields -}}
{{- if not (regexMatch "^[0-9A-Za-z*/,?-]+$" $f) -}}
{{- fail (printf "backup.schedule.cron: %q is not a cron field (digits, letters, * / , - ? only)" $f) -}}
{{- end -}}
{{- end -}}
{{- if not (has (toString $bk.wal.compression) (list "bzip2" "gzip" "lz4" "snappy" "xz" "zstd")) -}}
{{- fail (printf "backup.wal.compression must be one of bzip2, gzip, lz4, snappy, xz, zstd, got %q" (toString $bk.wal.compression)) -}}
{{- end -}}
{{- if not (has (toString $bk.data.compression) (list "bzip2" "gzip" "snappy")) -}}
{{- fail (printf "backup.data.compression must be one of bzip2, gzip, snappy (the base backup's: fewer than the WAL's), got %q" (toString $bk.data.compression)) -}}
{{- end -}}
{{- /* The sidecar's environment is for settings, not secrets: a credential has its Secret. */ -}}
{{- if not (kindIs "slice" $bk.sidecar.env) -}}
{{- fail "backup.sidecar.env must be a list of { name, value }" -}}
{{- end -}}
{{- $seenEnv := dict "AWS_DEFAULT_REGION" true -}}
{{- range $i, $e := $bk.sidecar.env -}}
{{- if not (kindIs "map" $e) -}}
{{- fail (printf "backup.sidecar.env[%d] must be a map with name and value" $i) -}}
{{- end -}}
{{- range $k, $_v := $e -}}
{{- if not (has $k (list "name" "value")) -}}
{{- fail (printf "backup.sidecar.env[%d]: %q is not a key (name and value are; a value from a Secret is not allowed here)" $i $k) -}}
{{- end -}}
{{- end -}}
{{- if not (regexMatch "^[A-Z][A-Z0-9_]*$" (toString $e.name)) -}}
{{- fail (printf "backup.sidecar.env[%d].name must be upper-case letters, digits and _, got %q" $i (toString $e.name)) -}}
{{- end -}}
{{- if regexMatch "(SECRET|KEY|TOKEN|PASSWORD)" (toString $e.name) -}}
{{- fail (printf "backup.sidecar.env[%d].name %q looks like a secret: the credentials are the Secret %s-db-backup, never a value" $i (toString $e.name) (include "agentic.fullname" $)) -}}
{{- end -}}
{{- if hasKey $seenEnv (toString $e.name) -}}
{{- fail (printf "backup.sidecar.env[%d].name %q is set already (AWS_DEFAULT_REGION is backup.s3.region; a name may be listed once)" $i (toString $e.name)) -}}
{{- end -}}
{{- $_ := set $seenEnv (toString $e.name) true -}}
{{- if not (kindIs "string" $e.value) -}}
{{- fail (printf "backup.sidecar.env[%d].value must be a string, got %s" $i (kindOf $e.value)) -}}
{{- end -}}
{{- end -}}
{{- if not (kindIs "map" $bk.sidecar.resources) -}}
{{- fail "backup.sidecar.resources must be a map with requests and limits" -}}
{{- end -}}
{{- range $k, $_v := $bk.sidecar.resources -}}
{{- if not (has $k (list "requests" "limits")) -}}
{{- fail (printf "backup.sidecar.resources: %q is not a key (requests and limits are)" $k) -}}
{{- end -}}
{{- end -}}
{{- /* The credentials: two properties of the AWS secret that are the backup bucket's own. */ -}}
{{- if .Values.externalSecrets.enabled -}}
{{- $idProp := toString .Values.externalSecrets.properties.backupS3AccessKeyId -}}
{{- $keyProp := toString .Values.externalSecrets.properties.backupS3SecretAccessKey -}}
{{- if or (not $idProp) (not $keyProp) -}}
{{- fail "backup.enabled needs externalSecrets.properties.backupS3AccessKeyId and backupS3SecretAccessKey: the properties of the AWS secret that hold the backup bucket's access key (backup_s3_access_key_id, backup_s3_secret_access_key); add them to the AWS secret before the sync" -}}
{{- end -}}
{{- if eq $idProp $keyProp -}}
{{- fail (printf "externalSecrets.properties.backupS3AccessKeyId and backupS3SecretAccessKey are both %q: the key id and the secret key are two values" $idProp) -}}
{{- end -}}
{{- if or (has $idProp (list (toString .Values.externalSecrets.properties.artifactsS3AccessKeyId) (toString .Values.externalSecrets.properties.artifactsS3SecretAccessKey))) (has $keyProp (list (toString .Values.externalSecrets.properties.artifactsS3AccessKeyId) (toString .Values.externalSecrets.properties.artifactsS3SecretAccessKey))) -}}
{{- fail "externalSecrets.properties.backupS3* must not be the artifacts' properties: the orchestrator's pod reads those, and the backups' credentials (which can delete them) are the database backups' own" -}}
{{- end -}}
{{- end -}}
{{- /* A coder's Secret must not be the one of the backups' credentials (the same Kind, the same namespace). */ -}}
{{- range $c := (include "agentic.db.coders" . | fromYamlArray) -}}
{{- if eq $c.secretName (include "agentic.secret.dbBackup" $) -}}
{{- fail (printf "sharedDatabase.coders: the Secret name %q is the backups' credentials Secret (backup.enabled)" $c.secretName) -}}
{{- end -}}
{{- end -}}
{{- end -}}
{{- end -}}

{{/* A whole number in a range, or the render fails: call with (dict "name" "a.b" "value" $v "min" 1 "max" 10). A values file gives a float64, `--set` an int64. */}}
{{- define "agentic.checkWhole" -}}
{{- $v := .value -}}
{{- if not (or (kindIs "float64" $v) (kindIs "int64" $v) (kindIs "int" $v)) -}}
{{- fail (printf "%s must be a whole number from %d to %d, got %v" .name (int64 .min) (int64 .max) $v) -}}
{{- end -}}
{{- $f := float64 $v -}}
{{- if or (ne (floor $f) $f) (lt $f (float64 .min)) (gt $f (float64 .max)) -}}
{{- fail (printf "%s must be a whole number from %d to %d, got %v" .name (int64 .min) (int64 .max) $v) -}}
{{- end -}}
{{- end -}}

{{/*
A list of exact origins, or the render fails: call with (dict "name" "a.b" "origins" $list). The rules of `orchestrator.cors.allowedOrigins`
(scheme://host[:port], lower case, no path, never *, http:// only for this machine, no default port) and no origin twice: the files host's
proxy compares each with the request's Origin header, exactly, and a `*` there would be a wildcard.
*/}}
{{- define "agentic.checkOrigins" -}}
{{- if not (kindIs "slice" .origins) -}}
{{- fail (printf "%s must be a list of origins" .name) -}}
{{- end -}}
{{- $seen := dict -}}
{{- range .origins -}}
{{- if or (not (kindIs "string" .)) (not (regexMatch "^[a-z][a-z0-9+.-]*://[a-z0-9.-]+(:[0-9]{1,5})?$" .)) -}}
{{- fail (printf "%s: %v is not one exact origin (scheme://host[:port], lower case, no path, no trailing slash, never *)" $.name .) -}}
{{- end -}}
{{- if and (hasPrefix "http://" .) (not (regexMatch "^http://(localhost|127\\.[0-9]{1,3}\\.[0-9]{1,3}\\.[0-9]{1,3}|[a-z0-9.-]+\\.localhost)(:[0-9]{1,5})?$" .)) -}}
{{- fail (printf "%s: %v is http:// off this machine; a browser reads files from an https origin (http:// is taken for localhost, a loopback address or a name under .localhost)" $.name .) -}}
{{- end -}}
{{- if or (regexMatch "^http://[^/]+:80$" .) (regexMatch "^https://[^/]+:443$" .) -}}
{{- fail (printf "%s: %v names its scheme's default port, which a browser leaves out of Origin: write it without the port" $.name .) -}}
{{- end -}}
{{- if hasKey $seen . -}}
{{- fail (printf "%s: %v is listed twice" $.name .) -}}
{{- end -}}
{{- $_ := set $seen . true -}}
{{- end -}}
{{- end -}}

{{/* The example alert rules (values.yaml, `alerts`). */}}
{{- define "agentic.validateAlerts" -}}
{{- $a := .Values.alerts -}}
{{- if not (kindIs "bool" $a.enabled) -}}
{{- fail (printf "alerts.enabled must be true or false, got %v" $a.enabled) -}}
{{- end -}}
{{- $labels := default dict $a.labels -}}
{{- if not (kindIs "map" $labels) -}}
{{- fail (printf "alerts.labels must be a map of labels, got %s" (kindOf $labels)) -}}
{{- end -}}
{{- range $k, $v := $labels -}}
{{- if or (hasPrefix "app.kubernetes.io/" $k) (eq $k "helm.sh/chart") -}}
{{- fail (printf "alerts.labels: %q is a label the chart sets" $k) -}}
{{- end -}}
{{- if not (kindIs "string" $v) -}}
{{- fail (printf "alerts.labels: the value of %q must be a string, got %v" $k $v) -}}
{{- end -}}
{{- end -}}
{{- include "agentic.checkRatio" (dict "name" "alerts.dispatcherSlots.threshold" "value" $a.dispatcherSlots.threshold) -}}
{{- include "agentic.checkRatio" (dict "name" "alerts.dbPool.threshold" "value" $a.dbPool.threshold) -}}
{{- include "agentic.checkRatio" (dict "name" "alerts.runPodQuota.threshold" "value" $a.runPodQuota.threshold) -}}
{{- include "agentic.checkWhole" (dict "name" "alerts.outboxAge.seconds" "value" $a.outboxAge.seconds "min" 1 "max" 86400) -}}
{{- range $name := list "dispatcherSlots" "outboxAge" "dbPool" "runPodQuota" -}}
{{- $for := (get $a $name).for -}}
{{- if or (not (kindIs "string" $for)) (not (regexMatch "^[0-9]+(s|m|h)$" $for)) (regexMatch "^0+[a-z]$" $for) -}}
{{- fail (printf "alerts.%s.for must be a whole number above zero and a unit (s, m or h), for example 5m, got %v" $name $for) -}}
{{- end -}}
{{- end -}}
{{- $q := $a.runPodQuota -}}
{{- if not (kindIs "bool" $q.enabled) -}}
{{- fail (printf "alerts.runPodQuota.enabled must be true or false, got %v" $q.enabled) -}}
{{- end -}}
{{- if and $q.enabled (not $a.enabled) -}}
{{- fail "alerts.runPodQuota.enabled needs alerts.enabled: the rule is part of the chart's PrometheusRule, which is not rendered" -}}
{{- end -}}
{{- if and $q.enabled (not $q.namespace) -}}
{{- fail "alerts.runPodQuota.enabled needs alerts.runPodQuota.namespace: the namespace of the run pods' ResourceQuota (without it the rule would watch every quota of the cluster)" -}}
{{- end -}}
{{- /* Both are written inside a PromQL string: a quote or a brace would change the expression. */ -}}
{{- if and $q.namespace (not (and (kindIs "string" $q.namespace) (regexMatch "^[a-z0-9]([-a-z0-9]*[a-z0-9])?$" (toString $q.namespace)))) -}}
{{- fail (printf "alerts.runPodQuota.namespace must be a Kubernetes namespace name, got %v" $q.namespace) -}}
{{- end -}}
{{- if not (and (kindIs "string" $q.resource) (regexMatch "^[a-z0-9]([-a-z0-9./]*[a-z0-9])?$" (toString $q.resource))) -}}
{{- fail (printf "alerts.runPodQuota.resource must be a ResourceQuota resource name such as pods or requests.cpu, got %v" $q.resource) -}}
{{- end -}}
{{- end -}}

{{/* A share above 0 and at most 1, or the render fails: call with (dict "name" "a.b" "value" $v). At 0 a rule always fires; above 1 (90 for 90 %) it never does. */}}
{{- define "agentic.checkRatio" -}}
{{- $v := .value -}}
{{- if not (or (kindIs "float64" $v) (kindIs "int64" $v) (kindIs "int" $v)) -}}
{{- fail (printf "%s must be a number above 0 and at most 1 (0.9 is 90 percent), got %v" .name $v) -}}
{{- end -}}
{{- if or (le (float64 $v) (float64 0)) (gt (float64 $v) (float64 1)) -}}
{{- fail (printf "%s must be a number above 0 and at most 1 (0.9 is 90 percent), got %v" .name $v) -}}
{{- end -}}
{{- end -}}
