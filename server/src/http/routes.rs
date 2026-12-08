//! Routing with Express semantics: one dispatcher reads and parses the body for every request (as the app-level
//! `express.urlencoded` / `express.json` middleware did), then matches the route case-insensitively with an optional
//! trailing slash. Unknown routes, body-parser failures and handler crashes answer with finalhandler's HTML error page.
use super::body::{self, BODY_LIMIT};
use super::guards::{self, Reject};
use crate::js::{js_string, truthy};
use crate::service::ServiceError;
use crate::state::{AppState, PARAMETER_DATA_TTL};
use axum::Router;
use axum::body::Body;
use axum::extract::{Request, State};
use axum::http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode, header};
use axum::response::Response;
use serde_json::{Map, Value, json};
use std::time::Instant;

pub fn build_app(state: AppState) -> Router {
    Router::new().fallback(dispatch).with_state(state)
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Route {
    Root,
    OutboundCall,
    ConnectConversationRelay,
    Handoff,
    TwilioStatusCallback,
    Conversation,
    UpdateResponseService,
    WebSocket,
}

/// Express's default routing: case-insensitive, one optional trailing slash, query string ignored.
fn match_route(path: &str) -> Option<Route> {
    let lower = path.to_ascii_lowercase();
    let key = if lower.len() > 1 { lower.strip_suffix('/').unwrap_or(&lower) } else { &lower };
    Some(match key {
        "/" => Route::Root,
        "/outboundcall" => Route::OutboundCall,
        "/connectconversationrelay" => Route::ConnectConversationRelay,
        "/handoff" => Route::Handoff,
        "/twiliostatuscallback" => Route::TwilioStatusCallback,
        "/conversation" => Route::Conversation,
        "/updateresponseservice" => Route::UpdateResponseService,
        "/conversation-relay" => Route::WebSocket,
        _ => return None,
    })
}

// ---- responses ----------------------------------------------------------------------------------------------------

fn with_type(status: u16, content_type: &'static str, body: String) -> Response {
    let mut resp = Response::new(Body::from(body));
    *resp.status_mut() = StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    resp.headers_mut().insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
    resp
}

/// `res.send(string)`
pub fn html(status: u16, body: impl Into<String>) -> Response {
    with_type(status, "text/html; charset=utf-8", body.into())
}

/// `res.type('text/plain').status(n).send(string)`
pub fn text_plain(status: u16, body: &str) -> Response {
    with_type(status, "text/plain; charset=utf-8", body.to_string())
}

/// `res.json(value)`
pub fn json_response(status: u16, value: &Value) -> Response {
    with_type(status, "application/json; charset=utf-8", value.to_string())
}

fn status_text(status: u16) -> &'static str {
    match status {
        400 => "Bad Request",
        404 => "Not Found",
        413 => "Payload Too Large",
        415 => "Unsupported Media Type",
        _ => "Internal Server Error",
    }
}

fn escape_html(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;").replace('\'', "&#39;")
}

/// finalhandler's error page (what Express sends when nothing else answers, with `NODE_ENV=production`). Never a stack trace.
pub fn error_page(status: u16, message: &str) -> Response {
    let body = format!(
        "<!DOCTYPE html>\n<html lang=\"en\">\n<head>\n<meta charset=\"utf-8\">\n<title>Error</title>\n</head>\n<body>\n<pre>{}</pre>\n</body>\n</html>\n",
        escape_html(message)
    );
    let mut resp = html(status, body);
    let h = resp.headers_mut();
    h.insert(HeaderName::from_static("content-security-policy"), HeaderValue::from_static("default-src 'none'"));
    h.insert(HeaderName::from_static("x-content-type-options"), HeaderValue::from_static("nosniff"));
    resp
}

fn reject(r: Reject) -> Response {
    match r {
        Reject::Text { status, body } => text_plain(status, body),
        Reject::Json { status, body } => json_response(status, &body),
    }
}

