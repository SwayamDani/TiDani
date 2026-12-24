// Platforms without an implementation: every signal is unknown.

use super::Sample;

pub struct Platform;

impl Platform {
    pub fn new() -> Platform {
        Platform
    }

    pub fn sample(&mut self) -> Sample {
        Sample::unknown()
    }
}
