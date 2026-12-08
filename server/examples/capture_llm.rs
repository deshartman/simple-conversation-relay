//! One-off LLM stream capture proxy (plan 5.3): a pass-through reverse proxy that records the raw SSE bytes of each
//! response, with inter-chunk timing, and scrubs keys, into `tests/fixtures/sse/<provider>/<case>.sse`.
//!
//! NOT RUN IN PHASE 0. It reaches a real upstream (the user's LiteLLM via ngrok) only with the user's explicit go-ahead at
//! the time: it refuses any non-loopback upstream unless `CAPTURE_LLM_GO_AHEAD=yes` is set in its environment.
//!
//!   CAPTURE_LLM_GO_AHEAD=yes cargo run --example capture_llm -- \
//!       --provider openai --upstream https://<host>/v1 --case plain_text [--listen 127.0.0.1:8099] [--out tests/fixtures/sse]
//!
//! Point the `main` recording checkout's `OPENAI_BASE_URL` (or `ANTHROPIC_BASE_URL`) at the listen address and drive the
//! scenario. Every response is stored as `<case>.sse` (`<case>-2.sse`, ... for later requests) next to the scrubbed request body.
use anyhow::{Context, Result, bail};
use axum::{
    Router,
    body::Body,
    extract::{Request, State},
    http::{HeaderName, HeaderValue, StatusCode},
    response::Response,
};
use bytes::Bytes;
use futures_util::StreamExt;
use regex::Regex;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;
use tokio::net::TcpListener;

