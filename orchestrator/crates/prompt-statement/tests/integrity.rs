//! The integrity rule (ADR 0087, the note of 2026-11-25): before the orchestrator signs, what goes into `user` must be what
//! the AG-UI request held. Each member is changed once, and the statement is refused with nothing to sign.
//!
//! The **second way to attest** is pinned below it (ADR 0087's note of 2026-11-28, ANR-1429): from the claims the intake
//! stored, where the hashes are trusted from storage and everything the send path still knows — the thread, the agent,
//! the message id where it has one, the credential's `sub` and `azp`, and the envelope's hash — is rechecked.
#![allow(clippy::unwrap_used, clippy::expect_used, missing_docs)]

use orch_prompt_statement::{
    A2aIds, Field, JTI_LEN, MAX_LIFETIME_SECS, Received, Source, Statement, StatementError,
    UserClaims, hash_of,
};
use serde_json::{Value, json};

const ENVELOPE: &str = "eyJhbGciOiJFZERTQSJ9..c2lnbmF0dXJl";

fn content() -> Value {
    json!([{ "type": "text", "text": "Run the tests again." }])
}

fn props() -> Value {
    json!({ "vymalo": { "accessTier": "read" }, "maxTurns": 12, "temperature": 0.25 })
}

fn received<'a>(content: &'a Value, props: &'a Value) -> Received<'a> {
    Received {
        thread: "thread-1",
        agent: "adam",
        msg: "msg-1",
        content,
        forwarded_props: Some(props),
    }
}

fn statement(user: Option<UserClaims>) -> Statement {
    Statement {
        aud: "https://models.test.invalid".into(),
        iat: 1_795_000_000,
        exp: 1_795_000_000 + 3600,
        jti: [7; JTI_LEN],
        src: Source::Chat,
        sub: "person-1".into(),
        azp: "app-client".into(),
        thread: "thread-1".into(),
        agent: "coder".into(),
        a2a: A2aIds {
            context_id: "ctx-1".into(),
            message_id: "a2a-msg-1".into(),
        },
        content_sha256: hash_of(&json!([{ "text": "Run the tests again." }])),
        user,
    }
}

fn bound_user() -> UserClaims {
    let (c, p) = (content(), props());
    UserClaims::from_request("https://api.test.invalid", &received(&c, &p), ENVELOPE)
}

fn refused(user: UserClaims, c: &Value, p: &Value) -> StatementError {
    statement(Some(user))
        .attest(Some(&received(c, p)), Some(ENVELOPE))
        .unwrap_err()
}

#[test]
fn a_user_bound_to_the_request_is_attested() {
    let (c, p) = (content(), props());
    let payload = statement(Some(bound_user()))
        .attest(Some(&received(&c, &p)), Some(ENVELOPE))
        .unwrap();
    let value: Value = serde_json::from_slice(payload.as_bytes()).unwrap();
    assert_eq!(value["user"]["thread"], "thread-1");
    assert_eq!(value["user"]["props_sha256"], hash_of(&props()));
}

#[test]
fn a_changed_content_is_refused() {
    let (p, other) = (
        props(),
        json!([{ "type": "text", "text": "Delete the branch." }]),
    );
    let error = refused(bound_user(), &other, &p);
    assert_eq!(error, StatementError::Mismatch(Field::ContentSha256));
    assert!(error.is_prompt_signature_invalid());
}

#[test]
fn a_changed_content_hash_in_user_is_refused() {
    let (c, p) = (content(), props());
    let mut user = bound_user();
    user.content_sha256 = hash_of(&json!("something else"));
    assert_eq!(
        refused(user, &c, &p),
        StatementError::Mismatch(Field::ContentSha256)
    );
}

#[test]
fn a_changed_option_is_refused() {
    let c = content();
    let other = json!({ "vymalo": { "accessTier": "full" }, "maxTurns": 12, "temperature": 0.25 });
    assert_eq!(
        refused(bound_user(), &c, &other),
        StatementError::Mismatch(Field::PropsSha256)
    );
}

#[test]
fn a_changed_props_hash_in_user_is_refused() {
    let (c, p) = (content(), props());
    let mut user = bound_user();
    user.props_sha256 = hash_of(&json!({}));
    assert_eq!(
        refused(user, &c, &p),
        StatementError::Mismatch(Field::PropsSha256)
    );
}

