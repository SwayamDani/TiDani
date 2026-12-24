//! The element model of RFC 0002 §5.1, as converters emit it.
//!
//! There is one definition, `ingest::document`; this module re-exports its
//! types so converters and the isolated worker's protocol use exactly what
//! the chunker consumes. `ElementKind::Comment` and `Element::label` exist
//! there mainly for converters (see that module's documentation).
//!
//! Spans are byte ranges into the converted text, which is UTF-8 and built
//! by the converter; for plain UTF-8 text and Markdown the converted text is
//! the file's own bytes.

pub use ingest::document::{Element, ElementKind, Unit, UnitKind};
