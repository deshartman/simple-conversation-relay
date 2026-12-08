//! Negative cases, the Validator API, and a seeded fuzz-ish no-panic property test.
use conversation_relay_kit::signature::{
    Algorithm, UrlVariant, Validator, Verdict, check_request, expected_body_hash,
    expected_signature, signature_algorithm,
};

const TOKEN: &str = "12345";
const URL: &str = "https://example.com/myapp.php?foo=1&bar=2";
const PARAMS: [(&str, &str); 3] = [
    ("Digits", "1234"),
    ("To", "+18005551212"),
    ("From", "+14158675310"),
];

fn good() -> String {
    expected_signature(TOKEN, URL, &PARAMS, Algorithm::HmacSha1)
}

#[test]
fn accepts_the_good_signature_and_reports_the_variant() {
    let v = Validator::new(TOKEN);
    assert_eq!(
        v.check(URL, &PARAMS, &good(), None),
        Verdict::Valid {
            matched: UrlVariant::AsReceivedWithoutPort
        }
    );
    let with_port = expected_signature(
        TOKEN,
        "https://example.com:443/p",
        &PARAMS,
        Algorithm::HmacSha1,
    );
    assert_eq!(
        v.check("https://example.com/p", &PARAMS, &with_port, None),
        Verdict::Valid {
            matched: UrlVariant::AsReceivedWithPort
        }
    );
}

#[test]
fn rejects_tampering() {
    let v = Validator::new(TOKEN);
    let g = good();
    assert!(v.validate(URL, &PARAMS, &g, None));
    assert!(!Validator::new("54321").validate(URL, &PARAMS, &g, None));
    assert!(!v.validate(URL, &PARAMS[1..], &g, None));
    let mut extra = PARAMS.to_vec();
    extra.push(("Extra", "1"));
    assert!(!v.validate(URL, &extra, &g, None));
    let mut changed = PARAMS.to_vec();
    changed[0].1 = "1235";
    assert!(!v.validate(URL, &changed, &g, None));
    assert!(!v.validate(
        "https://example.org/myapp.php?foo=1&bar=2",
        &PARAMS,
        &g,
        None
    ));
    assert!(!v.validate(
        "https://example.com/myapp.php?bar=2&foo=1",
        &PARAMS,
        &g,
        None
    ));
}

#[test]
fn rejects_malformed_headers() {
    let v = Validator::new(TOKEN);
    let g = good();
    for bad in [
        g[..g.len() - 1].to_owned(),
        format!("{g}A"),
        format!("{g}=="),
        g.trim_end_matches('=').to_owned(),
        format!(" {g}"),
        format!("{g}\n"),
        "!!!not base64!!!".to_owned(),
        "ünïcödé=".to_owned(),
        "\u{0}".repeat(28),
        "A".repeat(100_000),
        // same decoded bytes, non-canonical spelling (trailing bits set)
        {
            let mut s: Vec<char> = g.chars().collect();
            let n = s.len();
            s[n - 2] = if s[n - 2] == 'A' { 'B' } else { 'A' };
            s.into_iter().collect()
        },
    ] {
        assert!(!v.validate(URL, &PARAMS, &bad, None), "{bad:?}");
    }
}

#[test]
fn verdict_kinds() {
    let none: [(&str, &str); 0] = [];
    let v = Validator::new(TOKEN);
    assert_eq!(v.check(URL, &none, "", None), Verdict::MissingSignature);
    assert_eq!(
        Validator::new("").check(URL, &none, "x", None),
        Verdict::NoSecret
    );
    // settings header present, no shared key configured
    assert_eq!(
        v.check(URL, &none, "x", Some("algorithm=HMAC_SHA256")),
        Verdict::NoSecret
    );
    assert_eq!(
        Validator::new(TOKEN).with_shared_key_secret("k").check(
            URL,
            &none,
            "x",
            Some("algorithm=HMAC_SHA512")
        ),
        Verdict::UnsupportedAlgorithm("HMAC_SHA512".into())
    );
    assert_eq!(v.check("https://", &none, "x", None), Verdict::BadUrl);
    assert_eq!(v.check(URL, &none, "x", None), Verdict::Invalid);
    assert!(!Verdict::Invalid.is_valid());
}

#[test]
fn shared_key_uses_the_settings_header() {
    let v = Validator::new(TOKEN).with_shared_key_secret("shared-secret");
    let sig = expected_signature("shared-secret", URL, &PARAMS, Algorithm::HmacSha256);
    let header = "key=webhooks_sharedkey_abc,algorithm=HMAC_SHA256";
    assert!(v.validate(URL, &PARAMS, &sig, Some(header)));
    // the auth token's SHA1 signature is not accepted once a settings header is present
    assert!(!v.validate(URL, &PARAMS, &good(), Some(header)));
    // and an empty settings header means the auth token
    assert!(v.validate(URL, &PARAMS, &good(), Some("")));
    assert_eq!(
        signature_algorithm(Some(header)),
        Some(Algorithm::HmacSha256)
    );
}

