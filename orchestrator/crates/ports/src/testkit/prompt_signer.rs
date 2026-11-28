//! `PromptSigner` conformance cases: what the verifier behind the model gateway relies on from any signer of the
//! orchestrator's prompt statement (ADR 0087, the note of 2026-11-25), stated once and run against every adapter
//! (`orch-prompt-signer-static`, and the one over a PKI).
//!
//! An implementation supplies a fresh signer (`async fn() -> Option<S>`; `None` skips the suite) and the means to make
//! it unavailable, `unavailable = path::to::async_fn`, an `async fn(&S)` after which the signer has no certificate it
//! may sign with (a static signer is switched off; a PKI signer's certificate is let expire under a fake clock).
//!
//! Each case checks one rule, and a signer that breaks only that rule fails only that case (the static adapter's
//! `tests/kit_catches.rs` shows it). What is deliberately not asserted: the certificate chain (whether it builds to a
//! root, its SAN, its validity, the CRL), which is the verifier's to judge; the leaf is read only for its key.

use std::future::Future;
use std::time::Duration;

use aws_lc_rs::signature::{ED25519, UnparsedPublicKey};
use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use orch_core::{Classify, ErrorClass};
use orch_prompt_statement::{
    A2aIds, AttestedPayload, JTI_LEN, Received, STATEMENT_TYP, Source, Statement, StatementError,
    UserClaims, canonical, hash_of, statement_exp_of,
};
use serde_json::{Value, json};

use crate::{PromptSigner, SignedStatement, SignerError, SignerState};

/// The SubjectPublicKeyInfo of an Ed25519 key up to the key (RFC 8410): the 32 bytes that follow are the key.
const ED25519_SPKI_PREFIX: [u8; 12] = [
    0x30, 0x2a, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x03, 0x21, 0x00,
];

async fn within<T>(fut: impl Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(20), fut)
        .await
        .expect("the case took more than 20 seconds")
}

/// The envelope the conformance payloads are bound to: three parts, a detached payload.
const ENVELOPE: &str = "eyJhbGciOiJFZERTQSJ9..c2ln";

/// A payload the integrity rule passed: statement `n`, with a person's `user` bound to its request.
pub fn payload(n: u8) -> AttestedPayload {
    let (content, props, msg) = parts_of(n);
    let received = Received {
        thread: "thread-conformance",
        agent: "adam",
        msg: &msg,
        content: &content,
        forwarded_props: Some(&props),
    };
    statement(n)
        .attest(Some(&received), Some(ENVELOPE))
        .expect("the conformance payload is attested")
}

/// The content, the props and the message id of statement `n`, as its request holds them.
fn parts_of(n: u8) -> (Value, Value, String) {
    let content = json!([{ "type": "text", "text": format!("prompt number {n}, déjà vu 🙂") }]);
    let props = json!({ "vymalo": { "accessTier": "read" }, "maxTurns": n, "temperature": 0.25 });
    (content, props, format!("msg-{n}"))
}

/// Statement `n` as the conformance payload builds it, before it is attested.
fn statement(n: u8) -> Statement {
    let (content, props, msg) = parts_of(n);
    let received = Received {
        thread: "thread-conformance",
        agent: "adam",
        msg: &msg,
        content: &content,
        forwarded_props: Some(&props),
    };
    Statement {
        aud: "https://models.test.invalid".into(),
        iat: 1_795_000_000,
        exp: 1_795_000_000 + 3600,
        jti: [n; JTI_LEN],
        src: Source::Chat,
        sub: "person-conformance".into(),
        azp: "app-conformance".into(),
        thread: "thread-conformance".into(),
        agent: "coder".into(),
        a2a: A2aIds {
            context_id: "ctx-conformance".into(),
            message_id: format!("a2a-msg-{n}"),
        },
        content_sha256: hash_of(&content),
        user: Some(UserClaims::from_request(
            "https://api.test.invalid",
            &received,
            ENVELOPE,
        )),
    }
}

/// The three parts of a compact JWS, decoded: header bytes, payload bytes, signature bytes, and the signing input.
pub struct Parts {
    /// The protected header's bytes.
    pub header: Vec<u8>,
    /// The attached payload's bytes.
    pub payload: Vec<u8>,
    /// The signature's bytes.
    pub signature: Vec<u8>,
    /// `header.payload` as written.
    pub signing_input: String,
}