// ---- dispatch -------------------------------------------------------------------------------------------------------

/// Header values as Node presents them: repeated lines joined with ", ", whitespace trimmed.
fn header_text(headers: &HeaderMap, name: &str) -> Option<String> {
    let values: Vec<&str> = headers.get_all(name).iter().filter_map(|v| v.to_str().ok()).map(str::trim).collect();
    (!values.is_empty()).then(|| values.join(", "))
}

pub struct Ctx {
    pub state: AppState,
    pub headers: HeaderMap,
    /// The request target as sent (path and query): Express's `originalUrl`.
    pub original_url: String,
    /// `req.body`; `None` is `undefined`.
    pub body: Option<Value>,
}

impl Ctx {
    fn check_webhook(&self) -> Result<(), Reject> {
        let sig = header_text(&self.headers, "x-twilio-signature");
        let settings = header_text(&self.headers, "x-twilio-webhooks-signature-settings");
        guards::check_webhook(
            self.state.signature.as_ref(),
            self.state.config.validate_twilio_webhooks,
            &self.state.config.server_base_url,
            &self.original_url,
            sig.as_deref(),
            settings.as_deref(),
            self.body.as_ref(),
        )
    }
}

async fn dispatch(State(state): State<AppState>, req: Request) -> Response {
    let (mut parts, request_body) = req.into_parts();
    let method = parts.method.clone();
    let target = parts.uri.path_and_query().map(|p| p.as_str().to_string()).unwrap_or_else(|| "/".into());
    let path = parts.uri.path().to_string();
    let route = match_route(&path);

    let is_upgrade = method == Method::GET && header_text(&parts.headers, "upgrade").is_some_and(|u| u.eq_ignore_ascii_case("websocket"));
    if is_upgrade && let Some(resp) = super::ws::upgrade(&state, route == Some(Route::WebSocket), &mut parts).await {
        return resp;
    }

    // Body parsing runs before routing, for every request.
    if body::declared_length(&parts.headers).is_some_and(|n| n > BODY_LIMIT) {
        return error_page(413, status_text(413));
    }
    let bytes = match axum::body::to_bytes(request_body, BODY_LIMIT).await {
        Ok(b) => b,
        Err(_) => return error_page(413, status_text(413)),
    };
    let parsed = match body::parse(&parts.headers, &bytes) {
        Ok(p) => p,
        Err(e) => return error_page(e.status, status_text(e.status)),
    };
    let ctx = Ctx { state, headers: parts.headers, original_url: target, body: parsed };

    let not_found = || error_page(404, &format!("Cannot {} {}", method, path));
    match (route, &method) {
        (Some(Route::Root), &Method::GET | &Method::HEAD) => html(200, "WebSocket Server Running"),
        (Some(Route::OutboundCall), &Method::POST) => outbound_call(&ctx).await,
        (Some(Route::ConnectConversationRelay), &Method::POST) => connect_conversation_relay(&ctx),
        (Some(Route::Handoff), &Method::POST) => handoff(&ctx),
        (Some(Route::TwilioStatusCallback), &Method::POST) => twilio_status_callback(&ctx),
        (Some(Route::Conversation), &Method::POST) => conversation(&ctx).await,
        (Some(Route::UpdateResponseService), &Method::POST) => update_response_service(&ctx).await,
        _ => not_found(),
    }
}

fn internal_error() -> Response {
    error_page(500, status_text(500))
}

// ---- handlers -----------------------------------------------------------------------------------------------------

