//! [`MessageStream`]: SSE frames -> events -> accumulator, from one body.

use std::collections::VecDeque;
use std::future::Future;
use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::Duration;

use bytes::Bytes;
use futures_core::Stream;
use http::HeaderMap;
use serde_json::Value;
use tokio::time::{Instant, Sleep};

use crate::accumulator::Accumulator;
use crate::error::{Error, TimeoutKind};
use crate::event::{StreamEvent, parse_frame};
use crate::hooks::RawFrameHook;
use crate::message::Message;
use crate::sse::{RawFrame, SseParser};

pub(crate) type BodyStream = Pin<Box<dyn Stream<Item = Result<Bytes, Error>> + Send>>;

struct Idle {
    after: Duration,
    sleep: Pin<Box<Sleep>>,
}

/// Live events and the assembled final message from ONE connection.
///
/// Poll it as a [`Stream`] of `Result<StreamEvent, Error>`; every event is
/// applied to the internal [`Accumulator`] before it is yielded, so
/// [`snapshot`](Self::snapshot) always reflects the event just received.
/// After the stream returns `None`, [`final_message`](Self::final_message) is
/// ready. Dropping the stream closes the connection (the barge-in mechanism).
pub struct MessageStream {
    body: Option<BodyStream>,
    parser: SseParser,
    acc: Accumulator,
    pending: VecDeque<StreamEvent>,
    pending_err: Option<Error>,
    failure: Option<Error>,
    final_msg: Option<Message>,
    finished: bool,
    idle: Option<Idle>,
    headers: HeaderMap,
    request_id: Option<String>,
    on_frame: Option<RawFrameHook>,
}

impl std::fmt::Debug for MessageStream {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MessageStream")
            .field("request_id", &self.request_id)
            .field("finished", &self.finished)
            .finish_non_exhaustive()
    }
}

impl MessageStream {
    pub(crate) fn from_parts(
        body: BodyStream,
        headers: HeaderMap,
        idle: Option<Duration>,
        max_frame_size: usize,
        on_frame: Option<RawFrameHook>,
        lenient_tool_input: bool,
    ) -> Self {
        let request_id = headers
            .get("request-id")
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned);
        Self {
            body: Some(body),
            parser: SseParser::with_max_frame_size(max_frame_size),
            acc: Accumulator::new().lenient_tool_input(lenient_tool_input),
            pending: VecDeque::new(),
            pending_err: None,
            failure: None,
            final_msg: None,
            finished: false,
            idle: idle.map(|after| Idle {
                after,
                sleep: Box::pin(tokio::time::sleep(after)),
            }),
            headers,
            request_id,
            on_frame,
        }
    }

    /// Feed bytes that were already read from the body.
    pub(crate) fn feed_chunk(&mut self, chunk: &[u8]) {
        match self.parser.push(chunk) {
            Ok(frames) => self.feed_frames(frames),
            Err(e) => self.fail(e),
        }
    }

    /// The current partial message (a JSON object), once `message_start` arrived.
    pub fn snapshot(&self) -> Option<&Value> {
        self.acc.snapshot()
    }

    /// The `request-id` response header.
    pub fn request_id(&self) -> Option<&str> {
        self.request_id.as_deref()
    }

    /// The response headers (empty for replayed streams).
    pub fn response_headers(&self) -> &HeaderMap {
        &self.headers
    }

    /// The assembled message; valid once the stream returned `None`.
    ///
    /// After a failure this is an `Err` describing it (`Api` for an in-stream
    /// error event, `Timeout`, `Decode`, `Protocol`, ...). A mid-body
    /// transport failure was yielded once as `Transport`; here it is reported
    /// as `StreamEnded` because `reqwest::Error` cannot be duplicated. Before
    /// the stream finished it is `Err(StreamEnded)`. [`snapshot`](Self::snapshot)
    /// still exposes the partial message.
    pub fn final_message(&self) -> Result<&Message, Error> {
        match (&self.final_msg, &self.failure) {
            (Some(m), _) => Ok(m),
            (None, Some(e)) => Err(duplicate(e)),
            (None, None) => Err(Error::StreamEnded),
        }
    }

    /// Like [`final_message`](Self::final_message) but consumes the stream.
    pub fn into_final_message(self) -> Result<Message, Error> {
        let MessageStream {
            final_msg, failure, ..
        } = self;
        match (final_msg, failure) {
            (Some(m), _) => Ok(m),
            (None, Some(e)) => Err(e),
            (None, None) => Err(Error::StreamEnded),
        }
    }

    /// Drain the rest of the stream and return the final message.
    pub async fn collect_final(mut self) -> Result<Message, Error> {
        while let Some(item) = std::future::poll_fn(|cx| Pin::new(&mut self).poll_next(cx)).await {
            item?;
        }
        self.into_final_message()
    }

    /// Stop reading and close the connection (same as dropping).
    pub fn cancel(self) {}

    fn fail(&mut self, e: Error) {
        self.failure = Some(duplicate(&e));
        self.pending_err = Some(e);
        self.body = None;
    }

    fn feed_frames(&mut self, frames: Vec<RawFrame>) {
        for frame in frames {
            if let Some(hook) = &self.on_frame {
                hook(&frame);
            }
            let event = match parse_frame(&frame) {
                Ok(Some(event)) => event,
                Ok(None) => continue,
                Err(e) => return self.fail(e),
            };
            if let Err(e) = self.acc.apply(&event) {
                return self.fail(e);
            }
            match &event {
                StreamEvent::Error { error, .. } => {
                    let e = Error::Api {
                        error: error.clone(),
                        raw: frame.data.clone(),
                    };
                    self.pending.push_back(event);
                    return self.fail(e);
                }
                StreamEvent::MessageStop { .. } => {
                    self.pending.push_back(event);
                    self.finished = true;
                    self.body = None;
                    match self.acc.finish() {
                        Ok(m) => self.final_msg = Some(m),
                        Err(e) => self.fail(e),
                    }
                    return;
                }
                _ => self.pending.push_back(event),
            }
        }
    }
}

