//! Cancellation: dropping the stream (or the connect future) closes the connection
//! promptly. HTTP/1.1 over real sockets, observed from the server side.

mod support;

use std::time::Duration;

use futures_util::StreamExt;
use responses_stream::{Client, EventKind, Request, RetryConfig};
use support::*;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::oneshot;
use tokio::time::timeout;

fn req() -> Request {
    Request::new("gpt-fake").input(vec![serde_json::json!({"role": "user", "content": "hi"})])
}

/// A server that sends one delta then keeps the response open, and reports when the
/// client side of the socket goes away (read returns 0 or an error).
async fn watching_server() -> (String, oneshot::Receiver<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let (tx, rx) = oneshot::channel();
    tokio::spawn(async move {
        let (mut sock, _) = listener.accept().await.unwrap();
        let mut buf = vec![0u8; 8192];
        let mut seen = Vec::new();
        // Read the whole request (headers + small body).
        while !seen.windows(4).any(|w| w == b"\r\n\r\n") {
            let n = sock.read(&mut buf).await.unwrap();
            seen.extend_from_slice(&buf[..n]);
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
        let head = "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\n\r\n";
        sock.write_all(head.as_bytes()).await.unwrap();
        sock.write_all(delta_frame("a").as_bytes()).await.unwrap();
        loop {
            match sock.read(&mut buf).await {
                Ok(0) | Err(_) => break,
                Ok(_) => {}
            }
            // Keep writing so a closed peer shows up as a write error as well.
            if sock.write_all(b": keep-alive\n\n").await.is_err() {
                break;
            }
        }
        let _ = tx.send(());
    });
    (base, rx)
}

#[tokio::test]
async fn dropping_the_stream_closes_the_connection() {
    let (base, closed) = watching_server().await;
    let c = Client::builder()
        .base_url(base)
        .api_key("sk-test-FAKE")
        .build()
        .unwrap();
    let mut stream = c.stream(req()).await.unwrap();
    assert!(matches!(
        stream.next().await.unwrap().unwrap().kind(),
        EventKind::OutputTextDelta { .. }
    ));
    drop(stream);
    timeout(Duration::from_millis(500), closed)
        .await
        .expect("server did not see the connection close within 500 ms")
        .unwrap();
}

#[tokio::test]
async fn cancel_closes_the_connection_like_drop() {
    let (base, closed) = watching_server().await;
    let c = Client::builder()
        .base_url(base)
        .api_key("sk-test-FAKE")
        .build()
        .unwrap();
    let mut stream = c.stream(req()).await.unwrap();
    stream.next().await.unwrap().unwrap();
    stream.cancel();
    timeout(Duration::from_millis(500), closed)
        .await
        .expect("server did not see the connection close within 500 ms")
        .unwrap();
}

#[tokio::test]
async fn dropping_the_raw_stream_closes_the_connection() {
    let (base, closed) = watching_server().await;
    let c = Client::builder()
        .base_url(base)
        .api_key("sk-test-FAKE")
        .build()
        .unwrap();
    let mut stream = c.stream_raw(req()).await.unwrap();
    stream.next().await.unwrap().unwrap();
    stream.cancel();
    timeout(Duration::from_millis(500), closed)
        .await
        .expect("server did not see the connection close within 500 ms")
        .unwrap();
}

#[tokio::test]
async fn dropping_the_connect_future_during_backoff_cancels_the_retry() {
    let mock = always(|| error_response(503, &[("retry-after-ms", "300")], "{}")).await;
    let c = Client::builder()
        .base_url(mock.base())
        .api_key("sk-test-FAKE")
        .retry(RetryConfig::default().max_retries(3))
        .build()
        .unwrap();
    // The first attempt fails fast, then the client sleeps 300 ms; give up at 150 ms.
    let r = timeout(Duration::from_millis(150), c.stream(req())).await;
    assert!(r.is_err(), "still backing off, so the future is pending");
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(mock.count(), 1, "no retry after the future was dropped");
}

#[tokio::test]
async fn dropping_before_the_first_poll_sends_nothing() {
    let mock = always(ok_script).await;
    let c = Client::builder()
        .base_url(mock.base())
        .api_key("sk-test-FAKE")
        .build()
        .unwrap();
    drop(c.stream(req()));
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(mock.count(), 0);
}
