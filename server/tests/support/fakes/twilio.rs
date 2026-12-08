//! Fake Twilio REST (3.10): an HTTPS CONNECT proxy that terminates TLS for whatever host Node asks for with a leaf
//! signed by a throwaway CA, then answers `Calls.json` and `Messages.json` and captures the raw form body.
//! Node reaches it through `HTTP_PROXY` and `TWILIO_CA_BUNDLE` (twilio-node's `RequestClient`); nothing is forwarded
//! anywhere, and a CONNECT to a host outside `twilio.com` is refused and recorded.
use super::{Captures, sanitise_headers};
use crate::support::scenario::{RestReply, TwilioScript};
use base64::Engine;
use bytes::Bytes;
use http_body_util::{BodyExt, Full};
use hyper::{Request, Response, body::Incoming, service::service_fn};
use hyper_util::rt::TokioIo;
use rcgen::{BasicConstraints, CertificateParams, DnType, IsCa, Issuer, KeyPair, KeyUsagePurpose};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Notify;
use tokio_rustls::TlsAcceptor;
use tokio_rustls::rustls::{
    self,
    pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer},
};

pub struct TwilioFake {
    pub proxy_port: u16,
    pub ca_path: PathBuf,
    state: Arc<St>,
    task: tokio::task::JoinHandle<()>,
}

struct St {
    ca: Issuer<'static, KeyPair>,
    script: TwilioScript,
    captures: Captures,
    refused: Mutex<Vec<String>>,
    arrived: Notify,
}

pub fn default_call_reply() -> RestReply {
    RestReply {
        status: 201,
        body: json!({"sid": "CA00000000000000000000000000000001", "account_sid": "AC00000000000000000000000000000001", "status": "queued", "direction": "outbound-api", "api_version": "2010-04-01", "date_created": "Mon, 01 Jan 2024 00:00:00 +0000", "uri": "/2010-04-01/Accounts/AC00000000000000000000000000000001/Calls/CA00000000000000000000000000000001.json"}),
    }
}
pub fn default_message_reply() -> RestReply {
    RestReply {
        status: 201,
        body: json!({"sid": "SM00000000000000000000000000000001", "account_sid": "AC00000000000000000000000000000001", "status": "queued", "direction": "outbound-api", "api_version": "2010-04-01", "date_created": "Mon, 01 Jan 2024 00:00:00 +0000", "uri": "/2010-04-01/Accounts/AC00000000000000000000000000000001/Messages/SM00000000000000000000000000000001.json"}),
    }
}

impl TwilioFake {
    pub async fn start(script: TwilioScript, dir: &Path) -> anyhow::Result<Self> {
        let ca_key = KeyPair::generate()?;
        let mut params = CertificateParams::new(Vec::<String>::new())?;
        params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        params.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
        params.distinguished_name.push(DnType::CommonName, "scr recording throwaway CA");
        let ca_cert = params.self_signed(&ca_key)?;
        std::fs::create_dir_all(dir)?;
        let ca_path = dir.join("twilio-fake-ca.pem");
        std::fs::write(&ca_path, ca_cert.pem())?;
        let state = Arc::new(St {
            ca: Issuer::new(params, ca_key),
            script,
            captures: Captures::default(),
            refused: Mutex::new(vec![]),
            arrived: Notify::new(),
        });
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let proxy_port = listener.local_addr()?.port();
        let st = state.clone();
        let task = tokio::spawn(async move {
            loop {
                let Ok((sock, _)) = listener.accept().await else { break };
                let st = st.clone();
                tokio::spawn(async move {
                    let _ = connection(st, sock).await;
                });
            }
        });
        Ok(Self { proxy_port, ca_path, state, task })
    }
    pub fn captures(&self) -> Vec<Value> {
        self.state.captures.lock().unwrap().clone()
    }
    pub fn refused(&self) -> Vec<String> {
        self.state.refused.lock().unwrap().clone()
    }
    pub fn request_count(&self) -> usize {
        self.state.captures.lock().unwrap().len()
    }
    pub async fn wait_for_requests(&self, count: usize) {
        loop {
            let notified = self.state.arrived.notified();
            if self.request_count() >= count {
                return;
            }
            notified.await;
        }
    }
}
impl Drop for TwilioFake {
    fn drop(&mut self) {
        self.task.abort();
    }
}

