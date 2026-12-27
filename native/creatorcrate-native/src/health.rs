//! Whether the application database answers.
//!
//! Asked with a request of its own ([`READ`]) for the application's
//! unauthenticated health page, so it takes nothing (no member beside its type
//! and id, an authority as little as a name or a statement) and tells nothing
//! but that the database was read: no version, no path, no generation, and of
//! a failure only that there was one. It is one of the read service's small
//! reads and is refused like them while there is no room for it, the session
//! retires or the database is being replaced.

use serde_json::json;

use crate::reads::Read;
use crate::specification::json::Node;

pub const READ: &str = "health_read";
/// What it is answered with when the database cannot be read.
const READ_FAILED: &str = "health_unavailable";
const UNREADABLE: &str = "the application database cannot be read";

/// The read the request `payload`, accepted JSON, asks for.
pub fn read(payload: &[u8]) -> Result<Read, (&'static str, String)> {
    if Node::root(payload).members().any(|member| !matches!(member.key.text().as_deref(), Some("type" | "id"))) {
        return Err(("malformed_message", format!("\"{READ}\" takes nothing")));
    }
    Ok(Box::new(|store| store.answers().map(|()| json!({ "type": "health" })).map_err(|_| (READ_FAILED, UNREADABLE.to_owned()))))
}
