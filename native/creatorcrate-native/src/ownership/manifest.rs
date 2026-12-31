//! The legacy manifest of a project's directory, `project.json`: the format
//! the application once wrote, which nothing writes any more.
//!
//! It is read for two things alone. Adoption takes from it which project a
//! directory was made for, and nothing else, since everything else in it may
//! be stale ([`evidence`]). Cleanup compares all of it with the database, to
//! remove a manifest that holds nothing the database does not ([`judge`]).
//! Nothing of it is ever written to the database, and it is never rewritten.
//!
//! It is read from its text without a tree of it, so that a hostile file of
//! the largest size accepted takes no more than itself.

use std::collections::HashSet;

use super::Directory;
use super::entry::{self, Entry, Evidence, Unmoved};
use crate::authentication::service::{iso_timestamp, parse_iso_timestamp};
use crate::persistence::category::management::{validate_directory_slug, validate_display_name};
use crate::persistence::ownership::Facts;
use crate::specification::json::{self, Node};

pub(super) const NAME: &str = "project.json";
/// What the name of a manifest cleanup moved aside begins with.
const ASIDE: &str = ".project.json.cleanup-";
/// Larger files are malformed without being judged.
pub(super) const LIMIT: usize = 1024 * 1024;
const SCHEMA_VERSION: f64 = 3.0;

/// The members the old writer wrote, no more and no fewer.
const MEMBERS: [&str; 12] = [
    "schemaVersion",
    "id",
    "title",
    "slug",
    "description",
    "notes",
    "tags",
    "createdAt",
    "updatedAt",
    "patreonUrl",
    "thumbnail",
    "assetCategories",
];

/// Why a manifest is not one of this format.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Invalid {
    Malformed,
    Unsupported,
}

/// A number that is an integer, however it is written.
fn integer(node: Node<'_>) -> Option<f64> {
    if node.is_object() || node.is_array() || node.is_string() {
        return None;
    }
    node.value().as_f64().filter(|number| number.is_finite() && number.fract() == 0.0)
}

struct Category<'a> {
    name: Node<'a>,
    slug: Node<'a>,
    order: f64,
    enabled: bool,
}

fn category(node: Node<'_>) -> Option<Category<'_>> {
    const NAMED: [&str; 4] = ["displayName", "directorySlug", "displayOrder", "enabled"];
    if node.members().any(|member| !member.key.text().is_some_and(|key| NAMED.contains(&key.as_ref()))) {
        return None;
    }
    let [Some(name), Some(slug), Some(order), Some(enabled)] = node.fields(NAMED) else { return None };
    validate_display_name(&name.text()?).ok()?;
    if validate_directory_slug(&slug.text()?).is_some() {
        return None;
    }
    let order = integer(order).filter(|order| *order >= 0.0)?;
    Some(Category { name, slug, order, enabled: enabled.value().as_bool()? })
}

/// Checks the manifest `root` whole, as its last reader did; the project it
/// names.
fn validated(root: Node<'_>) -> Result<f64, Invalid> {
    let malformed = Invalid::Malformed;
    if !root.is_object() {
        return Err(malformed);
    }
    let [version, id, slug, categories, obsolete, status] =
        root.fields(["schemaVersion", "id", "slug", "assetCategories", "categories", "status"]);
    if version.and_then(integer) != Some(SCHEMA_VERSION) {
        return Err(Invalid::Unsupported);
    }
    let id = id.and_then(integer).filter(|id| *id > 0.0).ok_or(malformed)?;
    if slug.and_then(|slug| slug.text()).is_none_or(|slug| slug.is_empty()) || obsolete.is_some() || status.is_some() {
        return Err(malformed);
    }
    let categories = categories.filter(Node::is_array).ok_or(malformed)?;
    let count = categories.elements().count();
    let (mut slugs, mut ordered) = (HashSet::with_capacity(count), vec![false; count]);
    for element in categories.elements() {
        let category = category(element).ok_or(malformed)?;
        // A valid slug is lower case already.
        if !slugs.insert(category.slug.text()) {
            return Err(malformed);
        }
        // Their orders are 0 to one less than they are, each once.
        let taken = ordered.get_mut(category.order as usize).ok_or(malformed)?;
        if std::mem::replace(taken, true) {
            return Err(malformed);
        }
    }
    Ok(id)
}

fn root(bytes: &[u8]) -> Result<Node<'_>, Invalid> {
    json::validate(bytes, &|| false).map_err(|_| Invalid::Malformed)?;
    Ok(Node::root(bytes))
}

