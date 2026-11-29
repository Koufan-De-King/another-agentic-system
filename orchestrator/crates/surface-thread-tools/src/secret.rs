//! `secret_collect`: a key a person pasted is checked, proved **once** against its provider, and only
//! then kept in the vault — and the agent that asked gets a reference, never the bytes.
//!
//! The server side of the owner's ruling of 2026-11-22 (decision row 114, ANR-644): *a pasted key
//! gets a format check and a test call before it is saved*, and agents get only a reference. The
//! client side of the same ruling is the trusted component `SecretCollect` of
//! [ADR 0083](../../../../docs/decisions/0083-trusted-components-the-agent-names-and-the-client-draws.md),
//! which never puts a value in a data model; this is the tool for the case the contract names: an
//! agent was handed a key and must keep it.
//!
//! **The order is the contract.** The arguments are read, the name and the provider are checked, the
//! shape of the key is checked ([`check_format`]), the provider is asked once
//! ([`KeyProver::prove`]) and **only then** is [`VaultStore::put`] called. Every refusal before the
//! last step writes nothing: a malformed key and a key the provider rejects both leave the vault as
//! it was, which `tests/secret_collect.rs` shows by asking for the next version.
//!
//! * **`tools/list`** offers it to the thread's addressed agent only; an asked agent is offered
//!   none, and a call by name is refused before the arguments are read.
//! * **`tools/call`** answers `{name, version, where}` — the reference a configuration names — as
//!   structured content and the same JSON as text. Every failure is a tool error (`isError: true`)
//!   whose text starts with a code and a reason: `not_main_caller`, `invalid` (a missing, mistyped
//!   or unknown argument, a name the vault refuses, a provider that is not one of
//!   [`KeyProvider::ALL`]), `key_malformed` (the shape check), `key_rejected` (the provider's own
//!   answer) and `unavailable` (the provider could not be asked, the vault could not keep it, or the
//!   call was cut off after [`CALL_TIMEOUT`]).
//! * **The key is in nothing.** No response, no log line, no event: the arguments are moved into a
//!   [`Zeroizing`] buffer, [`SecretMaterial`] wipes what it holds, and nothing here formats a
//!   request or an error with a value in it.

use std::sync::Arc;
use std::time::Duration;

use orch_ports::{
    KeyProofError, KeyProver, KeyProvider, SecretMaterial, VaultError, VaultName, VaultStore,
    check_format,
};
use rmcp::ErrorData;
use rmcp::model::{CallToolResult, ContentBlock, JsonObject, Tool, ToolAnnotations};
use serde::Deserialize;
use serde_json::{Value, json};
use zeroize::Zeroizing;

use crate::{ThreadToolProvider, ToolCtx};

/// The name of the tool.
pub const SECRET_COLLECT: &str = "secret_collect";

/// How long a call may take before it is cut off: the provider is one request and the vault one
/// write, so the bound the built-in tools have is enough.
pub const CALL_TIMEOUT: Duration = Duration::from_secs(30);

/// A failure of the tool for the model to read: `<code>: <reason>`.
fn refused(code: &str, reason: &str) -> CallToolResult {
    CallToolResult::error(vec![ContentBlock::text(format!("{code}: {reason}"))])
}

/// The arguments of the call. Never `Debug`: it holds the key.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CollectArgs {
    /// The person's own name for the secret.
    name: String,
    /// The provider's id ([`KeyProvider::id`]).
    provider: String,
    /// The key, as it was pasted.
    value: String,
}

/// The definition of the tool.
fn definition() -> Tool {
    Tool::new(
        SECRET_COLLECT,
        "Keep an API key the person pasted, and answer a reference to it. Give it the person's own \
         name for the secret (1 to 80 characters), the provider it is for (one of: anthropic, \
         github, openai) and the key itself. The key's shape is checked first and the provider is \
         asked once whether the key works: a key that is not shaped like one of that provider \
         (key_malformed) or that the provider refuses (key_rejected) is refused and NOTHING is \
         saved. A key that works is kept as a new version of the name, and the answer is {name, \
         version, where}: `where` is the reference a configuration names (vault:<name>#v<n>). The \
         answer never holds the key: never repeat the key in your reply, in a file, in a step or in \
         another tool call.",
        object(json!({
            "type": "object",
            "properties": {
                "name": {
                    "type": "string",
                    "minLength": 1,
                    "maxLength": orch_ports::MAX_VAULT_NAME_CHARS,
                    "description": "The person's own name for the secret: 1 to 80 characters, no '#'."
                },
                "provider": {
                    "type": "string",
                    "enum": ["anthropic", "github", "openai"],
                    "description": "The provider the key is for."
                },
                "value": {
                    "type": "string",
                    "minLength": 1,
                    "maxLength": orch_ports::MAX_KEY_BYTES,
                    "description": "The key, as the person pasted it. White space around it is cut."
                }
            },
            "required": ["name", "provider", "value"],
            "additionalProperties": false
        })),
    )
    .with_raw_output_schema(object(json!({
        "type": "object",
        "properties": {
            "name": {"type": "string"},
            "version": {"type": "integer", "minimum": 1},
            "where": {
                "type": "string",
                "description": "The reference a configuration names: vault:<name>#v<n>."
            }
        },
        "required": ["name", "version", "where"],
        "additionalProperties": false
    })))
    .annotate(
        ToolAnnotations::new()
            .read_only(false)
            .destructive(false)
            .idempotent(false)
            .open_world(true),
    )
}