/// Splits and decodes a compact JWS; panics with what is wrong.
pub fn parts(statement: &SignedStatement) -> Parts {
    let text = statement.as_str();
    let segments: Vec<&str> = text.split('.').collect();
    assert_eq!(
        segments.len(),
        3,
        "a compact JWS has three parts separated by dots"
    );
    let decode = |what: &str, s: &str| {
        URL_SAFE_NO_PAD
            .decode(s)
            .unwrap_or_else(|_| panic!("the {what} is not base64url without padding"))
    };
    let (signing_input, _) = text.rsplit_once('.').expect("three parts");
    Parts {
        header: decode("header", segments[0]),
        payload: decode("payload", segments[1]),
        signature: decode("signature", segments[2]),
        signing_input: signing_input.to_owned(),
    }
}

/// The DER of each `x5c` certificate; panics when the header has none.
pub fn x5c(header: &[u8]) -> Vec<Vec<u8>> {
    let value: Value = serde_json::from_slice(header).expect("the protected header is JSON");
    let chain = value["x5c"]
        .as_array()
        .expect("the protected header has an x5c array");
    assert!(!chain.is_empty(), "x5c names at least the leaf");
    chain
        .iter()
        .map(|c| {
            STANDARD
                .decode(c.as_str().expect("an x5c entry is a string"))
                .expect("an x5c entry is standard base64 DER")
        })
        .collect()
}

/// The Ed25519 key of a certificate: the 32 bytes after the one Ed25519 SubjectPublicKeyInfo prefix in its DER.
pub fn ed25519_key_of(der: &[u8]) -> [u8; 32] {
    let at = der
        .windows(ED25519_SPKI_PREFIX.len())
        .position(|w| w == ED25519_SPKI_PREFIX)
        .expect("the leaf holds an Ed25519 public key");
    der[at + ED25519_SPKI_PREFIX.len()..][..32]
        .try_into()
        .expect("32 bytes of key")
}

async fn sign<S: PromptSigner>(signer: &S, payload: &AttestedPayload) -> SignedStatement {
    signer
        .sign(payload)
        .await
        .expect("a signer that is not unavailable signs")
}

/// The payload travels attached, byte for byte: the verifier reads the statement from the header and nothing else.
pub async fn the_payload_is_attached_byte_for_byte<S: PromptSigner>(signer: S) {
    within(async {
        let payload = payload(1);
        let statement = sign(&signer, &payload).await;
        assert_eq!(parts(&statement).payload, payload.as_bytes());
    })
    .await;
}

/// The protected header is exactly `{"alg":"EdDSA","typ":"prompt-statement/v1","x5c":[...]}`, in RFC 8785 form.
pub async fn the_protected_header_is_the_statements<S: PromptSigner>(signer: S) {
    within(async {
        let statement = sign(&signer, &payload(2)).await;
        let header = parts(&statement).header;
        let value: Value = serde_json::from_slice(&header).expect("the protected header is JSON");
        assert_eq!(value["alg"], "EdDSA", "alg");
        assert_eq!(value["typ"], STATEMENT_TYP, "typ");
        let mut keys: Vec<&str> = value
            .as_object()
            .expect("the protected header is an object")
            .keys()
            .map(String::as_str)
            .collect();
        keys.sort_unstable();
        assert_eq!(keys, ["alg", "typ", "x5c"], "the header holds nothing else");
        x5c(&header);
        assert_eq!(header, canonical(&value), "the header is RFC 8785 JSON");
    })
    .await;
}

/// The signature is Ed25519 over the signing input, under the key of the first `x5c` certificate.
pub async fn the_signature_verifies_under_the_leaf_key<S: PromptSigner>(signer: S) {
    within(async {
        let statement = sign(&signer, &payload(3)).await;
        let parts = parts(&statement);
        let leaf = x5c(&parts.header).remove(0);
        let key = ed25519_key_of(&leaf);
        UnparsedPublicKey::new(&ED25519, key)
            .verify(parts.signing_input.as_bytes(), &parts.signature)
            .expect("the signature verifies under the leaf's key");
    })
    .await;
}

