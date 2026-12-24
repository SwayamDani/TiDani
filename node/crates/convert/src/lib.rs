//! File converters for the node (RFC 0002 §5): a format registry, converters
//! that turn a file into converted text plus an element stream, typed
//! outcomes that map onto the ledger, and an isolated worker process that
//! runs them under a wall-clock timeout and a memory ceiling.
//!
//! In-process: [`convert::convert_file`] with a [`emit::Sink`]. Isolated
//! (how the node should run it): [`isolate::convert_isolated`], which
//! re-invokes a worker binary that calls [`worker::run`].
#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used, clippy::panic))]

pub mod alloc;
pub mod convert;
pub mod document;
pub mod emit;
pub mod formats;
pub mod isolate;
pub mod outcome;
pub mod registry;
pub mod sniff;
pub mod textenc;
pub mod worker;

pub use convert::{convert_bytes, convert_file, Options};
pub use emit::{Collected, Sink, SinkError};
pub use outcome::{Conversion, FailureKind, Outcome, SkipReason};
