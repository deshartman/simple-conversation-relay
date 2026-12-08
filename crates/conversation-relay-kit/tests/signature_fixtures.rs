//! Signature validation against twilio-node 6.4.0 outputs: vectors and the seeded differential.
use std::fs;
use std::path::PathBuf;

use conversation_relay_kit::signature::{
    Algorithm, check_request, check_request_with_body, expected_body_hash, expected_signature,
    signature_algorithm_name,
};
use serde_json::Value;

fn load(name: &str) -> Value {
    let p = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/signature")
        .join(name);
    serde_json::from_str(&fs::read_to_string(p).unwrap()).unwrap()
}

fn pairs(v: &Value) -> Vec<(String, String)> {
    v.as_array()
        .unwrap()
        .iter()
        .map(|p| {
            (
                p[0].as_str().unwrap().to_owned(),
                p[1].as_str().unwrap().to_owned(),
            )
        })
        .collect()
}

fn alg(c: &Value) -> Option<String> {
    c.get("algorithm")
        .and_then(Value::as_str)
        .map(str::to_owned)
}

#[test]
fn expected_signatures_match_node() {
    let fx = load("vectors.json");
    let cases = fx["expected_signature"].as_array().unwrap();
    assert!(cases.len() >= 13);
    for c in cases {
        let name = c["name"].as_str().unwrap();
        let a = Algorithm::from_name(alg(c).as_deref().unwrap_or("")).unwrap();
        let got = expected_signature(
            c["token"].as_str().unwrap(),
            c["url"].as_str().unwrap(),
            &pairs(&c["params"]),
            a,
        );
        assert_eq!(got, c["expected_signature"].as_str().unwrap(), "{name}");
    }
}

#[test]
fn validate_request_matches_node() {
    let fx = load("vectors.json");
    let cases = fx["validate_request"].as_array().unwrap();
    assert!(cases.len() >= 35);
    for c in cases {
        let name = c["name"].as_str().unwrap();
        let v = check_request(
            c["token"].as_str().unwrap(),
            c["signature"].as_str().unwrap(),
            c["url"].as_str().unwrap(),
            &pairs(&c["params"]),
            alg(c).as_deref(),
        );
        assert_eq!(
            v.is_valid(),
            c["verdict"].as_bool().unwrap(),
            "{name}: {v:?}"
        );
    }
}

#[test]
fn validate_request_with_body_matches_node() {
    let fx = load("vectors.json");
    let cases = fx["validate_request_with_body"].as_array().unwrap();
    assert!(cases.len() >= 11);
    for c in cases {
        let name = c["name"].as_str().unwrap();
        let body = c["body"].as_str().unwrap().as_bytes();
        assert_eq!(
            expected_body_hash(body),
            c["expected_body_hash"].as_str().unwrap(),
            "{name} hash"
        );
        let v = check_request_with_body(
            c["token"].as_str().unwrap(),
            c["signature"].as_str().unwrap(),
            c["url"].as_str().unwrap(),
            body,
            alg(c).as_deref(),
        );
        assert_eq!(
            v.is_valid(),
            c["verdict"].as_bool().unwrap(),
            "{name}: {v:?}"
        );
    }
}

#[test]
fn settings_header_algorithm_matches_node() {
    let fx = load("vectors.json");
    let cases = fx["signature_algorithm_header"].as_array().unwrap();
    assert!(cases.len() >= 16);
    for c in cases {
        let header = c["header"].as_str();
        assert_eq!(
            signature_algorithm_name(header),
            c["algorithm"].as_str().unwrap(),
            "{header:?}"
        );
    }
}

#[test]
fn differential_against_node() {
    let fx = load("differential.json");
    let cases = fx["cases"].as_array().unwrap();
    assert_eq!(cases.len(), fx["count"].as_u64().unwrap() as usize);
    assert_eq!(cases.len(), 1500);
    let mut matched = 0;
    let mut valid = 0;
    let mut failures = Vec::new();
    for c in cases {
        let want = c["verdict"].as_bool().unwrap();
        let got = check_request(
            c["token"].as_str().unwrap(),
            c["signature"].as_str().unwrap(),
            c["url"].as_str().unwrap(),
            &pairs(&c["params"]),
            alg(c).as_deref(),
        )
        .is_valid();
        valid += usize::from(want);
        if got == want {
            matched += 1;
        } else {
            failures.push(format!(
                "id {} signed_as {} want {want} url {}",
                c["id"], c["signed_as"], c["url"]
            ));
        }
    }
    println!(
        "differential: {matched}/{} match ({valid} valid verdicts)",
        cases.len()
    );
    assert!(
        failures.is_empty(),
        "{} mismatches:\n{}",
        failures.len(),
        failures.join("\n")
    );
}
