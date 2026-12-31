//! The ownership marker of a project's directory, `.creatorcrate-owner`:
//! exactly `creatorcrate-owner/1 <64 lowercase hexadecimal digits>\n`, no other
//! byte. It names no project, holds nothing of one, and is never replaced but
//! by a recovery an operator asked for.

use cap_std::fs::Dir;

use super::entry::{self, Entry, Evidence, Returned, Uncreated, Unmoved};
use super::{Directory, reason};
use crate::authentication::{fill_random, lower_hex};
use crate::recovery::job::WORKSPACE_MARKER as NAME;

const PREFIX: &str = "creatorcrate-owner/1 ";
/// More than a marker has, so that a longer file is told from one that grew.
const LIMIT: usize = 256;
/// What the name of a marker a recovery moved aside begins with.
const ASIDE: &str = ".creatorcrate-owner.quarantine-";

/// What a directory holds as its marker.
#[derive(Debug)]
pub(super) enum Marker {
    Missing,
    Valid(String, Evidence),
    Malformed(Evidence),
    /// A link or anything else that is no regular file.
    Unsafe,
    /// It could not be read, or changed while it was.
    Unavailable,
    /// The directory is gone.
    Detached,
}

/// Whether `token` has the form of one.
pub(super) fn is_token(token: &str) -> bool {
    token.len() == 64 && token.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// A new token, of 256 random bits.
pub(crate) fn new_token() -> Option<String> {
    let mut random = [0u8; 32];
    fill_random(&mut random).ok()?;
    Some(lower_hex(&random).to_string())
}

fn parse(bytes: &[u8]) -> Option<String> {
    let token = bytes.strip_prefix(PREFIX.as_bytes())?.strip_suffix(b"\n")?;
    std::str::from_utf8(token).ok().filter(|token| is_token(token)).map(str::to_owned)
}

pub(super) fn read(directory: &Directory) -> Marker {
    match entry::inspect(directory.root.dir(), NAME, LIMIT) {
        Entry::Missing => Marker::Missing,
        Entry::Detached => Marker::Detached,
        Entry::Link | Entry::Other => Marker::Unsafe,
        Entry::Changed | Entry::Unreadable => Marker::Unavailable,
        Entry::File(bytes, evidence) => match bytes.as_deref().and_then(parse) {
            Some(token) => Marker::Valid(token, evidence),
            None => Marker::Malformed(evidence),
        },
    }
}

/// Creates the marker of `token`, never over an entry of its name, and
/// confirms it.
pub(super) fn create(directory: &Directory, token: &str) -> Result<(), Uncreated> {
    create_in(directory.root.dir(), token)
}

/// Likewise in `directory`, which no project records yet.
pub(crate) fn create_in(directory: &Dir, token: &str) -> Result<(), Uncreated> {
    entry::create(directory, NAME, format!("{PREFIX}{token}\n").as_bytes()).map(drop)
}

/// A marker moved aside, by the name it has now.
#[derive(Debug)]
pub(super) struct Aside {
    name: String,
    evidence: Evidence,
}

/// Moves the marker seen as `evidence` aside, within its directory.
pub(super) fn set_aside(directory: &Directory, evidence: &Evidence) -> Result<Aside, Unmoved> {
    let name = entry::set_aside(directory.root.dir(), NAME, ASIDE, evidence, LIMIT)?;
    Ok(Aside { name, evidence: evidence.clone() })
}

/// Puts the marker moved aside back, never over an entry that has its name.
pub(super) fn put_back(directory: &Directory, aside: &Aside) -> Returned {
    entry::put_back(directory.root.dir(), &aside.name, NAME, LIMIT)
}

/// Removes the marker moved aside, only while it is still that one.
pub(super) fn discard(directory: &Directory, aside: &Aside) -> bool {
    entry::discard(directory.root.dir(), &aside.name, &aside.evidence, LIMIT)
}

/// Why a marker that was not created leaves its project as it is.
pub(super) fn uncreated(why: &Uncreated) -> super::Finding {
    match why {
        Uncreated::Remnant => super::Finding::Decide(reason::MARKER_REMNANT),
        Uncreated::Occupied => super::Finding::Later(reason::STATE_CHANGED),
        Uncreated::Refused => super::Finding::Later(reason::MARKER_WRITE_FAILED),
    }
}
