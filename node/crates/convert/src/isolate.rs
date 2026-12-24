//! The parent side: run one conversion in a worker process under a
//! wall-clock timeout and a memory ceiling, streaming its frames into a
//! [`Sink`]. See [`crate::worker`] for the protocol.
//!
//! - **Timeout.** A watchdog thread owns the child and polls `try_wait`
//!   every 10 ms; at the deadline it calls `Child::kill` (SIGKILL on Unix,
//!   `TerminateProcess` on Windows) and reaps it. Killing closes the pipe,
//!   so the frame reader returns. Tested on Linux only.
//! - **Memory.** The worker's global allocator refuses allocations over
//!   the ceiling ([`crate::alloc`]); the abort that follows is recognised
//!   from the worker's stderr and recorded as `memory_ceiling`.
//! - **Crashes.** No outcome frame plus a non-zero exit or a signal is
//!   `crashed`, with the exit status and the tail of stderr.
//! - **Hostile output.** Frames over [`MAX_FRAME`], text that is not
//!   UTF-8, and elements whose spans run past the text received or go
//!   backwards are `protocol` failures, and the worker is killed.
//!
//! The sink may already have received text and elements when a failure
//! is reported; a caller must discard them unless the outcome is
//! `Converted` (the index writes a file's chunks in one transaction).

use std::io::{BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};

use crate::convert::Options;
use crate::document::Element;
use crate::emit::{Sink, SinkError};
use crate::outcome::{FailureKind, Outcome, SkipReason};
use crate::worker::{Request, MAX_FRAME, TAG_ELEMENT, TAG_OUTCOME, TAG_TEXT};

/// How to start a worker: the program and the arguments that select worker
/// mode (for the node binary, its own path and e.g. `["convert-worker"]`).
#[derive(Debug, Clone)]
pub struct WorkerCommand {
    /// Program.
    pub program: PathBuf,
    /// Arguments.
    pub args: Vec<String>,
    /// Extra environment variables.
    pub env: Vec<(String, String)>,
}

/// Limits for one isolated conversion.
#[derive(Debug, Clone)]
pub struct Limits {
    /// Wall-clock time from spawn to exit.
    pub timeout: Duration,
    /// Worker heap ceiling.
    pub memory_bytes: u64,
}

impl Default for Limits {
    fn default() -> Self {
        Limits { timeout: Duration::from_secs(120), memory_bytes: 1 << 30 }
    }
}

/// The marker Rust's allocation-error handler prints before aborting.
const OOM_MARKER: &str = "memory allocation of";

struct Ended {
    status: Option<ExitStatus>,
    timed_out: bool,
}

fn read_exact_or_eof(r: &mut dyn Read, buf: &mut [u8]) -> std::io::Result<bool> {
    let mut got = 0;
    while got < buf.len() {
        let n = r.read(&mut buf[got..])?;
        if n == 0 {
            if got == 0 {
                return Ok(false);
            }
            return Err(std::io::Error::new(std::io::ErrorKind::UnexpectedEof, "truncated frame"));
        }
        got += n;
    }
    Ok(true)
}

