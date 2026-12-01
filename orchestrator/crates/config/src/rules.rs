//! Pass 3: the rules the schema cannot say, and the secrets resolved.
//!
//! [`Config::validate`] checks the cross-key rules (both or neither of `threadTools.url` and
//! `secret`; a surface that is mounted has what it needs), the URLs and hosts, and resolves every
//! secret reference, collecting every error. It reads nothing itself: the environment and the
//! files come through a [`Resolve`].
//!
//! What needs the agents file, the build's features or the gate rules of the application (a gate
//! that requires `ci` names a check, a verifier is another configured agent, a surface this build
//! compiled in) is not here: it needs more than the file, and the binary checks it.

use std::collections::BTreeMap;
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr};
use std::path::{Path, PathBuf};

use url::{Host, Url};

use crate::error::{ConfigError, ErrorKind};
use crate::secret::{MAX_SECRET_FILE_BYTES, Resolve, Secret};
use crate::tree::child;
use crate::types::{
    ArtifactDownloads, ArtifactStoreKind, Artifacts, Auth, AuthMode, AuthPermission, AuthScope,
    AuthScopes, Config, Database, Environment, LogFormat, MAX_PRESIGN_TTL_SECS,
    MAX_UPLOAD_BYTES_LIMIT, MAX_UPLOAD_TTL_SECS, MIN_PRESIGN_TTL_SECS, MIN_UPLOAD_TTL_SECS,
    OAUTH_CALLBACK_PATH, Prompt, PromptSignerKind, Provisioner, ProvisionerCredentials, SecretRef,
    SecretStoreKind, SharingMode, Surface, ToolServer, ToolServerSigning, UrlRef, UserSecrets,
    UserToolServers,
};

/// The tokens of the run routes: the orchestrator's own, each agent's, the meter's, the injector's.
type InternalTokens = (
    Option<Secret>,
    BTreeMap<String, Secret>,
    Option<Secret>,
    Option<Secret>,
);

/// What `gate.maxAttempts` is when it is not set and the cap allows it (the core's default).
pub const DEFAULT_MAX_ATTEMPTS: u64 = 3;

/// The shortest HMAC key or webhook secret: 32 bytes, what `openssl rand -hex 32` gives.
pub const MIN_SECRET_BYTES: usize = 32;

/// The longest a task's prompt may be, 4 KiB: the guidance of a model call that costs a few tokens.
pub const MAX_PROMPT_BYTES: usize = 4 * 1024;

/// The most bytes of a tool server's icon (`toolServers[].icon`, a `data:` URI): 8 KiB.
pub const MAX_ICON_BYTES: usize = 8 * 1024;

/// The headers a tool server's `headers` may not set: the ones the orchestrator's own MCP client
/// owns (`Authorization` is `bearer`).
const RESERVED_HEADERS: &[&str] = &[
    "authorization",
    "accept",
    "content-type",
    "host",
    "mcp-session-id",
    "mcp-protocol-version",
    "last-event-id",
];

/// What is wrong with a model endpoint's base URL, written or read.
const BASE_URL_EXPECTED: &str =
    "expected an http:// or https:// URL, like https://api.example.com/v1";

/// The secrets of a valid configuration, resolved. `Debug` shows references, never values.
#[derive(Debug, Clone)]
pub struct Secrets {
    /// `database.url`.
    pub database_url: Secret,
    /// `database.directUrl`, when the file sets it.
    pub database_direct_url: Option<Secret>,
    /// `agents.registry.token`.
    pub registry_token: Option<Secret>,
    /// `agents.registry.agentToken`.
    pub registry_agent_token: Option<Secret>,
    /// `threadTools.secret`.
    pub thread_tools_secret: Option<Secret>,
    /// `threadTools.previousSecret`.
    pub thread_tools_previous_secret: Option<Secret>,
    /// `sharing.secret`.
    pub sharing_secret: Option<Secret>,
    /// `sharing.previousSecret`.
    pub sharing_previous_secret: Option<Secret>,
    /// `artifacts.s3.accessKeyId`; `None` unless `artifacts.store` is `s3`.
    pub s3_access_key_id: Option<Secret>,
    /// `artifacts.s3.secretAccessKey`; `None` unless `artifacts.store` is `s3`.
    pub s3_secret_access_key: Option<Secret>,
    /// `models.endpoints.<name>.apiKey`, by endpoint name.
    pub model_api_keys: BTreeMap<String, Secret>,
    /// `models.endpoints.<name>.baseUrl` when it is a reference, by endpoint name, read and
    /// checked as an `http` or `https` URL. A URL is not a credential, but a deployment that
    /// keeps it in a secret store does not want it printed: `Debug` shows the reference. An
    /// endpoint whose URL is written in the file has no entry; use [`Validated::model_base_url`].
    pub model_base_urls: BTreeMap<String, Secret>,
    /// `server.internal.token`: the orchestrator's own bearer token on the run routes (ADR 0084).
    pub internal_token: Option<Secret>,
    /// `server.internal.agents`: each agent's bearer token on the run routes, by agent id.
    pub internal_agent_tokens: BTreeMap<String, Secret>,
    /// `server.internal.meter`: the operator's meter bearer token on the account route (ADR 0108).
    pub internal_meter_token: Option<Secret>,
    /// `server.internal.injector`: the model-credential injector's bearer token on the lease route
    /// (ADR 0084).
    pub internal_injector_token: Option<Secret>,
    /// `webhooks.generic.secrets`; empty when the section is absent or this process serves no
    /// routes (a worker is not asked for secrets it would never use).
    pub webhook_generic: Vec<Secret>,
    /// `webhooks.github.secrets`; empty as above.
    pub webhook_github: Vec<Secret>,
    /// The credentials of `toolServers`, by server id; a server that has none has no entry.
    pub tool_servers: BTreeMap<String, ToolServerSecrets>,
    /// `secrets.pg.keys`, in the order of the file, each read and checked to be 64 hexadecimal
    /// characters; empty without the section.
    pub user_secret_keys: Vec<UserSecretKeyValue>,
    /// `secrets.openbao.token`; `None` unless `secrets.store` is `openbao`.
    pub openbao_token: Option<Secret>,
    /// `secrets.openbao.caFile`, read: the PEM text of the certificates. A certificate is public,
    /// but it is held as a `Secret` for the one reader that resolves a file the same way.
    pub openbao_ca: Option<Secret>,
    /// `provisioner.credentials.clientSecret`; `None` without the section, and for credentials
    /// that need none (`openbao-pki`).
    pub provisioner_client_secret: Option<Secret>,
    /// `provisioner.credentials.caFile` (`openbao-pki`), read: the PEM text of the certificates
    /// OpenBao's certificate is checked against. A certificate is public, but it is held as a
    /// `Secret` for the one reader that resolves a file the same way.
    pub provisioner_openbao_ca: Option<Secret>,
    /// `provisioner.credentials.serverCaFile` (`openbao-pki`), read: the PEM text of the
    /// certificates the platform's listener is checked against.
    pub provisioner_server_ca: Option<Secret>,
    /// `promptStatement.static.key` (ADR 0087): the Ed25519 private key of the static signer.
    /// `None` without the section or with another signer.
    pub prompt_statement_key: Option<Secret>,
    /// `promptStatement.static.chain` (ADR 0087): the PEM chain of the static signer, read. A
    /// certificate is public, but it is held as a `Secret` for the one reader that resolves a file
    /// the same way.
    pub prompt_statement_chain: Option<Secret>,
}

/// One key of `secrets.pg.keys`, resolved. `Debug` shows the reference, never the key.
#[derive(Debug, Clone)]
pub struct UserSecretKeyValue {
    /// The key's id.
    pub id: String,
    /// The key as it was read: 64 hexadecimal characters, perhaps with white space around them
    /// (`orch-secrets-pg`'s `KeyBytes::from_hex` cuts it).
    pub key: Secret,
}

/// The credentials of one tool server, resolved. `Debug` shows references, never values.
#[derive(Debug, Clone, Default)]
pub struct ToolServerSecrets {
    /// `toolServers[].bearer`.
    pub bearer: Option<Secret>,
    /// `toolServers[].headers`, by header name as written in the file, in the order of the names.
    pub headers: Vec<(String, Secret)>,
    /// `toolServers[].signing.key`: the PEM text as it was read. That it is an Ed25519 key is checked where it is used (the
    /// binary), which has the crypto; here it is only a value that was found and is not blank.
    pub signing_key: Option<Secret>,
}

/// The prompts of the tasks (`tasks.<task>.system`), read: the text itself, whether it was written
/// inline or in a file. A task with no `system` has none here and runs on the core's guidance.
/// Not secrets: they are shown by `--print-config` as the reference the file has.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Prompts {
    /// `tasks.title.system`.
    pub title: Option<String>,
    /// `tasks.description.system`.
    pub description: Option<String>,
    /// `tasks.suggestions.system`.
    pub suggestions: Option<String>,
}

/// A configuration that passed the three passes: the keys (defaults filled in), the secrets and
/// the prompts, resolved.
#[derive(Debug, Clone)]
pub struct Validated {
    /// The keys.
    pub config: Config,
    /// The secrets.
    pub secrets: Secrets,
    /// The prompts of the tasks.
    pub prompts: Prompts,
    /// The directory the relative paths of the file are relative to.
    pub base_dir: PathBuf,
}

impl Validated {
    /// `agents.file`, resolved against the directory of the configuration file.
    pub fn agents_file(&self) -> Option<PathBuf> {
        self.config
            .agents
            .file
            .as_deref()
            .map(|p| join(&self.base_dir, p))
    }

    /// `mcp.tokensFile`, resolved against the directory of the configuration file.
    pub fn mcp_tokens_file(&self) -> Option<PathBuf> {
        self.config
            .mcp
            .tokens_file
            .as_deref()
            .map(|p| join(&self.base_dir, p))
    }
}

impl Validated {
    /// The base URL of the model endpoint `name`, as the file gives it or as its reference read
    /// it (untrimmed of a trailing `/`); `None` when the file has no such endpoint.
    pub fn model_base_url(&self, name: &str) -> Option<&str> {
        match &self.config.models.endpoints.get(name)?.base_url {
            UrlRef::Literal(url) => Some(url),
            UrlRef::Ref(_) => self.secrets.model_base_urls.get(name).map(Secret::expose),
        }
    }

    /// `artifacts.fs.root`, resolved against the directory of the configuration file; `None`
    /// unless `artifacts.store` is `fs`.
    pub fn artifacts_fs_root(&self) -> Option<PathBuf> {
        let artifacts = self.config.artifacts.as_ref()?;
        match artifacts.store {
            ArtifactStoreKind::Fs => artifacts
                .fs
                .as_ref()
                .map(|fs| join(&self.base_dir, &fs.root)),
            ArtifactStoreKind::S3 => None,
        }
    }
}

/// The artifact store of a configuration, and nothing else of it: what a process that only needs
/// the store reads ([`Config::validate_artifacts`], `orchestrator artifacts migrate`, ADR 0058
/// A5.4). `Debug` shows references, never values.
#[derive(Debug, Clone)]
pub struct ValidatedArtifacts {
    /// `artifacts`, defaults filled in.
    pub artifacts: Artifacts,
    /// `artifacts.s3.accessKeyId`; `None` unless `artifacts.store` is `s3`.
    pub s3_access_key_id: Option<Secret>,
    /// `artifacts.s3.secretAccessKey`; `None` unless `artifacts.store` is `s3`.
    pub s3_secret_access_key: Option<Secret>,
    /// `log.format`.
    pub log_format: LogFormat,
}

/// The database and the secret store of a configuration, and nothing else of it: what a process
/// that only re-seals secrets reads ([`Config::validate_user_secrets`], `orchestrator secrets
/// rewrap`, ADR 0046). `Debug` shows references, never values.
#[derive(Debug, Clone)]
pub struct ValidatedUserSecrets {
    /// `database.url`.
    pub database_url: Secret,
    /// `database.directUrl`, when the file sets it.
    pub database_direct_url: Option<Secret>,
    /// `secrets`, defaults filled in.
    pub secrets: UserSecrets,
    /// `secrets.pg.keys`, resolved; empty unless `secrets.store` is `pg`.
    pub keys: Vec<UserSecretKeyValue>,
    /// `secrets.openbao.token`; `None` unless `secrets.store` is `openbao`.
    pub openbao_token: Option<Secret>,
    /// `secrets.openbao.caFile`, read; `None` unless the file names one.
    pub openbao_ca: Option<Secret>,
    /// `log.format`.
    pub log_format: LogFormat,
}

/// The database of a configuration, and nothing else of it: what a process that only reads the
/// database through a command needs ([`Config::validate_database`], `orchestrator usage backfill`,
/// ADR 0065). `Debug` shows references, never values.
#[derive(Debug, Clone)]
pub struct ValidatedDatabase {
    /// `database.url`.
    pub database_url: Secret,
    /// `database.directUrl`, when the file sets it.
    pub database_direct_url: Option<Secret>,
    /// `log.format`.
    pub log_format: LogFormat,
}

fn join(base: &Path, path: &str) -> PathBuf {
    let path = Path::new(path);
    if path.is_absolute() {
        path.to_owned()
    } else {
        base.join(path)
    }
}

impl Config {
    /// The surfaces this configuration mounts: the list, or `[agui]` when none is given.
    pub fn mounted_surfaces(&self) -> Vec<Surface> {
        self.server
            .surfaces
            .clone()
            .unwrap_or_else(|| vec![Surface::Agui])
    }

    /// This configuration with the defaults that depend on other keys filled in, as
    /// `--print-config` shows it: the surfaces, and the attempts a gate allows.
    #[must_use]
    pub fn effective(&self) -> Config {
        let mut config = self.clone();
        config.server.surfaces = Some(self.mounted_surfaces());
        // the pool with every default applied, under its own name (the alias is folded in)
        let pool = self.database.pool_values();
        config.database.max_connections = None;
        config.database.pool = crate::DatabasePool {
            max_connections: Some(pool.max_connections),
            min_connections: Some(pool.min_connections),
            acquire_timeout_ms: Some(pool.acquire_timeout_ms),
            idle_timeout_ms: Some(pool.idle_timeout_ms),
            max_lifetime_ms: Some(pool.max_lifetime_ms),
        };
        config.gate.max_attempts = Some(
            self.gate
                .max_attempts
                .unwrap_or_else(|| DEFAULT_MAX_ATTEMPTS.min(self.gate.max_attempts_cap)),
        );
        config
    }

