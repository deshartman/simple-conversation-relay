//! The live event stream: body chunks -> `EventPipeline` -> events, with the idle
//! timeout. A plain state machine that owns the response body: dropping it closes the
//! connection (or resets the HTTP/2 stream). No background task is spawned.

use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::Duration;

use bytes::Bytes;
use futures_util::Stream;
use tokio::time::{Instant, Sleep, sleep};

use crate::error::{Error, TimeoutKind};
use crate::event::Event;
use crate::pipeline::EventPipeline;
use crate::transport::BodyStream;

/// A stream of events from one response. Yields `Err` items for decode problems
/// without ending; it ends after a terminal event, `[DONE]`, an in-stream API error
/// (see [`Error::Api`]), a transport error or an idle timeout.
pub struct ResponseStream {
    pipeline: EventPipeline,
    body: BodyStream,
    body_done: bool,
    idle: Option<Duration>,
    sleep: Option<Pin<Box<Sleep>>>,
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
    ) -> Self {
        let mut pipeline = EventPipeline::new(max_frame_size);
        pipeline.push(&first_chunk);
        ResponseStream {
            pipeline,
            body,
            body_done: false,
            idle,
            sleep: idle.map(|d| Box::pin(sleep(d))),
        }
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
            match this.body.as_mut().poll_next(cx) {
                Poll::Ready(Some(Ok(chunk))) => {
                    if let (Some(s), Some(d)) = (this.sleep.as_mut(), this.idle) {
                        s.as_mut().reset(Instant::now() + d);
                    }
                    this.pipeline.push(&chunk);
                }
                Poll::Ready(Some(Err(e))) => {
                    this.body_done = true;
                    this.pipeline.fail(Error::Transport {
                        source: e,
                        retryable: false,
                    });
                }
                Poll::Ready(None) => {
                    this.body_done = true;
                    this.pipeline.finish_eof();
                }
                Poll::Pending => {
                    if let Some(s) = this.sleep.as_mut()
                        && s.as_mut().poll(cx).is_ready()
                    {
                        this.body_done = true;
                        this.pipeline.fail(Error::Timeout(TimeoutKind::Idle));
                        continue;
                    }
                    return Poll::Pending;
                }
            }
        }
    }
}
