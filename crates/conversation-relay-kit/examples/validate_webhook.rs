//! Validate a Twilio webhook signature and a WebSocket upgrade signature. Runs offline.
//!
//! `cargo run --example validate_webhook`

use conversation_relay_kit::signature::{Algorithm, Validator, expected_signature};

fn main() {
    let auth_token = "test_auth_token";
    let validator = Validator::new(auth_token);

    // A form webhook: the public URL Twilio called plus the posted fields.
    let url = "https://example.ngrok.test/voice?lang=en";
    let params = [
        ("CallSid", "CA00000000000000000000000000000000"),
        ("From", "+15550100001"),
    ];
    // In a server this comes from the `X-Twilio-Signature` header; here we compute one.
    let signature = expected_signature(auth_token, url, &params, Algorithm::HmacSha1);

    let verdict = validator.check(url, &params, &signature, None);
    println!("webhook: {verdict:?}");
    assert!(verdict.is_valid());

    let tampered = [
        ("CallSid", "CA00000000000000000000000000000000"),
        ("From", "+15550100999"),
    ];
    println!(
        "tampered: {:?}",
        validator.check(url, &tampered, &signature, None)
    );

    // A WebSocket upgrade signs the public wss:// URL with no parameters.
    let ws_url = "wss://example.ngrok.test/relay";
    let no_params: [(&str, &str); 0] = [];
    let ws_signature = expected_signature(auth_token, ws_url, &no_params, Algorithm::HmacSha1);
    println!(
        "websocket: {}",
        validator.validate_ws_upgrade(ws_url, &ws_signature)
    );
}
