//! HMAC algorithms, expected signature and body hash, settings-header parsing.

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use hmac::{Hmac, KeyInit, Mac};
use sha1::Sha1;
use sha2::{Digest, Sha256};

use super::params::signing_data;

/// Header that carries the webhook signature.
pub const SIGNATURE_HEADER: &str = "X-Twilio-Signature";
/// Header Twilio adds to webhooks signed with a SharedKey: `key=<id>,algorithm=<algorithm>`.
pub const SIGNATURE_SETTINGS_HEADER: &str = "X-Twilio-Webhooks-Signature-Settings";

/// A signature algorithm Twilio uses.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Algorithm {
    /// `HMAC_SHA1`, the default (Auth Token signatures).
    HmacSha1,
    /// `HMAC_SHA256`.
    HmacSha256,
}

impl Algorithm {
    /// Map an algorithm name like twilio-node: case-insensitive, and an empty name means
    /// `HMAC_SHA1`. Any other name is unsupported (`None`).
    pub fn from_name(name: &str) -> Option<Algorithm> {
        // JS `toUpperCase` is full Unicode (for example U+017F uppercases to `S`).
        let upper = name.to_uppercase();
        if name.is_empty() || upper == "HMAC_SHA1" {
            Some(Algorithm::HmacSha1)
        } else if upper == "HMAC_SHA256" {
            Some(Algorithm::HmacSha256)
        } else {
            None
        }
    }
}

/// The algorithm name in an `X-Twilio-Webhooks-Signature-Settings` header (twilio-node
/// `getSignatureAlgorithm`): the first `algorithm=` part with a non-empty trimmed value, else
/// `HMAC_SHA1`. The name is returned as written; it may be one this crate does not support.
pub fn signature_algorithm_name(settings_header: Option<&str>) -> String {
    for part in settings_header.unwrap_or("").split(',') {
        if let Some((name, value)) = part.split_once('=')
            && name.trim_matches(is_js_whitespace) == "algorithm"
        {
            let value = value.trim_matches(is_js_whitespace);
            if !value.is_empty() {
                return value.to_owned();
            }
        }
    }
    "HMAC_SHA1".to_owned()
}

/// Like [`signature_algorithm_name`] but mapped to an [`Algorithm`] (`None` if unsupported).
pub fn signature_algorithm(settings_header: Option<&str>) -> Option<Algorithm> {
    Algorithm::from_name(&signature_algorithm_name(settings_header))
}

/// JS `String#trim` whitespace (WhiteSpace and LineTerminator productions).
fn is_js_whitespace(c: char) -> bool {
    (c.is_whitespace() && c != '\u{85}') || c == '\u{FEFF}'
}

fn mac_of<M: Mac + KeyInit>(secret: &str, data: &str) -> M {
    // HMAC accepts keys of any length, so this cannot fail.
    let mut mac =
        <M as KeyInit>::new_from_slice(secret.as_bytes()).expect("HMAC accepts keys of any length");
    mac.update(data.as_bytes());
    mac
}

/// Base64 HMAC of `url` plus the canonicalised params. `secret` is the Auth Token (or the
/// SharedKey secret). Params are `(name, value)` pairs; a repeated name acts as an array.
pub fn expected_signature<K: AsRef<str>, V: AsRef<str>>(
    secret: &str,
    url: &str,
    params: &[(K, V)],
    algorithm: Algorithm,
) -> String {
    let data = signing_data(url, params);
    let bytes = match algorithm {
        Algorithm::HmacSha1 => mac_of::<Hmac<Sha1>>(secret, &data)
            .finalize()
            .into_bytes()
            .to_vec(),
        Algorithm::HmacSha256 => mac_of::<Hmac<Sha256>>(secret, &data)
            .finalize()
            .into_bytes()
            .to_vec(),
    };
    STANDARD.encode(bytes)
}

/// Constant-time check that `header` is the expected signature for `data`.
///
/// The header must be canonical standard base64 (re-encoding it must reproduce it exactly, so
/// there is one accepted spelling, like twilio-node's byte comparison) and is then compared with
/// `Mac::verify_slice`, which is constant time. A wrong-length header is rejected without
/// touching the secret: the expected length is fixed by the algorithm and not secret.
pub(crate) fn verify_signature(
    secret: &str,
    data: &str,
    header: &str,
    algorithm: Algorithm,
) -> bool {
    let Ok(decoded) = STANDARD.decode(header) else {
        return false;
    };
    if STANDARD.encode(&decoded) != header {
        return false;
    }
    match algorithm {
        Algorithm::HmacSha1 => mac_of::<Hmac<Sha1>>(secret, data)
            .verify_slice(&decoded)
            .is_ok(),
        Algorithm::HmacSha256 => mac_of::<Hmac<Sha256>>(secret, data)
            .verify_slice(&decoded)
            .is_ok(),
    }
}

/// Lower-case hex SHA-256 of the raw body (the `bodySHA256` query value).
pub fn expected_body_hash(body: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let digest = Sha256::digest(body);
    let mut out = String::with_capacity(64);
    for b in digest.iter() {
        out.push(HEX[usize::from(b >> 4)] as char);
        out.push(HEX[usize::from(b & 15)] as char);
    }
    out
}

/// Constant-time byte equality (length is not treated as secret).
pub(crate) fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let diff = a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y));
    std::hint::black_box(diff) == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_header() {
        assert_eq!(signature_algorithm_name(None), "HMAC_SHA1");
        assert_eq!(
            signature_algorithm_name(Some("key=k,algorithm=HMAC_SHA256")),
            "HMAC_SHA256"
        );
        assert_eq!(signature_algorithm(Some("algorithm=HMAC_SHA512")), None);
    }

    #[test]
    fn ct_eq_basics() {
        assert!(ct_eq(b"abc", b"abc"));
        assert!(!ct_eq(b"abc", b"abd"));
        assert!(!ct_eq(b"abc", b"ab"));
    }

    #[test]
    fn docs_vector() {
        let p = [
            ("Digits", "1234"),
            ("To", "+18005551212"),
            ("From", "+14158675310"),
            ("Caller", "+14158675310"),
            ("CallSid", "CA1234567890ABCDE"),
        ];
        let sig = expected_signature(
            "12345",
            "https://example.com/myapp.php?foo=1&bar=2",
            &p,
            Algorithm::HmacSha1,
        );
        assert_eq!(sig, "L/OH5YylLD5NRKLltdqwSvS0BnU=");
    }
}
