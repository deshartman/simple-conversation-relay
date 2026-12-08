//! Incremental Server-Sent Events decoder.
//!
//! Pure and synchronous: bytes in, frames out. Lines end at `\n`, `\r\n` or a
//! lone `\r`, found on raw bytes, so multi-byte UTF-8 sequences (including
//! U+2028, U+2029 and U+0085) are never split. A frame's `data` is validated
//! as UTF-8 only when the frame is dispatched.

use std::fmt;

/// Default limit for the buffered size of one frame (16 MiB).
pub const DEFAULT_MAX_FRAME_SIZE: usize = 16 * 1024 * 1024;

/// One dispatched SSE frame.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct RawFrame {
    /// The `event:` field, if present.
    pub event: Option<String>,
    /// The `data:` lines joined with `\n`.
    pub data: String,
    /// The `id:` field, if present.
    pub id: Option<String>,
    /// The `retry:` field, if present and numeric.
    pub retry: Option<u64>,
}

/// A problem found while decoding one frame. The decoder stays usable.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SseError {
    /// The frame's data was not valid UTF-8; `lossy` is for diagnostics only.
    InvalidUtf8 {
        /// Lossy rendering of the offending data.
        lossy: String,
    },
    /// The frame exceeded the configured size limit and was discarded.
    FrameTooLarge,
}

impl fmt::Display for SseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SseError::InvalidUtf8 { .. } => f.write_str("SSE frame data is not valid UTF-8"),
            SseError::FrameTooLarge => f.write_str("SSE frame exceeds the size limit"),
        }
    }
}

impl std::error::Error for SseError {}

/// Incremental SSE decoder. See the module docs.
#[derive(Debug)]
pub struct SseDecoder {
    line: Vec<u8>,
    pending_cr: bool,
    first_line: bool,
    skipping: bool,
    skip_nonblank: bool,
    max_frame_size: usize,
    event: Option<Vec<u8>>,
    id: Option<Vec<u8>>,
    retry: Option<u64>,
    data: Vec<u8>,
    has_data: bool,
}

impl Default for SseDecoder {
    fn default() -> Self {
        Self::new()
    }
}

impl SseDecoder {
    /// A decoder with the default frame size limit.
    pub fn new() -> Self {
        Self::with_max_frame_size(DEFAULT_MAX_FRAME_SIZE)
    }

    /// A decoder that rejects frames buffering more than `max` bytes.
    pub fn with_max_frame_size(max: usize) -> Self {
        SseDecoder {
            line: Vec::new(),
            pending_cr: false,
            first_line: true,
            skipping: false,
            skip_nonblank: false,
            max_frame_size: max,
            event: None,
            id: None,
            retry: None,
            data: Vec::new(),
            has_data: false,
        }
    }

    /// Feed one chunk. Completed frames (or per-frame errors) are appended to `out`.
    pub fn push(&mut self, chunk: &[u8], out: &mut Vec<Result<RawFrame, SseError>>) {
        for &b in chunk {
            if self.pending_cr {
                self.pending_cr = false;
                if b == b'\n' {
                    continue;
                }
            }
            match b {
                b'\n' => self.end_line(out),
                b'\r' => {
                    self.end_line(out);
                    self.pending_cr = true;
                }
                _ => {
                    if self.skipping {
                        self.skip_nonblank = true;
                        continue;
                    }
                    self.line.push(b);
                    if self.line.len() + self.data.len() > self.max_frame_size {
                        self.overflow(out);
                    }
                }
            }
        }
    }

    /// Signal end of input. A final frame without a trailing blank line is
    /// dispatched if it has data.
    pub fn finish(&mut self, out: &mut Vec<Result<RawFrame, SseError>>) {
        self.pending_cr = false;
        if !self.line.is_empty() {
            self.end_line(out);
        }
        self.dispatch(out);
        self.skipping = false;
    }

    fn overflow(&mut self, out: &mut Vec<Result<RawFrame, SseError>>) {
        self.reset_frame();
        self.line.clear();
        self.skipping = true;
        self.skip_nonblank = true;
        out.push(Err(SseError::FrameTooLarge));
    }

    fn end_line(&mut self, out: &mut Vec<Result<RawFrame, SseError>>) {
        let mut line = std::mem::take(&mut self.line);
        if self.first_line {
            self.first_line = false;
            if line.starts_with(&[0xEF, 0xBB, 0xBF]) {
                line.drain(..3);
            }
        }
        if self.skipping {
            // Discarding an oversize frame: only a blank line ends it.
            if !self.skip_nonblank {
                self.skipping = false;
            }
            self.skip_nonblank = false;
            return;
        }
        if line.is_empty() {
            self.dispatch(out);
        } else {
            self.process_field(&line);
        }
        line.clear();
        self.line = line;
    }

    fn process_field(&mut self, line: &[u8]) {
        if line[0] == b':' {
            return;
        }
        let (name, mut value) = match line.iter().position(|&b| b == b':') {
            Some(i) => (&line[..i], &line[i + 1..]),
            None => (line, &line[line.len()..]),
        };
        if value.first() == Some(&b' ') {
            value = &value[1..];
        }
        match name {
            b"data" => {
                if self.has_data {
                    self.data.push(b'\n');
                }
                self.data.extend_from_slice(value);
                self.has_data = true;
            }
            b"event" => self.event = Some(value.to_vec()),
            b"id" if !value.contains(&0) => self.id = Some(value.to_vec()),
            b"retry" if !value.is_empty() && value.iter().all(u8::is_ascii_digit) => {
                self.retry = std::str::from_utf8(value).ok().and_then(|s| s.parse().ok());
            }
            _ => {}
        }
    }

    fn dispatch(&mut self, out: &mut Vec<Result<RawFrame, SseError>>) {
        if !self.has_data {
            self.reset_frame();
            return;
        }
        let data = std::mem::take(&mut self.data);
        let event = self.event.take();
        let id = self.id.take();
        let retry = self.retry.take();
        self.reset_frame();
        match String::from_utf8(data) {
            Ok(data) => out.push(Ok(RawFrame {
                event: event.map(|e| String::from_utf8_lossy(&e).into_owned()),
                data,
                id: id.map(|e| String::from_utf8_lossy(&e).into_owned()),
                retry,
            })),
            Err(e) => out.push(Err(SseError::InvalidUtf8 {
                lossy: String::from_utf8_lossy(e.as_bytes()).into_owned(),
            })),
        }
    }

    fn reset_frame(&mut self) {
        self.event = None;
        self.id = None;
        self.retry = None;
        self.data.clear();
        self.has_data = false;
    }
}
