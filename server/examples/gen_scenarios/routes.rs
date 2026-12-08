use crate::dsl::*;
use serde_json::json;

#[rustfmt::skip]
pub fn all() -> Vec<Scenario> {
    let r = |id: &str, desc: &str, steps: Vec<Step>| sc("routes", id, "http", desc).with_bot().steps(steps);
    let twilio_form: &[(&str, &str)] = &[("CallSid", "CA0001"), ("AccountSid", "AC00000000000000000000000000000001"), ("From", "+61400000001"), ("To", "+61400000002"), ("CallStatus", "ringing"), ("Direction", "inbound")];
    vec![
        r("root_get", "GET / liveness text", vec![get("root", "/")]),
        r("root_head", "HEAD / (Express answers HEAD from the GET handler)", vec![req("root", "HEAD", "/")]),
        r("root_post", "POST / has no handler: Express 404", vec![post_empty("root", "/")]),
        r("unknown_get", "unknown GET route", vec![get("nope", "/nope")]),
        r("unknown_post", "unknown POST route", vec![post_form("nope", "/nope", &[("a", "b")])]),
        r("connect_get", "GET on a POST-only route: Express 404", vec![get("connect", "/connectConversationRelay")]),
        r("connect_empty_body", "POST with no body", vec![post_empty("connect", "/connectConversationRelay")]),
        r("connect_twilio_form", "a typical Twilio voice webhook body", vec![post_form("connect", "/connectConversationRelay", twilio_form)]),
        r("connect_json_parameters", "JSON body with a parameters object", vec![post_json("connect", "/connectConversationRelay", json!({"parameters": {"callReference": "ref-1", "contextKey": "defaultContext"}}))]),
        r("connect_form_bracket_parameters", "form body parameters[k]=v (extended urlencoded parser)", vec![post_form("connect", "/connectConversationRelay", &[("parameters[callReference]", "ref-2"), ("parameters[firstname]", "Ada")])]),
        r("connect_parameters_not_object", "parameters sent as a plain string", vec![post_form("connect", "/connectConversationRelay", &[("parameters", "oops")])]),
        r("connect_malformed_json", "Content-Type JSON with a broken body: Express error handler", vec![post_raw("connect", "/connectConversationRelay", "application/json", "{bad")]),
        r("connect_trailing_slash", "non-strict routing", vec![post_empty("connect", "/connectConversationRelay/")]),
        r("connect_query_string", "query string is ignored", vec![post_form("connect", "/connectConversationRelay?x=1&x=2", &[("a", "b")])]),
        r("connect_wrong_case_path", "routing is case-insensitive", vec![post_empty("connect", "/connectconversationrelay")]),
        r("connect_unsupported_content_type", "text/plain body is not parsed", vec![post_raw("connect", "/connectConversationRelay", "text/plain", "parameters[a]=b")]),
        r("handoff_no_data", "no HandoffData: empty TwiML", vec![post_form("handoff", "/handoff", &[("CallSid", "CA0001")])]),
        r("handoff_live_agent", "reasonCode live-agent-handoff plays hold music", vec![post_form("handoff", "/handoff", &[("HandoffData", "{\"reasonCode\":\"live-agent-handoff\",\"reason\":\"asked for a person\"}")])]),
        r("handoff_end_call", "reasonCode end-call: empty TwiML", vec![post_form("handoff", "/handoff", &[("HandoffData", "{\"reasonCode\":\"end-call\"}")])]),
        r("handoff_malformed_json", "HandoffData is not JSON", vec![post_form("handoff", "/handoff", &[("HandoffData", "{not json")])]),
        r("handoff_empty_string", "HandoffData is empty", vec![post_form("handoff", "/handoff", &[("HandoffData", "")])]),
        r("handoff_json_null", "HandoffData is the JSON null", vec![post_form("handoff", "/handoff", &[("HandoffData", "null")])]),
        r("handoff_get", "GET on /handoff", vec![get("handoff", "/handoff")]),
        r("handoff_json_body", "HandoffData in a JSON body", vec![post_json("handoff", "/handoff", json!({"HandoffData": "{\"reasonCode\":\"live-agent-handoff\"}"}))]),
        r("status_callback_no_session", "no WebSocket session for the CallSid: success true", vec![post_form("status", "/twilioStatusCallback", &[("CallSid", "CA9999"), ("CallStatus", "completed")])]),
        r("status_callback_empty", "empty body: CallSid undefined", vec![post_empty("status", "/twilioStatusCallback")]),
        r("status_callback_get", "GET on the status route", vec![get("status", "/twilioStatusCallback")]),
        r("conversation_missing_message", "400 when message is missing", vec![post_json("conv", "/conversation", json!({"sessionId": "abc"}))]),
        r("conversation_empty_body", "400 with no body", vec![post_empty("conv", "/conversation")]),
        r("conversation_new_session", "first message creates a session and echoes through the HTTP bot", vec![post_json("conv", "/conversation", json!({"message": "hello"}))]),
        r("conversation_existing_session", "second message reuses the session id", vec![save(post_json("one", "/conversation", json!({"message": "first"})), "sid", "/sessionId"), post_json("two", "/conversation", json!({"sessionId": "${sid}", "message": "second"}))]),
        r("conversation_unknown_session_id", "an unknown sessionId starts a new session", vec![post_json("conv", "/conversation", json!({"sessionId": "does-not-exist", "message": "hi"}))]),
        r("conversation_bot_error", "bot 500: error path is a 500 response? or the error text", vec![post_json("conv", "/conversation", json!({"message": "hi"}))]).bot(vec![bot_status(500)]),
        r("conversation_form_body", "form-encoded body works too", vec![post_form("conv", "/conversation", &[("message", "from a form")])]),
        r("update_missing_fields", "400 when callSid/contextKey missing", vec![post_json("upd", "/updateResponseService", json!({"callSid": "CA1"}))]),
        r("update_no_session", "404 when the call is not connected", vec![post_json("upd", "/updateResponseService", json!({"callSid": "CA404", "contextKey": "defaultContext"}))]),
        r("update_manifest_key_deprecated", "manifestKey is accepted and ignored", vec![post_json("upd", "/updateResponseService", json!({"callSid": "CA404", "contextKey": "x", "manifestKey": "old"}))]),
        r("update_empty_body", "400 with no body", vec![post_empty("upd", "/updateResponseService")]),
        r("update_http_service_context_event", "the http service ignores the context event: success true", vec![ws("c"), setup("c", "CA0001"), idle(200), post_json("upd", "/updateResponseService", json!({"callSid": "CA0001", "contextKey": "defaultContext"}))]),
        r("ws_path_not_found", "an upgrade to an unknown path", vec![ws_at("c", "/not-a-socket"), idle(100)]),
        r("ws_plain_get_on_ws_route", "a plain GET on the WebSocket path", vec![get("plain", "/conversation-relay")]),
    ]
}
