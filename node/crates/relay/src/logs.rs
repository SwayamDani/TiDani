//! The bounded buffer of log lines the node forwards while an admin watches it
//! (`relay/log_stream.py`): the last [`LOG_BUFFER_LINES`] lines, always kept, sent as
//! `log_line` frames only between `watch_start` and `watch_stop`.
//!
//! One difference from the Python buffer, on purpose: lines carry a sequence number, so the
//! forwarder keeps sending after the buffer has wrapped. The Python forwarder counts by
//! position in a deque that stops growing at 200, so after 200 lines it forwards nothing
//! more (README, "Findings").
//!
//! What goes into a line is the caller's concern (the aligner's `nodelog` puts only a fixed
//! message and fields marked streamable into it: RFC 0002 §10 keeps paths, SQL and query
//! text out). Whether lines are sent at all is the owner's setting,
//! [`crate::egress::Egress::log_watch`], off by default: without it `watch_start` is ignored.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

use crate::frames::LogLine;

/// Lines kept.
pub const LOG_BUFFER_LINES: usize = 200;

#[derive(Debug, Default)]
struct Inner {
    next: u64,
    lines: VecDeque<(u64, LogLine)>,
}

/// The buffer and the watching flag, shared by the whole process.
#[derive(Debug, Default)]
pub struct LogBuffer {
    inner: Mutex<Inner>,
    watching: AtomicBool,
}

impl LogBuffer {
    fn push(&self, line: LogLine) {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let seq = inner.next;
        inner.next += 1;
        inner.lines.push_back((seq, line));
        while inner.lines.len() > LOG_BUFFER_LINES {
            inner.lines.pop_front();
        }
    }

    /// Record a formatted line, stamped `ts` (Unix seconds). Safe from any thread.
    pub fn record(&self, line: String, ts: f64) {
        self.push(LogLine::new(line, ts, None));
    }

    /// Mark the point the node became ready to serve.
    pub fn record_ready(&self, ts: f64) {
        self.push(LogLine::new("node is ready".to_string(), ts, Some("ready")));
    }

    /// Whether an admin is watching.
    pub fn is_watching(&self) -> bool {
        self.watching.load(Ordering::SeqCst)
    }

    /// Set by `watch_start` / `watch_stop`. It outlives a connection, as in the Python client.
    pub fn set_watching(&self, on: bool) {
        self.watching.store(on, Ordering::SeqCst);
    }

    /// The lines from sequence `from` on, and the sequence to continue from.
    pub fn since(&self, from: u64) -> (Vec<LogLine>, u64) {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let lines = inner.lines.iter().filter(|(s, _)| *s >= from).map(|(_, l)| l.clone()).collect();
        (lines, inner.next)
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    #[test]
    fn the_buffer_is_bounded_and_forwarding_survives_the_wrap() {
        let b = LogBuffer::default();
        for i in 0..250 {
            b.record(format!("l{i}"), 1.0);
        }
        let (all, next) = b.since(0);
        assert_eq!(all.len(), LOG_BUFFER_LINES);
        assert_eq!(all[0].line, "l50");
        b.record("after".into(), 2.0);
        let (new, _) = b.since(next);
        assert_eq!(new.len(), 1);
        assert_eq!(new[0].line, "after");
        b.record_ready(3.0);
        let (ready, _) = b.since(next + 1);
        assert_eq!(serde_json::to_value(&ready[0]).unwrap()["phase"], "ready");
    }
}