    /// Pass 3: checks the rules between keys and resolves every secret through `resolver`.
    /// `base_dir` is the directory of the configuration file, which relative paths are relative
    /// to.
    ///
    /// # Errors
    ///
    /// Every error, sorted by key path. None carries a value.
    pub fn validate(
        self,
        base_dir: &Path,
        resolver: &dyn Resolve,
    ) -> Result<Validated, Vec<ConfigError>> {
        let mut checker = Checker {
            errors: Vec::new(),
            base_dir,
            resolver,
        };
        checker.rules(&self);
        let secrets = checker.secrets(&self);
        let prompts = checker.prompts(&self);
        let mut errors = checker.errors;
        match secrets {
            Some(secrets) if errors.is_empty() => Ok(Validated {
                config: self,
                secrets,
                prompts,
                base_dir: base_dir.to_owned(),
            }),
            _ => {
                errors.sort();
                errors.dedup();
                Err(errors)
            }
        }
    }
}

impl Config {
    /// Pass 3 for a process that needs the artifact store and nothing else: only the rules of the
    /// `artifacts` section (the store has its section and the other has none, a bucket, a region,
    /// an endpoint, a prefix and the fetch hosts can be used; the download, presign and upload
    /// settings and the public endpoint, which the server refuses to start with when they are
    /// wrong, so a process that writes to that bucket refuses them too), and only the secrets of the store
    /// (`artifacts.s3.accessKeyId` and `secretAccessKey`) resolved. The database, the agents, the
    /// thread-tools key, the model keys and every other section are neither checked nor read: a
    /// process that does not use them is not given them, and an error about them is not its
    /// business. The file's shape (pass 2) has been checked whole by [`check`](crate::check).
    ///
    /// # Errors
    ///
    /// Every error of the section, sorted by key path. None carries a value.
    pub fn validate_artifacts(
        self,
        base_dir: &Path,
        resolver: &dyn Resolve,
    ) -> Result<ValidatedArtifacts, Vec<ConfigError>> {
        let Some(artifacts) = self.artifacts else {
            return Err(vec![ConfigError::invalid(
                "artifacts",
                "required: this command reads the artifact store from the configuration file",
            )]);
        };
        let mut checker = Checker {
            errors: Vec::new(),
            base_dir,
            resolver,
        };
        // everything the server checks of the section and needs nothing else for: the store, the
        // download and upload settings and the public endpoint. (What an upload needs of the
        // thread-tools surface is the service's business, and is not checked here.)
        checker.artifacts(&artifacts);
        checker.downloads(&artifacts);
        checker.uploads_of_the_section(
            &artifacts,
            self.server.environment == Environment::Production,
        );
        let (s3_access_key_id, s3_secret_access_key) = match (artifacts.store, &artifacts.s3) {
            (ArtifactStoreKind::S3, Some(s3)) => (
                checker.resolve(&s3.access_key_id, "artifacts.s3.accessKeyId", true),
                checker.resolve(&s3.secret_access_key, "artifacts.s3.secretAccessKey", true),
            ),
            _ => (None, None),
        };
        let mut errors = checker.errors;
        if errors.is_empty() {
            Ok(ValidatedArtifacts {
                artifacts,
                s3_access_key_id,
                s3_secret_access_key,
                log_format: self.log.format,
            })
        } else {
            errors.sort();
            errors.dedup();
            Err(errors)
        }
    }
}

impl Config {
    /// Pass 3 for a process that needs the database and the secret store and nothing else: only
    /// the rules of the `secrets` section (the store has its section, every key is an id and 64
    /// hexadecimal characters, `current` names one), and only `database.url` and the keys
    /// resolved. The agents, the thread-tools key, the model keys and every other section are
    /// neither checked nor read: a process that does not use them is not given them. The file's
    /// shape (pass 2) has been checked whole by [`check`](crate::check).
    ///
    /// # Errors
    ///
    /// Every error of the section and of `database.url`, sorted by key path. None carries a
    /// value.
    pub fn validate_user_secrets(
        self,
        base_dir: &Path,
        resolver: &dyn Resolve,
    ) -> Result<ValidatedUserSecrets, Vec<ConfigError>> {
        let Some(section) = self.secrets else {
            return Err(vec![ConfigError::invalid(
                "secrets",
                "required: this command reads the secret store's keys from the configuration file",
            )]);
        };
        let mut checker = Checker {
            errors: Vec::new(),
            base_dir,
            resolver,
        };
        checker.user_secrets(&section);
        let (database_url, database_direct_url) = checker.database(&self.database);
        let keys = checker.user_secret_keys(&section);
        let (openbao_token, openbao_ca) = checker.user_secrets_openbao(&section);
        let mut errors = checker.errors;
        match database_url {
            Some(database_url) if errors.is_empty() => Ok(ValidatedUserSecrets {
                database_url,
                database_direct_url,
                secrets: section,
                keys,
                openbao_token,
                openbao_ca,
                log_format: self.log.format,
            }),
            _ => {
                errors.sort();
                errors.dedup();
                Err(errors)
            }
        }
    }
}

impl Config {
    /// Pass 3 for a process that needs the database and nothing else: only `database.url` is
    /// resolved. The agents, the thread-tools key, the model keys, the secret store and every
    /// other section are neither checked nor read: a process that does not use them is not given
    /// them. The file's shape (pass 2) has been checked whole by [`check`](crate::check).
    ///
    /// # Errors
    ///
    /// Every error of `database.url`, sorted by key path. None carries a value.
    pub fn validate_database(
        self,
        base_dir: &Path,
        resolver: &dyn Resolve,
    ) -> Result<ValidatedDatabase, Vec<ConfigError>> {
        let mut checker = Checker {
            errors: Vec::new(),
            base_dir,
            resolver,
        };
        let (database_url, database_direct_url) = checker.database(&self.database);
        let mut errors = checker.errors;
        match database_url {
            Some(database_url) if errors.is_empty() => Ok(ValidatedDatabase {
                database_url,
                database_direct_url,
                log_format: self.log.format,
            }),
            _ => {
                errors.sort();
                errors.dedup();
                Err(errors)
            }
        }
    }
}

struct Checker<'a> {
    errors: Vec<ConfigError>,
    base_dir: &'a Path,
    resolver: &'a dyn Resolve,
}