#[test]
fn json_body_flow() {
    let v = Validator::new(TOKEN);
    let body = br#"{"CallSid":"CA123"}"#;
    let url = format!(
        "https://example.com/hook?bodySHA256={}",
        expected_body_hash(body)
    );
    let none: [(&str, &str); 0] = [];
    let sig = expected_signature(TOKEN, &url, &none, Algorithm::HmacSha1);
    assert!(v.validate_json_body(&url, body, &sig, None));
    assert!(!v.validate_json_body(&url, br#"{"CallSid":"CA124"}"#, &sig, None));
    assert!(!v.validate_json_body(&url, b"", &sig, None));
    // a validly signed URL with no bodySHA256 at all
    let plain = "https://example.com/hook";
    let psig = expected_signature(TOKEN, plain, &none, Algorithm::HmacSha1);
    assert!(!v.validate_json_body(plain, body, &psig, None));
    assert_eq!(
        v.check_json_body("https://", body, "x", None),
        Verdict::BadUrl
    );
}

#[test]
fn ws_upgrade() {
    let v = Validator::new(TOKEN);
    let url = "wss://example.ngrok.test/conversation-relay?cs=abc";
    let none: [(&str, &str); 0] = [];
    let sig = expected_signature(TOKEN, url, &none, Algorithm::HmacSha1);
    assert!(v.validate_ws_upgrade(url, &sig));
    assert!(!v.validate_ws_upgrade("wss://example.ngrok.test/other", &sig));
    assert!(!v.validate_ws_upgrade(url, ""));
}

#[test]
fn validator_debug_redacts_secrets() {
    let v = Validator::new("super-secret-token").with_shared_key_secret("super-shared");
    let s = format!("{v:?}");
    assert!(!s.contains("super"), "{s}");
}

#[test]
fn large_param_set_is_fast_and_does_not_panic() {
    let params: Vec<(String, String)> = (0..25_000)
        .map(|i| {
            (
                format!("key{}", i % 5000),
                format!("value-{i}-{}", "x".repeat(30)),
            )
        })
        .collect();
    let total: usize = params.iter().map(|(k, v)| k.len() + v.len()).sum();
    assert!(total >= 1_000_000, "{total}");
    let sig = expected_signature(TOKEN, URL, &params, Algorithm::HmacSha256);
    let start = std::time::Instant::now();
    let v = check_request(TOKEN, &sig, URL, &params, Some("HMAC_SHA256"));
    assert!(v.is_valid());
    let bad = check_request(TOKEN, "AAAA", "https://", &params, None);
    assert_eq!(bad, Verdict::BadUrl);
    assert!(start.elapsed().as_secs() < 20);
}

/// xorshift, seeded: the test is deterministic.
struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
}

fn rand_string(r: &mut Rng, pieces: &[&str], max: usize) -> String {
    let n = r.below(max + 1);
    let mut s = String::new();
    for _ in 0..n {
        match r.below(4) {
            0 => {
                // arbitrary scalar value, including astral and control characters
                let c = char::from_u32((r.next() % 0x11_0000) as u32).unwrap_or('\u{FFFD}');
                s.push(c);
            }
            _ => s.push_str(pieces[r.below(pieces.len())]),
        }
    }
    s
}

#[test]
fn fuzz_never_panics_and_own_signatures_validate() {
    let url_bits = [
        "https://",
        "http://",
        "wss://",
        "HTTPS://",
        "u:p@",
        "@",
        "[::1]",
        "]",
        "[",
        ":",
        ":443",
        ":80",
        "example.com",
        "/",
        "?",
        "&",
        "=",
        "#",
        "%",
        "%41",
        "%zz",
        "%E9",
        "+",
        "a",
        "1",
        "'",
        " ",
        "\\",
        "..",
    ];
    let val_bits = ["a", "1", "&", "=", "%41", " ", "é", "😀", ""];
    let hdr_bits = [
        "key=k",
        ",",
        "algorithm",
        "=",
        "HMAC_SHA256",
        "hmac_sha1",
        " ",
        "ſ",
    ];
    let mut r = Rng(0x9E37_79B9_7F4A_7C15);
    for i in 0..3000 {
        let url = rand_string(&mut r, &url_bits, 14);
        let n = r.below(6);
        let params: Vec<(String, String)> = (0..n)
            .map(|_| {
                (
                    rand_string(&mut r, &val_bits, 4),
                    rand_string(&mut r, &val_bits, 4),
                )
            })
            .collect();
        let settings = rand_string(&mut r, &hdr_bits, 8);
        let sig = rand_string(&mut r, &["A", "B", "=", "/", "+", "AAAA", "é"], 12);
        let v = Validator::new(TOKEN).with_shared_key_secret("k");
        let _ = v.check(&url, &params, &sig, Some(&settings));
        let _ = v.check(&url, &params, &sig, None);
        let _ = v.check_json_body(&url, sig.as_bytes(), &sig, None);
        let _ = v.check_ws_upgrade(&url, &sig);

        // A signature over the URL exactly as received always validates (the as-received
        // candidates only remove or add a port, and one of them is the URL itself).
        let signed = expected_signature(TOKEN, &url, &params, Algorithm::HmacSha1);
        let direct = check_request(TOKEN, &signed, &url, &params, None).is_valid();
        assert!(direct, "case {i}: {url:?}");
    }
}