// The ring provider is enough for a throwaway local TLS endpoint (no post-quantum needed).
#[allow(deprecated)]
async fn connection(st: Arc<St>, mut sock: TcpStream) -> anyhow::Result<()> {
    // Read the CONNECT request head.
    let mut head = Vec::new();
    let mut byte = [0u8; 1];
    while !head.ends_with(b"\r\n\r\n") {
        if sock.read(&mut byte).await? == 0 {
            return Ok(());
        }
        head.push(byte[0]);
        anyhow::ensure!(head.len() < 16 * 1024, "oversized CONNECT head");
    }
    let text = String::from_utf8_lossy(&head).into_owned();
    let first = text.lines().next().unwrap_or_default().to_string();
    let mut it = first.split_whitespace();
    let (method, target) = (it.next().unwrap_or(""), it.next().unwrap_or(""));
    let host = target.rsplit_once(':').map(|(h, _)| h).unwrap_or(target).to_string();
    if method != "CONNECT" || !(host == "twilio.com" || host.ends_with(".twilio.com")) {
        st.refused.lock().unwrap().push(first);
        sock.write_all(b"HTTP/1.1 403 Forbidden\r\ncontent-length: 0\r\n\r\n").await?;
        return Ok(());
    }
    sock.write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n").await?;

    let leaf_key = KeyPair::generate()?;
    let leaf = CertificateParams::new(vec![host.clone()])?.signed_by(&leaf_key, &st.ca)?;
    let cfg = rustls::ServerConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
        .with_safe_default_protocol_versions()?
        .with_no_client_auth()
        .with_single_cert(
            vec![CertificateDer::from(leaf.der().to_vec())],
            PrivateKeyDer::from(PrivatePkcs8KeyDer::from(leaf_key.serialize_der())),
        )?;
    let tls = TlsAcceptor::from(Arc::new(cfg)).accept(sock).await?;
    let svc = service_fn(move |req| {
        let st = st.clone();
        let host = host.clone();
        async move { rest(st, host, req).await }
    });
    hyper::server::conn::http1::Builder::new().serve_connection(TokioIo::new(tls), svc).await?;
    Ok(())
}

async fn rest(st: Arc<St>, connect_host: String, req: Request<Incoming>) -> Result<Response<Full<Bytes>>, std::convert::Infallible> {
    let (parts, body) = req.into_parts();
    let bytes = body.collect().await.map(|b| b.to_bytes()).unwrap_or_default();
    let (user, has_password) = parts
        .headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Basic "))
        .and_then(|v| base64::engine::general_purpose::STANDARD.decode(v).ok())
        .map(|d| {
            let s = String::from_utf8_lossy(&d).into_owned();
            match s.split_once(':') {
                Some((u, p)) => (Some(u.to_string()), !p.is_empty()),
                None => (Some(s), false),
            }
        })
        .unwrap_or((None, false));
    let path = parts.uri.path().to_string();
    st.captures.lock().unwrap().push(json!({
        "connect_host": connect_host,
        "method": parts.method.as_str(),
        "path": path,
        "query": parts.uri.query(),
        "auth_user": user,
        "auth_password_present": has_password,
        "headers": sanitise_headers(&parts.headers, &[]),
        // The raw form body: repeated keys and percent-encoding are compared byte for byte.
        "body_raw": String::from_utf8_lossy(&bytes),
    }));
    st.arrived.notify_waiters();
    let reply = if path.ends_with("/Calls.json") {
        st.script.calls.clone().unwrap_or_else(default_call_reply)
    } else if path.ends_with("/Messages.json") {
        st.script.messages.clone().unwrap_or_else(default_message_reply)
    } else {
        RestReply { status: 404, body: json!({"code": 20404, "message": "fake: unknown resource", "status": 404}) }
    };
    Ok(Response::builder()
        .status(reply.status)
        .header("content-type", "application/json")
        .body(Full::new(Bytes::from(reply.body.to_string())))
        .unwrap())
}
