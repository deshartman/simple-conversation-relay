//! The "no-LLM" response service whose brain is an existing chatbot reachable over HTTP (`HttpBotService` and
//! `HttpBotResponseService` in Node).
//!
//! On each caller utterance it POSTs `{"sessionId": "<callSid>", "text": "<what the caller said>"}` and speaks the text
//! that comes back as one `last` token (`{"text": "..."}` as JSON, or a `text/plain` body). The bot owns its prompt, tools
//! and conversation state, so no tools run and the bot cannot end the call or send digits.
//!
//! Failures (timeout, non-2xx, unusable or oversized body) speak the configured error message and report the error; they
//! never end the call. No retries: a retry doubles dead air. An interrupt aborts the in-flight request and any late
//! reply is dropped. `HttpBotService` is also what the `ask-chatbot` tool uses, so both share one request, timeout and
//! auth path.
use super::{CallEvent, EventDone, OutputSink, Service, ServiceOutput};
use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio_util::sync::CancellationToken;

/// Bot replies are spoken, so anything larger than this is not a reply.
pub const MAX_BODY_BYTES: usize = 64 * 1024;

#[derive(Debug, Clone)]
pub struct HttpBotOptions {
    pub url: String,
    /// Header that carries the credential; `Authorization` when empty.
    pub auth_header_name: Option<String>,
    /// The credential, e.g. `Bearer abc`. No header is sent when absent or empty.
    pub auth_header_value: Option<String>,
    pub timeout_ms: u64,
}

#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum BotError {
    /// The caller cancelled the request (an interrupt, a newer prompt, hang-up).
    #[error("aborted")]
    Aborted,
    #[error("Bot did not reply within {0}ms")]
    Timeout(u64),
    #[error("{0}")]
    Failed(String),
}

// ---- wire format: the only place that knows a field name or body shape -----------------------------------------------

fn build_request(session_id: &str, text: &str) -> String {
    serde_json::json!({"sessionId": session_id, "text": text}).to_string()
}

/// The text to speak; an error on an unusable body.
pub fn parse_reply(body: &str, content_type: Option<&str>) -> Result<String, BotError> {
    let content_type = content_type.unwrap_or("").to_lowercase();
    if content_type.contains("application/json") {
        let parsed: serde_json::Value = serde_json::from_str(body).map_err(|e| BotError::Failed(e.to_string()))?;
        return Ok(match parsed.get("text").and_then(|t| t.as_str()) {
            Some(text) => text.to_string(),
            None => {
                tracing::error!(target: "HttpBotService", "Bot reply has no string 'text' field; speaking nothing");
                String::new()
            }
        });
    }
    if content_type.contains("text/plain") && !body.is_empty() {
        return Ok(body.to_string());
    }
    Err(BotError::Failed(format!("Unusable bot reply (content-type '{}')", content_type)))
}

// ---- transport -----------------------------------------------------------------------------------------------------

pub struct HttpBotService {
    options: HttpBotOptions,
    client: reqwest::Client,
}

impl HttpBotService {
    pub fn new(options: HttpBotOptions) -> Self {
        // Node's `fetch` ignores proxy variables and follows up to 20 redirects (undici); so does this.
        let client =
            reqwest::Client::builder().no_proxy().redirect(reqwest::redirect::Policy::limited(20)).build().expect("an HTTP client");
        Self { options, client }
    }

    fn headers(&self) -> Result<HeaderMap, BotError> {
        let mut headers = HeaderMap::new();
        headers.insert("content-type", HeaderValue::from_static("application/json"));
        headers.insert("accept", HeaderValue::from_static("application/json"));
        if let Some(value) = self.options.auth_header_value.as_deref().filter(|v| !v.is_empty()) {
            let name = self.options.auth_header_name.as_deref().filter(|n| !n.is_empty()).unwrap_or("Authorization");
            let name = HeaderName::from_bytes(name.as_bytes()).map_err(|e| BotError::Failed(e.to_string()))?;
            let value = HeaderValue::from_str(value).map_err(|e| BotError::Failed(e.to_string()))?;
            headers.insert(name, value);
        }
        Ok(headers)
    }

