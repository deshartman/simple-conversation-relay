//! /outboundCall guards and the Twilio REST `calls.create` form body.
use crate::dsl::*;
use serde_json::{Value, json};

const KEY: &str = "fake-outbound-key";

fn o(id: &str, desc: &str, steps: Vec<Step>) -> Scenario {
    sc("outbound", id, "http", desc).with_bot().steps(steps)
}
fn call(name: &str, body: Value) -> Step {
    bearer(post_json(name, "/outboundCall", body), KEY)
}
fn props(extra: Value) -> Value {
    let mut p = json!({"phoneNumber": "+61400000002", "callReference": "ref-1", "firstname": "Ada"});
    if let (Some(m), Some(e)) = (p.as_object_mut(), extra.as_object()) {
        m.extend(e.clone());
    }
    json!({"properties": p})
}

#[rustfmt::skip]
pub fn all() -> Vec<Scenario> {
    vec![
        o("no_key_configured", "503 when OUTBOUND_API_KEY is not set", vec![call("c", props(json!({})))]).env_remove("OUTBOUND_API_KEY"),
        o("no_auth_header", "401 without a bearer token", vec![post_json("c", "/outboundCall", props(json!({})))]),
        o("wrong_key", "401 with a wrong token", vec![bearer(post_json("c", "/outboundCall", props(json!({}))), "wrong-key")]),
        o("basic_scheme", "401 for Basic auth", vec![with_header(post_json("c", "/outboundCall", props(json!({}))), "authorization", "Basic ZmFrZTpmYWtl")]),
        o("lowercase_bearer", "401: the scheme is case-sensitive", vec![with_header(post_json("c", "/outboundCall", props(json!({}))), "authorization", &format!("bearer {KEY}"))]),
        o("empty_bearer", "401 for 'Bearer ' with nothing after it", vec![with_header(post_json("c", "/outboundCall", props(json!({}))), "authorization", "Bearer ")]),
        o("key_with_extra_space", "401 when the token has a trailing space", vec![bearer(post_json("c", "/outboundCall", props(json!({}))), &format!("{KEY} "))]),
        o("missing_properties", "400 when properties is missing", vec![call("c", json!({}))]),
        o("missing_phone_number", "400 when phoneNumber is missing", vec![call("c", json!({"properties": {"callReference": "x"}}))]),
        o("phone_not_string", "400 when phoneNumber is a number", vec![call("c", json!({"properties": {"phoneNumber": 61400000002i64}}))]),
        o("phone_empty", "400 when phoneNumber is empty", vec![call("c", json!({"properties": {"phoneNumber": ""}}))]),
        o("phone_not_e164", "400 when phoneNumber is not E.164", vec![call("c", json!({"properties": {"phoneNumber": "0400000002"}}))]),
        o("phone_e164_max", "a 15-digit number is accepted", vec![call("c", json!({"properties": {"phoneNumber": "+123456789012345"}}))]),
        o("phone_e164_too_long", "a 16-digit number is rejected", vec![call("c", json!({"properties": {"phoneNumber": "+1234567890123456"}}))]),
        o("phone_leading_zero_country", "+0 is rejected", vec![call("c", json!({"properties": {"phoneNumber": "+0123456789"}}))]),
        o("auth_before_validation", "no key and a bad number: 401, not 400", vec![post_json("c", "/outboundCall", json!({"properties": {"phoneNumber": "bad"}}))]),
        o("malformed_json_body", "broken JSON: Express error handler", vec![with_header(post_raw("c", "/outboundCall", "application/json", "{bad"), "authorization", &format!("Bearer {KEY}"))]),
        o("success", "200 and the captured calls.create form body", vec![call("c", props(json!({})))]),
        o("success_no_call_reference", "no callReference: nothing stored", vec![call("c", json!({"properties": {"phoneNumber": "+61400000002"}}))]),
        o("success_special_characters", "parameters with characters that need escaping in the TwiML and the form", vec![call("c", props(json!({"note": "a&b <c> \"d\" 'e' + f=g", "uni": "\u{e9}\u{1F600}", "empty": ""})))]),
        o("success_custom_config", "calls.create twiml for a config variant", vec![call("c", props(json!({})))]).config("tw_params_cfg"),
        o("twilio_error", "Twilio answers 400: the route answers 500 with the message", vec![call("c", props(json!({})))]).twilio_calls(400, json!({"code": 21211, "message": "The 'To' number +61400000002 is not a valid phone number.", "more_info": "https://www.twilio.com/docs/errors/21211", "status": 400})),
        o("twilio_server_error", "Twilio answers 500: never retried", vec![call("c", props(json!({})))]).twilio_calls(500, json!({"code": 20500, "message": "Internal Server Error", "status": 500})),
        o("twilio_auth_error", "Twilio answers 401", vec![call("c", props(json!({})))]).twilio_calls(401, json!({"code": 20003, "message": "Authenticate", "status": 401})),
        o("twilio_rate_limited", "Twilio answers 429: never retried (autoRetry is off)", vec![call("c", props(json!({})))]).twilio_calls(429, json!({"code": 20429, "message": "Too Many Requests", "status": 429})),
        o("rate_limit_trips", "the third call within a minute is 429 with a limit of 2", vec![call("a", props(json!({}))), call("b", props(json!({}))), call("c", props(json!({})))]).env("OUTBOUND_RATE_LIMIT_PER_MINUTE", "2"),
        o("rate_limit_not_consumed_by_unauthorised", "401s do not use up the quota", vec![bearer(post_json("bad", "/outboundCall", props(json!({}))), "wrong"), bearer(post_json("bad2", "/outboundCall", props(json!({}))), "wrong"), call("a", props(json!({}))), call("b", props(json!({})))]).env("OUTBOUND_RATE_LIMIT_PER_MINUTE", "2"),
        o("rate_limit_not_consumed_by_invalid", "400s do not use up the quota", vec![call("bad", json!({"properties": {"phoneNumber": "x"}})), call("bad2", json!({"properties": {"phoneNumber": "y"}})), call("a", props(json!({}))), call("b", props(json!({})))]).env("OUTBOUND_RATE_LIMIT_PER_MINUTE", "2"),
        o("rate_limit_consumed_by_twilio_error", "a call Twilio rejects still counts", vec![call("a", props(json!({}))), call("b", props(json!({}))), call("c", props(json!({})))]).env("OUTBOUND_RATE_LIMIT_PER_MINUTE", "2").twilio_calls(400, json!({"code": 21211, "message": "bad number", "status": 400})),
        o("edge_and_region", "TWILIO_EDGE and TWILIO_REGION both set: the host the REST call goes to", vec![call("c", props(json!({})))]).env("TWILIO_EDGE", "sydney").env("TWILIO_REGION", "au1"),
        o("edge_only_in_env", "only TWILIO_EDGE set: twilio-node still reads it from the process env", vec![call("c", props(json!({})))]).env("TWILIO_EDGE", "sydney"),
        o("region_only_in_env", "only TWILIO_REGION set", vec![call("c", props(json!({})))]).env("TWILIO_REGION", "au1"),
        o("invalid_rate_limit_value", "OUTBOUND_RATE_LIMIT_PER_MINUTE=0 fails startup", vec![]).env("OUTBOUND_RATE_LIMIT_PER_MINUTE", "0").startup_failure(),
    ]
}
