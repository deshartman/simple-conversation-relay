//! The seam between the retry/stream logic and HTTP. The real implementation wraps
//! `reqwest`; unit tests substitute a scripted one that runs on tokio's paused clock.

use std::future::Future;
use std::pin::Pin;

use bytes::Bytes;
use futures_util::{Stream, StreamExt};
use reqwest::Url;
use reqwest::header::HeaderMap;

pub(crate) type BoxError = Box<dyn std::error::Error + Send + Sync>;
pub(crate) type BodyStream = Pin<Box<dyn Stream<Item = Result<Bytes, BoxError>> + Send>>;

pub(crate) struct TransportResponse {
    pub(crate) status: u16,
    pub(crate) headers: HeaderMap,
    pub(crate) body: BodyStream,
}

pub(crate) enum SendError {
    /// The request itself is invalid; never retried.
    Builder(String),
    /// The connect timeout of the underlying client fired.
    ConnectTimeout,
    /// Connection, DNS, TLS or write failure.
    Other(BoxError),
}

pub(crate) trait Transport: Send + Sync {
    fn send(
        &self,
        url: Url,
        headers: HeaderMap,
        body: Bytes,
    ) -> Pin<Box<dyn Future<Output = Result<TransportResponse, SendError>> + Send + '_>>;
}

pub(crate) struct ReqwestTransport(pub(crate) reqwest::Client);

impl Transport for ReqwestTransport {
    fn send(
        &self,
        url: Url,
        headers: HeaderMap,
        body: Bytes,
    ) -> Pin<Box<dyn Future<Output = Result<TransportResponse, SendError>> + Send + '_>> {
        Box::pin(async move {
            // Never `.timeout()` here: it bounds the whole response and kills streams.
            let response = self
                .0
                .post(url)
                .headers(headers)
                .body(body)
                .send()
                .await
                .map_err(|e| {
                    if e.is_builder() {
                        SendError::Builder(e.to_string())
                    } else if e.is_timeout() {
                        SendError::ConnectTimeout
                    } else {
                        SendError::Other(Box::new(e))
                    }
                })?;
            Ok(TransportResponse {
                status: response.status().as_u16(),
                headers: response.headers().clone(),
                body: Box::pin(
                    response
                        .bytes_stream()
                        .map(|r| r.map_err(|e| Box::new(e) as BoxError)),
                ),
            })
        })
    }
}