fn duplicate(e: &Error) -> Error {
    match e {
        Error::Api { error, raw } => Error::Api {
            error: error.clone(),
            raw: raw.clone(),
        },
        Error::Timeout(k) => Error::Timeout(*k),
        Error::FrameTooLarge => Error::FrameTooLarge,
        Error::Cancelled => Error::Cancelled,
        Error::Protocol(s) => Error::Protocol(s.clone()),
        Error::Config(s) => Error::Config(s.clone()),
        Error::Decode { raw_frame, .. } => match serde_json::from_str::<Value>(raw_frame) {
            Err(source) => Error::Decode {
                source,
                raw_frame: raw_frame.clone(),
            },
            Ok(_) => Error::StreamEnded,
        },
        _ => Error::StreamEnded,
    }
}

impl Stream for MessageStream {
    type Item = Result<StreamEvent, Error>;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let this = self.get_mut();
        loop {
            if let Some(event) = this.pending.pop_front() {
                return Poll::Ready(Some(Ok(event)));
            }
            if let Some(e) = this.pending_err.take() {
                return Poll::Ready(Some(Err(e)));
            }
            let Some(body) = this.body.as_mut() else {
                return Poll::Ready(None);
            };
            match body.as_mut().poll_next(cx) {
                Poll::Ready(Some(Ok(chunk))) => {
                    if let Some(idle) = this.idle.as_mut() {
                        idle.sleep.as_mut().reset(Instant::now() + idle.after);
                    }
                    this.feed_chunk(&chunk);
                }
                Poll::Ready(Some(Err(e))) => this.fail(e),
                Poll::Ready(None) => {
                    match this.parser.finish() {
                        Ok(frames) => this.feed_frames(frames),
                        Err(e) => this.fail(e),
                    }
                    if !this.finished && this.pending_err.is_none() {
                        this.fail(Error::StreamEnded);
                    }
                    this.body = None;
                }
                Poll::Pending => {
                    if let Some(idle) = this.idle.as_mut()
                        && idle.sleep.as_mut().poll(cx).is_ready()
                    {
                        this.fail(Error::Timeout(TimeoutKind::Idle));
                        continue;
                    }
                    return Poll::Pending;
                }
            }
        }
    }
}