/// Two payloads signed at once give two statements, each carrying and signing its own payload.
pub async fn each_payload_gets_its_own_statement<S: PromptSigner>(signer: S) {
    within(async {
        let (a, b) = (payload(4), payload(5));
        let (sa, sb) = futures::join!(sign(&signer, &a), sign(&signer, &b));
        assert_ne!(sa, sb, "two payloads, two statements");
        for (statement, payload) in [(&sa, &a), (&sb, &b)] {
            let parts = parts(statement);
            assert_eq!(parts.payload, payload.as_bytes(), "each carries its own");
            let key = ed25519_key_of(&x5c(&parts.header)[0]);
            UnparsedPublicKey::new(&ED25519, key)
                .verify(parts.signing_input.as_bytes(), &parts.signature)
                .expect("each is signed over its own payload");
        }
    })
    .await;
}

/// A signer that signs does not say it is unavailable.
pub async fn a_signer_that_signs_is_not_unavailable<S: PromptSigner>(signer: S) {
    within(async {
        assert_ne!(
            signer.state(),
            SignerState::Unavailable,
            "a fresh signer can sign"
        );
        sign(&signer, &payload(6)).await;
        assert_ne!(signer.state(), SignerState::Unavailable);
    })
    .await;
}

/// An unavailable signer says so and refuses, with an error that may succeed later and names no secret.
pub async fn an_unavailable_signer_refuses_and_says_so<S: PromptSigner>(
    signer: S,
    make_unavailable: impl AsyncFnOnce(&S),
) {
    within(async {
        make_unavailable(&signer).await;
        assert_eq!(signer.state(), SignerState::Unavailable);
        let error = signer
            .sign(&payload(7))
            .await
            .expect_err("an unavailable signer signs nothing");
        assert!(
            matches!(error, SignerError::Unavailable { .. }),
            "{error:?}"
        );
        assert_eq!(error.class(), ErrorClass::Transient);
    })
    .await;
}

/// The statement's `exp` is the leaf's `notAfter`, never a guess: a signer that reports one signs a statement whose
/// `exp` is exactly it (when the 24 hour cap does not bind first) **and reports the end of the certificate it signs
/// with** — a signer that reported another end would bound `exp` with it, and the verifier must refuse the statement.
/// A signer that reports none makes the caller **refuse** to build a statement.
pub async fn the_exp_is_the_leafs_not_after<S: PromptSigner>(signer: S) {
    within(async {
        match signer.not_after() {
            Some(not_after) => {
                let not_after = u64::try_from(not_after.as_second())
                    .expect("the conformance leaf ends after 1970");
                // An `iat` early enough that `iat + 24 h` is after the leaf's end: `exp` is the end.
                let iat = not_after.saturating_sub(60);
                let exp = statement_exp_of(iat, Some(not_after))
                    .expect("a signer that reports a notAfter bounds exp");
                assert_eq!(exp, not_after, "exp is the leaf's end, not a guess");
                let (content, props, msg) = parts_of(8);
                let received = Received {
                    thread: "thread-conformance",
                    agent: "adam",
                    msg: &msg,
                    content: &content,
                    forwarded_props: Some(&props),
                };
                let statement = Statement {
                    iat,
                    exp,
                    ..statement(8)
                };
                let payload = statement
                    .attest(Some(&received), Some(ENVELOPE))
                    .expect("the statement of the leaf's end is attested");
                let signed = sign(&signer, &payload).await;
                let parts = parts(&signed);
                let value: Value =
                    serde_json::from_slice(&parts.payload).expect("the attached payload is JSON");
                assert_eq!(value["exp"].as_u64(), Some(not_after), "{value}");
                // The end it reports is the leaf's own: the certificate in the statement it just signed.
                let leaf = x5c(&parts.header).remove(0);
                let leaf_end = leaf_not_after(&leaf).expect("the leaf's end is readable");
                assert_eq!(
                    i64::try_from(not_after).unwrap(),
                    leaf_end,
                    "the signer reports the leaf's own notAfter"
                );
            }
            None => {
                // No end to bound `exp` with: the caller refuses, rather than guessing one.
                assert_eq!(
                    statement_exp_of(1_795_000_000, None),
                    Err(StatementError::NoExpiry)
                );
                assert!(signer.not_after().is_none());
            }
        }
    })
    .await;
}