impl Checker<'_> {
    fn invalid(&mut self, path: impl Into<String>, reason: impl Into<String>) {
        self.errors.push(ConfigError::invalid(path, reason));
    }

    fn rules(&mut self, cfg: &Config) {
        let surfaces = cfg.mounted_surfaces();
        let mounts = |s: Surface| surfaces.contains(&s);
        let serves = cfg.server.role.runs_control_plane();

        // server
        if cfg.server.listen.parse::<SocketAddr>().is_err() {
            self.invalid("server.listen", "not a socket address like 0.0.0.0:8080");
        }
        self.internal(cfg);
        if let Some(listed) = &cfg.server.surfaces {
            for (i, surface) in listed.iter().enumerate() {
                if listed[..i].contains(surface) {
                    self.invalid(
                        format!("server.surfaces[{i}]"),
                        "a surface is listed more than once",
                    );
                }
            }
        }
        if let Some(url) = &cfg.server.public_url
            && !is_origin(url)
        {
            self.invalid(
                "server.publicUrl",
                "must be an origin such as https://chat.example.com: http or https, a host, no \
                 credentials, path, query or fragment",
            );
        }

        self.database_pool(&cfg.database);
        self.cors(cfg);
        self.min_client_version(cfg);

        // ui.history: the web may not ask for more turns than a page may hold
        for (key, turns) in [
            ("ui.history.initialTurns", cfg.ui.history.initial_turns),
            ("ui.history.pageTurns", cfg.ui.history.page_turns),
        ] {
            if turns > cfg.server.history.max_turns {
                self.invalid(
                    key,
                    "is above server.history.maxTurns, and the server would refuse it",
                );
            }
        }

        // ui.languages (ADR 0085): the interface languages the screens offer. The list is the web's
        // picker, so a tag is held to the shape the client sends (a language, an optional script and
        // an optional region), not to the wider grammar a message may carry. Its size is the
        // schema's (`minItems` 1, `maxItems` MAX_UI_LANGUAGES); the grammar and the case-insensitive
        // uniqueness the schema cannot say are checked here.
        for (i, tag) in cfg.ui.languages.iter().enumerate() {
            if !is_locale_tag(tag) {
                self.invalid(
                    format!("ui.languages[{i}]"),
                    "not a language tag an interface offers (a language, an optional script and an optional region), like en-GB",
                );
            }
            if cfg.ui.languages[..i]
                .iter()
                .any(|earlier| earlier.eq_ignore_ascii_case(tag))
            {
                self.invalid(
                    format!("ui.languages[{i}]"),
                    "a language is listed more than once",
                );
            }
        }

        // agents
        let registry_url = cfg.agents.registry.as_ref().map(|r| r.url.as_str());
        if cfg.agents.file.is_none() && registry_url.is_none() {
            self.invalid(
                "agents.file",
                "required unless agents.registry.url is set (the agents have to come from somewhere)",
            );
        }
        if let Some(url) = registry_url
            && !is_plain_http_url(url)
        {
            self.invalid(
                "agents.registry.url",
                "expected an absolute http:// or https:// URL with a host and no user name or \
                 password, like https://platform.example.com/registry/v1/agents",
            );
        }

        // gate
        if let Some(attempts) = cfg.gate.max_attempts
            && attempts > cfg.gate.max_attempts_cap
        {
            self.invalid("gate.maxAttempts", "is above gate.maxAttemptsCap");
        }

        // usage
        self.usage(&cfg.usage);

        // models and tasks
        for (name, endpoint) in &cfg.models.endpoints {
            let at = format!("models.endpoints.{}", crate::tree::display_key(name));
            if !is_slug(name) {
                self.invalid(
                    &at,
                    "an endpoint name is a slug: a to z, 0 to 9 and -, 1 to 32 characters",
                );
            }
            // a written URL is checked here; one read through a reference is checked once it
            // has been read, with the secrets (`secrets`), under the same key and message
            if let UrlRef::Literal(url) = &endpoint.base_url
                && !is_http_url(url)
            {
                self.invalid(format!("{at}.baseUrl"), BASE_URL_EXPECTED);
            }
        }
        // a task names an endpoint that exists: the model port answers `NotConfigured` for any
        // other, so this check is what makes that a bug and never a configuration outcome
        let tasks = [
            ("tasks.title", cfg.tasks.title.as_ref().map(|t| &t.endpoint)),
            (
                "tasks.description",
                cfg.tasks.description.as_ref().map(|t| &t.endpoint),
            ),
            (
                "tasks.suggestions",
                cfg.tasks.suggestions.as_ref().map(|t| &t.endpoint),
            ),
        ];
        for (path, endpoint) in tasks {
            if let Some(endpoint) = endpoint
                && !cfg.models.endpoints.contains_key(endpoint)
            {
                self.invalid(
                    format!("{path}.endpoint"),
                    "names no endpoint of models.endpoints",
                );
            }
        }

        // promptStatement (ADR 0087)
        self.prompt_statement(cfg);

        // artifacts
        if let Some(artifacts) = &cfg.artifacts {
            self.artifacts(artifacts);
            self.downloads(artifacts);
            self.uploads(
                cfg,
                artifacts,
                mounts(Surface::ThreadTools),
                cfg.server.environment == Environment::Production,
            );
        }

        // secrets
        if let Some(section) = &cfg.secrets {
            self.user_secrets(section);
        }

        // provisioner
        if let Some(section) = &cfg.provisioner {
            self.provisioner(section);
            // ADR 0108: a person's own agent carries their account, and the account is the `sub`.
            // The alphabet alone cannot tell: a user name or another claim passes it.
            if !reads_sub(&cfg.auth) {
                self.invalid(
                    "provisioner",
                    "needs auth.mode jwt with auth.jwt.userClaim: sub: a person's own agent is \
                     charged to the identity provider's sub, never an e-mail address or another \
                     claim (ADR 0108). The owner key moves to the sub with the owner-key \
                     migration (ANR-1524): run `orchestrator owners report` first (ANR-1523)",
                );
            }
        }

        // userToolServers
        if let Some(section) = &cfg.user_tool_servers {
            self.user_tool_servers(cfg, section);
        }

        // threadTools
        let tools = &cfg.thread_tools;
        match (&tools.url, &tools.secret) {
            (Some(_), Some(_)) => {}
            (None, None) if mounts(Surface::ThreadTools) => {
                for key in ["url", "secret"] {
                    self.invalid(
                        format!("threadTools.{key}"),
                        "required when server.surfaces mounts thread-tools (in every role)",
                    );
                }
            }
            (None, None) => {}
            (Some(_), None) => self.invalid(
                "threadTools.secret",
                "required with threadTools.url: set both or neither",
            ),
            (None, Some(_)) => self.invalid(
                "threadTools.url",
                "required with threadTools.secret: set both or neither",
            ),
        }
        if tools.previous_secret.is_some() && tools.secret.is_none() {
            self.invalid(
                "threadTools.previousSecret",
                "needs threadTools.secret: the previous key only verifies",
            );
        }
        if let Some(url) = &tools.url
            && !is_base_url(url)
        {
            self.invalid(
                "threadTools.url",
                "expected an http:// or https:// URL with a host, without credentials, query or fragment",
            );
        }
        self.hosts("threadTools.allowedHosts", tools.allowed_hosts.as_deref());

        // sharing (ADR 0040): a key that does nothing is an error, as ADR 0034 asks
        let sharing = &cfg.sharing;
        if sharing.mode != SharingMode::Disabled && sharing.secret.is_none() {
            self.invalid(
                "sharing.secret",
                "required unless sharing.mode is disabled (a link is made with it)",
            );
        }
        if sharing.previous_secret.is_some() && sharing.secret.is_none() {
            self.invalid(
                "sharing.previousSecret",
                "needs sharing.secret: the previous secret only verifies",
            );
        }
        if sharing.mode != SharingMode::Public {
            for (present, key) in [
                (sharing.public.is_some(), "sharing.public"),
                (sharing.rate_limit.is_some(), "sharing.rateLimit"),
            ] {
                if present {
                    self.invalid(
                        key,
                        "only with sharing.mode public: it would silently do nothing",
                    );
                }
            }
        }

        // mcp
        if mounts(Surface::Mcp) && serves {
            if cfg.mcp.tokens_file.is_none() {
                self.invalid("mcp.tokensFile", "required when server.surfaces mounts mcp");
            }
            if cfg.mcp.allowed_hosts.is_none() {
                self.invalid(
                    "mcp.allowedHosts",
                    "required when server.surfaces mounts mcp",
                );
            }
        }
        self.hosts("mcp.allowedHosts", cfg.mcp.allowed_hosts.as_deref());
        for (i, origin) in cfg.mcp.allowed_origins.iter().enumerate() {
            if !is_allowed_origin(origin) {
                self.invalid(
                    format!("mcp.allowedOrigins[{i}]"),
                    "not an origin: write https://host or https://host:port, with no path",
                );
            }
        }

        // webhooks
        if mounts(Surface::WebhookGeneric) && serves && cfg.webhooks.generic.is_none() {
            self.invalid(
                "webhooks.generic",
                "required when server.surfaces mounts webhook-generic",
            );
        }
        if mounts(Surface::WebhookGithub) && serves && cfg.webhooks.github.is_none() {
            self.invalid(
                "webhooks.github",
                "required when server.surfaces mounts webhook-github",
            );
        }

        self.tool_servers(&cfg.tool_servers);
        self.auth(cfg);
    }

    /// `server.internal` (ADR 0084 decision 5): the run routes' own address, and the agent ids the
    /// tokens are keyed by. The tokens themselves are resolved with the secrets.
    fn internal(&mut self, cfg: &Config) {
        let Some(internal) = &cfg.server.internal else {
            return;
        };
        match internal.listen.parse::<SocketAddr>() {
            Err(_) => self.invalid(
                "server.internal.listen",
                "not a socket address like 0.0.0.0:8081",
            ),
            Ok(addr) => {
                // Port 0 asks the operating system for a port, and two such requests never collide.
                if addr.port() != 0
                    && let Ok(listen) = cfg.server.listen.parse::<SocketAddr>()
                    && listen == addr
                {
                    self.invalid(
                        "server.internal.listen",
                        "is server.listen: one process cannot serve two listeners on one address",
                    );
                }
            }
        }
        // ADR 0108: the meter is answered the person's `sub`, and only a deployment that reads `sub`
        // has one. An e-mail is not an account id (the platform's alphabet has no `@`), so a meter
        // token with any other claim could only ever be refused at the route: it is refused here.
        if internal.meter.is_some() && !reads_sub(&cfg.auth) {
            self.invalid(
                "server.internal.meter",
                "needs auth.mode jwt with auth.jwt.userClaim: sub: the meter is answered the \
                 identity provider's sub, never an e-mail address (ADR 0108). The owner key moves \
                 to the sub with the owner-key migration (ANR-1524): run `orchestrator owners \
                 report` first (ANR-1523)",
            );
        }
        for agent in internal.agents.keys() {
            if !is_agent_id(agent) {
                self.invalid(
                    format!("server.internal.agents.{}", crate::tree::display_key(agent)),
                    "not an agent id: lower-case letters, digits and -, at most 63, starting with \
                     a letter or a digit",
                );
            }
        }
    }

    /// `toolServers[].signing` (ADR 0080): no bearer beside it, a header of its own that no `headers` entry takes, an audience
    /// the contract can carry. The lifetime's bounds are a shape error (`range`), checked before this runs.
    fn tool_server_signing(&mut self, at: &str, server: &ToolServer, signing: &ToolServerSigning) {
        let here = format!("{at}.signing");
        if server.bearer.is_some() {
            self.invalid(
                &here,
                "a server that takes signed requests takes no bearer: signing replaces it",
            );
        }
        if server
            .headers
            .keys()
            .any(|name| name.eq_ignore_ascii_case("tool-request-claims"))
        {
            self.invalid(
                format!("{at}.headers"),
                "Tool-Request-Claims is the header the signed requests carry, set by signing",
            );
        }
        let audience = signing.audience.as_str();
        if audience.is_empty() || audience.len() > 256 || audience.chars().any(char::is_control) {
            self.invalid(
                format!("{here}.audience"),
                "an audience is 1 to 256 bytes of one line: the name the tool server calls itself",
            );
        }
        if !(1..=crate::types::MAX_TOOL_SIGNING_TTL_SECS).contains(&signing.ttl_secs) {
            self.invalid(
                format!("{here}.ttlSecs"),
                "a signed request lives 1 to 60 seconds",
            );
        }
    }

    /// `toolServers` (ADR 0024): ids that tell the servers apart and make `<id>__<tool>` unambiguous,
    /// a URL with no credential in it, an icon that is a small `data:` image, header names the
    /// client can send, tool and agent lists that name something.
    fn tool_servers(&mut self, servers: &[ToolServer]) {
        let mut ids: Vec<&str> = Vec::new();
        for (i, server) in servers.iter().enumerate() {
            let at = format!("toolServers[{i}]");
            if !is_server_id(&server.id) {
                self.invalid(
                    format!("{at}.id"),
                    "an id is a to z, 0 to 9 and -, starting with a letter or a digit, 1 to 31 \
                     characters",
                );
            } else if ids.contains(&server.id.as_str()) {
                self.invalid(format!("{at}.id"), "another server has this id");
            }
            ids.push(&server.id);
            if server.name.trim().is_empty()
                || server.name.chars().count() > 80
                || server.name.chars().any(char::is_control)
            {
                self.invalid(
                    format!("{at}.name"),
                    "a name is 1 to 80 characters of one line, and not blank",
                );
            }
            if let Some(description) = &server.description
                && (description.chars().count() > 500 || description.chars().any(char::is_control))
            {
                self.invalid(
                    format!("{at}.description"),
                    "a description is at most 500 characters of one line",
                );
            }
            if !is_plain_http_url(&server.url)
                || Url::parse(&server.url)
                    .is_ok_and(|u| u.query().is_some() || u.fragment().is_some())
            {
                self.invalid(
                    format!("{at}.url"),
                    "expected an absolute http:// or https:// URL with a host and no user name, \
                     password, query or fragment: a credential goes in bearer or headers",
                );
            }
            if let Some(icon) = &server.icon
                && !is_icon(icon)
            {
                self.invalid(
                    format!("{at}.icon"),
                    format!(
                        "an icon is a data: URI, data:image/svg+xml;base64,... (or image/png, \
                         image/webp), at most {MAX_ICON_BYTES} bytes: an icon at a URL is never \
                         fetched"
                    ),
                );
            }
            if server.bearer.is_some()
                && server
                    .headers
                    .keys()
                    .any(|h| h.eq_ignore_ascii_case("authorization"))
            {
                self.invalid(
                    format!("{at}.headers"),
                    "Authorization is set by bearer, once",
                );
            }
            if let Some(signing) = &server.signing {
                self.tool_server_signing(&at, server, signing);
            }
            let mut names: Vec<String> = Vec::new();
            for name in server.headers.keys() {
                let header = format!("{at}.headers.{}", crate::tree::display_key(name));
                let lower = name.to_ascii_lowercase();
                if !is_header_name(name) {
                    self.invalid(&header, "not a header name: letters, digits and - only");
                } else if RESERVED_HEADERS.contains(&lower.as_str()) {
                    self.invalid(
                        &header,
                        if lower == "authorization" {
                            "Authorization is set by bearer".to_owned()
                        } else {
                            "this header is the orchestrator's own to set".to_owned()
                        },
                    );
                } else if names.contains(&lower) {
                    self.invalid(
                        &header,
                        "the same header is named twice (names do not differ by case)",
                    );
                }
                names.push(lower);
            }
            // (an empty list is a shape error: `minItems`)
            if let Some(tools) = &server.tools {
                for (j, tool) in tools.iter().enumerate() {
                    let tool_at = format!("{at}.tools[{j}]");
                    if !is_tool_name(tool) || server.id.len() + 2 + tool.len() > 64 {
                        self.invalid(
                            &tool_at,
                            "a tool the relay can expose: a to z, A to Z, 0 to 9, _ and -, not \
                             starting with _, and <id>__<tool> at most 64 characters",
                        );
                    } else if tools[..j].contains(tool) {
                        self.invalid(&tool_at, "a tool is listed more than once");
                    }
                }
            }
            if let Some(agents) = &server.agents {
                for (j, agent) in agents.iter().enumerate() {
                    let agent_at = format!("{at}.agents[{j}]");
                    if agent.trim().is_empty() || agent.trim() != agent {
                        self.invalid(
                            &agent_at,
                            "an agent id is not empty and has no space around it",
                        );
                    } else if agents[..j].contains(agent) {
                        self.invalid(&agent_at, "an agent is listed more than once");
                    }
                }
            }
        }
    }

    /// `auth` (ADR 0033): the mode has what it needs, nothing is set that the mode ignores, and
    /// a production process does not trust the identity header.
    fn auth(&mut self, cfg: &Config) {
        let auth = &cfg.auth;
        if let Some(user) = &auth.dev_user {
            if !user.contains('@') {
                self.invalid("auth.devUser", "expected an e-mail address");
            }
            if auth.mode != AuthMode::ProxyHeader {
                self.invalid(
                    "auth.devUser",
                    "only with auth.mode proxy_header: a development identity beside token validation would let anyone in",
                );
            }
        }
        if cfg.server.environment == Environment::Production && auth.mode == AuthMode::ProxyHeader {
            self.invalid(
                "auth.mode",
                "proxy_header is for a single user on a local machine and is refused when \
                 server.environment is production: use jwt (or jwt_or_proxy_header for the \
                 one release of migration)",
            );
        }
        // `internal` authenticates nobody: the loopback listener is the only unauthenticated one
        // this process may serve, and a production process never serves one (ADR 0099 decision 6).
        if auth.mode.is_unauthenticated() {
            if cfg.server.environment == Environment::Production {
                self.invalid(
                    "auth.mode",
                    "internal authenticates nobody: it is refused when server.environment is \
                     production. Use jwt (or proxy_header behind a proxy that strips the header)",
                );
            }
            // A bad address is the shape pass's error; here it is only the address that counts.
            if let Ok(addr) = cfg.server.listen.parse::<SocketAddr>()
                && !addr.ip().is_loopback()
            {
                self.invalid(
                    "auth.mode",
                    format!(
                        "internal has no authenticator, so the listener must be a loopback \
                         address; server.listen (LISTEN_ADDR) is {addr}, which is not loopback. \
                         Bind 127.0.0.1 or [::1], or configure an authenticator (auth.mode jwt)"
                    ),
                );
            }
            // The broker's run routes are a listener of the same process (ADR 0084 decision 5),
            // and theirs defaults to the wildcard: in a mode whose premise is "the loopback
            // only", a port a network reaches is the same mistake as a wildcard `server.listen`.
            if let Some(internal) = &cfg.server.internal
                && let Ok(addr) = internal.listen.parse::<SocketAddr>()
                && !addr.ip().is_loopback()
            {
                self.invalid(
                    "server.internal.listen",
                    format!(
                        "internal has no authenticator, so every listener of this process must \
                         be a loopback address; server.internal.listen is {addr}, which is not \
                         loopback. Bind 127.0.0.1 or [::1], or leave the section out"
                    ),
                );
            }
        }
        self.roles(auth);
        self.signing_clients(auth);
        self.public_origin(cfg);
        match (&auth.jwt, auth.mode.reads_tokens()) {
            (None, true) => self.invalid(
                "auth.jwt",
                format!("required when auth.mode is {}", auth.mode.as_str()),
            ),
            (Some(_), false) => self.invalid(
                "auth.jwt",
                "only with auth.mode jwt or jwt_or_proxy_header: it would silently do nothing",
            ),
            (None, false) => {}
            (Some(jwt), true) => {
                if !is_base_url(&jwt.issuer) {
                    self.invalid(
                        "auth.jwt.issuer",
                        "expected an http:// or https:// URL with a host, without credentials, \
                         query or fragment, like https://idp.example/realms/main",
                    );
                }
                for (i, audience) in jwt.audiences.iter().enumerate() {
                    if audience.trim().is_empty() {
                        self.invalid(
                            format!("auth.jwt.audiences[{i}]"),
                            "an audience is not empty",
                        );
                    }
                }
                if jwt.audiences.is_empty() {
                    self.invalid("auth.jwt.audiences", "at least one audience is needed");
                }
                if let Some(url) = &jwt.jwks_url
                    && !is_plain_http_url(url)
                {
                    self.invalid(
                        "auth.jwt.jwksUrl",
                        "expected an absolute http:// or https:// URL with a host and no user name \
                         or password",
                    );
                }
                // In production the keys that decide who is calling come over TLS only: anyone on
                // the path to a plain-http issuer could serve their own keys.
                if cfg.server.environment == Environment::Production {
                    let plain = |url: &str| url.trim().to_ascii_lowercase().starts_with("http://");
                    if plain(&jwt.issuer) {
                        self.invalid(
                            "auth.jwt.issuer",
                            "an https:// URL when server.environment is production: the issuer's \
                             keys decide who is calling",
                        );
                    }
                    // A cluster-local name (`<service>.<namespace>.svc`, `.svc.cluster.local`) is the
                    // in-cluster address of an issuer whose public name is `auth.jwt.issuer`: the keys
                    // never leave the cluster network, and `iss` is still compared with the public issuer.
                    if jwt
                        .jwks_url
                        .as_deref()
                        .is_some_and(|u| plain(u) && !is_cluster_local_url(u))
                    {
                        self.invalid(
                            "auth.jwt.jwksUrl",
                            "an https:// URL when server.environment is production, or an http:// URL \
                             to a cluster-local name (`<service>.<namespace>.svc`): the issuer's keys \
                             decide who is calling",
                        );
                    }
                }
                if jwt.user_claim.trim().is_empty() {
                    self.invalid("auth.jwt.userClaim", "a claim name is not empty");
                }
                if jwt
                    .roles_claim
                    .as_deref()
                    .is_some_and(|c| c.trim().is_empty())
                {
                    self.invalid("auth.jwt.rolesClaim", "a claim name is not empty");
                }
            }
        }
        self.dpop(cfg);
        self.browser(cfg);
    }

    /// `server.cors` (ADR 0047): an allow-list of exact origins, at least one, never a wildcard.
    /// `usage.prices` (ADR 0065): the currency has the shape of an ISO 4217 code, every price is
    /// a decimal string read exactly, a model is named once, and a label is one the ledger can
    /// hold. The messages are written here and quote nothing of the file.
    fn usage(&mut self, usage: &crate::types::Usage) {
        let Some(prices) = &usage.prices else {
            return;
        };
        if !is_currency(&prices.currency) {
            self.invalid(
                "usage.prices.currency",
                "expected exactly three upper-case ASCII letters, like EUR",
            );
        }
        for (i, entry) in prices.models.iter().enumerate() {
            let at = format!("usage.prices.models[{i}]");
            if let Some(provider) = &entry.provider
                && !is_usage_label(provider)
            {
                self.invalid(format!("{at}.provider"), USAGE_LABEL_EXPECTED);
            }
            if !is_usage_label(&entry.model) {
                self.invalid(format!("{at}.model"), USAGE_LABEL_EXPECTED);
            }
            for (key, text) in [
                ("input", &entry.input),
                ("cachedInput", &entry.cached_input),
                ("output", &entry.output),
            ] {
                self.price(format!("{at}.{key}"), text);
            }
            if let Some(earlier) = prices.models[..i]
                .iter()
                .position(|e| e.provider == entry.provider && e.model == entry.model)
            {
                self.invalid(
                    &at,
                    format!(
                        "prices the same provider and model as usage.prices.models[{earlier}]: a model has one price"
                    ),
                );
            }
        }
        if let Some(sandbox) = &prices.sandbox {
            self.price(
                "usage.prices.sandbox.cpuCoreHour".to_owned(),
                &sandbox.cpu_core_hour,
            );
            self.price("usage.prices.sandbox.gibHour".to_owned(), &sandbox.gib_hour);
        }
    }

    fn price(&mut self, path: String, text: &str) {
        if let Err(e) = crate::price::parse_price(text) {
            self.invalid(path, e.to_string());
        }
    }

    /// `server.minClientVersion`: one to four dotted decimal numbers of at most nine digits.
    fn min_client_version(&mut self, cfg: &Config) {
        let Some(version) = &cfg.server.min_client_version else {
            return;
        };
        let parts: Vec<&str> = version.split('.').collect();
        let ok = parts.len() <= 4
            && parts
                .iter()
                .all(|p| !p.is_empty() && p.len() <= 9 && p.bytes().all(|b| b.is_ascii_digit()));
        if !ok {
            self.invalid(
                "server.minClientVersion",
                "one to four dotted decimal numbers of at most nine digits, such as `1.4.0`, or leave it out",
            );
        }
    }

    fn cors(&mut self, cfg: &Config) {
        let Some(cors) = &cfg.server.cors else {
            return;
        };
        if cors.allowed_origins.is_empty() {
            self.invalid(
                "server.cors.allowedOrigins",
                "at least one origin, or leave server.cors out: an empty list allows nobody",
            );
        }
        let production = cfg.server.environment == Environment::Production;
        for (i, origin) in cors.allowed_origins.iter().enumerate() {
            let at = format!("server.cors.allowedOrigins[{i}]");
            if !is_cors_origin(origin) {
                self.invalid(
                    at,
                    "expected one exact origin, scheme://host[:port], with no path, query, fragment, \
                     credentials or trailing slash, like tauri://localhost; never * or null; an http(s) \
                     one as a browser sends it: lower case, no default port, the host in ASCII",
                );
            } else if production && is_plain_http_origin(origin) && !is_local_origin(origin) {
                self.invalid(
                    at,
                    "an https:// (or an app's own) origin when server.environment is production: \
                     http:// only for localhost, a loopback address or a name under .localhost",
                );
            } else if cors.allowed_origins[..i].contains(origin) {
                self.invalid(at, "an origin is listed more than once");
            }
        }
    }

    /// `auth.dpop` (RFC 9449, ADR 0054): a mode that reads tokens, and public origins that are origins.
    /// The window's numbers are the schema's (`maxAgeSeconds` 1 to 600, `futureSkewSeconds` 0 to 60).
    fn dpop(&mut self, cfg: &Config) {
        let auth = &cfg.auth;
        let Some(dpop) = &auth.dpop else {
            return;
        };
        if !auth.mode.reads_tokens() {
            self.invalid(
                "auth.dpop",
                "only with auth.mode jwt or jwt_or_proxy_header: it would silently do nothing",
            );
        }
        if dpop.public_origins.is_empty() {
            self.invalid(
                "auth.dpop.publicOrigins",
                "at least one origin is needed: a proof is for a URL, and the orchestrator cannot \
                 rebuild the public one behind its proxy",
            );
        }
        let production = cfg.server.environment == Environment::Production;
        for (i, origin) in dpop.public_origins.iter().enumerate() {
            let at = format!("auth.dpop.publicOrigins[{i}]");
            if !is_allowed_origin(origin) {
                self.invalid(
                    at,
                    "expected an http:// or https:// origin with a host, without credentials, path, \
                     query or fragment, like https://chat.example.com",
                );
            } else if production && is_plain_http_origin(origin) && !is_loopback_origin(origin) {
                self.invalid(
                    at,
                    "an https:// origin when server.environment is production (http:// only for \
                     localhost): the people's browsers call this API over TLS",
                );
            }
        }
    }

    /// `auth.browser` (ADR 0054): the web's client of the issuer, which needs tokens and DPoP.
    fn browser(&mut self, cfg: &Config) {
        let auth = &cfg.auth;
        let Some(browser) = &auth.browser else {
            return;
        };
        if !auth.mode.reads_tokens() {
            self.invalid(
                "auth.browser",
                "only with auth.mode jwt or jwt_or_proxy_header: the web signs in at the token issuer",
            );
        }
        if auth.dpop.is_none() {
            self.invalid(
                "auth.browser",
                "needs auth.dpop: the web's tokens are bound to its key (ADR 0054), and a bound token \
                 is refused without it",
            );
        }
        let client_id = browser.client_id.as_str();
        if client_id.is_empty()
            || client_id
                .chars()
                .any(|c| c.is_whitespace() || c.is_control())
        {
            self.invalid(
                "auth.browser.clientId",
                "expected a non-empty client id without spaces",
            );
        }
        if !is_scope(&browser.scope) {
            self.invalid(
                "auth.browser.scope",
                "expected scope tokens separated by single spaces, like \"openid email profile\" \
                 (RFC 6749 section 3.3)",
            );
        }
    }

    /// `server.publicOrigin` (ADR 0087): there, in its normal form, whenever a signing client is
    /// listed, because the `aud` of a signed prompt is never read from a request. An empty value is
    /// no value (fail closed). With no signing client the key may be absent, and a value that is
    /// given is checked all the same.
    fn public_origin(&mut self, cfg: &Config) {
        const KEY: &str = "server.publicOrigin";
        let given = cfg.server.public_origin.as_deref();
        match given.filter(|origin| !origin.is_empty()) {
            None if cfg.auth.signing_clients.is_empty() => {}
            None => self.invalid(
                KEY,
                "required when auth.signingClients lists a client: it is the aud of a signed \
                 prompt, which is never taken from a request",
            ),
            Some(origin) if !is_normal_origin(origin) => self.invalid(
                KEY,
                "expected an origin in its normal form, like https://chat.example.com: http or \
                 https, a lower-case host (an international name as punycode), no default port, \
                 credentials, path, query, fragment or trailing slash",
            ),
            Some(origin)
                if cfg.server.environment == Environment::Production
                    && is_plain_http_origin(origin)
                    && !is_loopback_origin(origin) =>
            {
                self.invalid(
                    KEY,
                    "an https:// origin when server.environment is production (http:// only for \
                     localhost, 127.0.0.1 and [::1])",
                );
            }
            Some(_) => {}
        }
    }

    /// `auth.signingClients` (ADR 0087): client ids that can be told apart, bounded, and never the web's.
    /// An error names the key and the index, never the value.
    fn signing_clients(&mut self, auth: &Auth) {
        if auth.signing_clients.len() > 64 {
            self.invalid("auth.signingClients", "at most 64 clients");
        }
        let mut seen = std::collections::BTreeSet::new();
        for (i, client) in auth.signing_clients.iter().enumerate() {
            let at = format!("auth.signingClients[{i}]");
            if client.is_empty()
                || client.len() > 256
                || !client.bytes().all(|b| b.is_ascii_graphic())
            {
                self.invalid(
                    at,
                    "expected a client id: 1 to 256 printable characters, no space",
                );
            } else if !seen.insert(client.as_str()) {
                self.invalid(at, "a client is listed more than once");
            } else if auth
                .browser
                .as_ref()
                .is_some_and(|b| &b.client_id == client)
            {
                self.invalid(
                    at,
                    "the web's client (auth.browser.clientId) is not a signing client",
                );
            }
        }
    }

    /// `promptStatement` (ADR 0087, the note of 2026-11-25): the statement's `aud` is an origin in
    /// its normal form, the static signer has its files, and **a production process never signs with
    /// the static signer** (it never renews or revokes its certificate; a deployment's signer is
    /// certified by a PKI). An absent section is signing off, and it is the only way to have none.
    fn prompt_statement(&mut self, cfg: &Config) {
        let Some(statement) = &cfg.prompt_statement else {
            return;
        };
        const AUD: &str = "promptStatement.aud";
        if !is_normal_origin(&statement.aud) {
            self.invalid(
                AUD,
                "expected an origin in its normal form, like https://gateway.example.com: http or \
                 https, a lower-case host (an international name as punycode), no default port, \
                 credentials, path, query, fragment or trailing slash",
            );
        } else if cfg.server.environment == Environment::Production
            && is_plain_http_origin(&statement.aud)
            && !is_loopback_origin(&statement.aud)
        {
            self.invalid(
                AUD,
                "an https:// origin when server.environment is production (http:// only for \
                 localhost, 127.0.0.1 and [::1])",
            );
        }
        match statement.signer {
            PromptSignerKind::Static => {
                if cfg.server.environment == Environment::Production {
                    self.invalid(
                        "promptStatement.signer",
                        "the static signer is for tests: it never renews or revokes its \
                         certificate, and is refused when server.environment is production (a \
                         deployment's signer is certified by a PKI, ADR 0087)",
                    );
                }
                if statement.static_signer.is_none() {
                    self.invalid(
                        "promptStatement.static",
                        "required with promptStatement.signer: static: its key and chain",
                    );
                }
            }
        }
    }

    /// `auth.roles` and `auth.defaultRole` (ADR 0033): every role can be told apart, nothing is set
    /// that its role ignores, and the default role is one of the roles.
    fn roles(&mut self, auth: &Auth) {
        use AuthPermission::{AgentInvoke, AgentRead, ArtifactRead, ThreadRead, ThreadWrite};
        let mut names: Vec<&str> = Vec::new();
        match &auth.roles {
            // The built-in roles.
            None => names.extend(["user", "admin"]),
            Some(roles) if roles.is_empty() => self.invalid(
                "auth.roles",
                "at least one role is needed (leave the key out for the built-in user and admin)",
            ),
            Some(roles) => {
                for (name, role) in roles {
                    let at = child("auth.roles", name);
                    // A role is compared exactly: a space around it is a role nobody has.
                    if name.trim().is_empty() || name.trim() != name {
                        self.invalid(&at, "a role name is not empty and has no space around it");
                    }
                    names.push(name);
                    for (i, permission) in role.permissions.iter().enumerate() {
                        if role.permissions[..i].contains(permission) {
                            self.invalid(
                                format!("{at}.permissions[{i}]"),
                                format!("{} is listed twice", permission.as_str()),
                            );
                        }
                    }
                    let holds = |wanted: &[AuthPermission]| {
                        role.permissions.iter().any(|p| wanted.contains(p))
                    };
                    if role.scope.is_some() && !holds(&[ThreadRead, ThreadWrite, ArtifactRead]) {
                        self.invalid(
                            format!("{at}.scope"),
                            "only with a role that holds thread.read, thread.write or \
                             artifact.read: it would silently do nothing",
                        );
                    }
                    if let Some(scopes) = &role.scope {
                        // ADR 0039: no role reaches another person's thread. The key stays for
                        // `version: 1` files, and what it could grant widely is refused by name.
                        let wide = match scopes {
                            AuthScopes::Both(scope) => {
                                vec![(format!("{at}.scope"), *scope)]
                            }
                            AuthScopes::Split(split) => vec![
                                (format!("{at}.scope.read"), split.read),
                                (format!("{at}.scope.write"), split.write),
                            ],
                        };
                        for (key, scope) in wide {
                            if scope == AuthScope::Any {
                                self.invalid(
                                    key,
                                    "any is refused: reading or acting on another person's \
                                     thread is not a permission (ADR 0039); share the thread \
                                     instead",
                                );
                            }
                        }
                    }
                    if role.max_tier.is_some() && !holds(&[AgentInvoke]) {
                        self.invalid(
                            format!("{at}.maxTier"),
                            "only with a role that holds agent.invoke: it would silently do nothing",
                        );
                    }
                    if let Some(agents) = &role.agents {
                        if !holds(&[AgentRead, AgentInvoke]) {
                            self.invalid(
                                format!("{at}.agents"),
                                "only with a role that holds agent.read or agent.invoke: it \
                                 would silently do nothing",
                            );
                        } else if agents.is_empty() {
                            self.invalid(
                                format!("{at}.agents"),
                                "at least one agent id, or \"*\" for every agent",
                            );
                        }
                        for (i, agent) in agents.iter().enumerate() {
                            if agent.trim().is_empty() {
                                self.invalid(
                                    format!("{at}.agents[{i}]"),
                                    "an agent id is not empty",
                                );
                            }
                        }
                    }
                }
            }
        }
        if let Some(Some(default)) = &auth.default_role
            && !names.contains(&default.as_str())
        {
            self.invalid(
                "auth.defaultRole",
                format!("not one of the roles ({})", names.join(", ")),
            );
        }
        // `internal` authenticates nobody, and the one user it answers has no token, so no token's
        // roles: a file that lists `auth.roles` leaves them with none, and every route but
        // `/api/me` is a 403 (ADR 0033). Naming one as the default is the only way to give them a
        // role, so it is what a file with `auth.roles` under this mode must do.
        if auth.mode.is_unauthenticated()
            && auth.roles.is_some()
            && !matches!(&auth.default_role, Some(Some(_)))
        {
            self.invalid(
                "auth.roles",
                "internal authenticates nobody: the one user, local@localhost, has no token and \
                 so no roles from one, and a file that lists auth.roles leaves them with none \
                 (every route but /api/me would be a 403). Name one of them in auth.defaultRole, \
                 or leave auth.roles out for the built-in user and admin",
            );
        }
    }

    /// The store `artifacts.store` names has its section, the other one has none, and what the
    /// section holds can be used.
    fn artifacts(&mut self, artifacts: &Artifacts) {
        let (wanted, other, other_name) = match artifacts.store {
            ArtifactStoreKind::Fs => (artifacts.fs.is_some(), artifacts.s3.is_some(), "s3"),
            ArtifactStoreKind::S3 => (artifacts.s3.is_some(), artifacts.fs.is_some(), "fs"),
        };
        let store = artifacts.store.as_str();
        self.hosts("artifacts.fetchHosts", Some(&artifacts.fetch_hosts));
        if !wanted {
            self.invalid(
                format!("artifacts.{store}"),
                format!("required when artifacts.store is {store}"),
            );
        }
        if other {
            self.invalid(
                format!("artifacts.{other_name}"),
                format!("only with artifacts.store: {other_name}; this file's store is {store}"),
            );
        }
        if let Some(fs) = &artifacts.fs
            && fs.root.trim().is_empty()
        {
            self.invalid("artifacts.fs.root", "must name a directory");
        }
        if let Some(s3) = &artifacts.s3 {
            if !is_bucket_name(&s3.bucket) {
                self.invalid(
                    "artifacts.s3.bucket",
                    "a bucket name is 3 to 63 characters: lower case letters, digits, - and ., \
                     starting and ending with a letter or a digit",
                );
            }
            if !is_slug(&s3.region) {
                self.invalid(
                    "artifacts.s3.region",
                    "a region is a slug: a to z, 0 to 9 and -, 1 to 32 characters (us-east-1)",
                );
            }
            if let Some(endpoint) = &s3.endpoint
                && !is_base_url(endpoint)
            {
                self.invalid(
                    "artifacts.s3.endpoint",
                    "expected an http:// or https:// URL with a host, without credentials, query \
                     or fragment, like https://minio.example.com:9000",
                );
            }
            if let Some(prefix) = &s3.prefix
                && !is_key_prefix(prefix)
            {
                self.invalid(
                    "artifacts.s3.prefix",
                    "a prefix is made of a to z, A to Z, 0 to 9, ., _, - and /, has no .. part and \
                     is at most 128 characters",
                );
            }
        }
    }

    /// `artifacts.s3.publicEndpoint` and `artifacts.upload` (ADR 0058): a public endpoint is an
    /// https URL (http outside production), and an upload needs everything the extension rides on.
    fn uploads(
        &mut self,
        cfg: &Config,
        artifacts: &Artifacts,
        thread_tools_mounted: bool,
        production: bool,
    ) {
        self.uploads_of_the_section(artifacts, production);
        if artifacts.upload.is_none() {
            return;
        }
        if cfg.thread_tools.url.is_none() || cfg.thread_tools.secret.is_none() {
            self.invalid(
                "artifacts.upload",
                "needs threadTools.url and threadTools.secret: the extension rides on thread-tools/v1 \
                 and its upload ids are signed with the thread-tools key",
            );
        }
        if !thread_tools_mounted {
            self.invalid(
                "artifacts.upload",
                "needs the thread-tools surface in server.surfaces: request_upload is a tool of its endpoint",
            );
        }
    }

    /// The part of [`uploads`](Self::uploads) that reads the `artifacts` section and nothing else:
    /// the public endpoint, and the limits, the store and the endpoint an upload needs.
    fn uploads_of_the_section(&mut self, artifacts: &Artifacts, production: bool) {
        let public = artifacts
            .s3
            .as_ref()
            .and_then(|s3| s3.public_endpoint.as_deref());
        if let Some(public) = public {
            if !is_base_url(public) {
                self.invalid(
                    "artifacts.s3.publicEndpoint",
                    "expected an https:// URL with a host, without credentials, query or fragment, \
                     like https://agentic-files.example.com",
                );
            } else if production && !public.trim().to_ascii_lowercase().starts_with("https://") {
                self.invalid(
                    "artifacts.s3.publicEndpoint",
                    "an https:// URL when server.environment is production: a presigned URL is a \
                     credential for its minutes and the files travel on it",
                );
            }
        }
        let Some(upload) = &artifacts.upload else {
            return;
        };
        if !(1..=MAX_UPLOAD_BYTES_LIMIT).contains(&upload.max_bytes) {
            self.invalid(
                "artifacts.upload.maxBytes",
                format!("from 1 to {MAX_UPLOAD_BYTES_LIMIT} (5 GiB, what one S3 PUT takes)"),
            );
        } else if upload.max_bytes > artifacts.max_per_job_bytes {
            self.invalid(
                "artifacts.upload.maxBytes",
                format!(
                    "more than artifacts.maxPerJobBytes ({}): a file larger than a job may keep \
                     could never be kept; raise artifacts.maxPerJobBytes or lower this",
                    artifacts.max_per_job_bytes
                ),
            );
        }
        if !(MIN_UPLOAD_TTL_SECS..=MAX_UPLOAD_TTL_SECS).contains(&upload.ttl_secs) {
            self.invalid(
                "artifacts.upload.ttlSecs",
                format!("from {MIN_UPLOAD_TTL_SECS} to {MAX_UPLOAD_TTL_SECS} seconds"),
            );
        }
        if artifacts.store != ArtifactStoreKind::S3 {
            self.invalid(
                "artifacts.upload",
                "needs artifacts.store: s3: the directory store cannot presign a URL",
            );
        } else if public.is_none() {
            self.invalid(
                "artifacts.upload",
                "needs artifacts.s3.publicEndpoint: the host of the presigned URLs, which an agent \
                 reaches the bucket at",
            );
        }
    }

    /// `artifacts.s3.downloads` and `artifacts.s3.presignTtlSecs` (ADR 0058, A1): a redirect needs the
    /// host the browser is sent to, and the lifetime of its URL is a number a signature can carry.
    fn downloads(&mut self, artifacts: &Artifacts) {
        let Some(s3) = &artifacts.s3 else {
            return;
        };
        if !(MIN_PRESIGN_TTL_SECS..=MAX_PRESIGN_TTL_SECS).contains(&s3.presign_ttl_secs) {
            self.invalid(
                "artifacts.s3.presignTtlSecs",
                format!("from {MIN_PRESIGN_TTL_SECS} to {MAX_PRESIGN_TTL_SECS} seconds"),
            );
        }
        if s3.downloads == ArtifactDownloads::Redirect && s3.public_endpoint.is_none() {
            self.invalid(
                "artifacts.s3.downloads",
                "redirect needs artifacts.s3.publicEndpoint: the host the browser is sent to",
            );
        }
    }

    fn hosts(&mut self, path: &str, hosts: Option<&[String]>) {
        for (i, host) in hosts.unwrap_or_default().iter().enumerate() {
            if !is_authority(host) {
                self.invalid(
                    format!("{path}[{i}]"),
                    "not a host name or address, with or without a port (no scheme, path, \
                     wildcard or credentials): write orch.example.com or orch.example.com:8443",
                );
            }
        }
    }

    /// The tokens of `server.internal` (ADR 0084 decision 5): the orchestrator's own and one per
    /// agent, each at least as long as a key, and no two callers sharing one. The door compares
    /// the orchestrator's token first, so a duplicate would silently make one caller another.
    fn internal_tokens(&mut self, cfg: &Config) -> InternalTokens {
        let Some(section) = &cfg.server.internal else {
            return (None, BTreeMap::new(), None, None);
        };
        let token = self.resolve(&section.token, "server.internal.token", true);
        if let Some(token) = &token {
            self.at_least(token, "server.internal.token");
        }
        let mut agents = BTreeMap::new();
        for (agent, reference) in &section.agents {
            let at = format!("server.internal.agents.{}", crate::tree::display_key(agent));
            if let Some(secret) = self.resolve(reference, &at, true) {
                self.at_least(&secret, &at);
                agents.insert(agent.clone(), secret);
            }
        }
        let meter = section.meter.as_ref().and_then(|reference| {
            let secret = self.resolve(reference, "server.internal.meter", true)?;
            self.at_least(&secret, "server.internal.meter");
            Some(secret)
        });
        let injector = section.injector.as_ref().and_then(|reference| {
            let secret = self.resolve(reference, "server.internal.injector", true)?;
            self.at_least(&secret, "server.internal.injector");
            Some(secret)
        });
        let mut seen: Vec<(String, &str)> = Vec::new();
        if let Some(token) = &token {
            seen.push(("server.internal.token".to_owned(), token.expose()));
        }
        if let Some(injector) = &injector {
            if seen.iter().any(|(_, value)| *value == injector.expose()) {
                self.invalid(
                    "server.internal.injector",
                    "is the same token as another caller of the run routes: each caller has its own",
                );
            } else {
                seen.push(("server.internal.injector".to_owned(), injector.expose()));
            }
        }
        if let Some(meter) = &meter {
            if seen.iter().any(|(_, value)| *value == meter.expose()) {
                self.invalid(
                    "server.internal.meter",
                    "is the same token as another caller of the run routes: each caller has its own",
                );
            } else {
                seen.push(("server.internal.meter".to_owned(), meter.expose()));
            }
        }
        for (agent, secret) in &agents {
            let at = format!("server.internal.agents.{}", crate::tree::display_key(agent));
            if seen.iter().any(|(_, value)| *value == secret.expose()) {
                self.invalid(
                    &at,
                    "is the same token as another caller of the run routes: each caller has its own",
                );
            } else {
                seen.push((at, secret.expose()));
            }
        }
        (token, agents, meter, injector)
    }

    /// Resolves every secret the process uses. `None` when `database.url` cannot be.
    fn secrets(&mut self, cfg: &Config) -> Option<Secrets> {
        let surfaces = cfg.mounted_surfaces();
        let serves = cfg.server.role.runs_control_plane();
        let generic_mounted = serves && surfaces.contains(&Surface::WebhookGeneric);
        let github_mounted = serves && surfaces.contains(&Surface::WebhookGithub);

        let (database_url, database_direct_url) = self.database(&cfg.database);
        let (registry_token, registry_agent_token) = match &cfg.agents.registry {
            Some(registry) => (
                self.optional(&registry.token, "agents.registry.token"),
                self.optional(&registry.agent_token, "agents.registry.agentToken"),
            ),
            None => (None, None),
        };
        let thread_tools_secret = self.optional(&cfg.thread_tools.secret, "threadTools.secret");
        let thread_tools_previous_secret = self.optional(
            &cfg.thread_tools.previous_secret,
            "threadTools.previousSecret",
        );
        for (secret, path) in [
            (&thread_tools_secret, "threadTools.secret"),
            (&thread_tools_previous_secret, "threadTools.previousSecret"),
        ] {
            if let Some(secret) = secret {
                self.at_least(secret, path);
            }
        }
        if let (Some(current), Some(previous)) =
            (&thread_tools_secret, &thread_tools_previous_secret)
            && current.expose() == previous.expose()
        {
            self.invalid(
                "threadTools.previousSecret",
                "is the same as threadTools.secret",
            );
        }
        // the secrets of a link (ADR 0040): as long as a key, and never the key of another purpose
        let sharing_secret = self.optional(&cfg.sharing.secret, "sharing.secret");
        let sharing_previous_secret =
            self.optional(&cfg.sharing.previous_secret, "sharing.previousSecret");
        for (secret, path) in [
            (&sharing_secret, "sharing.secret"),
            (&sharing_previous_secret, "sharing.previousSecret"),
        ] {
            if let Some(secret) = secret {
                self.at_least(secret, path);
            }
        }
        if let (Some(current), Some(previous)) = (&sharing_secret, &sharing_previous_secret)
            && current.expose() == previous.expose()
        {
            self.invalid("sharing.previousSecret", "is the same as sharing.secret");
        }
        for (secret, path) in [
            (&sharing_secret, "sharing.secret"),
            (&sharing_previous_secret, "sharing.previousSecret"),
        ] {
            let Some(secret) = secret else { continue };
            for (tools, name) in [
                (&thread_tools_secret, "threadTools.secret"),
                (&thread_tools_previous_secret, "threadTools.previousSecret"),
            ] {
                if tools
                    .as_ref()
                    .is_some_and(|t| t.expose() == secret.expose())
                {
                    self.invalid(
                        path,
                        format!(
                            "is the same as {name}: a link and a tool token are not made with one key"
                        ),
                    );
                }
            }
        }
        // the credentials of the S3 store; the section of another store is already an error
        let (s3_access_key_id, s3_secret_access_key) = match &cfg.artifacts {
            Some(artifacts) if artifacts.store == ArtifactStoreKind::S3 => match &artifacts.s3 {
                Some(s3) => (
                    self.resolve(&s3.access_key_id, "artifacts.s3.accessKeyId", true),
                    self.resolve(&s3.secret_access_key, "artifacts.s3.secretAccessKey", true),
                ),
                None => (None, None),
            },
            _ => (None, None),
        };
        let mut model_api_keys = BTreeMap::new();
        for (name, endpoint) in &cfg.models.endpoints {
            let path = format!("models.endpoints.{}.apiKey", crate::tree::display_key(name));
            if let Some(secret) = self.optional(&endpoint.api_key, &path) {
                model_api_keys.insert(name.clone(), secret);
            }
        }
        let mut model_base_urls = BTreeMap::new();
        for (name, endpoint) in &cfg.models.endpoints {
            let UrlRef::Ref(reference) = &endpoint.base_url else {
                continue;
            };
            let path = format!(
                "models.endpoints.{}.baseUrl",
                crate::tree::display_key(name)
            );
            if let Some(url) = self.resolve(reference, &path, true) {
                // never the value in the message: it is the address the deployment keeps private
                if is_http_url(url.expose()) {
                    model_base_urls.insert(name.clone(), url);
                } else {
                    self.invalid(&path, BASE_URL_EXPECTED);
                }
            }
        }
        let (internal_token, internal_agent_tokens, internal_meter_token, internal_injector_token) =
            self.internal_tokens(cfg);
        let webhook_generic = match &cfg.webhooks.generic {
            Some(section) if serves => self.list(
                &section.secrets,
                "webhooks.generic.secrets",
                generic_mounted,
            ),
            _ => Vec::new(),
        };
        let webhook_github = match &cfg.webhooks.github {
            Some(section) if serves => {
                self.list(&section.secrets, "webhooks.github.secrets", github_mounted)
            }
            _ => Vec::new(),
        };
        let mut tool_servers = BTreeMap::new();
        for (i, server) in cfg.tool_servers.iter().enumerate() {
            let at = format!("toolServers[{i}]");
            let bearer = self.optional(&server.bearer, &format!("{at}.bearer"));
            let mut headers = Vec::new();
            for (name, reference) in &server.headers {
                let path = format!("{at}.headers.{}", crate::tree::display_key(name));
                if let Some(secret) = self.resolve(reference, &path, true) {
                    // A value the HTTP client cannot send (a newline in a file, a control
                    // character) is refused here, naming the key, never the value.
                    if is_header_value(secret.expose()) {
                        headers.push((name.clone(), secret));
                    } else {
                        self.invalid(&path, "the value is not one a header can hold");
                    }
                }
            }
            if let Some(bearer) = &bearer
                && !is_header_value(bearer.expose())
            {
                self.invalid(
                    format!("{at}.bearer"),
                    "the value is not one a header can hold",
                );
            }
            let signing_key = server.signing.as_ref().and_then(|signing| {
                let path = format!("{at}.signing.key");
                let key = self.resolve(&signing.key, &path, true)?;
                if key.expose().trim().is_empty() {
                    self.invalid(&path, "the key is empty");
                    return None;
                }
                Some(key)
            });
            if bearer.is_some() || !headers.is_empty() || signing_key.is_some() {
                tool_servers.insert(
                    server.id.clone(),
                    ToolServerSecrets {
                        bearer,
                        headers,
                        signing_key,
                    },
                );
            }
        }
        let user_secret_keys = match &cfg.secrets {
            Some(section) => self.user_secret_keys(section),
            None => Vec::new(),
        };
        let (openbao_token, openbao_ca) = match &cfg.secrets {
            Some(section) => self.user_secrets_openbao(section),
            None => (None, None),
        };
        let (prompt_statement_key, prompt_statement_chain) = match &cfg.prompt_statement {
            Some(statement) if statement.signer == PromptSignerKind::Static => {
                match &statement.static_signer {
                    Some(signer) => (
                        self.resolve(&signer.key, "promptStatement.static.key", true),
                        self.pem_file(Some(signer.chain.as_str()), "promptStatement.static.chain"),
                    ),
                    None => (None, None),
                }
            }
            _ => (None, None),
        };
        let (provisioner_client_secret, provisioner_openbao_ca, provisioner_server_ca) =
            match &cfg.provisioner {
                Some(Provisioner {
                    credentials: ProvisionerCredentials::DevOidc { client_secret, .. },
                    ..
                }) => (
                    self.resolve(client_secret, "provisioner.credentials.clientSecret", true),
                    None,
                    None,
                ),
                Some(Provisioner {
                    credentials:
                        ProvisionerCredentials::OpenbaoPki {
                            ca_file,
                            server_ca_file,
                            ..
                        },
                    ..
                }) => (
                    None,
                    self.pem_file(ca_file.as_deref(), "provisioner.credentials.caFile"),
                    self.pem_file(
                        server_ca_file.as_deref(),
                        "provisioner.credentials.serverCaFile",
                    ),
                ),
                None => (None, None, None),
            };
        Some(Secrets {
            database_url: database_url?,
            database_direct_url,
            registry_token,
            registry_agent_token,
            thread_tools_secret,
            thread_tools_previous_secret,
            sharing_secret,
            sharing_previous_secret,
            s3_access_key_id,
            s3_secret_access_key,
            model_api_keys,
            model_base_urls,
            internal_token,
            internal_agent_tokens,
            internal_meter_token,
            internal_injector_token,
            webhook_generic,
            webhook_github,
            tool_servers,
            user_secret_keys,
            openbao_token,
            openbao_ca,
            provisioner_client_secret,
            provisioner_openbao_ca,
            provisioner_server_ca,
            prompt_statement_key,
            prompt_statement_chain,
        })
    }

    /// A file of PEM certificates, read: `None` when the key is absent, an error naming `path` when
    /// the file cannot be read or holds no certificate.
    fn pem_file(&mut self, file: Option<&str>, path: &str) -> Option<Secret> {
        let secret = self.resolve(&SecretRef::File(file?.to_owned()), path, true)?;
        if secret.expose().contains("-----BEGIN CERTIFICATE-----") {
            Some(secret)
        } else {
            self.invalid(
                path,
                "the file holds no PEM certificate (-----BEGIN CERTIFICATE-----)",
            );
            None
        }
    }

    /// `provisioner`: a URL the adapter can use, each kind once and with a form, and the
    /// credentials' endpoint and ids. Whether the issuer answers is for the process to find out.
    fn provisioner(&mut self, section: &Provisioner) {
        let url_ok = |text: &str| {
            url::Url::parse(text.trim()).is_ok_and(|u| {
                matches!(u.scheme(), "http" | "https")
                    && u.host_str().is_some()
                    && u.username().is_empty()
                    && u.password().is_none()
            })
        };
        if !url_ok(&section.url) {
            self.invalid(
                "provisioner.url",
                "expected an absolute http:// or https:// URL with a host and no user name or password",
            );
        }
        for (i, kind) in section.kinds.iter().enumerate() {
            if section.kinds[..i].contains(kind) {
                self.invalid(
                    format!("provisioner.kinds[{i}]"),
                    "is listed more than once",
                );
            }
            match section.forms.get(kind) {
                None => self.invalid(
                    format!("provisioner.forms.{}", kind.as_str()),
                    "a kind that is provisioned needs its agent form",
                ),
                Some(form) => {
                    if let Some(key) = ["name", "owner", "account", "suspend"]
                        .into_iter()
                        .find(|key| form.contains_key(*key))
                    {
                        self.invalid(
                            format!("provisioner.forms.{}.{key}", kind.as_str()),
                            "the orchestrator sets name, owner, account and suspend: leave it out",
                        );
                    }
                }
            }
        }
        for kind in section.forms.keys() {
            if !section.kinds.contains(kind) {
                self.invalid(
                    format!("provisioner.forms.{}", kind.as_str()),
                    "a form for a kind that is not in provisioner.kinds",
                );
            }
        }
        match &section.credentials {
            ProvisionerCredentials::DevOidc {
                token_url,
                client_id,
                ..
            } => {
                if !url_ok(token_url) {
                    self.invalid(
                        "provisioner.credentials.tokenUrl",
                        "expected an absolute http:// or https:// URL with a host and no user name or password",
                    );
                }
                if client_id.trim().is_empty() {
                    self.invalid("provisioner.credentials.clientId", "must not be blank");
                }
            }
            ProvisionerCredentials::OpenbaoPki {
                address,
                kubernetes_mount,
                auth_role,
                service_account_token_file,
                pki_mount,
                pki_role,
                spiffe_id,
                ttl_secs,
                renewal_margin_secs,
                ..
            } => {
                // The workload certificate is presented on the TLS connection: an `http` URL has
                // none, and a platform reached in the clear would be sent no identity at all.
                if !url::Url::parse(section.url.trim()).is_ok_and(|u| u.scheme() == "https") {
                    self.invalid(
                        "provisioner.url",
                        "must be an https:// URL when the credentials are openbao-pki: the \
                         certificate is presented on the TLS connection",
                    );
                }
                if !is_openbao_address(address) {
                    self.invalid(
                        "provisioner.credentials.address",
                        "expected an https URL with a host, at most 2 KiB, with no user name, \
                         password, query or fragment: the service-account token goes to it",
                    );
                }
                if !is_openbao_mount(kubernetes_mount) {
                    self.invalid(
                        "provisioner.credentials.kubernetesMount",
                        "parts of A-Z a-z 0-9 . _ - joined by single /, 1 to 128 characters",
                    );
                }
                if !is_openbao_mount(pki_mount) {
                    self.invalid(
                        "provisioner.credentials.pkiMount",
                        "parts of A-Z a-z 0-9 . _ - joined by single /, 1 to 128 characters",
                    );
                }
                for (key, role) in [("authRole", auth_role), ("pkiRole", pki_role)] {
                    if role.contains('/') || !is_openbao_mount(role) {
                        self.invalid(
                            format!("provisioner.credentials.{key}"),
                            "1 to 128 characters of A-Z a-z 0-9 . _ -",
                        );
                    }
                }
                let is_spiffe = spiffe_id.len() <= 2048
                    && url::Url::parse(spiffe_id).is_ok_and(|u| {
                        u.scheme() == "spiffe"
                            && u.host_str()
                                .is_some_and(|h| !h.is_empty() && h == h.to_ascii_lowercase())
                            && u.port().is_none()
                            && u.username().is_empty()
                            && u.password().is_none()
                            && u.query().is_none()
                            && u.fragment().is_none()
                            && u.path().len() > 1
                            && u.as_str() == spiffe_id
                    });
                if !is_spiffe {
                    self.invalid(
                        "provisioner.credentials.spiffeId",
                        "expected spiffe://<trust domain>/<path> in its plain form (lower-case \
                         host, a path, no user name, port, query or fragment)",
                    );
                }
                if service_account_token_file
                    .as_deref()
                    .is_some_and(|file| !file.starts_with('/'))
                {
                    self.invalid(
                        "provisioner.credentials.serviceAccountTokenFile",
                        "must be an absolute path: it is read at each login, not at startup",
                    );
                }
                if !(60..=604_800).contains(ttl_secs) {
                    self.invalid(
                        "provisioner.credentials.ttlSecs",
                        "expected 60 to 604800 seconds",
                    );
                }
                if renewal_margin_secs >= ttl_secs || *renewal_margin_secs == 0 {
                    self.invalid(
                        "provisioner.credentials.renewalMarginSecs",
                        "must be at least 1 and less than ttlSecs, so that a certificate is \
                         renewed before it expires and not at every call",
                    );
                }
            }
        }
    }

    /// `userToolServers` (ADR 0046): the lists are host patterns the egress guard reads, the plain
    /// `http` switch is not on in production, the OAuth client has a name and (when it has one) a
    /// metadata URL the broker can use, and, when the feature is on, no deployment server has an id
    /// that a person's server has. Checked whether the section is on or off, so that a typo is heard
    /// now and not on the day it is turned on (only the id rule needs `enabled`).
    fn user_tool_servers(&mut self, cfg: &Config, section: &UserToolServers) {
        for (list, name) in [
            (&section.egress.allow, "allow"),
            (&section.egress.deny, "deny"),
        ] {
            for (i, entry) in list.iter().enumerate() {
                let at = format!("userToolServers.egress.{name}[{i}]");
                if !is_host_pattern(entry) {
                    self.invalid(
                        &at,
                        "not a host pattern: a host name (mcp.example.com), an address \
                         (203.0.113.7 or [2001:db8::7]) or *. and a domain (*.example.com)",
                    );
                } else if list[..i].contains(entry) {
                    self.invalid(&at, "is listed more than once");
                }
            }
        }
        if section.egress.allow_http && cfg.server.environment == Environment::Production {
            self.invalid(
                "userToolServers.egress.allowHttp",
                "refused when server.environment is production: a person's credential would \
                 travel in the clear (ADR 0046)",
            );
        }
        let name = &section.oauth.client_name;
        if name.trim().is_empty() || name.chars().count() > 80 || name.chars().any(char::is_control)
        {
            self.invalid(
                "userToolServers.oauth.clientName",
                "a name is 1 to 80 characters of one line, and not blank",
            );
        }
        let production = cfg.server.environment == Environment::Production;
        let callback = cfg.user_tool_callback_url();
        let explicit = section.oauth.callback_url.as_deref();
        if explicit.is_some_and(|url| !is_oauth_callback_url(url, production)) {
            self.invalid(
                "userToolServers.oauth.callbackUrl",
                if production {
                    "expected an https URL with a host, at most 2 KiB, with no user name, \
                     password, query or fragment: the address the browser comes back to after a \
                     person authorizes a server"
                } else {
                    "expected an https URL, or an http URL on 127.0.0.1 or [::1] (the loopback \
                     address is not the name localhost), with a host, at most 2 KiB, with no user \
                     name, password, query or fragment: the address the browser comes back to \
                     after a person authorizes a server"
                },
            );
        } else if explicit.is_some_and(|url| !has_callback_path(url)) {
            // the router serves the callback at one path (axum matches exactly), so any other path
            // ends every authorization at a 404 and makes the document list a redirect nobody serves
            self.invalid(
                "userToolServers.oauth.callbackUrl",
                format!(
                    "its path must be {OAUTH_CALLBACK_PATH}, the only path the orchestrator \
                     serves the callback at (and the edge lets through): the key may name another \
                     origin, not another path"
                ),
            );
        } else if section.enabled && cfg.secrets.is_some() {
            // credentials are kept here, so an `oauth2` server can be added and has to be authorized
            match (&callback, &section.oauth.callback_url) {
                (None, _) => self.invalid(
                    "userToolServers.oauth.callbackUrl",
                    "required when userToolServers.enabled and secrets are set, unless \
                     server.publicUrl is: where the browser comes back to after a person \
                     authorizes a server (server.publicUrl and /api/user-tool-servers/oauth/callback \
                     by default)",
                ),
                (Some(url), None) if !is_oauth_callback_url(url, production) => self.invalid(
                    "server.publicUrl",
                    "with /api/user-tool-servers/oauth/callback is not an address OAuth takes as \
                     a redirect (https, or http on 127.0.0.1 or [::1], the latter outside \
                     production): use such an origin or set userToolServers.oauth.callbackUrl",
                ),
                _ => {}
            }
        }
        if let Some(url) = &section.oauth.client_metadata_url {
            if !is_client_metadata_url(url) {
                self.invalid(
                    "userToolServers.oauth.clientMetadataUrl",
                    "expected an https URL with a host and a path (not just /), at most 2 KiB, \
                     with no user name, password or fragment: an authorization server is given it \
                     as the client_id",
                );
            } else {
                self.client_metadata_url(url, callback.as_deref());
            }
        }
        if section.enabled {
            for (i, server) in cfg.tool_servers.iter().enumerate() {
                if server.id.starts_with("u-") {
                    self.invalid(
                        format!("toolServers[{i}].id"),
                        "starts with u-, which is how the ids of people's own servers begin while \
                         userToolServers.enabled is true: the two must never meet in <id>__<tool>",
                    );
                }
            }
        }
    }

    /// The orchestrator serves the Client ID Metadata Document at the path of `url`, so the path must
    /// be one nothing else is served at and the origin one the orchestrator is reached at (the
    /// origin of the OAuth callback, which the document lists as the redirect URI).
    fn client_metadata_url(&mut self, url: &str, callback: Option<&str>) {
        let Ok(parsed) = Url::parse(url) else {
            return;
        };
        let path = parsed.path();
        if let Some(prefix) = CLIENT_METADATA_RESERVED_PATHS
            .iter()
            .find(|p| path == **p || path.starts_with(&format!("{p}/")))
        {
            self.invalid(
                "userToolServers.oauth.clientMetadataUrl",
                format!(
                    "its path is under {prefix}, which the orchestrator or its edge serves \
                     already: pick another, such as /oauth/client-metadata.json"
                ),
            );
        }
        // with no callback known there is nothing to compare (when credentials are kept the rule
        // above has asked for one)
        match callback.and_then(|c| Url::parse(c).ok()) {
            None => {}
            Some(callback) if callback.origin() != parsed.origin() => self.invalid(
                "userToolServers.oauth.clientMetadataUrl",
                "must be on the origin of the OAuth callback (the orchestrator serves the \
                 document there, and the edge lets a GET of its path through): publish the \
                 document elsewhere yourself and leave this key out, or use the same origin",
            ),
            Some(_) => {}
        }
    }

    /// The rules of `secrets` that need no secret read: the store has its section and no other, ids
    /// are of a small alphabet and not repeated, `current` names a key; for OpenBao, an `https`
    /// address and a mount of the alphabet the adapter writes paths in.
    fn user_secrets(&mut self, section: &UserSecrets) {
        let store = section.store.as_str();
        let other = match section.store {
            SecretStoreKind::Pg => section.openbao.is_some().then_some("openbao"),
            SecretStoreKind::Openbao => section.pg.is_some().then_some("pg"),
        };
        if let Some(other) = other {
            self.invalid(
                format!("secrets.{other}"),
                format!("is not used with secrets.store {store}: leave it out"),
            );
        }
        match section.store {
            SecretStoreKind::Pg => self.user_secrets_pg(section),
            SecretStoreKind::Openbao => {
                let Some(bao) = &section.openbao else {
                    self.invalid(
                        "secrets.openbao",
                        "required when secrets.store is openbao: the server's address and the token",
                    );
                    return;
                };
                if !is_openbao_address(&bao.address) {
                    self.invalid(
                        "secrets.openbao.address",
                        "must be an https URL with a host, no credential, query or fragment: the \
                         token is sent with every call and never in the clear",
                    );
                }
                if !is_openbao_mount(&bao.mount) {
                    self.invalid(
                        "secrets.openbao.mount",
                        "is 1 to 128 characters of A-Z, a-z, 0-9, '.', '_', '-' and '/', not \
                         starting or ending with '/' and with no empty part",
                    );
                }
            }
        }
    }

    fn user_secrets_pg(&mut self, section: &UserSecrets) {
        let store = section.store.as_str();
        let Some(pg) = &section.pg else {
            self.invalid(
                format!("secrets.{store}"),
                format!("required when secrets.store is {store}"),
            );
            return;
        };
        for (i, key) in pg.keys.iter().enumerate() {
            let at = format!("secrets.pg.keys[{i}].id");
            if !is_key_id(&key.id) {
                self.invalid(
                    &at,
                    "a key id is 1 to 64 characters of A-Z, a-z, 0-9, '.', '_' and '-'",
                );
            } else if let Some(first) = pg.keys[..i].iter().position(|k| k.id == key.id) {
                self.invalid(&at, format!("is the same as secrets.pg.keys[{first}].id"));
            }
        }
        if !pg.keys.iter().any(|key| key.id == pg.current) {
            self.invalid("secrets.pg.current", "names no key of secrets.pg.keys");
        }
    }

    /// Resolves `secrets.openbao.token` (required, a secret) and reads `secrets.openbao.caFile`
    /// (when named). Nothing when the store is not `openbao`. An error names the key and never the
    /// value.
    fn user_secrets_openbao(&mut self, section: &UserSecrets) -> (Option<Secret>, Option<Secret>) {
        let Some(bao) = section
            .openbao
            .as_ref()
            .filter(|_| section.store == SecretStoreKind::Openbao)
        else {
            return (None, None);
        };
        let token = self.resolve(&bao.token, "secrets.openbao.token", true);
        let ca = bao.ca_file.as_ref().and_then(|file| {
            let secret = self.resolve(
                &SecretRef::File(file.clone()),
                "secrets.openbao.caFile",
                true,
            )?;
            if secret.expose().contains("-----BEGIN CERTIFICATE-----") {
                Some(secret)
            } else {
                self.invalid(
                    "secrets.openbao.caFile",
                    "the file holds no PEM certificate (-----BEGIN CERTIFICATE-----)",
                );
                None
            }
        });
        (token, ca)
    }

    /// Resolves the keys of `secrets.pg`: each is 64 hexadecimal characters. A key that does not
    /// resolve is an error naming its reference; one that does and is not a key is an error that
    /// says what a key is, and never what it read.
    fn user_secret_keys(&mut self, section: &UserSecrets) -> Vec<UserSecretKeyValue> {
        let Some(pg) = &section.pg else {
            return Vec::new();
        };
        let mut keys = Vec::new();
        for (i, key) in pg.keys.iter().enumerate() {
            let path = format!("secrets.pg.keys[{i}].key");
            let Some(secret) = self.resolve(&key.key, &path, true) else {
                continue;
            };
            if !is_hex_key(secret.expose()) {
                self.invalid(
                    &path,
                    "the secret is not 64 hexadecimal characters (32 bytes): generate one with \
                     `openssl rand -hex 32`",
                );
            } else if is_zero_key(secret.expose()) {
                self.invalid(
                    &path,
                    "the secret is all zero bytes, which is no key: generate one with \
                     `openssl rand -hex 32`",
                );
            } else {
                keys.push(UserSecretKeyValue {
                    id: key.id.clone(),
                    key: secret,
                });
            }
        }
        keys
    }

    /// `database.url` and `database.directUrl`, resolved. The direct URL must not be the text of the
    /// pooled one: the file would say two endpoints and mean one, and every migration would go through
    /// the pooler it was meant to avoid. The error names the key and carries no value.
    fn database(&mut self, database: &Database) -> (Option<Secret>, Option<Secret>) {
        let url = self.resolve(&database.url, "database.url", true);
        let direct = self.optional(&database.direct_url, "database.directUrl");
        if let (Some(url), Some(direct)) = (&url, &direct)
            && url.expose() == direct.expose()
        {
            self.invalid(
                "database.directUrl",
                "is the same as database.url: leave it out when there is no pooler in front of the database",
            );
        }
        (url, direct)
    }

    /// The rules between the pool's keys: the alias and `pool.maxConnections` say one number, and
    /// the minimum is not above the size.
    fn database_pool(&mut self, database: &Database) {
        if let (Some(alias), Some(new)) = (database.max_connections, database.pool.max_connections)
            && alias != new
        {
            self.invalid(
                "database.maxConnections",
                "is the alias of database.pool.maxConnections and says another number: set one of them",
            );
        }
        let values = database.pool_values();
        if values.min_connections > values.max_connections {
            self.invalid(
                "database.pool.minConnections",
                format!(
                    "must be at most database.pool.maxConnections ({})",
                    values.max_connections
                ),
            );
        }
    }

    fn optional(&mut self, reference: &Option<SecretRef>, path: &str) -> Option<Secret> {
        reference.as_ref().and_then(|r| self.resolve(r, path, true))
    }

    /// The secrets of a webhook. A reference that cannot be resolved is an error only when the
    /// route is mounted; one that can be is checked either way.
    fn list(&mut self, references: &[SecretRef], path: &str, mounted: bool) -> Vec<Secret> {
        let mut secrets = Vec::new();
        for (i, reference) in references.iter().enumerate() {
            let at = format!("{path}[{i}]");
            if let Some(secret) = self.resolve(reference, &at, mounted) {
                self.at_least(&secret, &at);
                secrets.push(secret);
            }
        }
        secrets
    }

    fn at_least(&mut self, secret: &Secret, path: &str) {
        if secret.expose().len() < MIN_SECRET_BYTES {
            self.invalid(
                path,
                format!(
                    "the secret is shorter than {MIN_SECRET_BYTES} bytes (generate one with \
                     `openssl rand -hex 32`)"
                ),
            );
        }
    }

    /// Reads the prompts of the tasks: inline text as it is, a file through the resolver. Each is
    /// UTF-8 and, with the space around it cut, 1 to [`MAX_PROMPT_BYTES`] bytes. An error names
    /// the key and, for a file, its path; never the text.
    fn prompts(&mut self, cfg: &Config) -> Prompts {
        let title = cfg.tasks.title.as_ref().and_then(|t| t.system.as_ref());
        let description = cfg
            .tasks
            .description
            .as_ref()
            .and_then(|t| t.system.as_ref());
        let suggestions = cfg
            .tasks
            .suggestions
            .as_ref()
            .and_then(|t| t.system.as_ref());
        Prompts {
            title: title.and_then(|p| self.prompt(p, "tasks.title.system")),
            description: description.and_then(|p| self.prompt(p, "tasks.description.system")),
            suggestions: suggestions.and_then(|p| self.prompt(p, "tasks.suggestions.system")),
        }
    }

    fn prompt(&mut self, prompt: &Prompt, path: &str) -> Option<String> {
        let (text, from) = match prompt {
            Prompt::Inline(text) => (text.clone(), "the prompt".to_owned()),
            Prompt::File(file) => {
                if file.trim().is_empty() {
                    self.invalid(path, "`file` must name a file");
                    return None;
                }
                match self.resolver.read_file(&join(self.base_dir, file)) {
                    Ok(text) => (text, format!("the file {file}")),
                    Err(_) => {
                        self.invalid(path, format!("the file {file} cannot be read"));
                        return None;
                    }
                }
            }
        };
        let text = text.trim();
        if text.is_empty() {
            self.invalid(path, format!("{from} is empty"));
            return None;
        }
        if text.len() > MAX_PROMPT_BYTES {
            self.invalid(path, format!("{from} is larger than 4 KiB"));
            return None;
        }
        Some(text.to_owned())
    }

    /// Reads one reference. Whatever is wrong is an error naming the key and the variable or
    /// the path, when `required`; never a value.
    fn resolve(&mut self, reference: &SecretRef, path: &str, required: bool) -> Option<Secret> {
        let outcome = match reference {
            SecretRef::Env(name) => self.env_value(name),
            SecretRef::File(file) => self.file_value(file),
        };
        match outcome {
            Ok(value) => Some(Secret::new(reference.clone(), value)),
            Err(message) => {
                if required {
                    self.errors
                        .push(ConfigError::new(path, ErrorKind::Unresolved(message)));
                }
                None
            }
        }
    }

    fn env_value(&self, name: &str) -> Result<String, String> {
        if name.trim().is_empty() || name.contains(['=', '\0']) {
            return Err("`env` must name an environment variable".to_owned());
        }
        match self.resolver.env(name).map(|v| v.trim().to_owned()) {
            Some(value) if !value.is_empty() => Ok(value),
            _ => Err(format!("the environment variable {name} is unset or empty")),
        }
    }

    fn file_value(&self, file: &str) -> Result<String, String> {
        if file.trim().is_empty() {
            return Err("`file` must name a file".to_owned());
        }
        let text = self
            .resolver
            .read_file(&join(self.base_dir, file))
            .map_err(|_| format!("the file {file} cannot be read"))?;
        if text.len() > MAX_SECRET_FILE_BYTES {
            return Err(format!("the file {file} is larger than 64 KiB"));
        }
        let text = text
            .strip_suffix("\r\n")
            .or_else(|| text.strip_suffix('\n'))
            .unwrap_or(&text);
        if text.is_empty() {
            return Err(format!("the file {file} is empty"));
        }
        Ok(text.to_owned())
    }
}

