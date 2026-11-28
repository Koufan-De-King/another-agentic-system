//! The three things this adapter reads from its leaf certificate: the Ed25519 key it certifies, its serial number and
//! its end of validity. A reader of the few DER shapes on that path, not an X.509 parser: the chain is the verifier's to
//! judge.

/// The SubjectPublicKeyInfo of an Ed25519 key up to the key (RFC 8410 §4): the 32 bytes that follow are the key.
const ED25519_SPKI_PREFIX: [u8; 12] = [
    0x30, 0x2a, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x03, 0x21, 0x00,
];

/// The Ed25519 key the certificate holds, when it holds exactly one.
pub(crate) fn ed25519_key(cert: &[u8]) -> Option<[u8; 32]> {
    let mut found = cert
        .windows(ED25519_SPKI_PREFIX.len())
        .enumerate()
        .filter(|(_, w)| *w == ED25519_SPKI_PREFIX)
        .map(|(at, _)| at + ED25519_SPKI_PREFIX.len());
    let at = found.next()?;
    if found.next().is_some() {
        return None;
    }
    cert.get(at..at + 32)?.try_into().ok()
}

/// The certificate's serial number (`tbsCertificate.serialNumber`), lower-case hexadecimal without leading zeros.
pub(crate) fn serial_hex(cert: &[u8]) -> Option<String> {
    let (tag, certificate, _) = tlv(cert)?;
    if tag != 0x30 {
        return None;
    }
    let (tag, tbs, _) = tlv(certificate)?;
    if tag != 0x30 {
        return None;
    }
    let (tag, value, rest) = tlv(tbs)?;
    let (tag, value) = if tag == 0xa0 {
        // [0] EXPLICIT version, then the serial
        let (tag, value, _) = tlv(rest)?;
        (tag, value)
    } else {
        (tag, value)
    };
    if tag != 0x02 || value.is_empty() {
        return None;
    }
    let digits: String = value.iter().map(|b| format!("{b:02x}")).collect();
    let trimmed = digits.trim_start_matches('0');
    Some(if trimmed.is_empty() { "0" } else { trimmed }.to_owned())
}

/// The certificate's end of validity (`tbsCertificate.validity.notAfter`) as whole seconds since the Unix epoch.
/// `None` for a certificate whose times this reader cannot read (a form other than `Z`-terminated UTCTime or
/// GeneralizedTime): a caller then refuses to bound a statement with it rather than guess.
pub(crate) fn not_after_secs(cert: &[u8]) -> Option<i64> {
    let (tag, certificate, _) = tlv(cert)?;
    if tag != 0x30 {
        return None;
    }
    let (tag, tbs, _) = tlv(certificate)?;
    if tag != 0x30 {
        return None;
    }
    // `version [0] EXPLICIT` is optional (v1 certificates have none), then the serial number.
    let (tag, _, mut rest) = tlv(tbs)?;
    if tag == 0xa0 {
        let (tag, _, after) = tlv(rest)?;
        if tag != 0x02 {
            return None;
        }
        rest = after;
    } else if tag != 0x02 {
        return None;
    }
    let (tag, _, after) = tlv(rest)?; // signature (AlgorithmIdentifier)
    if tag != 0x30 {
        return None;
    }
    let (tag, _, after) = tlv(after)?; // issuer
    if tag != 0x30 {
        return None;
    }
    let (tag, validity, _) = tlv(after)?;
    if tag != 0x30 {
        return None;
    }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_short_serial_after_the_version() {
        // SEQ { SEQ { [0] { INT 2 }, INT 0x00 0x10 0x01 } }
        let cert = [
            0x30, 0x0c, 0x30, 0x0a, 0xa0, 0x03, 0x02, 0x01, 0x02, 0x02, 0x03, 0x00, 0x10, 0x01,
        ];
        assert_eq!(serial_hex(&cert).as_deref(), Some("1001"));
    }

    #[test]
    fn a_cut_element_is_none() {
        assert_eq!(serial_hex(&[0x30, 0x0c, 0x30]), None);
        assert_eq!(serial_hex(&[]), None);
        assert_eq!(ed25519_key(&ED25519_SPKI_PREFIX), None);
    }

    #[test]
    fn a_utc_time_is_read_in_both_centuries() {
        // 1950-01-01 and 2026-01-01, and a GeneralizedTime after 2049
        assert_eq!(time_secs(0x17, b"500101000000Z"), Some(-631_152_000));
        assert_eq!(time_secs(0x17, b"260101000000Z"), Some(1_767_225_600));
        assert_eq!(time_secs(0x18, b"20500101000000Z"), Some(2_524_608_000));
        // a form this reader does not take is no end, never a guessed one
        assert_eq!(time_secs(0x17, b"260101000000+0100"), None);
        assert_eq!(time_secs(0x17, b"2601010000Z"), None);
        assert_eq!(time_secs(0x18, b"20500101000000"), None);
        assert_eq!(time_secs(0x05, b"260101000000Z"), None);
    }
}