#[test]
fn a_changed_thread_agent_or_message_is_refused() {
    let (c, p) = (content(), props());
    type Change = fn(&mut UserClaims);
    let cases: [(Change, Field); 3] = [
        (|u| u.thread = "thread-2".into(), Field::Thread),
        (|u| u.agent = "coder".into(), Field::Agent),
        (|u| u.msg = "msg-2".into(), Field::Msg),
    ];
    for (change, field) in cases {
        let mut user = bound_user();
        change(&mut user);
        let error = refused(user, &c, &p);
        assert_eq!(error, StatementError::Mismatch(field));
        assert_eq!(error.code(), Some("prompt_signature_invalid"));
        assert_eq!(error.client_reason(), Some("invalid"));
        assert_eq!(error.log_reason(), "mismatch");
    }
}

#[test]
fn a_user_with_no_request_to_compare_with_is_refused() {
    let error = statement(Some(bound_user()))
        .attest(None, None)
        .unwrap_err();
    assert_eq!(error, StatementError::Unbound);
    assert!(error.is_prompt_signature_invalid());
}

#[test]
fn no_user_needs_no_request() {
    let payload = statement(None).attest(None, None).unwrap();
    let value: Value = serde_json::from_slice(payload.as_bytes()).unwrap();
    assert_eq!(value["user"], Value::Null);
    assert_eq!(value["src"], "chat");
}

#[test]
fn a_lifetime_over_a_day_or_not_after_iat_is_refused_and_is_not_the_persons_fault() {
    for exp in [
        1_795_000_000,
        1_794_999_999,
        1_795_000_000 + MAX_LIFETIME_SECS + 1,
    ] {
        let mut st = statement(None);
        st.exp = exp;
        let error = st.attest(None, None).unwrap_err();
        assert_eq!(error, StatementError::Lifetime);
        assert!(!error.is_prompt_signature_invalid());
        assert_eq!(error.code(), None);
    }
    let mut st = statement(None);
    st.exp = st.iat + MAX_LIFETIME_SECS;
    assert!(st.attest(None, None).is_ok());
}

#[test]
fn every_source_is_written_as_the_contract_names_it_in_the_payload_and_in_json() {
    for (src, name) in [
        (Source::Chat, "chat"),
        (Source::Resume, "resume"),
        (Source::Schedule, "schedule"),
        (Source::Webhook, "webhook"),
        (Source::Mcp, "mcp"),
    ] {
        let mut st = statement(None);
        st.src = src;
        let value: Value =
            serde_json::from_slice(st.attest(None, None).unwrap().as_bytes()).unwrap();
        assert_eq!(value["src"], name);
        assert_eq!(src.as_str(), name);
        // the spelling a stored prompt keeps (`rename_all = "lowercase"`) is the payload's
        assert_eq!(
            serde_json::to_value(src).unwrap(),
            Value::String(name.to_owned())
        );
        assert_eq!(
            serde_json::from_value::<Source>(Value::String(name.to_owned())).unwrap(),
            src
        );
    }
}

#[test]
fn the_payload_holds_exactly_the_contracts_members() {
    let (c, p) = (content(), props());
    let payload = statement(Some(bound_user()))
        .attest(Some(&received(&c, &p)), Some(ENVELOPE))
        .unwrap();
    let value: Value = serde_json::from_slice(payload.as_bytes()).unwrap();
    let mut keys: Vec<_> = value.as_object().unwrap().keys().cloned().collect();
    keys.sort();
    assert_eq!(
        keys,
        [
            "a2a",
            "agent",
            "aud",
            "azp",
            "content_sha256",
            "exp",
            "iat",
            "jti",
            "src",
            "sub",
            "thread",
            "typ",
            "user"
        ]
    );
    let mut user_keys: Vec<_> = value["user"].as_object().unwrap().keys().cloned().collect();
    user_keys.sort();
    assert_eq!(
        user_keys,
        [
            "agent",
            "aud",
            "content_sha256",
            "env_sha256",
            "msg",
            "props_sha256",
            "thread"
        ]
    );
    assert_eq!(value["jti"], "BwcHBwcHBwcHBwcHBwcHBw");
}

#[test]
fn the_payloads_debug_shows_its_length_and_not_the_person() {
    let payload = statement(None).attest(None, None).unwrap();
    let debug = format!("{payload:?}");
    assert!(!debug.contains("person-1"), "{debug}");
    assert!(
        debug.contains(&payload.as_bytes().len().to_string()),
        "{debug}"
    );
}

