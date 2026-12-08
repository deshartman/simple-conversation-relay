//! Terminal-event rules, via `replay::decode_sse_bytes` (the live stream shares the
//! same pipeline; tests/client_config.rs checks the live side).

use responses_stream::replay::decode_sse_bytes;
use responses_stream::{Error, EventKind};

const COMPLETED: &str = "data: {\"type\":\"response.completed\",\"response\":{\"id\":\"r\"}}\n\n";
const DELTA: &str = "data: {\"type\":\"response.output_text.delta\",\"delta\":\"a\"}\n\n";

#[test]
fn eof_without_terminal_event_is_stream_ended() {
    let r = decode_sse_bytes(DELTA.as_bytes());
    assert_eq!(r.len(), 2);
    assert!(r[0].is_ok());
    assert!(matches!(r[1], Err(Error::StreamEnded)));
}

#[test]
fn completed_ends_cleanly() {
    let r = decode_sse_bytes(format!("{DELTA}{COMPLETED}").as_bytes());
    assert_eq!(r.len(), 2);
    assert!(r.iter().all(Result::is_ok));
}

#[test]
fn trailing_done_after_completed_is_drained_silently() {
    let r = decode_sse_bytes(format!("{DELTA}{COMPLETED}data: [DONE]\n\n").as_bytes());
    assert_eq!(r.len(), 2);
    assert!(r.iter().all(Result::is_ok));
}

#[test]
fn done_without_terminal_event_is_stream_ended_and_nothing_follows() {
    let r = decode_sse_bytes(format!("{DELTA}data: [DONE]\n\n{DELTA}").as_bytes());
    assert_eq!(r.len(), 2);
    assert!(matches!(r[1], Err(Error::StreamEnded)));
}

#[test]
fn incomplete_is_terminal() {
    let sse = "data: {\"type\":\"response.incomplete\",\"response\":{}}\n\n";
    let r = decode_sse_bytes(sse.as_bytes());
    assert_eq!(r.len(), 1);
    assert!(r[0].is_ok());
}

#[test]
fn failed_event_is_followed_by_api_error_and_the_stream_ends() {
    let failed = "data: {\"type\":\"response.failed\",\"response\":{\"status\":\"failed\",\"error\":{\"code\":\"server_error\",\"message\":\"boom\"}}}\n\n";
    let r = decode_sse_bytes(format!("{DELTA}{failed}{DELTA}{COMPLETED}").as_bytes());
    assert_eq!(r.len(), 3);
    assert!(matches!(
        r[1].as_ref().unwrap().kind(),
        EventKind::Failed { .. }
    ));
    let Err(Error::Api { error, raw }) = &r[2] else {
        panic!("expected Api, got {:?}", r[2]);
    };
    assert_eq!(error.code.as_deref(), Some("server_error"));
    assert_eq!(error.message.as_deref(), Some("boom"));
    assert!(raw.contains("response.failed"));
    assert!(!r[2].as_ref().unwrap_err().is_retryable());
}

#[test]
fn error_event_is_followed_by_api_error() {
    let err = "data: {\"type\":\"error\",\"code\":\"rate_limit_exceeded\",\"message\":\"slow down\",\"param\":null}\n\n";
    let r = decode_sse_bytes(err.as_bytes());
    assert_eq!(r.len(), 2);
    assert!(matches!(
        r[0].as_ref().unwrap().kind(),
        EventKind::Error { .. }
    ));
    let Err(Error::Api { error, .. }) = &r[1] else {
        panic!()
    };
    assert_eq!(error.code.as_deref(), Some("rate_limit_exceeded"));
}

#[test]
fn decode_errors_do_not_stop_the_stream() {
    let r = decode_sse_bytes(format!("data: {{nope\n\n{DELTA}{COMPLETED}").as_bytes());
    assert_eq!(r.len(), 3);
    assert!(matches!(r[0], Err(Error::Decode { .. })));
    assert!(r[1].is_ok() && r[2].is_ok());
}

#[test]
fn empty_input_is_stream_ended() {
    let r = decode_sse_bytes(b"");
    assert_eq!(r.len(), 1);
    assert!(matches!(r[0], Err(Error::StreamEnded)));
}

#[test]
fn failed_fixture_yields_api_error_and_ignores_the_trailing_error_frame() {
    // tests/fixtures/failed.sse: created, response.failed, then an `error` frame.
    let r = decode_sse_bytes(include_bytes!("fixtures/failed.sse"));
    assert_eq!(r.len(), 3, "created, failed, Api; nothing after: {r:?}");
    assert!(r[0].is_ok());
    assert!(matches!(
        r[1].as_ref().unwrap().kind(),
        EventKind::Failed { .. }
    ));
    let Err(Error::Api { error, .. }) = &r[2] else {
        panic!("expected Api, got {:?}", r[2]);
    };
    assert_eq!(error.code.as_deref(), Some("server_error"));
}
