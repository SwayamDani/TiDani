//! The worker side of the isolation protocol.
//!
//! The parent starts the worker (the node binary re-invoked in worker mode,
//! or `convert-worker`), writes one [`Request`] as a JSON line on its stdin
//! and closes it. The worker sets its memory ceiling, converts, and writes
//! frames to stdout as it goes:
//!
//! | tag | payload |
//! |---|---|
//! | `T` | a piece of converted text, UTF-8, at most 1 MiB, cut on a character boundary |
//! | `E` | one element, JSON; its span lies within the text sent so far |
//! | `O` | the [`Outcome`], JSON; always the last frame |
//!
//! Each frame is the tag byte, the payload length as a little-endian
//! `u32`, and the payload. Text is never held whole on either side: the
//! worker writes each piece as the converter produces it and the parent
//! hands it on. The worker exits 0 after the outcome frame; anything else
//! (no outcome, a signal, an abort) is a crash the parent records.

use std::io::{BufWriter, Read, Write};
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::convert::{self, Options};
use crate::document::Element;
use crate::emit::{Sink, SinkError};
use crate::outcome::{FailureKind, Outcome};

/// Frame tag: text.
pub const TAG_TEXT: u8 = b'T';
/// Frame tag: element.
pub const TAG_ELEMENT: u8 = b'E';
/// Frame tag: outcome.
pub const TAG_OUTCOME: u8 = b'O';
/// Largest frame accepted.
pub const MAX_FRAME: u32 = 16 << 20;

/// What the parent asks for.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Request {
    /// The file.
    pub path: PathBuf,
    /// Conversion limits.
    pub options: Options,
    /// Heap ceiling in bytes, applied before anything is read.
    pub memory_limit: Option<u64>,
}

/// Writes one frame.
pub fn write_frame(w: &mut dyn Write, tag: u8, payload: &[u8]) -> std::io::Result<()> {
    let len = u32::try_from(payload.len()).map_err(|_| std::io::Error::other("frame too large"))?;
    w.write_all(&[tag])?;
    w.write_all(&len.to_le_bytes())?;
    w.write_all(payload)
}

struct FrameSink<W: Write> {
    w: W,
}

impl<W: Write> Sink for FrameSink<W> {
    fn text(&mut self, piece: &str) -> Result<(), SinkError> {
        write_frame(&mut self.w, TAG_TEXT, piece.as_bytes()).map_err(|e| SinkError::Closed(e.to_string()))
    }
    fn element(&mut self, element: Element) -> Result<(), SinkError> {
        let json = serde_json::to_vec(&element).map_err(|e| SinkError::Closed(e.to_string()))?;
        write_frame(&mut self.w, TAG_ELEMENT, &json).map_err(|e| SinkError::Closed(e.to_string()))
    }
}

/// Runs the worker over `input` and `output` (the process's stdin and
/// stdout). `set_memory_limit` applies the ceiling, normally
/// [`crate::alloc::Limited::set_limit`] on the binary's global allocator.
/// Returns the process exit code.
pub fn run(input: &mut dyn Read, output: &mut dyn Write, set_memory_limit: &dyn Fn(u64)) -> i32 {
    let mut line = Vec::new();
    if input.take(1 << 20).read_to_end(&mut line).is_err() {
        return 2;
    }
    let req: Request = match serde_json::from_slice(&line) {
        Ok(r) => r,
        Err(e) => {
            let o = Outcome::failed(None, FailureKind::Protocol, format!("bad request: {e}"));
            let _ = write_frame(output, TAG_OUTCOME, &serde_json::to_vec(&o).unwrap_or_default());
            return 2;
        }
    };
    if let Some(m) = req.memory_limit {
        set_memory_limit(m);
    }
    let mut sink = FrameSink { w: BufWriter::with_capacity(1 << 16, output) };
    let outcome = convert::convert_file(&req.path, &req.options, &mut sink);
    let json = serde_json::to_vec(&outcome).unwrap_or_default();
    if write_frame(&mut sink.w, TAG_OUTCOME, &json).and_then(|_| sink.w.flush()).is_err() {
        return 3;
    }
    0
}
