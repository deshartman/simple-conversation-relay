//! Bytes in, `Result<Event, Error>` out, with the terminal-event rules. Shared by the
//! live stream and [`crate::replay`] so both behave identically.
//!
//! Rules: after `error` / `response.failed` is yielded, the next item is
//! `Err(Error::Api)` and nothing follows. `data: [DONE]` ends output. EOF (or `[DONE]`)
//! before any terminal event yields `Err(Error::StreamEnded)`. Terminal events are
//! `response.completed`, `response.failed`, `response.incomplete` and `error`.

use std::collections::VecDeque;

use crate::client::FrameHook;
use crate::error::{DecodeSource, Error};
use crate::event::{Decoded, Event, EventKind, decode_frame};
use crate::sse::{RawFrame, SseDecoder, SseError};

pub(crate) struct EventPipeline {
    sse: SseDecoder,
    frames: Vec<Result<RawFrame, SseError>>,
    queue: VecDeque<Result<Event, Error>>,
    saw_terminal: bool,
    finished: bool,
    on_frame: Option<FrameHook>,
}

/// Map a framing problem to the error callers see.
pub(crate) fn sse_error(e: SseError) -> Error {
    match e {
        SseError::InvalidUtf8 { lossy } => Error::Decode {
            raw_frame: lossy,
            source: DecodeSource::Utf8,
        },
        SseError::FrameTooLarge => Error::FrameTooLarge,
    }
}

impl EventPipeline {
    pub(crate) fn new(max_frame_size: Option<usize>) -> Self {
        EventPipeline {
            sse: match max_frame_size {
                Some(max) => SseDecoder::with_max_frame_size(max),
                None => SseDecoder::new(),
            },
            frames: Vec::new(),
            queue: VecDeque::new(),
            saw_terminal: false,
            finished: false,
            on_frame: None,
        }
    }

    /// Call `hook` with every frame before it is decoded.
    pub(crate) fn set_frame_hook(&mut self, hook: Option<FrameHook>) {
        self.on_frame = hook;
    }

    /// Feed a body chunk.
    pub(crate) fn push(&mut self, chunk: &[u8]) {
        if self.finished {
            return;
        }
        self.sse.push(chunk, &mut self.frames);
        self.drain_frames();
    }

    /// The body ended.
    pub(crate) fn finish_eof(&mut self) {
        if self.finished {
            return;
        }
        self.sse.finish(&mut self.frames);
        self.drain_frames();
        self.end();
    }

    /// Queue an error and end the stream (e.g. a transport failure mid-body).
    pub(crate) fn fail(&mut self, error: Error) {
        if !self.finished {
            self.queue.push_back(Err(error));
            self.finished = true;
        }
    }

    pub(crate) fn next_item(&mut self) -> Option<Result<Event, Error>> {
        self.queue.pop_front()
    }

    /// True once nothing more will ever be queued.
    pub(crate) fn is_finished(&self) -> bool {
        self.finished
    }

    fn end(&mut self) {
        if !self.finished {
            if !self.saw_terminal {
                self.queue.push_back(Err(Error::StreamEnded));
            }
            self.finished = true;
        }
    }

    fn drain_frames(&mut self) {
        let frames = std::mem::take(&mut self.frames);
        for frame in frames {
            if self.finished {
                break;
            }
            match frame {
                Ok(frame) => {
                    if let Some(hook) = &self.on_frame {
                        hook(&frame);
                    }
                    match decode_frame(frame) {
                        Ok(Decoded::Event(event)) => self.accept(*event),
                        Ok(Decoded::Done) => self.end(),
                        Ok(Decoded::Skip) => {}
                        Err(e) => self.queue.push_back(Err(e)),
                    }
                }
                Err(e) => self.queue.push_back(Err(sse_error(e))),
            }
        }
    }

    fn accept(&mut self, event: Event) {
        let terminal = match event.kind() {
            EventKind::Completed { .. } => true,
            EventKind::Failed { .. } | EventKind::Error { .. } => {
                let error = Box::new(event.as_error().unwrap_or_default());
                let raw = event.raw_frame().to_owned();
                self.queue.push_back(Ok(event));
                self.queue.push_back(Err(Error::Api { error, raw }));
                self.saw_terminal = true;
                self.finished = true;
                return;
            }
            EventKind::Unknown { event_type } => event_type == "response.incomplete",
            _ => false,
        };
        if terminal {
            self.saw_terminal = true;
        }
        self.queue.push_back(Ok(event));
    }
}
