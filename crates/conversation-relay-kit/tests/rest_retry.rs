//! Retry semantics: 429 only, bounded, jittered; one attempt by default.
use std::sync::{Arc, Mutex};
use std::time::Duration;

use conversation_relay_kit::rest::{Client, ClientConfig, CreateCall, Credentials, RetryPolicy};
use serde_json::json;
use wiremock::matchers::method;
use wiremock::{Mock, MockServer, ResponseTemplate};

fn creds() -> Credentials {
    Credentials::auth_token("AC00000000000000000000000000000000", "test_auth_token")
}

fn too_many() -> ResponseTemplate {
    ResponseTemplate::new(429).set_body_json(json!({"code": 20429, "message": "Too Many Requests"}))
}

fn created() -> ResponseTemplate {
    ResponseTemplate::new(201).set_body_json(json!({"sid": "CA1", "status": "queued"}))
}

/// A policy whose sleeper records the requested delays and returns at once.
fn recording(policy: RetryPolicy) -> (RetryPolicy, Arc<Mutex<Vec<Duration>>>) {
    let log = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&log);
    let policy = policy.with_sleeper(move |d| {
        sink.lock().unwrap().push(d);
        async {}
    });
    (policy, log)
}

fn client(server: &MockServer, policy: RetryPolicy) -> Client {
    Client::new(
        ClientConfig::new(creds())
            .base_url(server.uri())
            .retry(policy),
    )
    .unwrap()
}

async fn create(c: &Client) -> Result<(), conversation_relay_kit::rest::Error> {
    c.calls()
        .create(CreateCall::new("+1", "+2").url("https://h/v"))
        .await
        .map(|_| ())
}

async fn count(server: &MockServer) -> usize {
    server.received_requests().await.unwrap().len()
}

#[tokio::test]
async fn none_is_exactly_one_attempt() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(too_many())
        .mount(&server)
        .await;
    let (policy, log) = recording(RetryPolicy::none());
    assert!(
        create(&client(&server, policy))
            .await
            .unwrap_err()
            .is_rate_limited()
    );
    assert_eq!(count(&server).await, 1);
    assert!(log.lock().unwrap().is_empty());
}

#[tokio::test]
async fn twilio_node_retries_429_three_times_then_succeeds() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(too_many())
        .up_to_n_times(3)
        .with_priority(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .respond_with(created())
        .with_priority(2)
        .mount(&server)
        .await;
    let (policy, log) = recording(RetryPolicy::twilio_node().with_random(|| 0.5));
    create(&client(&server, policy)).await.unwrap();
    assert_eq!(count(&server).await, 4);
    // floor(min(3000, 100 * 2^n) * 0.5) for n = 1, 2, 3
    assert_eq!(
        *log.lock().unwrap(),
        [100, 200, 400].map(Duration::from_millis)
    );
}

#[tokio::test]
async fn persistent_429_stops_after_four_requests_with_the_error() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(too_many())
        .mount(&server)
        .await;
    let (policy, log) = recording(RetryPolicy::twilio_node());
    let err = create(&client(&server, policy)).await.unwrap_err();
    assert!(err.is_rate_limited());
    assert_eq!(count(&server).await, 4);
    assert_eq!(log.lock().unwrap().len(), 3);
}

#[tokio::test]
async fn server_errors_are_not_retried() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(500).set_body_string("boom"))
        .mount(&server)
        .await;
    let (policy, log) = recording(RetryPolicy::twilio_node());
    assert!(create(&client(&server, policy)).await.is_err());
    assert_eq!(count(&server).await, 1);
    assert!(log.lock().unwrap().is_empty());
}

#[tokio::test]
async fn retry_after_is_ignored_unless_honoured() {
    for (honor, expected) in [
        (false, Duration::from_millis(100)),
        (true, Duration::from_secs(2)),
    ] {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(too_many().insert_header("Retry-After", "2"))
            .up_to_n_times(1)
            .with_priority(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .respond_with(created())
            .with_priority(2)
            .mount(&server)
            .await;
        let (policy, log) = recording(
            RetryPolicy::twilio_node()
                .with_random(|| 0.5)
                .honor_retry_after(honor),
        );
        create(&client(&server, policy)).await.unwrap();
        assert_eq!(*log.lock().unwrap(), [expected], "honor = {honor}");
    }
}

#[tokio::test]
async fn max_retries_zero_means_one_attempt() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(too_many())
        .mount(&server)
        .await;
    let (policy, _) = recording(RetryPolicy::twilio_node().max_retries(0));
    assert!(create(&client(&server, policy)).await.is_err());
    assert_eq!(count(&server).await, 1);
}

#[tokio::test]
async fn connect_errors_retry_only_when_asked() {
    // A port nothing listens on: bind to 0, note the port, drop the listener.
    let port = {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        l.local_addr().unwrap().port()
    };
    let base = format!("http://127.0.0.1:{port}");
    for (opt_in, attempts) in [(false, 1usize), (true, 3)] {
        let (policy, log) = recording(
            RetryPolicy::none()
                .max_retries(2)
                .retry_on_connect_error(opt_in),
        );
        let c = Client::new(ClientConfig::new(creds()).base_url(&base).retry(policy)).unwrap();
        assert!(create(&c).await.is_err());
        assert_eq!(log.lock().unwrap().len() + 1, attempts, "opt_in = {opt_in}");
    }
}

/// The default sleeper is tokio's: on paused time it waits exactly the requested delay, and the
/// jitter bounds hold for every retry.
#[tokio::test(start_paused = true)]
async fn default_sleeper_uses_the_tokio_clock() {
    let policy = RetryPolicy::twilio_node().with_random(|| 0.999_999);
    let mut total = Duration::ZERO;
    let start = tokio::time::Instant::now();
    for retry in 1..=3 {
        let delay = policy.delay_for(retry, None);
        assert!(delay < Duration::from_millis(100 << retry));
        policy.sleep(delay).await;
        total += delay;
        assert_eq!(start.elapsed(), total);
    }
    assert_eq!(total, Duration::from_millis(199 + 399 + 799));
}