// ---------------------------------------------------------------------------------------------
// The second way to attest: from the claims the intake stored (ADR 0087's note of 2026-11-28,
// ANR-1429). The request is gone, so the hashes are trusted from storage; what the send still knows
// is rechecked against them.

fn stored() -> orch_prompt_statement::StoredClaims {
    let (c, p) = (content(), props());
    orch_prompt_statement::StoredClaims::from_request(
        "https://api.test.invalid",
        &received(&c, &p),
        ENVELOPE,
        Some("person-1"),
        Some("app-client"),
    )
}

/// The names `adam` answers to: the person wrote the agent's alias (ADR 0049).
const ALIASES: [&str; 1] = ["adam"];

/// The statement of the stored path: `user` is filled from the claims, so it carries none of its own.
fn sending(msg: Option<&str>) -> orch_prompt_statement::Sending<'_> {
    orch_prompt_statement::Sending {
        agent_aliases: &ALIASES,
        msg,
    }
}

#[test]
fn a_stored_claim_attests_the_message_without_the_request() {
    let claims = stored();
    let payload = statement(None)
        .attest_from_stored(&claims, ENVELOPE, &sending(Some("msg-1")))
        .unwrap();
    let value: Value = serde_json::from_slice(payload.as_bytes()).unwrap();
    let user = claims.user();
    assert_eq!(value["user"]["env_sha256"], user.env_sha256);
    assert_eq!(value["user"]["thread"], "thread-1");
    assert_eq!(value["user"]["agent"], "adam");
    assert_eq!(value["user"]["msg"], "msg-1");
    assert_eq!(value["user"]["content_sha256"], hash_of(&content()));
    assert_eq!(value["user"]["props_sha256"], hash_of(&props()));
    // and the members the credential supplied, never the owner key
    assert_eq!(value["sub"], "person-1");
    assert_eq!(value["azp"], "app-client");
}

#[test]
fn a_stored_claim_of_another_thread_is_refused() {
    let claims = stored();
    let mut other = statement(None);
    other.thread = "thread-2".into();
    assert_eq!(
        other.attest_from_stored(&claims, ENVELOPE, &sending(Some("msg-1"))),
        Err(StatementError::Stored(Field::Thread))
    );
}

#[test]
fn a_stored_agent_as_sent_is_accepted_through_an_alias() {
    let claims = stored();
    // the person wrote `adam`; the thread's target is `coder`, and `adam` is one of its names
    assert!(
        statement(None)
            .attest_from_stored(&claims, ENVELOPE, &sending(Some("msg-1")))
            .is_ok()
    );
    // and without the alias, the same statement is refused
    let no_alias = orch_prompt_statement::Sending {
        agent_aliases: &[],
        msg: Some("msg-1"),
    };
    assert_eq!(
        statement(None).attest_from_stored(&claims, ENVELOPE, &no_alias),
        Err(StatementError::Stored(Field::Agent))
    );
}

#[test]
fn a_stored_agent_that_is_neither_the_resolved_one_nor_an_alias_is_refused() {
    let (c, p) = (content(), props());
    // the claim names another agent of the deployment, and `adam` (the only alias offered) is not it
    let claims = orch_prompt_statement::StoredClaims::from_request(
        "https://api.test.invalid",
        &Received {
            agent: "someone-else",
            ..received(&c, &p)
        },
        ENVELOPE,
        Some("person-1"),
        Some("app-client"),
    );
    assert_eq!(
        statement(None).attest_from_stored(&claims, ENVELOPE, &sending(None)),
        Err(StatementError::Stored(Field::Agent))
    );
}

#[test]
fn the_resolved_agent_passes_with_no_aliases() {
    let (c, p) = (content(), props());
    // the person wrote the resolved agent itself: no alias is needed, so an empty list is enough
    let claims = orch_prompt_statement::StoredClaims::from_request(
        "https://api.test.invalid",
        &Received {
            agent: "coder",
            ..received(&c, &p)
        },
        ENVELOPE,
        Some("person-1"),
        Some("app-client"),
    );
    let no_aliases = orch_prompt_statement::Sending {
        agent_aliases: &[],
        msg: Some("msg-1"),
    };
    assert!(
        statement(None)
            .attest_from_stored(&claims, ENVELOPE, &no_aliases)
            .is_ok()
    );
}