fn object(value: Value) -> Arc<JsonObject> {
    match value {
        Value::Object(map) => Arc::new(map.clone()),
        // the schemas above are written as objects; a test of `tools/list` reads each of them
        _ => Arc::new(JsonObject::new()),
    }
}

/// The arguments, read as the schema says; a missing, mistyped or unknown member is `invalid`.
fn parse(args: JsonObject) -> Result<CollectArgs, CallToolResult> {
    serde_json::from_value(Value::Object(args)).map_err(|_| {
        // the parser's own message quotes the value it could not read, which may be the key
        refused(
            "invalid",
            "arguments: name, provider and value are required, as strings, and nothing else",
        )
    })
}

/// The sentence a shape refusal gives the model: the provider, what is wrong, and never the value.
fn malformed(error: &orch_ports::KeyFormatError) -> CallToolResult {
    refused(
        "key_malformed",
        &format!(
            "the value is not shaped like a key of {}: {}. Nothing was saved.",
            error.provider, error.reason
        ),
    )
}

/// The provider of `secret_collect`, over one vault and one prover. Built by the composition root;
/// asked for each request, it keeps nothing between calls.
pub struct SecretCollect<V: VaultStore, P: KeyProver> {
    vault: Arc<V>,
    prover: Arc<P>,
}

impl<V: VaultStore, P: KeyProver> std::fmt::Debug for SecretCollect<V, P> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SecretCollect").finish_non_exhaustive()
    }
}

impl<V: VaultStore, P: KeyProver> SecretCollect<V, P> {
    /// The tool over `vault` (where the key is kept) and `prover` (what proves it first).
    pub fn new(vault: Arc<V>, prover: Arc<P>) -> Self {
        SecretCollect { vault, prover }
    }

    async fn run(&self, ctx: &ToolCtx, args: JsonObject) -> CallToolResult {
        let args = match parse(args) {
            Ok(args) => args,
            Err(refusal) => return refusal,
        };
        let name = match VaultName::parse(&args.name) {
            Ok(name) => name,
            Err(_) => {
                return refused(
                    "invalid",
                    "name is 1 to 80 characters with no control character and no '#'",
                );
            }
        };
        let Some(provider) = KeyProvider::parse(&args.provider) else {
            return refused(
                "invalid",
                &format!("provider is one of: {}", KeyProvider::ids()),
            );
        };
        // the buffer the key came in is wiped when this function returns, and the material wipes
        // its own copy; the request's body is the client's to wipe
        let bytes = Zeroizing::new(args.value.into_bytes());
        let trimmed = bytes.trim_ascii();
        let Ok(text) = std::str::from_utf8(trimmed) else {
            return refused("key_malformed", "the value is not text. Nothing was saved.");
        };
        if let Err(error) = check_format(provider, text) {
            return malformed(&error);
        }
        let Ok(material) = SecretMaterial::new(trimmed) else {
            return refused("key_malformed", "the value is too long. Nothing was saved.");
        };
        // the one call to the provider, before anything is written
        match self.prover.prove(provider, &material).await {
            Ok(()) => {}
            Err(KeyProofError::Rejected) => {
                return refused(
                    "key_rejected",
                    &format!(
                        "{provider} did not accept this key. Nothing was saved; check the key and \
                         try again."
                    ),
                );
            }
            Err(KeyProofError::Unavailable { .. }) => {
                return refused(
                    "unavailable",
                    &format!(
                        "{provider} could not be asked whether the key works, so nothing was \
                         saved; try again"
                    ),
                );
            }
            // `KeyProofError` is non-exhaustive: a later variant is not a verdict on the key
            Err(_) => {
                return refused(
                    "unavailable",
                    &format!("{provider} did not say whether the key works, so nothing was saved"),
                );
            }
        }
        match self.vault.put(&ctx.owner, &name, &material).await {
            Ok(reference) => CallToolResult::structured(json!({
                "name": reference.name().as_str(),
                "version": reference.version().get(),
                "where": reference.to_string(),
            })),
            Err(error) => {
                tracing::warn!(
                    thread = %ctx.claims.thread,
                    tool = SECRET_COLLECT,
                    error = %error,
                    "a proved key could not be kept"
                );
                let reason = match error {
                    VaultError::Unavailable { .. } => {
                        "the vault could not keep the key now; nothing was saved, try again"
                    }
                    _ => "the vault refused to keep the key; nothing was saved",
                };
                refused("unavailable", reason)
            }
        }
    }
}