/// The leaf certificate's end of validity (`tbsCertificate.validity.notAfter`), as whole seconds since the Unix
/// epoch. A reader of the few DER shapes on that path, **independent of any adapter's**: it is how this case sees a
/// signer that reports an end its own certificate does not have. Not an X.509 parser: the chain is the verifier's.
fn leaf_not_after(cert: &[u8]) -> Option<i64> {
    let (0x30, certificate, _) = tlv(cert)? else {
        return None;
    };
    let (0x30, tbs, _) = tlv(certificate)? else {
        return None;
    };
    // `version [0] EXPLICIT` is optional (v1 certificates have none), then the serial number.
    let (tag, _, mut rest) = tlv(tbs)?;
    if tag == 0xa0 {
        let (0x02, _, after) = tlv(rest)? else {
            return None;
        };
        rest = after;
    } else if tag != 0x02 {
        return None;
    }
    let (0x30, _, after) = tlv(rest)? else {
        return None; // signature (AlgorithmIdentifier)
    };
    let (0x30, _, after) = tlv(after)? else {
        return None; // issuer
    };
    let (0x30, validity, _) = tlv(after)? else {
        return None;
    };
    let (_, _, after) = tlv(validity)?; // notBefore
    let (tag, time, _) = tlv(after)?; // notAfter
    time_secs(tag, time)
}

/// One X.509 `Time` (`UTCTime` or `GeneralizedTime`) as whole seconds since the Unix epoch. Only the `Z`-terminated
/// forms are read.
fn time_secs(tag: u8, bytes: &[u8]) -> Option<i64> {
    let text = std::str::from_utf8(bytes).ok()?;
    let digits = text.strip_suffix('Z')?;
    if !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    match tag {
        // UTCTime: YYMMDDHHMMSSZ; 50..=99 is the 20th century, 00..=49 the 21st (RFC 5280 §4.1.2.5.1).
        0x17 if digits.len() == 12 => {
            let yy: i64 = digits.get(0..2)?.parse().ok()?;
            let year = if yy >= 50 { 1900 + yy } else { 2000 + yy };
            from_parts(year, digits.get(2..)?)
        }
        // GeneralizedTime: YYYYMMDDHHMMSSZ.
        0x18 if digits.len() == 14 => {
            let year: i64 = digits.get(0..4)?.parse().ok()?;
            from_parts(year, digits.get(4..)?)
        }
        _ => None,
    }
}

/// `MMDDHHMMSS` of `year` as seconds since the epoch (proleptic Gregorian, Howard Hinnant's days-from-civil).
fn from_parts(year: i64, rest: &str) -> Option<i64> {
    let field = |from: usize| -> Option<i64> { rest.get(from..from + 2)?.parse().ok() };
    let (month, day) = (field(0)?, field(2)?);
    let (hour, minute, second) = (field(4)?, field(6)?, field(8)?);
    if !(1..=12).contains(&month)
        || !(1..=31).contains(&day)
        || hour > 23
        || minute > 59
        || second > 60
    {
        return None;
    }
    let y = if month <= 2 { year - 1 } else { year };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = (month + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    Some(days * 86_400 + hour * 3600 + minute * 60 + second)
}

/// One DER element: its tag, its contents and what follows it. Definite lengths only, of at most four bytes.
fn tlv(input: &[u8]) -> Option<(u8, &[u8], &[u8])> {
    let (&tag, rest) = input.split_first()?;
    let (&first, rest) = rest.split_first()?;
    let (len, rest) = if first < 0x80 {
        (usize::from(first), rest)
    } else {
        let n = usize::from(first & 0x7f);
        if n == 0 || n > 4 || rest.len() < n {
            return None;
        }
        let len = rest[..n]
            .iter()
            .fold(0_usize, |acc, b| (acc << 8) | usize::from(*b));
        (len, &rest[n..])
    };
    if rest.len() < len {
        return None;
    }
    Some((tag, &rest[..len], &rest[len..]))
}
