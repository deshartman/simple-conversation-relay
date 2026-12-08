//! A tiny scripted HTTP/1.1 mock server on 127.0.0.1:0, built on tokio sockets so it
//! shares the (possibly paused) test clock. Each request gets the script chosen by
//! its zero-based arrival index; every connection is closed after its script ends.
#![allow(dead_code)]

use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::task::JoinHandle;

#[derive(Debug, Clone)]
pub struct Recorded {
    pub method: String,
    pub path: String,
    /// Header names lower-cased.
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl Recorded {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
    }
}

pub enum Step {
    Write(Vec<u8>),
    Sleep(Duration),
    /// Keep the connection open forever without writing anything more.
    Hang,
}

pub type Script = Vec<Step>;

pub fn head(status: u16, headers: &[(&str, &str)]) -> Step {
    let mut s = format!("HTTP/1.1 {status} X\r\nconnection: close\r\n");
    for (k, v) in headers {
        s.push_str(&format!("{k}: {v}\r\n"));
    }
    s.push_str("\r\n");
    Step::Write(s.into_bytes())
}

pub fn sse_head() -> Step {
    head(200, &[("content-type", "text/event-stream")])
}

pub fn write(s: &str) -> Step {
    Step::Write(s.as_bytes().to_vec())
}

pub fn sleep(d: Duration) -> Step {
    Step::Sleep(d)
}

/// A complete non-2xx response with a JSON body.
pub fn error_response(status: u16, headers: &[(&str, &str)], body: &str) -> Script {
    let len = body.len().to_string();
    let mut h = vec![
        ("content-type", "application/json"),
        ("content-length", &len),
    ];
    h.extend_from_slice(headers);
    vec![head(status, &h), write(body)]
}

pub const COMPLETED_FRAME: &str = "event: response.completed\ndata: {\"type\":\"response.completed\",\"response\":{\"id\":\"resp_fake\",\"status\":\"completed\"}}\n\n";

pub fn delta_frame(text: &str) -> String {
    format!(
        "event: response.output_text.delta\ndata: {{\"type\":\"response.output_text.delta\",\"item_id\":\"msg_1\",\"output_index\":0,\"content_index\":0,\"delta\":\"{text}\"}}\n\n"
    )
}

/// A 200 SSE response with one delta and a completed event.
pub fn ok_script() -> Script {
    vec![
        sse_head(),
        write(&delta_frame("hi")),
        write(COMPLETED_FRAME),
    ]
}

pub struct Mock {
    pub addr: std::net::SocketAddr,
    pub requests: Arc<Mutex<Vec<Recorded>>>,
    task: JoinHandle<()>,
}

impl Mock {
    pub fn base(&self) -> String {
        format!("http://{}", self.addr)
    }

    pub fn count(&self) -> usize {
        self.requests.lock().unwrap().len()
    }

    pub fn request(&self, i: usize) -> Recorded {
        self.requests.lock().unwrap()[i].clone()
    }
}

impl Drop for Mock {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// Start a mock whose `script` closure maps (request index, request) to the script.
pub async fn start<F>(script: F) -> Mock
where
    F: Fn(usize, &Recorded) -> Script + Send + Sync + 'static,
{
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let requests = Arc::new(Mutex::new(Vec::new()));
    let script = Arc::new(script);
    let reqs = requests.clone();
    let task = tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                return;
            };
            let reqs = reqs.clone();
            let script = script.clone();
            tokio::spawn(async move {
                let Some(rec) = read_request(&mut sock).await else {
                    return;
                };
                let index = {
                    let mut g = reqs.lock().unwrap();
                    g.push(rec.clone());
                    g.len() - 1
                };
                for step in script(index, &rec) {
                    match step {
                        Step::Write(b) => {
                            if sock.write_all(&b).await.is_err() {
                                return;
                            }
                            let _ = sock.flush().await;
                        }
                        Step::Sleep(d) => tokio::time::sleep(d).await,
                        Step::Hang => std::future::pending::<()>().await,
                    }
                }
                let _ = sock.shutdown().await;
            });
        }
    });
    Mock {
        addr,
        requests,
        task,
    }
}

/// A mock that serves the same script to every request.
pub async fn always(make: impl Fn() -> Script + Send + Sync + 'static) -> Mock {
    start(move |_, _| make()).await
}

async fn read_request(sock: &mut tokio::net::TcpStream) -> Option<Recorded> {
    let mut buf = Vec::new();
    let mut tmp = [0u8; 4096];
    let head_end = loop {
        if let Some(p) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break p + 4;
        }
        let n = sock.read(&mut tmp).await.ok()?;
        if n == 0 {
            return None;
        }
        buf.extend_from_slice(&tmp[..n]);
    };
    let head = String::from_utf8_lossy(&buf[..head_end]).into_owned();
    let mut lines = head.split("\r\n");
    let mut first = lines.next()?.split(' ');
    let method = first.next()?.to_owned();
    let path = first.next()?.to_owned();
    let headers: Vec<(String, String)> = lines
        .filter(|l| !l.is_empty())
        .filter_map(|l| l.split_once(':'))
        .map(|(k, v)| (k.trim().to_ascii_lowercase(), v.trim().to_owned()))
        .collect();
    let len = headers
        .iter()
        .find(|(k, _)| k == "content-length")
        .and_then(|(_, v)| v.parse::<usize>().ok())
        .unwrap_or(0);
    let mut body = buf[head_end..].to_vec();
    while body.len() < len {
        let n = sock.read(&mut tmp).await.ok()?;
        if n == 0 {
            return None;
        }
        body.extend_from_slice(&tmp[..n]);
    }
    body.truncate(len);
    Some(Recorded {
        method,
        path,
        headers,
        body,
    })
}
