//! A tiny scripted HTTP/1.1 server on a raw tokio TCP listener (port 0).
//!
//! The n-th request gets script n (the last script repeats). Every response
//! carries `connection: close`, so one connection is one request.
#![allow(dead_code)]

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Notify;
use tokio::task::JoinHandle;
use tokio::time::Instant;

#[derive(Debug, Clone)]
pub struct Request {
    pub method: String,
    pub path: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
    pub at: Instant,
}

impl Request {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
}

#[derive(Debug, Clone)]
pub enum Act {
    /// Status line + headers, chunked body follows.
    Head(u16, Vec<(String, String)>),
    /// One chunk of the chunked body.
    Chunk(Vec<u8>),
    /// Wait (virtual time when the test runtime is paused).
    Sleep(Duration),
    /// Terminate the chunked body properly.
    End,
    /// Close the socket without any terminator.
    Close,
    /// Read until the client closes the connection, then count it.
    WaitClose,
    /// Complete non-chunked response with a body, then close.
    Full(u16, Vec<(String, String)>, String),
}

pub fn head200() -> Act {
    Act::Head(
        200,
        vec![
            ("content-type".into(), "text/event-stream".into()),
            ("request-id".into(), "req_test".into()),
        ],
    )
}

pub fn chunk(bytes: impl AsRef<[u8]>) -> Act {
    Act::Chunk(bytes.as_ref().to_vec())
}

pub fn full(status: u16, headers: &[(&str, &str)], body: &str) -> Act {
    Act::Full(
        status,
        headers
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect(),
        body.into(),
    )
}

pub struct MockServer {
    pub port: u16,
    pub requests: Arc<Mutex<Vec<Request>>>,
    pub closed: Arc<AtomicUsize>,
    pub closed_notify: Arc<Notify>,
    handle: JoinHandle<()>,
}

impl Drop for MockServer {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

impl MockServer {
    pub async fn start(scripts: Vec<Vec<Act>>) -> MockServer {
        assert!(!scripts.is_empty());
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let requests = Arc::new(Mutex::new(Vec::new()));
        let closed = Arc::new(AtomicUsize::new(0));
        let closed_notify = Arc::new(Notify::new());
        let (reqs, cl, notify) = (requests.clone(), closed.clone(), closed_notify.clone());
        let handle = tokio::spawn(async move {
            loop {
                let Ok((sock, _)) = listener.accept().await else {
                    return;
                };
                let (reqs, cl, notify) = (reqs.clone(), cl.clone(), notify.clone());
                let scripts = scripts.clone();
                tokio::spawn(async move {
                    let Some(req) = read_request(sock_ref(&sock)).await else {
                        return;
                    };
                    let n = {
                        let mut r = reqs.lock().unwrap();
                        r.push(req);
                        r.len() - 1
                    };
                    let script = scripts[n.min(scripts.len() - 1)].clone();
                    run_script(sock, script, cl, notify).await;
                });
            }
        });
        MockServer {
            port,
            requests,
            closed,
            closed_notify,
            handle,
        }
    }

    pub fn url(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }

    pub fn count(&self) -> usize {
        self.requests.lock().unwrap().len()
    }

    pub fn request(&self, n: usize) -> Request {
        self.requests.lock().unwrap()[n].clone()
    }
}

/// A port nothing listens on.
pub async fn refused_port() -> u16 {
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    l.local_addr().unwrap().port()
}

fn sock_ref(s: &TcpStream) -> &TcpStream {
    s
}

async fn read_request(sock: &TcpStream) -> Option<Request> {
    let mut buf = Vec::new();
    let mut tmp = [0u8; 4096];
    let head_end = loop {
        sock.readable().await.ok()?;
        match sock.try_read(&mut tmp) {
            Ok(0) => return None,
            Ok(n) => buf.extend_from_slice(&tmp[..n]),
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => continue,
            Err(_) => return None,
        }
        if let Some(p) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break p + 4;
        }
    };
    let head = String::from_utf8_lossy(&buf[..head_end]).into_owned();
    let mut lines = head.split("\r\n");
    let mut first = lines.next()?.split(' ');
    let method = first.next()?.to_owned();
    let path = first.next()?.to_owned();
    let headers: Vec<(String, String)> = lines
        .filter(|l| !l.is_empty())
        .filter_map(|l| l.split_once(':'))
        .map(|(k, v)| (k.trim().to_owned(), v.trim().to_owned()))
        .collect();
    let len = headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("content-length"))
        .and_then(|(_, v)| v.parse::<usize>().ok())
        .unwrap_or(0);
    let mut body = buf[head_end..].to_vec();
    while body.len() < len {
        sock.readable().await.ok()?;
        match sock.try_read(&mut tmp) {
            Ok(0) => return None,
            Ok(n) => body.extend_from_slice(&tmp[..n]),
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => continue,
            Err(_) => return None,
        }
    }
    body.truncate(len);
    Some(Request {
        method,
        path,
        headers,
        body,
        at: Instant::now(),
    })
}

fn status_line(code: u16) -> String {
    format!("HTTP/1.1 {code} X\r\n")
}

async fn run_script(
    mut sock: TcpStream,
    script: Vec<Act>,
    closed: Arc<AtomicUsize>,
    notify: Arc<Notify>,
) {
    for act in script {
        match act {
            Act::Head(code, headers) => {
                let mut s = status_line(code);
                for (k, v) in headers {
                    s.push_str(&format!("{k}: {v}\r\n"));
                }
                s.push_str("transfer-encoding: chunked\r\nconnection: close\r\n\r\n");
                if sock.write_all(s.as_bytes()).await.is_err() {
                    return;
                }
            }
            Act::Chunk(bytes) => {
                let mut out = format!("{:x}\r\n", bytes.len()).into_bytes();
                out.extend_from_slice(&bytes);
                out.extend_from_slice(b"\r\n");
                if sock.write_all(&out).await.is_err() {
                    return;
                }
            }
            Act::Sleep(d) => tokio::time::sleep(d).await,
            Act::End => {
                let _ = sock.write_all(b"0\r\n\r\n").await;
                let _ = sock.shutdown().await;
            }
            Act::Close => return,
            Act::WaitClose => {
                let mut tmp = [0u8; 64];
                loop {
                    match sock.read(&mut tmp).await {
                        Ok(0) | Err(_) => break,
                        Ok(_) => {}
                    }
                }
                closed.fetch_add(1, Ordering::SeqCst);
                notify.notify_waiters();
                return;
            }
            Act::Full(code, headers, body) => {
                let mut s = status_line(code);
                for (k, v) in headers {
                    s.push_str(&format!("{k}: {v}\r\n"));
                }
                s.push_str(&format!(
                    "content-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                ));
                let _ = sock.write_all(s.as_bytes()).await;
                let _ = sock.shutdown().await;
                return;
            }
        }
    }
}
