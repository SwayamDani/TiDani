//! The node's tabular vertical (RFC 0002 §8.2, phase 5): spreadsheets and
//! delimited files normalised into DuckDB tables, schema cards for the cloud
//! model, and the validated read-only SQL path. See README.md.

pub mod card;
pub mod error;
pub mod infer;
pub mod layout;
pub mod lex;
pub mod normalize;
pub mod read;
mod registry;
pub mod reread;
pub mod sql;
pub mod store;

pub use error::{Error, Result};
