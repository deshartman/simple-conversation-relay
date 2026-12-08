//! Signature matrix. The harness computes the signature; `main`'s accept/reject answer is the oracle.
use crate::dsl::*;
use serde_json::json;

const FORM: &[(&str, &str)] = &[("CallSid", "CA0001"), ("From", "+61400000001"), ("To", "+61400000002"), ("CallStatus", "ringing")];
const CONNECT: &str = "/connectConversationRelay";

fn a(id: &str, desc: &str, steps: Vec<Step>) -> Scenario {
    sc("auth", id, "http", desc).validate().with_bot().steps(steps)
}
fn sign(f: impl FnOnce(&mut Sign)) -> Sign {
    let mut s = ok_sign();
    f(&mut s);
    s
}

#[rustfmt::skip]
pub fn all() -> Vec<Scenario> {
    let mut v = vec![];
    // --- /connectConversationRelay ---
    v.push(a("connect_valid", "correct signature", vec![signed(post_form("connect", CONNECT, FORM), ok_sign())]));
    v.push(a("connect_no_signature", "no X-Twilio-Signature: 400", vec![post_form("connect", CONNECT, FORM)]));
    v.push(a("connect_empty_signature", "empty header value", vec![with_header(post_form("connect", CONNECT, FORM), "x-twilio-signature", "")]));
    v.push(a("connect_bad_signature", "one character wrong: 403", vec![signed(post_form("connect", CONNECT, FORM), sign(|s| s.corrupt = true))]));
    v.push(a("connect_garbage_signature", "not base64", vec![with_header(post_form("connect", CONNECT, FORM), "x-twilio-signature", "!!!not-a-signature!!!")]));
    v.push(a("connect_wrong_token", "signed with another token", vec![signed(post_form("connect", CONNECT, FORM), sign(|s| s.token = Some("another-token".into())))]));
    v.push(a("connect_other_path", "signature for a different path", vec![signed(post_form("connect", CONNECT, FORM), sign(|s| s.path_and_query = Some("/handoff".into())))]));
    v.push(a("connect_other_host", "signed for a host other than SERVER_BASE_URL", vec![signed(post_form("connect", CONNECT, FORM), sign(|s| s.host = Some("other.example.test".into())))]));
    v.push(a("connect_http_scheme", "signed over http:// instead of https://", vec![signed(post_form("connect", CONNECT, FORM), sign(|s| s.proto = Some("http".into())))]));
    v.push(a("connect_host_header_differs", "Host header differs but the pinned host is signed: accepted", vec![signed(with_header(post_form("connect", CONNECT, FORM), "host", "evil.example.test"), ok_sign())]));
    v.push(a("connect_forwarded_headers", "ngrok-shaped X-Forwarded-* are irrelevant for HTTP webhooks", vec![signed(with_header(with_header(post_form("connect", CONNECT, FORM), "x-forwarded-proto", "http"), "x-forwarded-host", "elsewhere.example.test"), ok_sign())]));
    v.push(a("connect_query_string_signed", "signed URL includes the query string", vec![signed(post_form("connect", "/connectConversationRelay?x=1&y=2", FORM), ok_sign())]));
    v.push(a("connect_query_string_unsigned", "signed without the query string that was sent", vec![signed(post_form("connect", "/connectConversationRelay?x=1", FORM), sign(|s| s.path_and_query = Some(CONNECT.into())))]));
    v.push(a("connect_trailing_slash_signed", "request and signature both with a trailing slash", vec![signed(post_form("connect", "/connectConversationRelay/", FORM), ok_sign())]));
    v.push(a("connect_trailing_slash_mismatch", "request has a trailing slash, signature does not", vec![signed(post_form("connect", "/connectConversationRelay/", FORM), sign(|s| s.path_and_query = Some(CONNECT.into())))]));
    v.push(a("connect_empty_values", "empty parameter values are signed", vec![signed(post_form("connect", CONNECT, &[("CallSid", "CA0001"), ("Empty", ""), ("Other", "x")]), ok_sign())]));
    v.push(a("connect_unicode_params", "non-ASCII parameter values", vec![signed(post_form("connect", CONNECT, &[("CallSid", "CA0001"), ("CallerName", "Zo\u{eb} \u{1F600}"), ("Note", "a+b c&d=e")]), ok_sign())]));
    v.push(a("connect_duplicate_params", "a repeated key signed the way twilio-node does (de-duplicated, sorted)", vec![signed(post_form("connect", CONNECT, &[("Digits", "2"), ("Digits", "1"), ("Digits", "2"), ("CallSid", "CA0001")]), ok_sign())]));
    v.push(a("connect_duplicate_params_naive", "a repeated key signed naively (not de-duplicated)", vec![signed(post_form("connect", CONNECT, &[("Digits", "2"), ("Digits", "2"), ("CallSid", "CA0001")]), sign(|s| s.naive_duplicates = true))]));
    v.push(a("connect_params_not_signed", "signature computed over no parameters", vec![signed(post_form("connect", CONNECT, FORM), sign(|s| s.params = Some(vec![])))]));
    v.push(a("connect_extra_param", "a parameter was added after signing", vec![signed(post_form("connect", CONNECT, &[("CallSid", "CA0001"), ("Extra", "1")]), sign(|s| s.params = Some(vec![("CallSid".into(), "CA0001".into())])))]));
    v.push(a("connect_json_body_signed", "JSON body: params are the parsed object", vec![signed(post_json("connect", CONNECT, json!({"a": "1"})), sign(|s| s.params = Some(vec![("a".into(), "1".into())])))]));
    v.push(a("connect_signature_header_lowercase", "header name case does not matter", vec![signed(post_form("connect", CONNECT, FORM), sign(|s| s.header = Some("x-twilio-signature".into())))]));
    v.push(a("connect_validation_off_no_signature", "TWILIO_VALIDATE_WEBHOOKS=false: no signature accepted", vec![post_form("connect", CONNECT, FORM)]).env("TWILIO_VALIDATE_WEBHOOKS", "false"));
    v.push(a("connect_validation_off_bad_signature", "TWILIO_VALIDATE_WEBHOOKS=false: bad signature accepted", vec![signed(post_form("connect", CONNECT, FORM), sign(|s| s.corrupt = true))]).env("TWILIO_VALIDATE_WEBHOOKS", "false"));
    v.push(a("connect_validation_true_string", "TWILIO_VALIDATE_WEBHOOKS=true validates", vec![post_form("connect", CONNECT, FORM)]).env("TWILIO_VALIDATE_WEBHOOKS", "true"));
    v.push(a("connect_validation_FALSE_uppercase", "only the exact string false disables validation", vec![post_form("connect", CONNECT, FORM)]).env("TWILIO_VALIDATE_WEBHOOKS", "FALSE"));
    v.push(a("connect_validation_zero", "0 does not disable validation", vec![post_form("connect", CONNECT, FORM)]).env("TWILIO_VALIDATE_WEBHOOKS", "0"));
    // --- /handoff and /twilioStatusCallback ---
    let handoff = [("HandoffData", "{\"reasonCode\":\"live-agent-handoff\"}")];
    v.push(a("handoff_valid", "valid signature", vec![signed(post_form("handoff", "/handoff", &handoff), ok_sign())]));
    v.push(a("handoff_no_signature", "no signature", vec![post_form("handoff", "/handoff", &handoff)]));
    v.push(a("handoff_bad_signature", "bad signature", vec![signed(post_form("handoff", "/handoff", &handoff), sign(|s| s.corrupt = true))]));
    v.push(a("handoff_signed_for_connect", "signature for the other route", vec![signed(post_form("handoff", "/handoff", &handoff), sign(|s| s.path_and_query = Some(CONNECT.into())))]));
    let status = [("CallSid", "CA9999"), ("CallStatus", "completed"), ("Duration", "12")];
    v.push(a("status_valid", "valid signature", vec![signed(post_form("status", "/twilioStatusCallback", &status), ok_sign())]));
    v.push(a("status_no_signature", "no signature", vec![post_form("status", "/twilioStatusCallback", &status)]));
    v.push(a("status_bad_signature", "bad signature", vec![signed(post_form("status", "/twilioStatusCallback", &status), sign(|s| s.corrupt = true))]));
    v.push(a("status_unicode", "unicode parameter", vec![signed(post_form("status", "/twilioStatusCallback", &[("CallSid", "CA9999"), ("CallerName", "J\u{fc}rgen")]), ok_sign())]));
    // --- routes that are NOT guarded ---
    v.push(a("unguarded_conversation_no_signature", "/conversation has no signature guard", vec![post_json("conv", "/conversation", json!({"message": "hi"}))]));
    v.push(a("unguarded_update_no_signature", "/updateResponseService has no signature guard", vec![post_json("upd", "/updateResponseService", json!({"callSid": "CA404", "contextKey": "defaultContext"}))]));
    v.push(a("unguarded_root", "GET / has no signature guard", vec![get("root", "/")]));
    // --- WebSocket upgrade ---
    let wsc = |id: &str, desc: &str, connect: Step| -> Scenario { a(id, desc, vec![connect, setup("c", "CA0001"), idle(300)]) };
    let fwd = |s: Step| with_header(with_header(s, "x-forwarded-proto", "https"), "x-forwarded-host", "scr.example.test");
    v.push(wsc("ws_valid_forwarded", "ngrok shape: X-Forwarded-Proto https and X-Forwarded-Host", signed(fwd(ws("c")), ok_sign())));
    v.push(wsc("ws_valid_no_forwarded", "no forwarded headers: the signed URL uses the connect host and port", signed(ws("c"), ok_sign())));
    v.push(wsc("ws_valid_proto_http", "X-Forwarded-Proto http signs a ws:// URL", signed(with_header(with_header(ws("c"), "x-forwarded-proto", "http"), "x-forwarded-host", "scr.example.test"), sign(|s| s.proto = Some("ws".into())))));
    v.push(wsc("ws_valid_proto_ws", "X-Forwarded-Proto ws is treated as ws", signed(with_header(with_header(ws("c"), "x-forwarded-proto", "ws"), "x-forwarded-host", "scr.example.test"), sign(|s| s.proto = Some("ws".into())))));
    v.push(wsc("ws_valid_proto_list", "X-Forwarded-Proto 'https,http': the first value", signed(with_header(with_header(ws("c"), "x-forwarded-proto", "https,http"), "x-forwarded-host", "scr.example.test"), ok_sign())));
    v.push(wsc("ws_valid_proto_unknown", "X-Forwarded-Proto 'wss' maps to wss", signed(with_header(with_header(ws("c"), "x-forwarded-proto", "wss"), "x-forwarded-host", "scr.example.test"), ok_sign())));
    v.push(wsc("ws_valid_host_list", "X-Forwarded-Host with two values: the first", signed(with_header(with_header(ws("c"), "x-forwarded-proto", "https"), "x-forwarded-host", "scr.example.test, proxy.internal"), sign(|s| s.host = Some("scr.example.test".into())))));
    v.push(wsc("ws_valid_query_string", "signed URL includes the query string", signed(fwd(ws_at("c", "/conversation-relay?x=1")), sign(|s| s.path_and_query = Some("/conversation-relay?x=1".into())))));
    v.push(wsc("ws_no_signature", "no signature: accepted then closed 1008", fwd(ws("c"))));
    v.push(wsc("ws_bad_signature", "bad signature", signed(fwd(ws("c")), sign(|s| s.corrupt = true))));
    v.push(wsc("ws_wrong_host", "signed for another host", signed(fwd(ws("c")), sign(|s| s.host = Some("other.example.test".into())))));
    v.push(wsc("ws_wrong_path", "signed for another path", signed(fwd(ws("c")), sign(|s| s.path_and_query = Some("/other".into())))));
    v.push(wsc("ws_wrong_proto", "signed wss but X-Forwarded-Proto says http", signed(with_header(with_header(ws("c"), "x-forwarded-proto", "http"), "x-forwarded-host", "scr.example.test"), ok_sign())));
    v.push(wsc("ws_wrong_token", "signed with another token", signed(fwd(ws("c")), sign(|s| s.token = Some("another-token".into())))));
    v.push(wsc("ws_params_signed", "the upgrade is signed over the URL only: signing parameters breaks it", signed(fwd(ws("c")), sign(|s| s.params = Some(vec![("CallSid".into(), "CA0001".into())])))));
    v.push(wsc("ws_valid_trailing_slash", "path with a trailing slash signed as sent", signed(fwd(ws_at("c", "/conversation-relay/")), ok_sign())));
    v.push(wsc("ws_validation_off_no_signature", "validation off: the socket stays open", fwd(ws("c"))).env("TWILIO_VALIDATE_WEBHOOKS", "false"));
    v
}
