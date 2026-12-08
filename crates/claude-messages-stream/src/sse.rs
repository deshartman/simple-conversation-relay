//! Hand-rolled, IO-free Server-Sent Events parser.
//!
//! Lines end at `\n`, `\r\n` or a lone `\r` (WHATWG SSE). Only the raw bytes
//! `0x0A` and `0x0D` terminate a line, so U+2028, U+2029 and U+0085 stay in the
//! payload. UTF-8 is decoded per complete line, so a chunk boundary inside a
//! code point is harmless. A `\r` at the very end of the buffered input is held
//! until the next byte shows whether `\n` follows (or the stream ends).

use bytes::{Bytes, BytesMut};

use crate::error::Error;

/// Default guard for one line or one frame: 16 MiB.
pub const DEFAULT_MAX_FRAME_SIZE: usize = 16 * 1024 * 1024;

/// One dispatched SSE frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawFrame {
    /// Value of the last `event:` field, if any (empty counts as none).
    pub event: Option<String>,
    /// `data:` lines joined with `\n`.
    pub data: String,
    /// The frame exactly as received (all lines with their terminators,
    /// including comments and the blank line; a leading BOM is excluded).
    pub raw: Bytes,
}

/// Incremental SSE parser. Feed chunks with [`push`](Self::push), then call
/// [`finish`](Self::finish) at end of input.
#[derive(Debug)]
pub struct SseParser {
    buf: BytesMut,
    scanned: usize,
    first_line: bool,
    event: Option<String>,
    data: Option<String>,
    raw: Vec<u8>,
    max: usize,
    failed: bool,
}

impl Default for SseParser {
    fn default() -> Self {
        Self::new()
    }
}

impl SseParser {
    /// New parser with the default 16 MiB guard.
    pub fn new() -> Self {
        Self::with_max_frame_size(DEFAULT_MAX_FRAME_SIZE)
    }

    /// New parser with a custom line/frame size guard in bytes.
    pub fn with_max_frame_size(max: usize) -> Self {
        Self {
            buf: BytesMut::new(),
            scanned: 0,
            first_line: true,
            event: None,
            data: None,
            raw: Vec::new(),
            max,
            failed: false,
        }
    }

    /// Feed one chunk; returns the frames it completed.
    pub fn push(&mut self, chunk: &[u8]) -> Result<Vec<RawFrame>, Error> {
        if self.failed {
            return Err(Error::FrameTooLarge);
        }
        self.buf.extend_from_slice(chunk);
        let mut out = Vec::new();
        self.drain(false, &mut out)?;
        if self.raw.len() + self.buf.len() > self.max {
            self.failed = true;
            return Err(Error::FrameTooLarge);
        }
        Ok(out)
    }

    /// Signal end of input: a held `\r` becomes a terminator, an unterminated
    /// last line is processed and a pending frame with data is dispatched.
    pub fn finish(&mut self) -> Result<Vec<RawFrame>, Error> {
        if self.failed {
            return Err(Error::FrameTooLarge);
        }
        let mut out = Vec::new();
        self.drain(true, &mut out)?;
        if !self.buf.is_empty() {
            let line = self.buf.split();
            self.scanned = 0;
            self.line(&line, line.len(), &mut out);
        }
        if self.data.is_some() {
            self.dispatch(&mut out);
        }
        Ok(out)
    }

    fn drain(&mut self, eof: bool, out: &mut Vec<RawFrame>) -> Result<(), Error> {
        loop {
            let Some(rel) = self.buf[self.scanned..]
                .iter()
                .position(|b| matches!(b, b'\n' | b'\r'))
            else {
                self.scanned = self.buf.len();
                return Ok(());
            };
            let end = self.scanned + rel;
            let mut term = 1;
            if self.buf[end] == b'\r' {
                if end + 1 == self.buf.len() {
                    if !eof {
                        // Hold: the next byte may be the `\n` of a CRLF.
                        self.scanned = end;
                        return Ok(());
                    }
                } else if self.buf[end + 1] == b'\n' {
                    term = 2;
                }
            }
            let line = self.buf.split_to(end + term);
            self.scanned = 0;
            self.line(&line, end, out);
            if self.raw.len() > self.max {
                self.failed = true;
                return Err(Error::FrameTooLarge);
            }
        }
    }

    /// Process one line. `full` is the line with its terminator, `len` the
    /// length of the content before the terminator.
    fn line(&mut self, full: &[u8], len: usize, out: &mut Vec<RawFrame>) {
        let mut full = full;
        let mut content = &full[..len];
        if self.first_line {
            self.first_line = false;
            if let Some(rest) = content.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
                content = rest;
                full = &full[3..];
            }
        }
        self.raw.extend_from_slice(full);
        if content.is_empty() {
            self.dispatch(out);
            return;
        }
        if content[0] == b':' {
            return;
        }
        let (name, value) = match content.iter().position(|&b| b == b':') {
            Some(i) => {
                let v = &content[i + 1..];
                (&content[..i], v.strip_prefix(b" ").unwrap_or(v))
            }
            None => (content, &b""[..]),
        };
        match name {
            b"event" => {
                let v = String::from_utf8_lossy(value).into_owned();
                self.event = if v.is_empty() { None } else { Some(v) };
            }
            b"data" => {
                let v = String::from_utf8_lossy(value);
                match &mut self.data {
                    Some(d) => {
                        d.push('\n');
                        d.push_str(&v);
                    }
                    None => self.data = Some(v.into_owned()),
                }
            }
            _ => {} // id, retry and unknown fields are parsed and ignored
        }
    }

    fn dispatch(&mut self, out: &mut Vec<RawFrame>) {
        let event = self.event.take();
        let data = self.data.take();
        let raw = std::mem::take(&mut self.raw);
        if let Some(data) = data {
            out.push(RawFrame {
                event,
                data,
                raw: Bytes::from(raw),
            });
        }
    }
}