async fn outbound_call(ctx: &Ctx) -> Response {
    // Authenticate first so unauthenticated traffic cannot exhaust the rate-limit quota, then validate, so malformed
    // requests do not consume quota either.
    let auth = header_text(&ctx.headers, "authorization");
    if let Err(r) = guards::outbound_auth(ctx.state.config.outbound_api_key.as_deref(), auth.as_deref()) {
        return reject(r);
    }
    let properties = ctx.body.as_ref().and_then(|b| b.get("properties"));
    if let Err(r) = guards::destination_valid(properties.and_then(|p| p.get("phoneNumber"))) {
        return reject(r);
    }
    if let Err(r) = ctx.state.outbound_limiter.check() {
        return reject(r);
    }

    let fail = |message: String| {
        tracing::error!(target: "Server", "Error initiating outbound call: {message}");
        json_response(500, &json!({"success": false, "error": message}))
    };
    tracing::info!(target: "Server", "/outboundCall: Initiating outbound call");
    let props = properties.and_then(Value::as_object).cloned().unwrap_or_default();
    let phone_number = props.get("phoneNumber").map(js_string).unwrap_or_default();
    let parameters: Map<String, Value> = props.iter().filter(|(k, _)| *k != "phoneNumber").map(|(k, v)| (k.clone(), v.clone())).collect();
    if let Some(reference) = parameters.get("callReference").filter(|v| truthy(v)) {
        // Prune entries whose call never opened a WebSocket.
        let mut map = ctx.state.param_data.lock().unwrap();
        let now = Instant::now();
        map.retain(|_, (_, created)| now.duration_since(*created) <= PARAMETER_DATA_TTL);
        map.insert(js_string(reference), (Value::Object(props.clone()), now));
    }
    let config = &ctx.state.config;
    let call = crate::twilio::make_outbound_call(
        ctx.state.twilio_rest.as_ref(),
        &config.twilio_from_number,
        &config.server_base_url,
        &phone_number,
        &ctx.state.assets,
        &Value::Object(parameters),
    )
    .await;
    match call {
        Ok(call) => {
            tracing::info!(target: "Server", "/outboundCall: Call SID: {}", call.sid);
            json_response(200, &json!({"success": true, "response": call.instance}))
        }
        Err(e) => fail(e.to_string()),
    }
}

fn connect_conversation_relay(ctx: &Ctx) -> Response {
    if let Err(r) = ctx.check_webhook() {
        return reject(r);
    }
    tracing::info!(target: "Server", "Received request to connect to Conversation Relay");
    // `req.body.parameters` on an undefined body is a TypeError: Express answers 500.
    let Some(body) = &ctx.body else { return internal_error() };
    let parameters = body.get("parameters").filter(|p| truthy(p)).cloned().unwrap_or_else(|| json!({}));
    match crate::twilio::connect_conversation_relay(&ctx.state.config.server_base_url, &ctx.state.assets, &parameters) {
        Some(xml) => html(200, xml),
        None => html(500, "Failed to generate voice response to connect Conversation Relay"),
    }
}

/// `JSON.parse(handoffData).reasonCode`, with every failure meaning "no reason code".
fn reason_code(handoff_data: Option<&Value>) -> Option<Value> {
    let data = handoff_data.filter(|v| truthy(v))?;
    let text = js_string(data);
    serde_json::from_str::<Value>(&text).ok()?.get("reasonCode").cloned()
}

fn handoff(ctx: &Ctx) -> Response {
    if let Err(r) = ctx.check_webhook() {
        return reject(r);
    }
    let Some(body) = &ctx.body else { return internal_error() };
    let handoff_data = body.get("HandoffData");
    tracing::info!(target: "Server", "/handoff: Conversation Relay ended. HandoffData={}", handoff_data.map(js_string).unwrap_or_else(|| "undefined".into()));
    // Malformed HandoffData falls through to empty TwiML (a clean hangup).
    let live_agent = reason_code(handoff_data).is_some_and(|c| c.as_str() == Some("live-agent-handoff"));
    match crate::adapters::twilio::twiml::render_handoff(live_agent) {
        Ok(xml) => with_type(200, "text/xml; charset=utf-8", xml),
        Err(_) => internal_error(),
    }
}