/// What the manifest of a directory tells of whose it is.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Proof {
    /// It names project `id`, the only fact taken from it.
    Names,
    NamesAnother,
    Missing,
    Unsafe,
    Malformed,
    Unsupported,
    Unavailable,
}

/// Whether the manifest in `directory` names project `project`.
pub(super) fn evidence(directory: &Directory, project: i64) -> Proof {
    let bytes = match entry::inspect(directory.root.dir(), NAME, LIMIT) {
        Entry::Missing => return Proof::Missing,
        Entry::Link | Entry::Other | Entry::Changed => return Proof::Unsafe,
        Entry::Unreadable | Entry::Detached => return Proof::Unavailable,
        Entry::File(None, _) => return Proof::Malformed,
        Entry::File(Some(bytes), _) => bytes,
    };
    // Bytes that are no UTF-8 were read as replacement characters, which only
    // matters to what is ignored.
    let text = String::from_utf8_lossy(&bytes);
    match root(text.as_bytes()).and_then(validated) {
        Ok(id) if id == project as f64 => Proof::Names,
        Ok(_) => Proof::NamesAnother,
        Err(Invalid::Malformed) => Proof::Malformed,
        Err(Invalid::Unsupported) => Proof::Unsupported,
    }
}

/// `value` as the old writer wrote a stored date.
fn written(value: &str) -> String {
    let digits = |shape: &str| {
        value.len() == shape.len()
            && value.bytes().zip(shape.bytes()).all(|(byte, wanted)| if wanted == b'0' { byte.is_ascii_digit() } else { byte == wanted })
    };
    if digits("0000-00-00") {
        format!("{value}T00:00:00.000Z")
    } else if digits("0000-00-00 00:00:00") {
        format!("{}.000Z", value.replacen(' ', "T", 1))
    } else {
        value.to_owned()
    }
}

/// The instant `text` names, if it is a real one in exactly the old writer's
/// form with a year of four digits: one that is impossible names none.
fn instant(text: &str) -> Option<i64> {
    let named = parse_iso_timestamp(text).filter(|_| text.as_bytes()[0].is_ascii_digit())?;
    (iso_timestamp(named)? == text).then_some(named)
}

/// Whether `node` is exactly the text `expected`, or null for none.
fn says(node: Option<Node<'_>>, expected: Option<&str>) -> bool {
    match (node, expected) {
        (Some(node), Some(expected)) => node.text().is_some_and(|text| text == expected),
        (Some(node), None) => node.raw() == b"null",
        (None, _) => false,
    }
}

