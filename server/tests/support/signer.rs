//! `X-Twilio-Signature`: HMAC-SHA1 over the URL followed by the sorted `key + value` pairs, base64.
//! Follows twilio-node's `getExpectedTwilioSignature`: keys sorted, and a key repeated in the body is
//! de-duplicated and sorted as one array (`toFormUrlEncodedParam`). `main`'s accept/reject answers are the oracle.
use base64::Engine;
use hmac::{Hmac, KeyInit, Mac};
use sha1::Sha1;
use std::collections::BTreeMap;

pub fn signature(token: &str, url: &str, params: &[(String, String)], naive_duplicates: bool) -> String {
    let mut grouped: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for (k, v) in params {
        grouped.entry(k).or_default().push(v);
    }
    let mut data = url.to_string();
    for (k, mut vals) in grouped {
        vals.sort();
        if !naive_duplicates {
            vals.dedup();
        }
        for v in vals {
            data.push_str(k);
            data.push_str(v);
        }
    }
    let mut mac = Hmac::<Sha1>::new_from_slice(token.as_bytes()).expect("hmac accepts any key length");
    mac.update(data.as_bytes());
    base64::engine::general_purpose::STANDARD.encode(mac.finalize().into_bytes())
}

/// Flip the first character so the signature is well-formed but wrong.
pub fn corrupt(sig: &str) -> String {
    let mut chars: Vec<char> = sig.chars().collect();
    if let Some(c) = chars.first_mut() {
        *c = if *c == 'A' { 'B' } else { 'A' };
    }
    chars.into_iter().collect()
}

#[cfg(test)]
mod tests {
    #[allow(unused_imports)] // the replay test target compiles this module without its #[test] fns
    use super::*;

    #[test]
    fn matches_twilio_documented_example() {
        // Value computed with twilio-node 6.0.2 getExpectedTwilioSignature (recording checkout) for the same inputs.
        let params: Vec<(String, String)> = [
            ("CallSid", "CA1234567890ABCDE"),
            ("Caller", "+12349013030"),
            ("Digits", "1234"),
            ("From", "+12349013030"),
            ("To", "+18005551212"),
        ]
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
        let sig = signature("12345", "https://mycompany.com/myapp.php?foo=1&bar=2", &params, false);
        assert_eq!(sig, "0/KCTR6DLpKmkAf8muzZqo1nDgQ=");
    }

    #[test]
    fn duplicates_are_deduplicated_unless_naive() {
        let p = |v: &[(&str, &str)]| v.iter().map(|(a, b)| (a.to_string(), b.to_string())).collect::<Vec<_>>();
        let dup = p(&[("a", "1"), ("a", "1")]);
        let single = p(&[("a", "1")]);
        assert_eq!(signature("t", "u", &dup, false), signature("t", "u", &single, false));
        assert_ne!(signature("t", "u", &dup, true), signature("t", "u", &single, true));
    }

    #[test]
    fn corrupt_changes_the_signature() {
        assert_ne!(corrupt("abc"), "abc");
    }
}