    /// One round trip: the bot's reply text. Fails on timeout, non-2xx, an oversize or unusable body; `cancel` rejects
    /// with `Aborted` and closes the connection.
    pub async fn ask(&self, session_id: &str, text: &str, cancel: &CancellationToken) -> Result<String, BotError> {
        let timeout = Duration::from_millis(self.options.timeout_ms);
        let round_trip = tokio::time::timeout(timeout, self.round_trip(session_id, text));
        tokio::select! {
            biased;
            _ = cancel.cancelled() => Err(BotError::Aborted),
            r = round_trip => r.unwrap_or(Err(BotError::Timeout(self.options.timeout_ms))),
        }
    }

    async fn round_trip(&self, session_id: &str, text: &str) -> Result<String, BotError> {
        let mut res = self
            .client
            .post(&self.options.url)
            .headers(self.headers()?)
            .body(build_request(session_id, text))
            .send()
            .await
            .map_err(|e| BotError::Failed(e.to_string()))?;
        if !res.status().is_success() {
            return Err(BotError::Failed(format!("Bot returned HTTP {}", res.status().as_u16())));
        }
        let content_type = res.headers().get("content-type").and_then(|v| v.to_str().ok()).map(str::to_string);
        // A declared length over the cap is refused without reading the body.
        if res.content_length().is_some_and(|n| n > MAX_BODY_BYTES as u64) {
            return Err(BotError::Failed("Bot reply too large".into()));
        }
        // Read at most the cap (counting bytes, not characters) so an oversized reply is never fully buffered; dropping
        // the response on the way out closes the connection.
        let mut body: Vec<u8> = vec![];
        while let Some(chunk) = res.chunk().await.map_err(|e| BotError::Failed(e.to_string()))? {
            if body.len() + chunk.len() > MAX_BODY_BYTES {
                return Err(BotError::Failed("Bot reply too large".into()));
            }
            body.extend_from_slice(&chunk);
        }
        parse_reply(&String::from_utf8_lossy(&body), content_type.as_deref())
    }
}

// ---- the response service ------------------------------------------------------------------------------------------

pub struct HttpBot(Arc<Inner>);

struct Inner {
    bot: HttpBotService,
    error_message: String,
    /// The bot URL without its query string (it may carry a secret).
    log_url: String,
    sink: Mutex<Option<OutputSink>>,
    state: Mutex<State>,
}

struct State {
    /// The callSid once `setup` arrives; `/conversation` has no setup, so it starts with a unique id.
    session_id: String,
    generation: u64,
    in_flight: Option<CancellationToken>,
}

impl HttpBot {
    pub fn new(options: HttpBotOptions, error_message: String) -> Self {
        let log_url = options.url.split('?').next().unwrap_or("").to_string();
        Self(Arc::new(Inner {
            bot: HttpBotService::new(options),
            error_message,
            log_url,
            sink: Mutex::new(None),
            state: Mutex::new(State { session_id: crate::js::random_uuid(), generation: 0, in_flight: None }),
        }))
    }
}

impl Inner {
    fn emit(&self, output: ServiceOutput) {
        if let Some(sink) = self.sink.lock().unwrap().as_ref() {
            sink(output);
        }
    }

    /// Abort the in-flight request and make any late reply stale.
    fn cancel(&self) {
        let mut st = self.state.lock().unwrap();
        st.generation += 1;
        if let Some(token) = st.in_flight.take() {
            token.cancel();
        }
    }
}

impl Service for HttpBot {
    fn create_response_handler(&self, sink: OutputSink) {
        *self.0.sink.lock().unwrap() = Some(sink);
    }

