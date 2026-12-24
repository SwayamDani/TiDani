// Platforms without an implementation (the node targets Linux, macOS and Windows).

use super::{Applied, PriorityError};

/// Nothing to remember.
#[derive(Debug)]
pub struct Saved;

pub fn enter() -> Result<(Saved, Applied), PriorityError> {
    Err(PriorityError::Unsupported)
}

pub fn restore(_saved: Saved) -> bool {
    true
}

pub fn lower_process() -> Result<(), PriorityError> {
    Err(PriorityError::Unsupported)
}
