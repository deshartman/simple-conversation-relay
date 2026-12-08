//! Parity hooks: `on_request`, `on_raw_frame`, `stream_raw`, `build_request_body`,
//! `ResponseMeta`.

mod support;

use std::sync::{Arc, Mutex};

use futures_util::StreamExt;
use responses_stream::{Client, Error, RawFrame, Request, RequestInfo, RetryConfig};
use support::*;

fn req() -> Request {
    Request::new("gpt-fake").input(vec![serde_json::json!({"role": "user", "content": "hi"})])
}

#[tokio::test]
async fn on_request_sees_every_attempt_with_the_exact_body_and_redacted_auth() {
    let mock = start(|i, _| {
        if i == 0 {
            error_response(503, &[("retry-after-ms", "5")], "{}")
        } else {
            ok_script()
        }
    })
    .await;
    let seen: Arc<Mutex<Vec<RequestInfo>>> = Arc::default();
    let s2 = seen.clone();
    let c = Client::builder()
        .base_url(mock.base())
        .api_key("sk-test-FAKE")
        .retry(RetryConfig::default().max_retries(1))
        .on_request(move |info| s2.lock().unwrap().push(info.clone()))
        .build()
        .unwrap();
    let expected = c.build_request_body(&req()).unwrap();
    let (meta, mut stream) = c.stream_with_meta(req()).await.unwrap();
    while stream.next().await.is_some() {}
    assert_eq!(meta.status, 200);
    assert_eq!(meta.retries, 1);
    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), 2);
    for info in seen.iter() {
        assert_eq!(info.method, reqwest::Method::POST);
        assert_eq!(info.url.path(), "/responses");
        assert_eq!(info.body, expected);
        let dbg = format!("{info:?}");
        assert!(!dbg.contains("sk-test-FAKE"), "{dbg}");
    }
    assert_eq!(mock.request(1).body, expected.to_vec());
}

#[tokio::test]
async fn on_raw_frame_sees_every_frame_before_decoding() {
    let sse = format!(
        "{}data: {{not json\n\n{COMPLETED_FRAME}data: [DONE]\n\n",
        delta_frame("a")
    );
    let body = sse.clone();
    let mock = always(move || vec![sse_head(), write(&body)]).await;
    let frames: Arc<Mutex<Vec<RawFrame>>> = Arc::default();
    let f2 = frames.clone();
    let c = Client::builder()
        .base_url(mock.base())
        .api_key("sk-test-FAKE")
        .on_raw_frame(move |f| f2.lock().unwrap().push(f.clone()))
        .build()
        .unwrap();
    let mut stream = c.stream(req()).await.unwrap();
    let mut decode_errors = 0;
    while let Some(item) = stream.next().await {
        if matches!(item, Err(Error::Decode { .. })) {
            decode_errors += 1;
        }
    }
    assert_eq!(decode_errors, 1);
    let frames = frames.lock().unwrap();
    let data: Vec<&str> = frames.iter().map(|f| f.data.as_str()).collect();
    assert_eq!(data.len(), 4, "{data:?}");
    assert_eq!(data[1], "{not json");
    assert_eq!(data[3], "[DONE]");
    assert_eq!(
        frames[0].event.as_deref(),
        Some("response.output_text.delta")
    );
}

#[tokio::test]
async fn stream_raw_yields_undecoded_frames_and_no_terminal_rules() {
    let failed =
        "data: {\"type\":\"response.failed\",\"response\":{\"error\":{\"message\":\"x\"}}}\n\n";
    let sse = format!("{}{failed}data: [DONE]\n\n", delta_frame("a"));
    let mock = always(move || vec![sse_head(), write(&sse)]).await;
    let seen: Arc<Mutex<usize>> = Arc::default();
    let s2 = seen.clone();
    let c = Client::builder()
        .base_url(mock.base())
        .api_key("sk-test-FAKE")
        .on_raw_frame(move |_| *s2.lock().unwrap() += 1)
        .build()
        .unwrap();
    let (meta, stream) = c.stream_raw_with_meta(req()).await.unwrap();
    assert_eq!(meta.status, 200);
    let items: Vec<_> = stream.collect().await;
    assert!(items.iter().all(Result::is_ok), "{items:?}");
    let data: Vec<String> = items.into_iter().map(|r| r.unwrap().data).collect();
    assert_eq!(data.len(), 3);
    assert!(data[1].contains("response.failed"));
    assert_eq!(data[2], "[DONE]");
    assert_eq!(*seen.lock().unwrap(), 3, "hook fires for raw streams too");
}

#[tokio::test]
async fn stream_raw_and_stream_agree_on_frames() {
    let mock = always(ok_script).await;
    let c = Client::builder()
        .base_url(mock.base())
        .api_key("sk-test-FAKE")
        .build()
        .unwrap();
    let raw: Vec<String> = c
        .stream_raw(req())
        .await
        .unwrap()
        .map(|r| r.unwrap().data)
        .collect()
        .await;
    let events: Vec<String> = c
        .stream(req())
        .await
        .unwrap()
        .map(|r| r.unwrap().raw_frame().to_owned())
        .collect()
        .await;
    assert_eq!(raw, events);
}