    fn handle_event(&self, event: CallEvent) -> Option<EventDone> {
        let inner = &self.0;
        match event {
            CallEvent::Setup { setup, .. } => {
                let mut st = inner.state.lock().unwrap();
                if let Some(sid) = setup.get("callSid").and_then(|v| v.as_str()).filter(|s| !s.is_empty()) {
                    st.session_id = sid.to_string();
                }
                tracing::info!(target: "HttpBot", "Session {} -> {}", st.session_id, inner.log_url);
                None
            }
            CallEvent::Prompt { text, .. } => {
                // A newer prompt supersedes an older one: bump first so the older request sees it is stale.
                inner.cancel();
                let token = CancellationToken::new();
                let (generation, session_id) = {
                    let mut st = inner.state.lock().unwrap();
                    st.in_flight = Some(token.clone());
                    (st.generation, st.session_id.clone())
                };
                let inner = inner.clone();
                Some(tokio::spawn(async move {
                    let reply = inner.bot.ask(&session_id, &text, &token).await;
                    // Interrupted, superseded or cleaned up: nothing to say. The check and the emit are one step, so a
                    // cancel cannot slip in between.
                    let mut st = inner.state.lock().unwrap();
                    if generation != st.generation {
                        return Ok(());
                    }
                    st.in_flight = None;
                    match reply {
                        Ok(token) => inner.emit(ServiceOutput::Content { token, last: true }),
                        Err(error) => {
                            tracing::error!(target: "HttpBot", "{}: {error}", inner.log_url);
                            inner.emit(ServiceOutput::Content { token: inner.error_message.clone(), last: true });
                            inner.emit(ServiceOutput::Error(error.to_string()));
                        }
                    }
                    Ok(())
                }))
            }
            CallEvent::Interrupt { heard } => {
                tracing::info!(target: "HttpBot", "Interrupted (heard: {})", serde_json::Value::String(heard.unwrap_or_default()));
                inner.cancel();
                None
            }
            other => {
                let name = match other {
                    CallEvent::Dtmf { .. } => "dtmf",
                    CallEvent::Status(_) => "status",
                    _ => "context",
                };
                tracing::info!(target: "HttpBot", "Ignoring '{name}' event");
                None
            }
        }
    }

    fn cleanup(&self) {
        self.0.cancel();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::{TcpListener, TcpStream};

    const LIMIT: usize = MAX_BODY_BYTES;

    // ---- a bot on a loopback port, speaking just enough HTTP/1.1 -------------------------------------------------

    #[derive(Clone)]
    enum Behave {
        Reply {
            status: u16,
            content_type: Option<&'static str>,
            body: Vec<u8>,
        },
        /// Headers promise `declared` bytes of `text/plain`, then nothing comes.
        DeclareOnly {
            declared: usize,
        },
        /// Never answers.
        Hang,
        /// An unbounded `text/plain` stream in 16 KiB chunks.
        Endless,
    }

    struct Fake {
        url: String,
        hits: Arc<AtomicUsize>,
        /// Set when the client closes its end (an abort, or a body it stopped reading).
        client_gone: Arc<AtomicBool>,
        requests: Arc<Mutex<Vec<String>>>,
    }

    fn reply(status: u16, content_type: &'static str, body: impl Into<Vec<u8>>) -> Behave {
        Behave::Reply { status, content_type: Some(content_type), body: body.into() }
    }

    async fn read_request(sock: &mut TcpStream) -> Option<String> {
        let mut buf = vec![];
        let mut chunk = [0u8; 4096];
        loop {
            if let Some(end) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                let head = String::from_utf8_lossy(&buf[..end]).to_string();
                let length = head
                    .lines()
                    .find_map(|l| l.to_lowercase().strip_prefix("content-length:").map(|v| v.trim().parse::<usize>().unwrap_or(0)))
                    .unwrap_or(0);
                while buf.len() < end + 4 + length {
                    let n = sock.read(&mut chunk).await.ok()?;
                    if n == 0 {
                        return None;
                    }
                    buf.extend_from_slice(&chunk[..n]);
                }
                return Some(String::from_utf8_lossy(&buf).to_string());
            }
            let n = sock.read(&mut chunk).await.ok()?;
            if n == 0 {
                return None;
            }
            buf.extend_from_slice(&chunk[..n]);
        }
    }