#[test]
fn a_stored_claim_of_another_envelope_is_refused() {
    let claims = stored();
    // the same request and the same credential, another envelope: the claims were computed for the first one
    assert_eq!(
        statement(None).attest_from_stored(
            &claims,
            "eyJhbGciOiJFZERTQSJ9..b3RoZXI",
            &sending(None)
        ),
        Err(StatementError::Stored(Field::Envelope))
    );
}

#[test]
fn an_envelope_no_verifier_could_accept_is_refused_on_both_paths() {
    let claims = stored();
    let (c, p) = (content(), props());
    for envelope in [
        String::new(),
        "a".repeat(orch_prompt_statement::MAX_ENVELOPE_LEN + 1),
    ] {
        assert_eq!(
            statement(Some(bound_user())).attest(Some(&received(&c, &p)), Some(&envelope)),
            Err(StatementError::Envelope),
            "{envelope:?}"
        );
        assert_eq!(
            statement(None).attest_from_stored(&claims, &envelope, &sending(None)),
            Err(StatementError::Envelope),
            "{envelope:?}"
        );
    }
    // a `user` with no envelope at all is refused too; a statement without one needs none
    assert_eq!(
        statement(Some(bound_user())).attest(Some(&received(&c, &p)), None),
        Err(StatementError::Envelope)
    );
    assert!(statement(None).attest(None, None).is_ok());
}

#[test]
fn a_stored_claim_of_another_message_is_refused_when_the_send_knows_it() {
    let claims = stored();
    assert_eq!(
        statement(None).attest_from_stored(&claims, ENVELOPE, &sending(Some("msg-2"))),
        Err(StatementError::Stored(Field::Msg))
    );
    // ... and not checked at all where the send cannot know it (a delegation)
    assert!(
        statement(None)
            .attest_from_stored(&claims, ENVELOPE, &sending(None))
            .is_ok()
    );
}

#[test]
fn a_stored_claim_of_another_subject_or_client_is_refused() {
    let claims = stored();
    let mut other = statement(None);
    other.sub = "someone-else".into();
    assert_eq!(
        other.attest_from_stored(&claims, ENVELOPE, &sending(None)),
        Err(StatementError::Stored(Field::Sub))
    );
    let mut other = statement(None);
    other.azp = "another-app".into();
    assert_eq!(
        other.attest_from_stored(&claims, ENVELOPE, &sending(None)),
        Err(StatementError::Stored(Field::Azp))
    );
}

#[test]
fn a_credential_with_no_subject_cannot_attest() {
    let (c, p) = (content(), props());
    let claims = orch_prompt_statement::StoredClaims::from_request(
        "https://api.test.invalid",
        &received(&c, &p),
        ENVELOPE,
        None,
        Some("app-client"),
    );
    assert_eq!(
        statement(None).attest_from_stored(&claims, ENVELOPE, &sending(None)),
        Err(StatementError::Stored(Field::Sub))
    );
}

#[test]
fn a_statement_for_the_stored_path_carries_no_user_of_its_own() {
    let claims = stored();
    assert_eq!(
        statement(Some(bound_user())).attest_from_stored(&claims, ENVELOPE, &sending(None)),
        Err(StatementError::Stored(Field::User))
    );
}

#[test]
fn the_lifetime_rule_applies_to_the_stored_path_too() {
    let claims = stored();
    let mut other = statement(None);
    other.exp = other.iat;
    assert_eq!(
        other.attest_from_stored(&claims, ENVELOPE, &sending(None)),
        Err(StatementError::Lifetime)
    );
}

#[test]
fn an_exp_is_bounded_by_the_signers_end_or_refused() {
    // the 24 hour cap binds first
    assert_eq!(
        orch_prompt_statement::statement_exp_of(1_795_000_000, Some(1_795_000_000 + 90_000)),
        Ok(1_795_000_000 + MAX_LIFETIME_SECS)
    );
    // the leaf's end binds first
    assert_eq!(
        orch_prompt_statement::statement_exp_of(1_795_000_000, Some(1_795_000_000 + 60)),
        Ok(1_795_000_000 + 60)
    );
    // no end: refused, never guessed
    assert_eq!(
        orch_prompt_statement::statement_exp_of(1_795_000_000, None),
        Err(StatementError::NoExpiry)
    );
}
