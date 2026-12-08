//! `Error::is_retryable` for every variant.

use std::time::Duration;

use claude_messages_stream::{ApiErrorBody, Error, TimeoutKind};
use http::HeaderMap;
use serde_json::{Value, json};

fn body() -> ApiErrorBody {
    ApiErrorBody {
        r#type: "overloaded_error".into(),
        message: "busy".into(),
        raw: json!({}),
    }
}

fn http(retryable: bool) -> Error {
    Error::Http {
        status: 529,
        body: Some(body()),
        raw_body: String::new(),
        headers: HeaderMap::new(),
        request_id: None,
        retry_after: Some(Duration::from_secs(1)),
        retryable,
    }
}

async fn reqwest_error() -> reqwest::Error {
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = l.local_addr().unwrap().port();
    drop(l);
    reqwest::Client::new()
        .get(format!("http://127.0.0.1:{port}"))
        .send()
        .await
        .unwrap_err()
}

#[tokio::test]
async fn is_retryable_table() {
    let decode = serde_json::from_str::<Value>("{").unwrap_err();
    let rows: Vec<(&str, Error, bool)> = vec![
        ("Http retryable", http(true), true),
        ("Http not retryable", http(false), false),
        (
            "Transport retryable",
            Error::Transport {
                source: reqwest_error().await,
                retryable: true,
            },
            true,
        ),
        (
            "Transport not retryable",
            Error::Transport {
                source: reqwest_error().await,
                retryable: false,
            },
            false,
        ),
        (
            "Timeout Connect",
            Error::Timeout(TimeoutKind::Connect),
            true,
        ),
        (
            "Timeout Headers",
            Error::Timeout(TimeoutKind::Headers),
            true,
        ),
        // Idle is retried inside Client::stream before the first byte; the
        // error itself reports false (after the first byte it must be false).
        ("Timeout Idle", Error::Timeout(TimeoutKind::Idle), false),
        (
            "Api",
            Error::Api {
                error: body(),
                raw: String::new(),
            },
            false,
        ),
        (
            "Decode",
            Error::Decode {
                source: decode,
                raw_frame: "{".into(),
            },
            false,
        ),
        ("StreamEnded", Error::StreamEnded, false),
        ("FrameTooLarge", Error::FrameTooLarge, false),
        ("Cancelled", Error::Cancelled, false),
        ("Protocol", Error::Protocol("x".into()), false),
        ("Config", Error::Config("x".into()), false),
    ];
    for (name, err, want) in rows {
        assert_eq!(err.is_retryable(), want, "{name}");
    }
}

#[test]
fn api_error_kind_helper() {
    assert_eq!(body().kind(), "overloaded_error");
}
