//! Section 7.5: dropping the stream closes the connection (real time; the
//! condition is event driven, the 5 s is only a failure deadline).

mod common;

use std::sync::atomic::Ordering;
use std::time::Duration;

use claude_messages_stream::{Client, MessagesRequest};
use common::fixture;
use common::mock::{Act, MockServer, chunk, head200};
use futures_util::StreamExt;
use serde_json::json;

fn req() -> MessagesRequest {
    MessagesRequest::new("m", 10, vec![json!({"role":"user","content":"hi"})])
}

async fn server_saw_close(server: &MockServer) {
    tokio::time::timeout(Duration::from_secs(5), async {
        while server.closed.load(Ordering::SeqCst) == 0 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("server did not observe the client closing the connection");
}

fn slow_script() -> Vec<Act> {
    // Several frames, then the server just waits for the client to go away.
    let all = fixture("text_basic.sse");
    let cut = all
        .windows(2)
        .enumerate()
        .filter(|(_, w)| *w == b"\n\n")
        .nth(4)
        .unwrap()
        .0
        + 2;
    vec![head200(), chunk(&all[..cut]), Act::WaitClose]
}

fn client(server: &MockServer) -> Client {
    Client::builder()
        .api_key("k")
        .base_url(server.url())
        .max_retries(0)
        .build()
        .unwrap()
}

#[tokio::test]
async fn dropping_the_stream_after_n_events_closes_the_connection() {
    let server = MockServer::start(vec![slow_script()]).await;
    let mut stream = client(&server).stream(&req()).await.unwrap();
    for _ in 0..3 {
        stream.next().await.unwrap().unwrap();
    }
    assert_eq!(
        server.closed.load(Ordering::SeqCst),
        0,
        "still open while held"
    );
    drop(stream);
    server_saw_close(&server).await;
}

#[tokio::test]
async fn cancel_method_closes_the_connection() {
    let server = MockServer::start(vec![slow_script()]).await;
    let stream = client(&server).stream(&req()).await.unwrap();
    stream.cancel();
    server_saw_close(&server).await;
}

#[tokio::test]
async fn select_on_barge_in_closes_the_connection() {
    let server = MockServer::start(vec![slow_script()]).await;
    let mut stream = client(&server).stream(&req()).await.unwrap();
    let (tx, mut rx) = tokio::sync::oneshot::channel::<()>();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(50)).await;
        let _ = tx.send(());
    });
    let mut seen = 0;
    loop {
        tokio::select! {
            _ = &mut rx => break,
            ev = stream.next() => {
                if ev.is_none() { break }
                seen += 1;
            }
        }
    }
    assert!(seen >= 1);
    drop(stream);
    server_saw_close(&server).await;
}

#[tokio::test]
async fn dropping_after_message_stop_also_leaves_nothing_open() {
    // A finished stream releases the body itself.
    let server = MockServer::start(vec![vec![
        head200(),
        chunk(fixture("text_basic.sse")),
        Act::WaitClose,
    ]])
    .await;
    let mut stream = client(&server).stream(&req()).await.unwrap();
    while let Some(ev) = stream.next().await {
        ev.unwrap();
    }
    assert!(stream.final_message().is_ok());
    server_saw_close(&server).await;
}
