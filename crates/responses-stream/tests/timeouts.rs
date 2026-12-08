//! Phase 3 timeouts against real sockets. These run in real time with small timeouts
//! and only assert outcomes that cannot flip (a server that never answers, a stall
//! that never ends). Precise virtual-time behaviour (steady stream vs idle timeout,
//! header timeout not bounding the body, exact durations) is covered on the paused
//! clock in `src/client_tests.rs`.

mod support;

use std::time::Duration;

use futures_util::StreamExt;
use responses_stream::{Client, Error, EventKind, Request, RetryConfig, TimeoutKind};
use support::*;

const SHORT: Duration = Duration::from_millis(250);

fn req() -> Request {
    Request::new("gpt-fake").input(vec![serde_json::json!({"role": "user", "content": "hi"})])
}

fn builder(mock: &Mock) -> responses_stream::ClientBuilder {
    Client::builder()
        .base_url(mock.base())
        .api_key("sk-fake-key")
        .retry(RetryConfig::disabled())
}

#[tokio::test]
async fn header_timeout_fires_when_the_server_never_answers() {
    let mock = always(|| vec![Step::Hang]).await;
    let c = builder(&mock)
        .response_headers_timeout(SHORT)
        .build()
        .unwrap();
    let err = c.stream(req()).await.unwrap_err();
    assert!(
        matches!(err, Error::Timeout(TimeoutKind::Headers)),
        "{err:?}"
    );
    assert!(err.is_retryable());
    assert_eq!(mock.count(), 1, "the request did reach the server");
}

#[tokio::test]
async fn idle_timeout_fires_when_the_server_stalls_between_chunks() {
    let mock = always(|| vec![sse_head(), write(&delta_frame("a")), Step::Hang]).await;
    let c = builder(&mock).idle_timeout(SHORT).build().unwrap();
    let mut stream = c.stream(req()).await.unwrap();
    assert!(matches!(
        stream.next().await.unwrap().unwrap().kind(),
        EventKind::OutputTextDelta { .. }
    ));
    let err = stream.next().await.unwrap().unwrap_err();
    assert!(matches!(err, Error::Timeout(TimeoutKind::Idle)), "{err:?}");
    assert!(stream.next().await.is_none());
}

#[tokio::test]
async fn idle_timeout_before_the_first_body_byte_with_no_retries() {
    let mock = always(|| vec![sse_head(), Step::Hang]).await;
    let c = builder(&mock).idle_timeout(SHORT).build().unwrap();
    let err = c.stream(req()).await.unwrap_err();
    assert!(matches!(err, Error::Timeout(TimeoutKind::Idle)), "{err:?}");
}

/// A listener whose accept queue is full: further SYNs are dropped, so connecting
/// hangs until the connect timeout.
async fn blackhole() -> (tokio::net::TcpListener, Vec<tokio::task::JoinHandle<()>>) {
    let socket = tokio::net::TcpSocket::new_v4().unwrap();
    socket.bind("127.0.0.1:0".parse().unwrap()).unwrap();
    let listener = socket.listen(1).unwrap();
    let addr = listener.local_addr().unwrap();
    let mut fillers = Vec::new();
    for _ in 0..16 {
        fillers.push(tokio::spawn(async move {
            let _s = tokio::net::TcpStream::connect(addr).await;
            std::future::pending::<()>().await;
        }));
    }
    // Let the fillers occupy the queue before the client connects.
    tokio::time::sleep(Duration::from_millis(200)).await;
    (listener, fillers)
}

#[tokio::test]
async fn connect_timeout_fires_against_a_blackhole_listener() {
    let (listener, fillers) = blackhole().await;
    let addr = listener.local_addr().unwrap();
    let c = Client::builder()
        .base_url(format!("http://{addr}"))
        .connect_timeout(SHORT)
        .response_headers_timeout(Duration::from_secs(60))
        .retry(RetryConfig::disabled())
        .build()
        .unwrap();
    let err = c.stream(req()).await.unwrap_err();
    assert!(
        matches!(err, Error::Timeout(TimeoutKind::Connect)),
        "{err:?}"
    );
    assert!(err.is_retryable());
    for f in fillers {
        f.abort();
    }
}

#[tokio::test]
async fn connection_refused_is_a_retryable_transport_error() {
    let port = {
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        l.local_addr().unwrap().port()
    };
    let c = Client::builder()
        .base_url(format!("http://127.0.0.1:{port}"))
        .retry(RetryConfig::disabled())
        .build()
        .unwrap();
    let err = c.stream(req()).await.unwrap_err();
    assert!(
        matches!(
            err,
            Error::Transport {
                retryable: true,
                ..
            }
        ),
        "{err:?}"
    );
}
