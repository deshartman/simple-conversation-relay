//! Edge/region host rewrite against twilio-node's `getHostname` and the real client's host.
use std::fs;
use std::path::PathBuf;

use conversation_relay_kit::rest::{
    Client, ClientConfig, Credentials, DEFAULT_BASE_URL, rewrite_host,
};
use serde_json::Value;

fn fixture() -> Value {
    let p = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/form/host_rewrite.json");
    serde_json::from_str(&fs::read_to_string(p).unwrap()).unwrap()
}

fn opt(v: &Value) -> Option<&str> {
    v.as_str()
}

fn creds() -> Credentials {
    Credentials::auth_token("AC00000000000000000000000000000000", "test_auth_token")
}

#[test]
fn get_hostname_table() {
    let doc = fixture();
    let rows = doc["get_hostname"].as_array().unwrap();
    assert!(rows.len() >= 4);
    for r in rows {
        assert_eq!(
            rewrite_host(
                r["input_host"].as_str().unwrap(),
                opt(&r["edge"]),
                opt(&r["region"])
            ),
            r["host"].as_str().unwrap(),
            "{r}"
        );
    }
}

#[test]
fn client_host_table() {
    let doc = fixture();
    let rows = doc["client_requests"].as_array().unwrap();
    assert_eq!(rows.len(), 6);
    for r in rows {
        let mut cfg = ClientConfig::new(creds());
        if let Some(e) = opt(&r["edge"]) {
            cfg = cfg.edge(e);
        }
        if let Some(g) = opt(&r["region"]) {
            cfg = cfg.region(g);
        }
        let client = Client::new(cfg).unwrap();
        assert_eq!(
            client.base_url(),
            format!("https://{}", r["host"].as_str().unwrap()),
            "{r}"
        );
    }
}

#[test]
fn defaults_and_explicit_base_url_means_no_rewrite() {
    assert_eq!(
        Client::new(ClientConfig::new(creds())).unwrap().base_url(),
        DEFAULT_BASE_URL
    );
    let c = Client::new(
        ClientConfig::new(creds())
            .base_url("http://127.0.0.1:9/prefix/")
            .edge("sydney")
            .region("au1"),
    )
    .unwrap();
    assert_eq!(c.base_url(), "http://127.0.0.1:9/prefix");
}