impl<V: VaultStore, P: KeyProver> ThreadToolProvider for SecretCollect<V, P> {
    async fn list(&self, ctx: &ToolCtx) -> Vec<Tool> {
        // a key is the person's: an asked agent works for the agent that asked it
        if !ctx.claims.caller.is_main() {
            return Vec::new();
        }
        vec![definition()]
    }

    async fn call(
        &self,
        ctx: &ToolCtx,
        name: &str,
        args: JsonObject,
    ) -> Option<Result<CallToolResult, ErrorData>> {
        if name != SECRET_COLLECT {
            return None;
        }
        // first of everything: an asked agent learns nothing, and nothing is asked or written
        if !ctx.claims.caller.is_main() {
            return Some(Ok(refused(
                "not_main_caller",
                "only the agent the conversation is addressed to may keep a key",
            )));
        }
        let result = match tokio::time::timeout(CALL_TIMEOUT, self.run(ctx, args)).await {
            Ok(result) => result,
            Err(_) => {
                tracing::warn!(
                    thread = %ctx.claims.thread,
                    tool = SECRET_COLLECT,
                    "a key could not be checked and kept in time"
                );
                refused("unavailable", "the call took too long; try again")
            }
        };
        Some(Ok(result))
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn the_definition_is_the_contracts_and_names_every_provider() {
        let tool = definition();
        assert_eq!(tool.name, SECRET_COLLECT);
        assert_eq!(tool.input_schema.get("type"), Some(&json!("object")));
        let required = tool.input_schema.get("required").unwrap().clone();
        assert_eq!(required, json!(["name", "provider", "value"]));
        let enum_ = &tool.input_schema["properties"]["provider"]["enum"];
        assert_eq!(
            enum_,
            &json!(["anthropic", "github", "openai"]),
            "every provider is offered"
        );
        assert_eq!(tool.input_schema["additionalProperties"], json!(false));
        assert!(tool.output_schema.is_some());
        // the description tells the model not to repeat the key
        assert!(tool.description.unwrap().contains("never repeat the key"));
    }

    #[test]
    fn the_arguments_are_the_three_members_and_nothing_else() {
        let ok = parse(
            json!({"name": "prod key", "provider": "openai", "value": "sk-x"})
                .as_object()
                .unwrap()
                .clone(),
        );
        assert!(ok.is_ok());
        for bad in [
            json!({}),
            json!({"name": "n", "provider": "openai"}),
            json!({"name": "n", "provider": "openai", "value": 7}),
            json!({"name": "n", "provider": "openai", "value": "v", "extra": 1}),
        ] {
            // `CollectArgs` is deliberately not `Debug` (it holds the key), so not `expect_err`
            let refusal = match parse(bad.as_object().unwrap().clone()) {
                Ok(_) => panic!("{bad} was read as arguments"),
                Err(refusal) => refusal,
            };
            assert_eq!(refusal.is_error, Some(true));
            let ContentBlock::Text(text) = &refusal.content[0] else {
                panic!("{:?}", refusal.content)
            };
            assert!(text.text.starts_with("invalid: "), "{}", text.text);
            // the parser's message is never passed on: it quotes the value it could not read
            assert!(!text.text.contains('7'), "{}", text.text);
        }
    }

    #[test]
    fn a_malformed_key_is_refused_in_the_contracts_code_and_never_quotes_the_value() {
        let error = check_format(KeyProvider::OpenAi, "sk-").unwrap_err();
        let result = malformed(&error);
        let ContentBlock::Text(text) = &result.content[0] else {
            panic!("{:?}", result.content)
        };
        assert!(text.text.starts_with("key_malformed: "), "{}", text.text);
        assert!(text.text.contains("openai"), "{}", text.text);
        assert!(text.text.ends_with("Nothing was saved."), "{}", text.text);
    }
}