    async fn fake(behaviours: Vec<Behave>) -> Fake {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/chat?secret=1", listener.local_addr().unwrap());
        let (hits, client_gone, requests) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicBool::new(false)), Arc::new(Mutex::new(vec![])));
        let (h, g, r) = (hits.clone(), client_gone.clone(), requests.clone());
        tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else { return };
                let n = h.fetch_add(1, Ordering::SeqCst);
                let behave = behaviours.get(n).or(behaviours.last()).cloned().unwrap();
                let (g, r) = (g.clone(), r.clone());
                tokio::spawn(async move {
                    let Some(request) = read_request(&mut sock).await else { return };
                    r.lock().unwrap().push(request);
                    match behave {
                        Behave::Reply { status, content_type, body } => {
                            let mut head = format!("HTTP/1.1 {status} X\r\nContent-Length: {}\r\nConnection: close\r\n", body.len());
                            if let Some(t) = content_type {
                                head.push_str(&format!("Content-Type: {t}\r\n"));
                            }
                            let _ = sock.write_all(format!("{head}\r\n").as_bytes()).await;
                            let _ = sock.write_all(&body).await;
                        }
                        Behave::DeclareOnly { declared } => {
                            let head = format!("HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: {declared}\r\n\r\n");
                            let _ = sock.write_all(head.as_bytes()).await;
                            let _ = sock.read(&mut [0u8; 16]).await;
                            g.store(true, Ordering::SeqCst);
                        }
                        Behave::Hang => {
                            let _ = sock.read(&mut [0u8; 16]).await;
                            g.store(true, Ordering::SeqCst);
                        }
                        Behave::Endless => {
                            let _ =
                                sock.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nTransfer-Encoding: chunked\r\n\r\n").await;
                            let chunk = format!("4000\r\n{}\r\n", "x".repeat(16 * 1024));
                            while sock.write_all(chunk.as_bytes()).await.is_ok() {
                                tokio::task::yield_now().await;
                            }
                            g.store(true, Ordering::SeqCst);
                        }
                    }
                });
            }
        });
        Fake { url, hits, client_gone, requests }
    }

    impl Fake {
        fn request(&self, n: usize) -> String {
            self.requests.lock().unwrap()[n].clone()
        }
        fn header(&self, n: usize, name: &str) -> Option<String> {
            let prefix = format!("{name}:");
            self.request(n).lines().find(|l| l.to_lowercase().starts_with(&prefix)).map(|l| l[prefix.len()..].trim().to_string())
        }
        async fn client_left(&self) {
            for _ in 0..200 {
                if self.client_gone.load(Ordering::SeqCst) {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            panic!("the client never closed its connection");
        }
    }

    fn options(url: &str) -> HttpBotOptions {
        HttpBotOptions { url: url.into(), auth_header_name: None, auth_header_value: None, timeout_ms: 1000 }
    }

    async fn ask_once(behave: Behave) -> Result<String, BotError> {
        let fake = fake(vec![behave]).await;
        HttpBotService::new(options(&fake.url)).ask("CA1", "hi", &CancellationToken::new()).await
    }

    // ---- ported: HttpBotService.test.ts, wire format --------------------------------------------------------------

    #[test]
    fn build_request_sends_session_id_and_text_as_json() {
        let body: serde_json::Value = serde_json::from_str(&build_request("CA123", "hello")).unwrap();
        assert_eq!(body, serde_json::json!({"sessionId": "CA123", "text": "hello"}));
    }

    #[test]
    fn parse_reply_accepts_json_and_plain_text() {
        for (name, body, ctype, expected) in [
            ("json text", r#"{"text":"hi"}"#, "application/json", "hi"),
            ("json with charset and extra fields", r#"{"text":"hi","x":1}"#, "application/json; charset=utf-8", "hi"),
            ("json empty text", r#"{"text":""}"#, "application/json", ""),
            ("json without text", r#"{"foo":"bar"}"#, "application/json", ""),
            ("json non-string text", r#"{"text":5}"#, "application/json", ""),
            ("json array", "[1,2]", "application/json", ""),
            ("json null", "null", "application/json", ""),
            ("plain text", "hello there", "text/plain", "hello there"),
            ("plain text with charset", "hello", "text/plain; charset=utf-8", "hello"),
            ("upper-case type", "hello", "TEXT/PLAIN", "hello"),
        ] {
            assert_eq!(parse_reply(body, Some(ctype)).unwrap(), expected, "{name}");
        }
    }

    #[test]
    fn parse_reply_throws_on_an_unusable_body() {
        for (name, body, ctype) in [
            ("malformed json", "{nope", Some("application/json")),
            ("empty plain text", "", Some("text/plain")),
            ("html", "<html/>", Some("text/html")),
            ("no content-type", "hi", None),
        ] {
            assert!(parse_reply(body, ctype).is_err(), "{name}");
        }
    }

    // ---- ported: HttpBotService.test.ts, reply size limit ---------------------------------------------------------

    #[tokio::test]
    async fn accepts_a_body_of_exactly_the_limit() {
        assert_eq!(ask_once(reply(200, "text/plain", "x".repeat(LIMIT))).await.unwrap().len(), LIMIT);
    }

    #[tokio::test]
    async fn rejects_a_body_one_byte_over_the_limit() {
        let err = ask_once(reply(200, "text/plain", "x".repeat(LIMIT + 1))).await.unwrap_err();
        assert_eq!(err, BotError::Failed("Bot reply too large".into()));
    }

    #[tokio::test]
    async fn measures_bytes_not_characters() {
        // 32769 characters, 65538 bytes
        let body = "\u{e9}".repeat(LIMIT / 2 + 1);
        let err = ask_once(reply(200, "text/plain", body)).await.unwrap_err();
        assert_eq!(err, BotError::Failed("Bot reply too large".into()));
    }

    #[tokio::test]
    async fn rejects_early_on_a_too_large_content_length_without_reading_the_body() {
        // The server promises LIMIT + 1 bytes and sends none: reading would end in the 1 s timeout, not this error.
        let err = ask_once(Behave::DeclareOnly { declared: LIMIT + 1 }).await.unwrap_err();
        assert_eq!(err, BotError::Failed("Bot reply too large".into()));
    }

    #[tokio::test]
    async fn stops_reading_an_unbounded_stream_once_the_limit_is_passed() {
        let fake = fake(vec![Behave::Endless]).await;
        let err = HttpBotService::new(options(&fake.url)).ask("CA1", "hi", &CancellationToken::new()).await.unwrap_err();
        assert_eq!(err, BotError::Failed("Bot reply too large".into()));
        fake.client_left().await;
    }

    // ---- ported: HttpBotResponseService.test.ts -------------------------------------------------------------------

    #[derive(Default)]
    struct Heard {
        content: Mutex<Vec<(String, bool)>>,
        errors: Mutex<Vec<String>>,
    }

    impl Heard {
        fn content(&self) -> Vec<(String, bool)> {
            self.content.lock().unwrap().clone()
        }
        fn errors(&self) -> Vec<String> {
            self.errors.lock().unwrap().clone()
        }
    }

    fn make(url: &str, tweak: impl FnOnce(&mut HttpBotOptions)) -> (HttpBot, Arc<Heard>) {
        let mut o = options(url);
        tweak(&mut o);
        let bot = HttpBot::new(o, "Sorry.".into());
        let heard = Arc::new(Heard::default());
        let h = heard.clone();
        bot.create_response_handler(Arc::new(move |out| match out {
            ServiceOutput::Content { token, last } => h.content.lock().unwrap().push((token, last)),
            ServiceOutput::Error(e) => h.errors.lock().unwrap().push(e),
            _ => unreachable!("the HTTP bot runs no tools"),
        }));
        (bot, heard)
    }

    async fn prompt(bot: &HttpBot, text: &str) {
        if let Some(done) = bot.handle_event(CallEvent::Prompt { text: text.into(), lang: None }) {
            done.await.unwrap().unwrap();
        }
    }

    fn setup(call_sid: &str) -> CallEvent {
        CallEvent::Setup { setup: serde_json::json!({"callSid": call_sid}), parameters: serde_json::json!({}) }
    }

    #[tokio::test]
    async fn posts_session_id_and_text_and_speaks_the_reply_as_one_last_token() {
        let fake = fake(vec![reply(200, "application/json", r#"{"text":"Your balance is 42."}"#)]).await;
        let (bot, heard) = make(&fake.url, |_| {});
        bot.handle_event(setup("CA123"));
        prompt(&bot, "balance?").await;

        assert_eq!(fake.hits.load(Ordering::SeqCst), 1);
        let request = fake.request(0);
        assert!(request.starts_with("POST /chat?secret=1 HTTP/1.1"), "{request}");
        assert_eq!(fake.header(0, "content-type").as_deref(), Some("application/json"));
        let body: serde_json::Value = serde_json::from_str(request.split("\r\n\r\n").nth(1).unwrap()).unwrap();
        assert_eq!(body, serde_json::json!({"sessionId": "CA123", "text": "balance?"}));
        assert_eq!(heard.content(), [("Your balance is 42.".to_string(), true)]);
        assert!(heard.errors().is_empty());
    }

    #[tokio::test]
    async fn speaks_a_plain_text_reply_verbatim() {
        let fake = fake(vec![reply(200, "text/plain", "plain reply")]).await;
        let (bot, heard) = make(&fake.url, |_| {});
        prompt(&bot, "hi").await;
        assert_eq!(heard.content(), [("plain reply".to_string(), true)]);
    }

    #[tokio::test]
    async fn still_sends_last_true_for_an_empty_reply() {
        let fake = fake(vec![reply(200, "application/json", r#"{"text":""}"#)]).await;
        let (bot, heard) = make(&fake.url, |_| {});
        prompt(&bot, "hi").await;
        assert_eq!(heard.content(), [(String::new(), true)]);
        assert!(heard.errors().is_empty());
    }

    #[tokio::test]
    async fn sends_a_configured_auth_header_and_none_otherwise() {
        let ok = || reply(200, "application/json", r#"{"text":"ok"}"#);
        let fake = fake(vec![ok(), ok(), ok()]).await;
        for tweak in [
            (|o: &mut HttpBotOptions| {
                o.auth_header_name = Some("X-Api-Key".into());
                o.auth_header_value = Some("abc".into());
            }) as fn(&mut HttpBotOptions),
            |o| o.auth_header_value = Some("Bearer t".into()),
            |_| {},
        ] {
            let (bot, _) = make(&fake.url, tweak);
            prompt(&bot, "hi").await;
        }
        assert_eq!(fake.header(0, "x-api-key").as_deref(), Some("abc"));
        assert_eq!(fake.header(0, "authorization"), None);
        assert_eq!(fake.header(1, "authorization").as_deref(), Some("Bearer t"));
        assert_eq!(fake.header(2, "authorization"), None);
    }

    #[test]
    fn the_logged_url_never_carries_the_query_string() {
        let bot = HttpBot::new(options("http://bot.test/chat?secret=1"), "Sorry.".into());
        assert_eq!(bot.0.log_url, "http://bot.test/chat");
    }

    #[tokio::test]
    async fn setup_dtmf_status_and_context_make_no_request_and_speak_nothing() {
        let fake = fake(vec![Behave::Hang]).await;
        let (bot, heard) = make(&fake.url, |_| {});
        for event in [
            setup("CA1"),
            CallEvent::Dtmf { digit: "1".into() },
            CallEvent::Status(serde_json::json!({})),
            CallEvent::Context { key: "other".into() },
        ] {
            assert!(bot.handle_event(event).is_none());
        }
        assert_eq!(fake.hits.load(Ordering::SeqCst), 0);
        assert!(heard.content().is_empty() && heard.errors().is_empty());
    }

    #[tokio::test]
    async fn times_out_speaks_the_fallback_once_and_reports_the_error() {
        let fake = fake(vec![Behave::Hang]).await;
        let (bot, heard) = make(&fake.url, |o| o.timeout_ms = 150);
        prompt(&bot, "slow").await;
        assert_eq!(heard.content(), [("Sorry.".to_string(), true)]);
        assert_eq!(heard.errors().len(), 1);
        assert!(heard.errors()[0].contains("150ms"), "{:?}", heard.errors());
        fake.client_left().await;
    }

    #[tokio::test]
    async fn failures_speak_the_fallback_and_report_the_error_without_throwing() {
        for (name, behave) in [
            ("non-2xx", reply(503, "text/plain", "boom")),
            ("malformed JSON", reply(200, "application/json", "{nope")),
            ("unusable content-type", reply(200, "text/html", "<html/>")),
            ("oversized body", reply(200, "text/plain", "x".repeat(LIMIT + 1))),
        ] {
            let fake = fake(vec![behave]).await;
            let (bot, heard) = make(&fake.url, |_| {});
            prompt(&bot, "hi").await;
            assert_eq!(heard.content(), [("Sorry.".to_string(), true)], "{name}");
            assert_eq!(heard.errors().len(), 1, "{name}");
        }
    }

    #[tokio::test]
    async fn a_network_error_speaks_the_fallback() {
        // Port 9 (discard) is closed on a loopback.
        let (bot, heard) = make("http://127.0.0.1:9/chat", |_| {});
        prompt(&bot, "hi").await;
        assert_eq!(heard.content(), [("Sorry.".to_string(), true)]);
        assert_eq!(heard.errors().len(), 1);
    }

    #[tokio::test]
    async fn interrupt_aborts_the_request_and_emits_nothing() {
        let fake = fake(vec![Behave::Hang]).await;
        let (bot, heard) = make(&fake.url, |_| {});
        let done = bot.handle_event(CallEvent::Prompt { text: "slow".into(), lang: None }).unwrap();
        while fake.hits.load(Ordering::SeqCst) == 0 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        bot.handle_event(CallEvent::Interrupt { heard: Some("par".into()) });
        done.await.unwrap().unwrap();
        fake.client_left().await;
        assert!(heard.content().is_empty() && heard.errors().is_empty());
    }

    #[tokio::test]
    async fn only_speaks_the_newer_of_two_overlapping_prompts() {
        let fake = fake(vec![Behave::Hang, reply(200, "application/json", r#"{"text":"answer two"}"#)]).await;
        let (bot, heard) = make(&fake.url, |_| {});
        let first = bot.handle_event(CallEvent::Prompt { text: "one".into(), lang: None }).unwrap();
        while fake.hits.load(Ordering::SeqCst) == 0 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let second = bot.handle_event(CallEvent::Prompt { text: "two".into(), lang: None }).unwrap();
        first.await.unwrap().unwrap();
        second.await.unwrap().unwrap();
        assert_eq!(heard.content(), [("answer two".to_string(), true)]);
        assert!(heard.errors().is_empty());
        fake.client_left().await;
    }

    #[tokio::test]
    async fn cleanup_aborts_the_in_flight_request_and_drops_its_reply() {
        let fake = fake(vec![Behave::Hang]).await;
        let (bot, heard) = make(&fake.url, |_| {});
        let done = bot.handle_event(CallEvent::Prompt { text: "hi".into(), lang: None }).unwrap();
        while fake.hits.load(Ordering::SeqCst) == 0 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        bot.cleanup();
        done.await.unwrap().unwrap();
        fake.client_left().await;
        assert!(heard.content().is_empty() && heard.errors().is_empty());
    }

    #[tokio::test]
    async fn a_session_without_setup_has_its_own_unique_id() {
        let fake = fake(vec![reply(200, "text/plain", "ok")]).await;
        let (bot, _) = make(&fake.url, |_| {});
        prompt(&bot, "hi").await;
        let body: serde_json::Value = serde_json::from_str(fake.request(0).split("\r\n\r\n").nth(1).unwrap()).unwrap();
        assert_eq!(body["sessionId"].as_str().unwrap().len(), 36);
    }
}