fn twilio_status_callback(ctx: &Ctx) -> Response {
    if let Err(r) = ctx.check_webhook() {
        return reject(r);
    }
    let Some(status) = &ctx.body else { return internal_error() };
    tracing::info!(target: "Server", "Received Twilio status callback for call SID {}: {status}", status.get("CallSid").map(js_string).unwrap_or_else(|| "undefined".into()));
    // A live session for this CallSid gets the evaluated status.
    if let Some(call_sid) = status.get("CallSid").map(js_string)
        && let Some(session) = ctx.state.ws_sessions.get(&call_sid)
        && let Some(evaluated) = crate::twilio::status::evaluate_status_callback(status)
    {
        session.status(evaluated);
    }
    json_response(200, &json!({"success": true}))
}

async fn conversation(ctx: &Ctx) -> Response {
    let auth = header_text(&ctx.headers, "authorization");
    if let Err(r) = guards::bearer_if_configured(ctx.state.config.outbound_api_key.as_deref(), auth.as_deref()) {
        return reject(r);
    }
    // `const { sessionId, message } = req.body` on an undefined body is a TypeError caught by the route's try/catch.
    let Some(body) = &ctx.body else {
        let message = "request body is missing";
        tracing::error!(target: "Server", "/conversation: Error: {message}");
        return json_response(500, &json!({"success": false, "error": message}));
    };
    let Some(message) = body.get("message").filter(|m| truthy(m)) else {
        return json_response(400, &json!({"success": false, "error": "Message is required"}));
    };
    match super::conversation::chat(&ctx.state, body.get("sessionId"), message).await {
        Ok((session_id, response)) => json_response(200, &json!({"success": true, "sessionId": session_id, "response": response})),
        Err(message) => {
            tracing::error!(target: "Server", "/conversation: Error: {message}");
            json_response(500, &json!({"success": false, "error": message}))
        }
    }
}

async fn update_response_service(ctx: &Ctx) -> Response {
    let auth = header_text(&ctx.headers, "authorization");
    if let Err(r) = guards::bearer_if_configured(ctx.state.config.outbound_api_key.as_deref(), auth.as_deref()) {
        return reject(r);
    }
    let Some(request_data) = &ctx.body else {
        let message = "request body is missing";
        tracing::error!(target: "Server", "Error updating response service: {message}");
        return json_response(500, &json!({"success": false, "error": message}));
    };
    tracing::info!(target: "Server", "Received request to update Response Service: {request_data}");
    if request_data.get("manifestKey").is_some_and(truthy) {
        tracing::info!(target: "Server", "/updateResponseService: 'manifestKey' is deprecated in v4.12 — tools are registered in code and no longer per-leg. Ignoring.");
    }
    let call_sid = request_data.get("callSid").filter(|v| truthy(v));
    let context_key = request_data.get("contextKey").filter(|v| truthy(v));
    let (Some(call_sid), Some(context_key)) = (call_sid, context_key) else {
        return json_response(400, &json!({"success": false, "error": "callSid and contextKey are required"}));
    };
    let call_sid = js_string(call_sid);
    let not_found = || json_response(404, &json!({"success": false, "error": format!("Session not found for call SID: {call_sid}")}));
    let Some(session) = ctx.state.ws_sessions.get(&call_sid) else { return not_found() };
    // The service resolves and applies the key; the transport only relays it.
    let Some(done) = session.switch_context(js_string(context_key)).await else { return not_found() };
    let result = match done {
        Some(handle) => handle.await.unwrap_or_else(|e| Err(ServiceError::Other(e.to_string()))),
        None => Ok(()),
    };
    match result {
        Ok(()) => json_response(200, &json!({"success": true})),
        Err(ServiceError::ContextNotFound(message)) => json_response(400, &json!({"success": false, "error": message})),
        Err(ServiceError::Other(message)) => {
            tracing::error!(target: "Server", "Error updating response service: {message}");
            json_response(500, &json!({"success": false, "error": message}))
        }
    }
}