/// Remove anything that looks like a credential from captured text.
pub fn scrub(text: &str) -> String {
    let rules: [(&str, &str); 4] = [
        (r"sk-[A-Za-z0-9_\-]{8,}", "<scrubbed-key>"),
        (r"(?i)bearer\s+[A-Za-z0-9._~+/=\-]{8,}", "Bearer <scrubbed>"),
        (r#"(?i)("(?:api[_-]?key|authorization|x-api-key)"\s*:\s*")[^"]*(")"#, "${1}<scrubbed>${2}"),
        (r"(?i)(x-api-key|authorization):\s*\S+", "$1: <scrubbed>"),
    ];
    rules.iter().fold(text.to_string(), |acc, (re, rep)| Regex::new(re).unwrap().replace_all(&acc, *rep).into_owned())
}

pub fn is_loopback(url: &str) -> bool {
    let host = url.split("://").nth(1).unwrap_or(url).split(['/', ':']).next().unwrap_or("");
    matches!(host, "127.0.0.1" | "localhost" | "[::1]")
}

/// Refuse a real upstream unless the user's go-ahead was given in the environment.
pub fn require_go_ahead(upstream: &str, env_value: Option<&str>) -> Result<()> {
    if is_loopback(upstream) || env_value == Some("yes") {
        return Ok(());
    }
    bail!(
        "refusing to proxy to {upstream}: capturing from a real upstream needs the user's explicit go-ahead (set CAPTURE_LLM_GO_AHEAD=yes)"
    )
}

/// The file written for one captured response: metadata as SSE comment lines, then the scrubbed raw stream.
pub fn render_capture(provider: &str, case: &str, status: u16, chunk_ms: &[u128], body: &str) -> String {
    let timing: Vec<String> = chunk_ms.iter().map(|t| t.to_string()).collect();
    format!(
        ": source: captured (real upstream)\n: provider: {provider}\n: case: {case}\n: status: {status}\n: proxy: examples/capture_llm.rs\n: chunk-arrival-ms: {}\n\n{}",
        timing.join(","),
        scrub(body)
    )
}

struct Opts {
    provider: String,
    upstream: String,
    case: String,
    out: PathBuf,
    counter: AtomicUsize,
    client: reqwest::Client,
    written: Mutex<Vec<PathBuf>>,
}

async fn proxy(State(o): State<Arc<Opts>>, req: Request) -> Response {
    match forward(o, req).await {
        Ok(r) => r,
        Err(e) => Response::builder().status(StatusCode::BAD_GATEWAY).body(Body::from(format!("capture proxy error: {e:#}"))).unwrap(),
    }
}

async fn forward(o: Arc<Opts>, req: Request) -> Result<Response> {
    let (parts, body) = req.into_parts();
    let bytes = axum::body::to_bytes(body, 16 * 1024 * 1024).await?;
    let pq = parts.uri.path_and_query().map(|p| p.as_str()).unwrap_or("/");
    let url = format!("{}{}", o.upstream.trim_end_matches('/'), pq);
    let mut up = o.client.request(parts.method.clone(), &url).body(bytes.clone());
    for (k, v) in &parts.headers {
        if !matches!(k.as_str(), "host" | "content-length" | "accept-encoding" | "connection") {
            up = up.header(k, v);
        }
    }
    let n = o.counter.fetch_add(1, Ordering::SeqCst) + 1;
    let case = if n == 1 { o.case.clone() } else { format!("{}-{n}", o.case) };
    let resp = up.send().await.context("upstream request")?;
    let status = resp.status();
    let mut builder = Response::builder().status(status);
    for (k, v) in resp.headers() {
        if !matches!(k.as_str(), "content-length" | "transfer-encoding" | "connection") {
            builder = builder.header(HeaderName::from_bytes(k.as_str().as_bytes())?, HeaderValue::from_bytes(v.as_bytes())?);
        }
    }
    let dir = o.out.join(&o.provider);
    std::fs::create_dir_all(&dir)?;
    std::fs::write(dir.join(format!("{case}.request.json")), scrub(&String::from_utf8_lossy(&bytes)))?;
    let (tx, rx) = tokio::sync::mpsc::channel::<Result<Bytes, std::io::Error>>(16);
    let o2 = o.clone();
    tokio::spawn(async move {
        let started = Instant::now();
        let (mut raw, mut times) = (Vec::new(), Vec::new());
        let mut stream = resp.bytes_stream();
        while let Some(chunk) = stream.next().await {
            match chunk {
                Ok(c) => {
                    times.push(started.elapsed().as_millis());
                    raw.extend_from_slice(&c);
                    let _ = tx.send(Ok(c)).await;
                }
                Err(e) => {
                    let _ = tx.send(Err(std::io::Error::other(e.to_string()))).await;
                    break;
                }
            }
        }
        let text = render_capture(&o2.provider, &case, status.as_u16(), &times, &String::from_utf8_lossy(&raw));
        let path = o2.out.join(&o2.provider).join(format!("{case}.sse"));
        if std::fs::write(&path, text).is_ok() {
            o2.written.lock().unwrap().push(path);
        }
    });
    Ok(builder.body(Body::from_stream(tokio_stream::wrappers::ReceiverStream::new(rx)))?)
}

fn arg(args: &[String], name: &str) -> Option<String> {
    args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).cloned()
}