/// Whether the valid manifest `root` is what the old writer would write for
/// the project now. It may only have been written earlier: the writer left it
/// alone when a change that is not in it advanced the project's time.
fn duplicates(root: Node<'_>, facts: &Facts) -> bool {
    if root.members().any(|member| !member.key.text().is_some_and(|key| MEMBERS.contains(&key.as_ref()))) {
        return false;
    }
    let [_, _, title, slug, description, notes, tags, created, updated, link, thumbnail, categories] = root.fields(MEMBERS);
    let expected_created = facts.created_at.as_deref().map(written);
    let expected_updated = facts.updated_at.as_deref().map(written);
    let same = says(title, facts.title.as_deref())
        && says(slug, facts.slug.as_deref())
        && says(description, Some(facts.description.as_deref().unwrap_or_default()))
        && says(notes, Some(facts.notes.as_deref().unwrap_or_default()))
        && says(created, expected_created.as_deref())
        && says(link, facts.link.as_deref())
        && says(thumbnail, None)
        && tags.is_some_and(|tags| tags.is_array() && tags.elements().next().is_none());
    if !same {
        return false;
    }
    if !says(updated, expected_updated.as_deref()) {
        let earlier = updated.and_then(|node| instant(&node.text()?));
        let now = expected_updated.as_deref().and_then(instant);
        if !matches!((earlier, now), (Some(earlier), Some(now)) if earlier < now) {
            return false;
        }
    }
    let Some(categories) = categories else { return false };
    let mut recorded = facts.categories.iter();
    let each = categories.elements().all(|element| {
        let (Some(written), Some(recorded)) = (category(element), recorded.next()) else { return false };
        written.name.text().is_some_and(|name| name == recorded.name)
            && written.slug.text().is_some_and(|slug| slug == recorded.slug)
            && written.order == recorded.order as f64
            && written.enabled == recorded.enabled
    });
    each && recorded.next().is_none()
}

/// Why `bytes` are no proven duplicate of the project as it is recorded, or
/// `Ok` when they are. The word is the reason's last part.
pub(super) fn judge(bytes: Option<&[u8]>, facts: &Facts) -> Result<(), &'static str> {
    // Its text has to be UTF-8 here, as a duplicate is compared exactly.
    let bytes = bytes.filter(|bytes| std::str::from_utf8(bytes).is_ok()).ok_or("malformed")?;
    let root = root(bytes).map_err(|_| "malformed")?;
    match validated(root) {
        Err(Invalid::Malformed) => Err("malformed"),
        Err(Invalid::Unsupported) => Err("unsupported"),
        Ok(id) if id != facts.project as f64 => Err("project-mismatch"),
        Ok(_) if !facts.comparable || !duplicates(root, facts) => Err("divergent"),
        Ok(_) => Ok(()),
    }
}

/// Which of the names cleanup knows a name is, in the order it looks at them.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Kind {
    Manifest,
    /// The old writer's temporary file.
    Temp,
    /// What an interrupted removal moved aside.
    Quarantine,
}

impl Kind {
    pub(super) fn of(name: &str) -> Option<Kind> {
        let hexadecimal = |text: &str, length: usize| text.len() == length && text.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
        if name == NAME {
            return Some(Kind::Manifest);
        }
        if let Some(random) = name.strip_prefix('.').and_then(|rest| rest.strip_suffix(".project.json.tmp")) {
            return hexadecimal(random, 12).then_some(Kind::Temp);
        }
        let (time, random) = name.strip_prefix(ASIDE)?.split_once('-')?;
        let timed = (1..=16).contains(&time.len()) && time.bytes().all(|b| b.is_ascii_digit() || b.is_ascii_lowercase());
        (timed && hexadecimal(random, 18)).then_some(Kind::Quarantine)
    }

    /// How a reason about one begins.
    pub(super) fn name(self) -> &'static str {
        match self {
            Kind::Manifest => "manifest",
            Kind::Temp => "temp",
            Kind::Quarantine => "quarantine",
        }
    }
}

/// How removing a proven duplicate ended.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Removal {
    Removed,
    /// Moved aside and proven, but not unlinked.
    Incomplete,
    Unmoved(Unmoved),
}

/// Reads the entry `name` of `directory`.
pub(super) fn inspect(directory: &Directory, name: &str) -> Entry {
    entry::inspect(directory.root.dir(), name, LIMIT)
}

/// Removes the entry `name` of `directory`, only if what is removed is what
/// was seen as `evidence`.
pub(super) fn remove(directory: &Directory, name: &str, evidence: &Evidence) -> Removal {
    let dir = directory.root.dir();
    match entry::set_aside(dir, name, ASIDE, evidence, LIMIT) {
        Err(unmoved) => Removal::Unmoved(unmoved),
        Ok(aside) if entry::discard(dir, &aside, evidence, LIMIT) => Removal::Removed,
        Ok(_) => Removal::Incomplete,
    }
}
