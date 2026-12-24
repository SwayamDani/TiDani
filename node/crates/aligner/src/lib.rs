//! The aligner: the node binary that wires the library crates into a working node
//! (RFC 0002 §14.2). See the README for the architecture, the pipeline and the local API.
#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used, clippy::panic))]

pub mod access;
pub mod api;
pub mod cli;
pub mod drive;
pub mod egress;
pub mod handler;
pub mod hot;
pub mod ingestor;
pub mod keys;
pub mod levels;
pub mod links;
pub mod mentions;
pub mod node;
pub mod nodelog;
pub mod paths;
pub mod pipeline;
pub mod profile;
pub mod routing;
pub mod routing_state;
pub mod serve;
pub mod sources;
pub mod swarmignore;
