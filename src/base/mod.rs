//! What every feature stands on. Nothing here knows about any of them.

#[allow(dead_code)] // `ENABLED` isn't used by tests
pub mod gate;
pub mod messages;
#[allow(dead_code)]
pub mod notices;
pub mod redact;
#[allow(dead_code)]
pub mod refs;
pub mod storage;