#[tokio::main]
async fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let provider = arg(&args, "--provider").context("--provider openai|anthropic")?;
    let upstream = arg(&args, "--upstream").context("--upstream <url>")?;
    let case = arg(&args, "--case").context("--case <name>")?;
    require_go_ahead(&upstream, std::env::var("CAPTURE_LLM_GO_AHEAD").ok().as_deref())?;
    let listen = arg(&args, "--listen").unwrap_or_else(|| "127.0.0.1:8099".into());
    let out = PathBuf::from(arg(&args, "--out").unwrap_or_else(|| "tests/fixtures/sse".into()));
    let opts = Arc::new(Opts {
        provider,
        upstream,
        case,
        out,
        counter: AtomicUsize::new(0),
        client: reqwest::Client::builder().no_proxy().build()?,
        written: Mutex::new(vec![]),
    });
    let listener = TcpListener::bind(&listen).await?;
    println!("capture proxy listening on {}", listener.local_addr()?);
    axum::serve(listener, Router::new().fallback(proxy).with_state(opts)).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scrub_removes_keys_and_bearer_tokens() {
        let s = scrub(
            "Authorization: Bearer abcdefgh12345678\nx-api-key: topsecretvalue\n\"api_key\": \"sk-abcdefghijkl\" sk-1234567890abcdef",
        );
        assert!(
            !s.contains("abcdefgh12345678")
                && !s.contains("topsecretvalue")
                && !s.contains("sk-abcdefghijkl")
                && !s.contains("sk-1234567890abcdef"),
            "{s}"
        );
        assert_eq!(scrub("data: {\"delta\":\"Hello\"}\n\n"), "data: {\"delta\":\"Hello\"}\n\n");
    }

    #[test]
    fn real_upstreams_need_the_go_ahead() {
        assert!(require_go_ahead("https://example.ngrok.app/v1", None).is_err());
        assert!(require_go_ahead("https://example.ngrok.app/v1", Some("no")).is_err());
        assert!(require_go_ahead("https://example.ngrok.app/v1", Some("yes")).is_ok());
        assert!(require_go_ahead("http://127.0.0.1:9000", None).is_ok());
        assert!(require_go_ahead("http://localhost:9000/v1", None).is_ok());
    }

    #[test]
    fn capture_file_carries_metadata_timing_and_the_scrubbed_body() {
        let f = render_capture("openai", "plain_text", 200, &[3, 40], "event: x\ndata: {\"a\":1}\n\n");
        assert!(f.starts_with(": source: captured (real upstream)\n"));
        assert!(f.contains(": chunk-arrival-ms: 3,40\n"));
        assert!(f.ends_with("event: x\ndata: {\"a\":1}\n\n"));
    }

    /// End to end against a LOCAL fake upstream only: no real host is involved.
    #[tokio::test]
    async fn proxies_a_local_stream_and_writes_the_capture() {
        let upstream = Router::new().fallback(|| async {
            let chunks: Vec<Result<Bytes, std::io::Error>> =
                vec![Ok(Bytes::from("event: e\ndata: {\"k\":\"sk-abcdefghijklmnop\"}\n\n")), Ok(Bytes::from("data: [DONE]\n\n"))];
            Response::builder()
                .header("content-type", "text/event-stream")
                .body(Body::from_stream(futures_util::stream::iter(chunks)))
                .unwrap()
        });
        let ul = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let up_addr = ul.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(ul, upstream).await.unwrap() });

        let out = std::env::temp_dir().join(format!("capture-llm-test-{}", std::process::id()));
        let opts = Arc::new(Opts {
            provider: "openai".into(),
            upstream: format!("http://{up_addr}/v1"),
            case: "t".into(),
            out: out.clone(),
            counter: AtomicUsize::new(0),
            client: reqwest::Client::builder().no_proxy().build().unwrap(),
            written: Mutex::new(vec![]),
        });
        let pl = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let p_addr = pl.local_addr().unwrap();
        let o2 = opts.clone();
        tokio::spawn(async move { axum::serve(pl, Router::new().fallback(proxy).with_state(o2)).await.unwrap() });

        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let body = client
            .post(format!("http://{p_addr}/responses"))
            .header("authorization", "Bearer abcdefgh12345678")
            .body("{\"input\":\"hi\"}")
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap();
        assert!(body.contains("[DONE]"));
        for _ in 0..50 {
            if !opts.written.lock().unwrap().is_empty() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        let file = std::fs::read_to_string(out.join("openai").join("t.sse")).unwrap();
        assert!(file.contains("<scrubbed-key>") && !file.contains("sk-abcdefghijklmnop"), "{file}");
        assert!(file.contains("data: [DONE]"));
        assert!(out.join("openai").join("t.request.json").exists());
        let _ = std::fs::remove_dir_all(out);
    }
}
