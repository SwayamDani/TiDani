//! The validated-SQL path: SQL written elsewhere (RFC 0002 decision 4: the
//! cloud model, against schema cards) is validated here and run read-only
//! under row, byte, time and memory caps. The node never writes SQL from a
//! question itself and never runs a model.

pub mod exec;
pub mod validate;

pub use exec::{CellValue, QueryError, QueryOptions, QueryResult, StaleFile, TableRef, Truncation};
pub use validate::{validate, Rejection, Validated, ALLOWED_FUNCTIONS};