/// Converts `path` in a worker process.
pub fn convert_isolated(
    cmd: &WorkerCommand,
    path: &Path,
    opts: &Options,
    limits: &Limits,
    sink: &mut dyn Sink,
) -> Outcome {
    let started = Instant::now();
    let mut command = Command::new(&cmd.program);
    command.args(&cmd.args).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
    for (k, v) in &cmd.env {
        command.env(k, v);
    }
    let mut child = match command.spawn() {
        Ok(c) => c,
        Err(e) => return Outcome::failed(None, FailureKind::Io, format!("cannot start worker: {e}")),
    };
    let req = Request { path: path.to_path_buf(), options: opts.clone(), memory_limit: Some(limits.memory_bytes) };
    if let Some(mut stdin) = child.stdin.take() {
        let line = serde_json::to_vec(&req).unwrap_or_default();
        // A worker that dies at once closes the pipe; that is seen below.
        let _ = stdin.write_all(&line);
    }
    let Some(stdout) = child.stdout.take() else {
        let _ = child.kill();
        let _ = child.wait();
        return Outcome::failed(None, FailureKind::Io, "worker has no stdout");
    };
    let stderr = child.stderr.take();
    let err_thread = std::thread::spawn(move || {
        let mut tail: Vec<u8> = Vec::new();
        if let Some(mut e) = stderr {
            let mut buf = [0u8; 4096];
            while let Ok(n) = e.read(&mut buf) {
                if n == 0 {
                    break;
                }
                tail.extend_from_slice(&buf[..n]);
                if tail.len() > 16 << 10 {
                    let cut = tail.len() - (8 << 10);
                    tail.drain(..cut);
                }
            }
        }
        String::from_utf8_lossy(&tail).into_owned()
    });
    let cancel = Arc::new(AtomicBool::new(false));
    let (tx, rx) = mpsc::channel::<Ended>();
    let deadline = started + limits.timeout;
    let watchdog = {
        let cancel = cancel.clone();
        std::thread::spawn(move || {
            let mut timed_out = false;
            let status = loop {
                match child.try_wait() {
                    Ok(Some(s)) => break Some(s),
                    Ok(None) => {}
                    Err(_) => break None,
                }
                let now = Instant::now();
                if now >= deadline || cancel.load(Ordering::Relaxed) {
                    timed_out = now >= deadline;
                    let _ = child.kill();
                    break child.wait().ok();
                }
                std::thread::sleep(Duration::from_millis(10));
            };
            let _ = tx.send(Ended { status, timed_out });
        })
    };

    let mut reader = BufReader::with_capacity(1 << 16, stdout);
    let mut text_len = 0usize;
    let mut last_start = 0usize;
    let mut outcome: Option<Outcome> = None;
    let mut local_failure: Option<Outcome> = None;
    let mut header = [0u8; 5];
    let mut payload = Vec::new();
    loop {
        match read_exact_or_eof(&mut reader, &mut header) {
            Ok(true) => {}
            Ok(false) => break,
            Err(e) => {
                if outcome.is_none() {
                    local_failure.get_or_insert(Outcome::failed(None, FailureKind::Protocol, e.to_string()));
                }
                break;
            }
        }
        let tag = header[0];
        let len = u32::from_le_bytes([header[1], header[2], header[3], header[4]]);
        if len > MAX_FRAME {
            local_failure = Some(Outcome::failed(None, FailureKind::Protocol, format!("frame of {len} bytes")));
            break;
        }
        payload.resize(len as usize, 0);
        match read_exact_or_eof(&mut reader, &mut payload) {
            Ok(true) => {}
            Ok(false) if len == 0 => {}
            _ => {
                local_failure = Some(Outcome::failed(None, FailureKind::Protocol, "truncated frame"));
                break;
            }
        }
        let step: Result<(), Outcome> = match tag {
            TAG_TEXT => match std::str::from_utf8(&payload) {
                Ok(s) => {
                    text_len += s.len();
                    sink.text(s).map_err(sink_outcome)
                }
                Err(_) => Err(Outcome::failed(None, FailureKind::Protocol, "text frame is not UTF-8")),
            },
            TAG_ELEMENT => match serde_json::from_slice::<Element>(&payload) {
                Ok(e) if e.span.start <= e.span.end && e.span.end <= text_len && e.span.start >= last_start => {
                    last_start = e.span.start;
                    sink.element(e).map_err(sink_outcome)
                }
                Ok(e) => Err(Outcome::failed(
                    None,
                    FailureKind::Protocol,
                    format!("element span {:?} outside text of {text_len} bytes", e.span),
                )),
                Err(e) => Err(Outcome::failed(None, FailureKind::Protocol, format!("bad element: {e}"))),
            },
            TAG_OUTCOME => match serde_json::from_slice::<Outcome>(&payload) {
                Ok(o) => {
                    outcome = Some(o);
                    Ok(())
                }
                Err(e) => Err(Outcome::failed(None, FailureKind::Protocol, format!("bad outcome: {e}"))),
            },
            t => Err(Outcome::failed(None, FailureKind::Protocol, format!("unknown frame tag {t}"))),
        };
        if let Err(o) = step {
            local_failure = Some(o);
            break;
        }
    }
    if local_failure.is_some() {
        cancel.store(true, Ordering::Relaxed);
    }
    drop(reader);
    let ended = rx.recv().unwrap_or(Ended { status: None, timed_out: false });
    let _ = watchdog.join();
    let stderr_tail = err_thread.join().unwrap_or_default();
    let tail =
        stderr_tail.trim().lines().rev().take(5).collect::<Vec<_>>().into_iter().rev().collect::<Vec<_>>().join(" / ");

    if ended.timed_out {
        return Outcome::failed(None, FailureKind::Timeout, format!("worker killed after {:?}", limits.timeout));
    }
    if let Some(f) = local_failure {
        return f;
    }
    match outcome {
        // An outcome frame is the worker's last word even if it then
        // failed to exit cleanly.
        Some(o) => o,
        None if stderr_tail.contains(OOM_MARKER) => Outcome::failed(
            None,
            FailureKind::MemoryCeiling,
            format!("worker went over the {}-byte heap ceiling", limits.memory_bytes),
        ),
        None => Outcome::failed(
            None,
            FailureKind::Crashed,
            format!(
                "worker exited without an outcome ({}){}",
                ended.status.map(|s| s.to_string()).unwrap_or_else(|| "unknown status".into()),
                if tail.is_empty() { String::new() } else { format!(": {tail}") }
            ),
        ),
    }
}

fn sink_outcome(e: SinkError) -> Outcome {
    match e {
        SinkError::TooLarge(n) => {
            Outcome::skipped(None, SkipReason::TooLarge, format!("converted text over {n} bytes"))
        }
        SinkError::Closed(m) => Outcome::failed(None, FailureKind::Io, m),
    }
}
