# orch-prompt-statement

The prompt statement of the cloud path ([ADR 0087](../../../docs/decisions/0087-a-signing-app-signs-each-prompt-and-the-orchestrator-refuses-an-unsigned-one.md),
the note of 2026-11-25): what the orchestrator signs in the place of a device's prompt key, so that the verifier behind the
model gateway can check a person's prompt it never saw. **Pure**: no I/O, no async, no clock (the caller gives `iat`) and no
randomness (the caller gives `jti`). **It never verifies a signature.**

## Where it sits

Depends on `serde`, `serde_json`, `sha2`, `base64`, `thiserror` and `ryu-js` (ECMAScript's printing of numbers; already in the lock
through `adam-a2a`); on no crate of the workspace. [`orch-ports`](../ports/README.md) re-exports `AttestedPayload`, the one thing
a `PromptSigner` takes; the signer adapters ([`orch-prompt-signer-static`](../prompt-signer-static/README.md)) write the JWS with
its `jws` module.

## API at a glance

| Item | What |
|---|---|
| `Statement { aud, iat, exp, jti, src, sub, azp, thread, agent, a2a, content_sha256, user }` | the members of the contract's payload; times are whole seconds since the Unix epoch, `jti` 16 bytes (`JTI_LEN`), `src` the closed `Source` (`Chat`, `Resume`, `Schedule`, `Webhook`, `Mcp` — `Chat` and `Resume` are the ones a route produces today), `a2a` an `A2aIds { context_id, message_id }`, `user` an `Option<UserClaims>` (`None` is `null`: a web client, a schedule, a webhook) |
| `statement.attest(Option<&Received>, Option<&str>)` | **the integrity rule**, then the payload: with a `user`, its `thread`, `agent`, `msg`, `content_sha256` and `props_sha256` must be what the request holds (the hashes recomputed from it), the request must be given, and so must the envelope it hashes — an empty or over-long one is `StatementError::Envelope`, because no verifier could accept what it hashes into. Returns an `AttestedPayload` (the RFC 8785 bytes with `typ`) or a `StatementError`; nothing may be signed then |
| `StoredClaims`, `StoredClaims::from_request(aud, &Received, envelope, sub, azp)`, `.user()` | **the claims the intake computed and stored with an envelope** (ADR 0087's note of 2026-11-28, ANR-1429): `env_sha256` (which binds them to that one envelope), `aud`, `thread`, `agent` as sent, `msg`, `content_sha256`, `props_sha256`, and the credential's `sub` and `azp` (never the owner key). The one constructor takes the request and the envelope, so **only an intake makes one**; a send path reads one back (`Deserialize`) and `.user()` builds the statement's `user` member from it. `Deserialize` is how a store reads a row, not a check: no request body is ever deserialised into a `SignedPrompt`. `Debug` shows lengths |
| `Sending { agent_aliases, msg }`, `statement.attest_from_stored(&StoredClaims, envelope, &Sending)` | the **second way to attest** (ANR-1429), for a message whose original `content` and `forwardedProps` are gone: the hashes are trusted from storage, and it rechecks `thread`, `agent` (the name as sent must be the resolved one, or **one of that agent's own aliases** — an empty list is the safe default), `msg` where the send knows it, `sub`/`azp` against the stored ones, and `env_sha256` against the envelope being sent. It refuses a `user` of its own (`Field::User`) and an empty or over-long envelope (`StatementError::Envelope`). Documented at length on the method: what it trusts, why, and what it does not recheck |
| `Received { thread, agent, msg, content, forwarded_props }` | the person's message as the AG-UI run route received it: `agent` as sent and percent-decoded once, `content` the member exactly as received, `forwarded_props` `None` (or JSON `null`) when the run has none |
| `UserClaims::from_request(aud, &Received, envelope)` | the `user` of a request: every member from it, `aud` from the configuration, `env_sha256` from the envelope's exact bytes. `.check_against(&Received)` is the rule alone |
| `StatementError::{Mismatch(Field), Unbound, Lifetime, Stored(Field), Envelope, NoExpiry}` | `Mismatch` and `Unbound` are ADR 0087's refusal: `.is_prompt_signature_invalid()`, `.code()` = `prompt_signature_invalid`, `.client_reason()` = `invalid`, `.log_reason()` = `mismatch` (for the log, never the response). `Lifetime` (`exp` not after `iat`, or more than `MAX_LIFETIME_SECS`, a day, after it), `Stored(Field)` (the statement disagrees with the claims kept at intake), `Envelope` (empty or over `MAX_ENVELOPE_LEN`, which the intake refuses first) and `NoExpiry` (the signer reports no `notAfter`) are the orchestrator's own mistakes and have no code. No variant holds a value of the request |
| `AttestedPayload` | the bytes, `.as_bytes()`; made only by `attest`; `Debug` shows the length (the payload names the person) |
| `check_presence(Option<&str>)` | the presence check of a signing client's envelope (ADR 0087, decision 1): present, at most `MAX_ENVELOPE_LEN` bytes, three base64url parts separated by two dots, the middle one (the detached payload) may be empty — `header..signature`. Returns the received `&str` itself, never a re-encoded copy, or a `PresenceError` (`Missing`, `Malformed`), refused as `403 prompt_signature_invalid`, reason `invalid`. No cryptography |
| `requires_signature(&[String], Option<&str>)` | **who must sign** (ADR 0087, decision 1), from the deployment's `auth.signingClients` and the token's client: an empty list asks nobody; `None` (the proxy header, an MCP static token) is never a signing client's; `Some("")` is the token-with-no-client sentinel and **is** one; another id is one only when the list names it, compared exactly |
| `statement_exp(iat, leaf_not_after)`, `statement_exp_of(iat, Option<u64>)` | `min(iat + 24 h, notAfter)`; the second **refuses** (`NoExpiry`) rather than guess when the signer reports no end |
| `canonical(&Value)`, `hash_of(&Value)`, `props_hash(Option<&Value>)`, `sha256_b64u(&[u8])` | RFC 8785 (members by UTF-16 code units, §3.2.2.2 escapes, ECMAScript numbers), and `base64url(SHA-256(...))` without padding; `props_hash` of none is the hash of `{}` |
| `jws::protected_header(&x5c)`, `jws::signing_input(&header, &payload)`, `jws::compact(&input, &signature)` | the statement's compact JWS: header `{"alg":"EdDSA","typ":"prompt-statement/v1","x5c":[...]}` in RFC 8785 form, the certificates' DER in standard base64 |
| `STATEMENT_TYP`, `PERSON_TYP`, `MAX_LIFETIME_SECS`, `JTI_LEN` | the contract's constants; `STATEMENT_TYP` is *proposed* until the shared signature contract fixes it |

## Tests

`cargo test -p orch-prompt-statement`:

* `tests/vectors.rs`: the shared prompt-signature vectors ([`tests/vectors/`](tests/vectors/README.md)): the content of V3a (a
  string) and V3b (two parts with non-ASCII text and an emoji) hashes as they say; absent `forwardedProps` hashes as `{}`;
  V3a's `user` is theirs; **the statement built for V2's input is V2's payload byte for byte**, and its header and signing
  input are the ones V2 was signed over.
* `tests/integrity.rs`: each member of the rule changed once (the content, the content hash in `user`, an option, the
  props hash, the thread, the agent, the message) is refused with its field and ADR 0087's code; a `user` without a request
  is refused; no `user` needs none; a lifetime of zero, negative or over a day is refused without a code; every `src` is
  spelled the same way in the payload and in JSON; the payload holds exactly the contract's members; `Debug` does not
  show the person. The stored path: the claims of another thread, agent, message, subject, client or envelope are
  refused with their field, an agent that is neither the resolved one nor one of its own aliases is refused while the
  resolved one passes with an empty alias list, a credential with no subject attests nothing, an empty or over-long
  envelope is refused on both paths, and a `user` of the statement's own is refused.
* `tests/jcs.rs`: members sorted by UTF-16 and not by code point, the escapes, nesting, the number samples of RFC 8785
  appendix B and numbers as a request parses them, and the hash form.
* `src/presence.rs`: the shape of an envelope (a detached or attached compact JWS, a bad one of every kind), and who
  must sign: an empty list, a listed client, a client that is not listed, the sentinel, and no client at all.
* The doctest of `src/lib.rs`: a statement attested, and refused once its content is changed.