/// The address of `secrets.openbao`: `https`, a host, no credential, query or fragment.
fn is_openbao_address(raw: &str) -> bool {
    raw.len() <= 2048
        && Url::parse(raw).is_ok_and(|u| {
            u.scheme() == "https"
                && u.host().is_some()
                && u.port() != Some(0)
                && u.username().is_empty()
                && u.password().is_none()
                && u.query().is_none()
                && u.fragment().is_none()
        })
}

/// The mount of `secrets.openbao`: parts of `A-Z a-z 0-9 . _ -` joined by single `/`, 1 to 128
/// characters, neither `.` nor `..` as a part.
fn is_openbao_mount(raw: &str) -> bool {
    !raw.is_empty()
        && raw.len() <= 128
        && raw.split('/').all(|part| {
            !part.is_empty()
                && part != "."
                && part != ".."
                && part
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
        })
}

/// A key id of `secrets.pg.keys`: 1 to 64 characters of `A-Z a-z 0-9 . _ -`.
fn is_key_id(id: &str) -> bool {
    (1..=64).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

/// A key as `openssl rand -hex 32` writes it: 64 hexadecimal characters, white space around them
/// cut.
fn is_hex_key(key: &str) -> bool {
    let key = key.trim();
    key.len() == 64 && key.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Whether a key that [`is_hex_key`] is 32 zero bytes: a template's placeholder or an empty buffer,
/// not something a generator makes. (`orch-secrets-pg` refuses it too.)
fn is_zero_key(key: &str) -> bool {
    key.trim().bytes().all(|b| b == b'0')
}

/// An entry of `userToolServers.egress.allow` or `deny`: what `orch_ports::HostPattern` reads, so
/// that a file that passes here is a file the binary can build the egress policy from. A host name
/// (`mcp.example.com`), an address in the standard library's strict form (`203.0.113.7`,
/// `2001:db8::7` or `[2001:db8::7]`) or `*.` and a domain. (`orch-config` depends on no other crate
/// of the workspace; the binary's tests hold the two to the same answers.)
fn is_host_pattern(text: &str) -> bool {
    // a name the guard can compare: lower case ASCII (the URL parser makes it so), letters, digits,
    // `-` and `_` in labels of 1 to 63 bytes, at most 253 bytes, one trailing dot ignored
    let is_name = |name: &str| {
        let name = name.strip_suffix('.').unwrap_or(name);
        !name.is_empty()
            && name.len() <= 253
            && name.split('.').all(|label| {
                (1..=63).contains(&label.len())
                    && label.bytes().all(|b| {
                        b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_'
                    })
            })
    };
    if let Some(domain) = text.strip_prefix("*.") {
        return matches!(Host::parse(domain), Ok(Host::Domain(name)) if is_name(&name));
    }
    let bare = text
        .strip_prefix('[')
        .and_then(|inner| inner.strip_suffix(']'))
        .unwrap_or(text);
    if bare.parse::<Ipv6Addr>().is_ok() || text.parse::<Ipv4Addr>().is_ok() {
        return true;
    }
    // an address in a spelling only the URL parser reads (octal, hex, decimal, short) is no pattern
    matches!(Host::parse(text), Ok(Host::Domain(name)) if is_name(&name))
}

/// The longest interface language tag `ui.languages` accepts, in bytes: the bound BCP 47 (RFC
/// 5646 section 4.4.1) asks an implementation to accept, the same as the core's `MAX_LOCALE_LEN`.
const MAX_LOCALE_TAG_LEN: usize = 35;

/// Whether `tag` is a language tag the **interface** can offer: a language of two to eight ASCII
/// letters, an optional script of four letters, an optional region of two letters or three digits,
/// and nothing else, at most [`MAX_LOCALE_TAG_LEN`] bytes.
///
/// This is deliberately **narrower** than `orch_core`'s `locale::well_formed`, which stays the source
/// of truth for the tag a **message** carries (`locale/v1`, ADR 0085) and also takes extlangs,
/// variants, extensions and a private-use part. `ui.languages` is the list the **web's picker
/// offers**, and the client sends only the narrower shape (a tag it would not send would be a 400
/// that holds the person's message back: `web/src/features/locale/lib/locale.ts`). Holding the list
/// to the client's rule means an operator who names `de-CH-1901` is refused at startup, rather than
/// offering a language the picker cannot send.
fn is_locale_tag(tag: &str) -> bool {
    if tag.is_empty() || tag.len() > MAX_LOCALE_TAG_LEN {
        return false;
    }
    let parts: Vec<&str> = tag.split('-').collect();
    let alpha = |p: &str| p.bytes().all(|b| b.is_ascii_alphabetic());
    // language: 2 to 8 ASCII letters
    if !(2..=8).contains(&parts[0].len()) || !alpha(parts[0]) {
        return false;
    }
    let mut i = 1;
    // script: 4ALPHA
    if i < parts.len() && parts[i].len() == 4 && alpha(parts[i]) {
        i += 1;
    }
    // region: 2ALPHA or 3DIGIT
    if i < parts.len() {
        let p = parts[i];
        let region =
            (p.len() == 2 && alpha(p)) || (p.len() == 3 && p.bytes().all(|b| b.is_ascii_digit()));
        if region {
            i += 1;
        }
    }
    i == parts.len()
}

/// The URL of the Client ID Metadata Document, as the broker takes it: `https`, a host, a path that
/// is not just `/` (the draft: the client identifier "MUST contain a path component"), no
/// fragment, no user information, at most 2 KiB.
fn is_client_metadata_url(raw: &str) -> bool {
    raw.len() <= 2048
        && Url::parse(raw).is_ok_and(|u| {
            u.scheme() == "https"
                && u.has_host()
                && u.path() != "/"
                && u.fragment().is_none()
                && u.username().is_empty()
                && u.password().is_none()
        })
}

/// The paths the orchestrator serves, or its edge sends elsewhere, that the Client ID Metadata
/// Document may not be served under: the API, the AG-UI routes, the MCP server, the thread tools,
/// the webhooks, the probes and the metrics, oauth2-proxy's own routes, and what the edge and the web
/// serve at the same origin (the edge's probe, the well-known documents, the web's pages, its
/// runtime configuration and its files). A test of the binary reads the chart's and the dev stack's
/// Caddyfiles and the web's routes, and fails when one of their paths is missing here.
pub const CLIENT_METADATA_RESERVED_PATHS: [&str; 28] = [
    // the orchestrator, and oauth2-proxy's own routes
    "/api",
    "/agui",
    "/mcp",
    "/thread-tools",
    "/webhooks",
    "/healthz",
    "/readyz",
    "/metrics",
    "/oauth2",
    // the edge's own (`/edge-healthz`) and the well-known documents the web serves (the mobile app
    // links)
    "/edge-healthz",
    "/.well-known",
    // the web: its pages, its runtime configuration, its files and the static export's own
    "/config.json",
    "/s",
    "/auth",
    "/signed-in",
    "/threads",
    "/usage",
    "/tools",
    "/prompts",
    "/_next",
    "/_not-found",
    "/brand",
    "/404.html",
    "/index.html",
    "/favicon.ico",
    "/icon.svg",
    "/apple-icon.png",
    "/manifest.webmanifest",
];

/// The address the browser comes back to after an authorization: what `orch_ports::RedirectUri`
/// takes (this crate depends on no other of the workspace; the binary's tests hold the two to the
/// same answers), and, in production, `https` only. `https`, or `http` on `127.0.0.1` or `[::1]`
/// (not the name `localhost`, which a name server can point elsewhere); a host; a port that is not 0;
/// no user information, query or fragment; at most 2 KiB.
fn is_oauth_callback_url(raw: &str, production: bool) -> bool {
    raw.len() <= 2048
        && Url::parse(raw).is_ok_and(|u| {
            let scheme_and_host = match (u.scheme(), u.host()) {
                ("https", Some(_)) => true,
                ("http", Some(Host::Ipv4(ip))) => !production && ip == Ipv4Addr::LOCALHOST,
                ("http", Some(Host::Ipv6(ip))) => !production && ip == Ipv6Addr::LOCALHOST,
                _ => false,
            };
            scheme_and_host
                && u.port() != Some(0)
                && u.username().is_empty()
                && u.password().is_none()
                && u.query().is_none()
                && u.fragment().is_none()
        })
}

/// Whether `raw` has the path the orchestrator serves the OAuth callback at,
/// [`OAUTH_CALLBACK_PATH`], once it is read: the path the broker sends as the `redirect_uri`, and the
/// one the router matches (exactly: no trailing slash, no case folding, no decoded `%2F`).
fn has_callback_path(raw: &str) -> bool {
    Url::parse(raw).is_ok_and(|u| u.path() == OAUTH_CALLBACK_PATH)
}

/// A tool server's id: `^[a-z0-9][a-z0-9-]{0,30}$`.
fn is_server_id(id: &str) -> bool {
    let mut bytes = id.bytes();
    let Some(first) = bytes.next() else {
        return false;
    };
    id.len() <= 31
        && (first.is_ascii_lowercase() || first.is_ascii_digit())
        && bytes.all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// An upstream tool name the relay can expose: `^[A-Za-z0-9_-]{1,64}$`, not starting with `_`.
fn is_tool_name(name: &str) -> bool {
    (1..=64).contains(&name.len())
        && !name.starts_with('_')
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// A header name a client can send: an HTTP token of letters, digits and `-`.
fn is_header_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

/// A header value: visible ASCII, space and tab, nothing that ends a line.
fn is_header_value(value: &str) -> bool {
    value
        .bytes()
        .all(|b| b == b'\t' || (0x20..0x7f).contains(&b))
}

/// An icon: `data:image/(svg+xml|png|webp);base64,<base64>`, at most [`MAX_ICON_BYTES`] bytes.
fn is_icon(icon: &str) -> bool {
    let Some(rest) = icon.strip_prefix("data:image/") else {
        return false;
    };
    let Some((kind, data)) = rest.split_once(";base64,") else {
        return false;
    };
    icon.len() <= MAX_ICON_BYTES
        && matches!(kind, "svg+xml" | "png" | "webp")
        && !data.is_empty()
        && data.len() % 4 == 0
        && data
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'='))
        && data.trim_end_matches('=').len() + 2 >= data.len()
        && !data.trim_end_matches('=').contains('=')
}

/// What `usage.prices.models[].provider` and `model` look like: a label the ledger holds (the
/// rule of a usage report's labels, `orch_core::MAX_USAGE_LABEL_BYTES`).
const USAGE_LABEL_EXPECTED: &str = "expected a name of 1 to 128 bytes with no control character (leave a provider out rather than empty)";

fn is_usage_label(label: &str) -> bool {
    !label.trim().is_empty() && label.len() <= 128 && !label.chars().any(char::is_control)
}

/// An ISO 4217 shaped code: exactly three upper-case ASCII letters.
fn is_currency(code: &str) -> bool {
    code.len() == 3 && code.bytes().all(|b| b.is_ascii_uppercase())
}

fn is_slug(name: &str) -> bool {
    (1..=32).contains(&name.len())
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// Whether every person's id is the identity provider's `sub` (ADR 0108): a mode that reads tokens
/// only, and `auth.jwt.userClaim: sub`. A mode that also reads the identity header gives some
/// people an e-mail for an id. What the meter and a `provisioner` section are held to.
fn reads_sub(auth: &Auth) -> bool {
    !auth.mode.reads_header()
        && auth
            .jwt
            .as_ref()
            .is_some_and(|jwt| jwt.user_claim.trim() == "sub")
}

/// An agent id, the rule of `orch_core::is_valid_agent_id` (this crate depends on no core crate):
/// lower-case letters, digits and `-`, at most 63 bytes, starting with a letter or a digit.
fn is_agent_id(id: &str) -> bool {
    let mut chars = id.chars();
    chars
        .next()
        .is_some_and(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
        && id.len() <= 63
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

/// An S3 bucket name as the services take it: 3 to 63 characters of `a-z`, `0-9`, `-` and `.`,
/// starting and ending with a letter or a digit.
fn is_bucket_name(name: &str) -> bool {
    let edge = |b: Option<&u8>| b.is_some_and(|b| b.is_ascii_lowercase() || b.is_ascii_digit());
    (3..=63).contains(&name.len())
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'.')
        && edge(name.as_bytes().first())
        && edge(name.as_bytes().last())
}

/// A key prefix: letters, digits, `.`, `_`, `-` and `/`, something besides `/`, no `..` part, at
/// most 128 characters.
fn is_key_prefix(prefix: &str) -> bool {
    prefix.bytes().any(|b| b != b'/')
        && prefix.len() <= 128
        && prefix
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-' | b'/'))
        && !prefix.split('/').any(|part| part == "..")
}

/// `http` or `https` with a host.
fn is_http_url(raw: &str) -> bool {
    Url::parse(raw).is_ok_and(|u| matches!(u.scheme(), "http" | "https") && u.has_host())
}

/// `http` or `https` with a host, and no user name or password.
/// A URL whose host is a cluster-local name: `<service>.<namespace>.svc` or
/// `<service>.<namespace>.svc.cluster.local` (at least a service and a namespace label), or a
/// loopback address. Anything else, another IP address or a public name included, is not.
fn is_cluster_local_url(raw: &str) -> bool {
    let Ok(u) = Url::parse(raw.trim()) else {
        return false;
    };
    match u.host() {
        Some(Host::Domain(d)) => {
            let d = d.trim_end_matches('.').to_ascii_lowercase();
            d.strip_suffix(".svc.cluster.local")
                .or_else(|| d.strip_suffix(".svc"))
                .is_some_and(|n| {
                    let labels: Vec<&str> = n.split('.').collect();
                    labels.len() >= 2
                        && labels.iter().all(|l| {
                            !l.is_empty()
                                && l.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
                        })
                })
        }
        Some(Host::Ipv4(a)) => a.is_loopback(),
        Some(Host::Ipv6(a)) => a.is_loopback(),
        None => false,
    }
}

fn is_plain_http_url(raw: &str) -> bool {
    Url::parse(raw).is_ok_and(|u| {
        matches!(u.scheme(), "http" | "https")
            && u.has_host()
            && u.username().is_empty()
            && u.password().is_none()
    })
}

/// An origin: `http(s)://host[:port]`, no credentials, path, query or fragment.
fn is_origin(raw: &str) -> bool {
    Url::parse(raw).is_ok_and(|u| {
        matches!(u.scheme(), "http" | "https")
            && u.has_host()
            && u.username().is_empty()
            && u.password().is_none()
            && u.path() == "/"
            && u.query().is_none()
            && u.fragment().is_none()
    })
}

/// An `http(s)` origin written as it is compared: exactly its own ASCII serialisation (RFC 6454),
/// so lower case, no default port, no credentials, path, query, fragment or trailing slash.
fn is_normal_origin(raw: &str) -> bool {
    Url::parse(raw).is_ok_and(|u| {
        matches!(u.scheme(), "http" | "https") && raw == u.origin().ascii_serialization()
    })
}

/// Whether an origin is `http://` and not `https://`.
fn is_plain_http_origin(raw: &str) -> bool {
    Url::parse(raw).is_ok_and(|u| u.scheme() == "http")
}

/// Whether an origin's host is this machine: `localhost`, `127.0.0.1`, `[::1]`.
fn is_loopback_origin(raw: &str) -> bool {
    Url::parse(raw).is_ok_and(|u| match u.host() {
        Some(Host::Domain(name)) => name.eq_ignore_ascii_case("localhost"),
        Some(Host::Ipv4(ip)) => ip.is_loopback(),
        Some(Host::Ipv6(ip)) => ip.is_loopback(),
        None => false,
    })
}

/// An entry of `server.cors.allowedOrigins`: exactly what a browser sends as `Origin` for a page of
/// that origin, `scheme://host[:port]`, any scheme (an app's own, `tauri`, included), never `*` or
/// `null`.
fn is_cors_origin(raw: &str) -> bool {
    // `*` is a host code point the URL standard allows, and a wildcard to a reader: refused anywhere
    if raw.ends_with('/') || raw.trim() != raw || raw.contains('*') {
        return false;
    }
    Url::parse(raw).is_ok_and(|u| {
        u.has_host()
            && u.username().is_empty()
            && u.password().is_none()
            && matches!(u.path(), "" | "/")
            && u.query().is_none()
            && u.fragment().is_none()
            && !raw[u.scheme().len()..]
                .trim_start_matches("://")
                .contains('/')
            // an http(s) origin as a browser sends it: lower case, no default port, the host in ASCII
            // (`HTTPS://X`, `https://x:443` or an IDN would never match a request's `Origin`)
            && (!matches!(u.scheme(), "http" | "https") || raw == u.origin().ascii_serialization())
    })
}

/// Whether an origin is of this machine: a loopback host, or a name under `.localhost` (RFC 6761).
fn is_local_origin(raw: &str) -> bool {
    is_loopback_origin(raw)
        || Url::parse(raw).is_ok_and(|u| {
            matches!(u.host(), Some(Host::Domain(name)) if name.to_ascii_lowercase().ends_with(".localhost"))
        })
}

/// A scope (RFC 6749 section 3.3): one or more scope tokens, each of printable ASCII but `"` and `\`,
/// separated by single spaces.
fn is_scope(raw: &str) -> bool {
    !raw.is_empty()
        && raw.split(' ').all(|token| {
            !token.is_empty()
                && token
                    .bytes()
                    .all(|b| b == 0x21 || (0x23..=0x5B).contains(&b) || (0x5D..=0x7E).contains(&b))
        })
}

/// An entry of `mcp.allowedOrigins`: an origin, written without a trailing slash.
fn is_allowed_origin(raw: &str) -> bool {
    is_origin(raw) && !raw.ends_with('/')
}

/// The base URL of the thread tools: an http(s) URL with a host, optionally a port and a path
/// prefix, and no credentials, query or fragment.
fn is_base_url(raw: &str) -> bool {
    Url::parse(raw.trim()).is_ok_and(|u| {
        matches!(u.scheme(), "http" | "https")
            && u.has_host()
            && u.username().is_empty()
            && u.password().is_none()
            && u.query().is_none()
            && u.fragment().is_none()
    })
}

/// A `Host` header value: a name or an address, with or without a port. The binary checks it
/// again with the HTTP library's own parser; this is the part that does not need one.
fn is_authority(host: &str) -> bool {
    if host.is_empty() || host.contains(['@', '*', '/', '?', '#', ' ', '\\']) {
        return false;
    }
    let (name, port) = match host.rsplit_once(':') {
        // An IPv6 literal has colons inside brackets; its port, if any, follows the bracket.
        Some((name, port)) if !port.contains(']') => (name, Some(port)),
        _ => (host, None),
    };
    if name.is_empty() || name.contains("://") {
        return false;
    }
    match port {
        None => true,
        Some(port) => !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()),
    }
}

#[cfg(test)]
mod tests {
    use super::{MAX_LOCALE_TAG_LEN, is_locale_tag};

    /// The tags an interface may offer: a language, an optional script and an optional region, the
    /// shape the web sends (`web/src/features/locale/lib/locale.ts`). Narrower than the core's
    /// `locale::well_formed` on purpose: a tag outside it would never be sent by the picker, so it is
    /// refused here rather than offered to nobody.
    #[test]
    fn a_language_tag_is_the_one_the_interface_sends() {
        for tag in [
            // the deployment's own, from day 0 (ADR 0085)
            "en-GB",
            "fr-FR",
            "gsw-CH",
            "fur-IT",
            // the plain language, the script, the region, and the case a page may write
            "en",
            "fr",
            "de-DE",
            "en-US",
            "es-419",
            "zh-Hant-TW",
            "sr-Latn-RS",
            "EN-gb",
            "abcd",
            "abcdefgh",
            "ab-Latn",
        ] {
            assert!(is_locale_tag(tag), "{tag:?}");
        }
        for tag in [
            "",
            "e",
            "en_CM",
            "en CM",
            "en--CM",
            "-en",
            "en-",
            "en-GB-",
            "1234",
            "en-12",
            "en-GB-abcdefghi",
            "fr-é",
            "en-GB-x",
            "en-a-bbb-a-ccc",
            "en-GB-CM-CM",
            "i-klingon",
            "en-GB-oed",
            "en-GB;q=1",
            " en-GB",
            "en-GB ",
            // the shapes the core accepts and an interface does not offer: a variant, a private-use
            // part, an extension, a grandfathered tag
            "de-CH-1901",
            "sl-rozaj-biske",
            "x-twain",
            "en-x-twain",
        ] {
            assert!(!is_locale_tag(tag), "{tag:?}");
        }
        // the bound is the one the constant names, in bytes
        let long = format!("en-GB-{}", "a".repeat(MAX_LOCALE_TAG_LEN));
        assert!(!is_locale_tag(&long));
        assert!(!is_locale_tag(&"a".repeat(MAX_LOCALE_TAG_LEN)));
    }
}
