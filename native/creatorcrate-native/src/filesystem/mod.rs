//! The shared native filesystem implementation used by every native operation.

pub mod birth;
pub mod directory;
#[cfg_attr(not(test), expect(dead_code, reason = "dormant until callers migrate"))]
pub mod movement;
#[cfg_attr(not(test), expect(dead_code, reason = "dormant until callers migrate"))]
pub mod publish;
pub mod read;
pub mod removal;
#[cfg_attr(not(test), expect(dead_code, reason = "dormant until callers migrate"))]
pub mod replacement;
pub mod workspace;
