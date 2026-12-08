//! Binding and serving: the port retry loop (no cap, next port up, logged) and the serve task.
use crate::http::build_app;
use crate::state::AppState;
use std::net::SocketAddr;
use tokio::net::{TcpListener, TcpSocket};
use tokio::task::JoinHandle;

fn bind(addr: SocketAddr) -> std::io::Result<TcpListener> {
    let socket = if addr.is_ipv6() { TcpSocket::new_v6()? } else { TcpSocket::new_v4()? };
    socket.set_reuseaddr(true)?;
    socket.bind(addr)?;
    socket.listen(1024)
}

/// Node bound with no host (dual-stack `::`). Try that first, `0.0.0.0` when the host has no IPv6.
fn bind_port(port: u16) -> std::io::Result<TcpListener> {
    match bind(SocketAddr::from(([0u16; 8], port))) {
        Err(e) if e.kind() != std::io::ErrorKind::AddrInUse => bind(SocketAddr::from(([0, 0, 0, 0], port))),
        other => other,
    }
}

/// Bind `port`, or the next free one up. Port 0 means "any port" and is never retried. Exhausting the range is an error
/// (Node crashed past 65535).
pub fn bind_with_retry(port: u16) -> Result<(TcpListener, u16), String> {
    let mut current = port;
    loop {
        match bind_port(current) {
            Ok(l) => {
                let actual = l.local_addr().map(|a| a.port()).unwrap_or(current);
                return Ok((l, actual));
            }
            Err(e) if e.kind() == std::io::ErrorKind::AddrInUse && current < u16::MAX => {
                tracing::info!(target: "Server", "Port {current} is in use, trying {}", current + 1);
                current += 1;
            }
            Err(e) => return Err(format!("Cannot listen on port {current}: {e}")),
        }
    }
}

pub struct ServerHandle {
    pub port: u16,
    task: JoinHandle<()>,
}

impl ServerHandle {
    /// Wait for the server to end (it only ends if serving fails).
    pub async fn wait(mut self) {
        let _ = (&mut self.task).await;
    }

    pub fn stop(&self) {
        self.task.abort();
    }
}

impl Drop for ServerHandle {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// Bind (with port retry) and serve the app in a background task.
pub fn start(state: AppState, port: u16) -> Result<ServerHandle, String> {
    let (listener, actual) = bind_with_retry(port)?;
    tracing::info!(target: "Server", "Server started on port {actual}");
    let app = build_app(state);
    let task = tokio::spawn(async move {
        if let Err(e) = axum::serve(listener, app).await {
            tracing::error!(target: "Server", "HTTP server error: {e}");
        }
    });
    Ok(ServerHandle { port: actual, task })
}
