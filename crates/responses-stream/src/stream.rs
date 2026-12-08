//! The live streams: body chunks -> frames (-> events), with the idle timeout. Plain
//! state machines that own the response body: dropping one closes the connection (or
//! resets the HTTP/2 stream). No background task is spawned.

use std::collections::VecDeque;
use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::Duration;

use bytes::Bytes;
use futures_util::Stream;
use tokio::time::{Instant, Sleep, sleep};

use crate::client::FrameHook;
use crate::error::{Error, TimeoutKind};
use crate::event::Event;
use crate::pipeline::{EventPipeline, sse_error};
use crate::sse::{RawFrame, SseDecoder, SseError};
use crate::transport::BodyStream;

/// The response body plus the between-chunks idle timeout.
struct IdleBody {
    body: BodyStream,
    idle: Option<Duration>,
    sleep: Option<Pin<Box<Sleep>>>,
}

impl IdleBody {
    fn new(body: BodyStream, idle: Option<Duration>) -> Self {
        IdleBody {
            body,
            idle,
            sleep: idle.map(|d| Box::pin(sleep(d))),
        }
    }

    /// Next chunk; `Some(Err(_))` is a transport error or the idle timeout (the caller
    /// ends the stream after it); `None` is a clean end of body.
    fn poll_chunk(&mut self, cx: &mut Context<'_>) -> Poll<Option<Result<Bytes, Error>>> {
        match self.body.as_mut().poll_next(cx) {
            Poll::Ready(Some(Ok(chunk))) => {
                if let (Some(s), Some(d)) = (self.sleep.as_mut(), self.idle) {
                    s.as_mut().reset(Instant::now() + d);
                }
                Poll::Ready(Some(Ok(chunk)))
            }
            Poll::Ready(Some(Err(e))) => Poll::Ready(Some(Err(Error::Transport {
                source: e,
                retryable: false,
            }))),
            Poll::Ready(None) => Poll::Ready(None),
            Poll::Pending => {
                if let Some(s) = self.sleep.as_mut()
                    && s.as_mut().poll(cx).is_ready()
                {
                    return Poll::Ready(Some(Err(Error::Timeout(TimeoutKind::Idle))));
                }
                Poll::Pending
            }
        }
    }
}

/// A stream of events from one response. Yields `Err` items for decode problems
/// without ending; it ends after a terminal event, `[DONE]`, an in-stream API error
/// (see [`Error::Api`]), a transport error or an idle timeout.
///
/// Dropping it (or calling [`ResponseStream::cancel`]) closes the connection: an
/// HTTP/1.1 socket is closed, an HTTP/2 stream is reset (a pooled h2 connection stays
/// open for other requests).
pub struct ResponseStream {
    pipeline: EventPipeline,
    body: IdleBody,
    body_done: bool,
}

impl std::fmt::Debug for ResponseStream {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ResponseStream").finish_non_exhaustive()
    }
}

impl ResponseStream {
    /// `first_chunk` is the first non-empty body chunk, already received by the
    /// retry phase.
    pub(crate) fn new(
        body: BodyStream,
        first_chunk: Bytes,
        idle: Option<Duration>,
        max_frame_size: Option<usize>,
        on_frame: Option<FrameHook>,
    ) -> Self {
        let mut pipeline = EventPipeline::new(max_frame_size);
        pipeline.set_frame_hook(on_frame);
        pipeline.push(&first_chunk);
        ResponseStream {
            pipeline,
            body: IdleBody::new(body, idle),
            body_done: false,
        }
    }

    /// Stop reading and close the connection. Exactly the same as dropping the stream.
    pub fn cancel(self) {
        drop(self);
    }
}

impl Stream for ResponseStream {
    type Item = Result<Event, Error>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let this = &mut *self;
        loop {
            if let Some(item) = this.pipeline.next_item() {
                return Poll::Ready(Some(item));
            }
            if this.pipeline.is_finished() || this.body_done {
                return Poll::Ready(None);
            }
            match this.body.poll_chunk(cx) {
                Poll::Ready(Some(Ok(chunk))) => this.pipeline.push(&chunk),
                Poll::Ready(Some(Err(e))) => {
                    this.body_done = true;
                    this.pipeline.fail(e);
                }
                Poll::Ready(None) => {
                    this.body_done = true;
                    this.pipeline.finish_eof();
                }
                Poll::Pending => return Poll::Pending,
            }
        }
    }
}

/// A stream of undecoded SSE frames from one response; see [`crate::Client::stream_raw`].
/// Dropping it (or calling [`RawFrameStream::cancel`]) closes the connection.
pub struct RawFrameStream {
    sse: SseDecoder,
    scratch: Vec<Result<RawFrame, SseError>>,
    queue: VecDeque<Result<RawFrame, Error>>,
    body: IdleBody,
    on_frame: Option<FrameHook>,
    done: bool,
}

impl std::fmt::Debug for RawFrameStream {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RawFrameStream").finish_non_exhaustive()
    }
}

impl RawFrameStream {
    pub(crate) fn new(
        body: BodyStream,
        first_chunk: Bytes,
        idle: Option<Duration>,
        max_frame_size: Option<usize>,
        on_frame: Option<FrameHook>,
    ) -> Self {
        let mut s = RawFrameStream {
            sse: match max_frame_size {
                Some(max) => SseDecoder::with_max_frame_size(max),
                None => SseDecoder::new(),
            },
            scratch: Vec::new(),
            queue: VecDeque::new(),
            body: IdleBody::new(body, idle),
            on_frame,
            done: false,
        };
        s.push(&first_chunk);
        s
    }

    /// Stop reading and close the connection. Exactly the same as dropping the stream.
    pub fn cancel(self) {
        drop(self);
    }

    fn push(&mut self, chunk: &[u8]) {
        self.sse.push(chunk, &mut self.scratch);
        self.drain();
    }

    fn drain(&mut self) {
        for item in std::mem::take(&mut self.scratch) {
            match item {
                Ok(frame) => {
                    if let Some(hook) = &self.on_frame {
                        hook(&frame);
                    }
                    self.queue.push_back(Ok(frame));
                }
                Err(e) => self.queue.push_back(Err(sse_error(e))),
            }
        }
    }
}

impl Stream for RawFrameStream {
    type Item = Result<RawFrame, Error>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let this = &mut *self;
        loop {
            if let Some(item) = this.queue.pop_front() {
                return Poll::Ready(Some(item));
            }
            if this.done {
                return Poll::Ready(None);
            }
            match this.body.poll_chunk(cx) {
                Poll::Ready(Some(Ok(chunk))) => this.push(&chunk),
                Poll::Ready(Some(Err(e))) => {
                    this.done = true;
                    this.queue.push_back(Err(e));
                }
                Poll::Ready(None) => {
                    this.done = true;
                    this.sse.finish(&mut this.scratch);
                    this.drain();
                }
                Poll::Pending => return Poll::Pending,
            }
        }
    }
}
