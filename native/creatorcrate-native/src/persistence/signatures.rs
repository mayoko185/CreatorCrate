//! The signatures a release's description can end with: one document of
//! `app_meta`, `{ version, entries: [{ id, name, body }], defaultId }`, as the
//! application has always written it.
//!
//! Every change reads the whole document, checks it and writes it again in
//! one transaction. A document that is not one is never repaired or replaced:
//! the change fails and nothing is written. How long it is only the database
//! tells, so its reader measures it first ([`Write::signatures_bytes`]) and a
//! document that has outgrown what was reserved for it is measured again.

use rusqlite::{OptionalExtension, params};
use super::PersistenceError;
use super::category::management::{js_trim, utf16_units};
use super::creation::{Claims, Decided, FieldMessage, Refusal};
use super::notes::undo::Attempt;
use super::records::Write;
use super::settings::random_id;
use crate::specification::json::{self, Node};

pub const SIGNATURES_KEY: &str = "releases.description_signatures";
pub const SIGNATURE_INVALID: &str = "SIGNATURE_INVALID";
const NAME_UNITS: usize = 100;
/// The most UTF-16 code units of a signature's text, and the most bytes.
const BODY_UNITS: usize = 4000;
pub const BODY_BYTES: usize = 3 * BODY_UNITS;
pub const ID_BYTES: usize = 36;

/// One signature.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Signature {
    pub id: String,
    pub name: String,
    pub body: String,
}

/// A change of the catalogue.
#[derive(Debug, PartialEq, Eq)]
pub enum Change {
    Add { name: String, body: String },
    Edit { id: String, name: String, body: String },
    Delete { id: String },
    Reorder { ids: Vec<String> },
    /// The one a new release starts with, or none.
    Choose { id: Option<String> },
}

/// The whole document. No fewer than 66 bytes of it make one entry, which
/// holds three texts.
#[derive(Debug, PartialEq, Eq)]
struct Document {
    entries: Vec<Signature>,
    default: Option<String>,
}

/// What reading and writing a document of `bytes` bytes holds: its text, its
/// entries and their storage, which may have grown to twice them, and the
/// text written.
pub const fn working_bytes(bytes: u64) -> u64 {
    const ENTRY: u64 = 2 * size_of::<Signature>() as u64 + 3 * crate::specification::ALLOCATION_OVERHEAD;
    8 * bytes + (bytes / 66 + 1) * ENTRY + 4 * crate::specification::ALLOCATION_OVERHEAD
}

fn identity(text: &str) -> bool {
    text.len() == ID_BYTES
        && text.bytes().enumerate().all(|(at, b)| match at {
            8 | 13 | 18 | 23 => b == b'-',
            _ => matches!(b, b'0'..=b'9' | b'a'..=b'f'),
        })
}

/// The members of an object that has exactly these.
fn exactly<'a, const N: usize>(node: Node<'a>, names: [&str; N]) -> Option<[Node<'a>; N]> {
    let found = node.fields(names);
    if !node.is_object() || node.members().count() != N || found.iter().any(Option::is_none) {
        return None;
    }
    Some(found.map(|node| node.expect("each was found")))
}

impl Document {
    fn parse(text: &str) -> Option<Document> {
        json::validate(text.as_bytes(), &|| false).ok()?;
        let [version, listed, default] = exactly(Node::root(text.as_bytes()), ["version", "entries", "defaultId"])?;
        if version.value().as_f64() != Some(1.0) || !listed.is_array() {
            return None;
        }
        let mut entries: Vec<Signature> = Vec::with_capacity(listed.elements().count());
        for entry in listed.elements() {
            let [id, name, body] = exactly(entry, ["id", "name", "body"])?;
            let (id, name, body) = (id.string()?, name.string()?, body.string()?);
            let named = js_trim(&name).len() == name.len() && (1..=NAME_UNITS).contains(&utf16_units(&name));
            if !identity(&id) || !named || utf16_units(&body) > BODY_UNITS || entries.iter().any(|known| known.id == id) {
                return None;
            }
            entries.push(Signature { id, name, body });
        }
        let default = match default.string() {
            Some(id) if entries.iter().any(|entry| entry.id == id) => Some(id),
            None if default.raw() == b"null" => None,
            _ => return None,
        };
        Some(Document { entries, default })
    }

    fn at(&self, id: &str) -> Option<usize> {
        self.entries.iter().position(|entry| entry.id == id)
    }

    /// As the application serializes it.
    fn text(&self) -> String {
        let quoted = |out: &mut Vec<u8>, text: &str| {
            let _ = serde_json::to_writer(out, text);
        };
        let length = self.entries.iter().map(|entry| 40 + ID_BYTES + entry.name.len() + entry.body.len()).sum::<usize>();
        let mut out = Vec::with_capacity(length + 96);
        out.extend_from_slice(br#"{"version":1,"entries":["#);
        for (index, entry) in self.entries.iter().enumerate() {
            out.extend_from_slice(if index == 0 { br#"{"id":"# } else { br#",{"id":"# });
            quoted(&mut out, &entry.id);
            out.extend_from_slice(br#","name":"#);
            quoted(&mut out, &entry.name);
            out.extend_from_slice(br#","body":"#);
            quoted(&mut out, &entry.body);
            out.push(b'}');
        }
        out.extend_from_slice(br#"],"defaultId":"#);
        match &self.default {
            Some(id) => quoted(&mut out, id),
            None => out.extend_from_slice(b"null"),
        }
        out.push(b'}');
        String::from_utf8(out).unwrap_or_default()
    }
}

/// The values of a signature as they are stored, or their messages.
fn checked(name: &str, body: &str) -> Decided<String> {
    let name = js_trim(name);
    let mut fields = Vec::new();
    if name.is_empty() || utf16_units(name) > NAME_UNITS {
        fields.push(FieldMessage { field: "name", message: format!("Name must be 1 to {NAME_UNITS} characters.") });
    }
    if utf16_units(body) > BODY_UNITS {
        fields.push(FieldMessage { field: "body", message: format!("Body must be text of at most {BODY_UNITS} characters.") });
    }
    if fields.is_empty() { Ok(name.to_owned()) } else { Err(Refusal { code: SIGNATURE_INVALID, fields }) }
}

fn refusal(field: &'static str, message: &str) -> Refusal {
    Refusal::field(SIGNATURE_INVALID, field, message)
}

/// `document` after `change`, and the signature it added.
fn decide(mut document: Document, change: &Change) -> Result<Decided<(Document, Option<Signature>)>, PersistenceError> {
    let invalid = || refusal("id", "Invalid signature ID.");
    let known = |document: &Document, id: &str, absent: &str| {
        if identity(id) { document.at(id).ok_or_else(|| refusal("id", absent)) } else { Err(invalid()) }
    };
    let mut added = None;
    match change {
        Change::Add { name, body } => match checked(name, body) {
            Ok(name) => {
                let signature = Signature { id: random_id()?, name, body: body.clone() };
                added = Some(signature.clone());
                document.entries.push(signature);
            }
            Err(refusal) => return Ok(Err(refusal)),
        },
        Change::Edit { id, name, body } => {
            if !identity(id) {
                return Ok(Err(invalid()));
            }
            let name = match checked(name, body) {
                Ok(name) => name,
                Err(refusal) => return Ok(Err(refusal)),
            };
            match known(&document, id, "Signature does not exist.") {
                Ok(at) => document.entries[at] = Signature { id: id.clone(), name, body: body.clone() },
                Err(refusal) => return Ok(Err(refusal)),
            }
        }
        Change::Delete { id } => match known(&document, id, "Signature does not exist.") {
            Ok(at) => {
                document.entries.remove(at);
                document.default = document.default.filter(|default| default != id);
            }
            Err(refusal) => return Ok(Err(refusal)),
        },
        Change::Reorder { ids } => {
            if ids.iter().enumerate().any(|(at, id)| ids[..at].contains(id)) {
                return Ok(Err(refusal("orderedIds", "Order must contain unique signature IDs.")));
            }
            let places: Option<Vec<usize>> = ids.iter().map(|id| document.at(id)).collect();
            let Some(places) = places.filter(|places| places.len() == document.entries.len()) else {
                return Ok(Err(refusal("orderedIds", "Order must contain every current signature ID exactly once.")));
            };
            let mut entries: Vec<Option<Signature>> = document.entries.into_iter().map(Some).collect();
            document.entries = places.into_iter().filter_map(|at| entries[at].take()).collect();
        }
        Change::Choose { id: None } => document.default = None,
        Change::Choose { id: Some(id) } => match known(&document, id, "Default signature must exist in the catalogue.") {
            Ok(_) => document.default = Some(id.clone()),
            Err(refusal) => return Ok(Err(refusal)),
        },
    }
    Ok(Ok((document, added)))
}

impl Write<'_> {
    /// How long the stored document is.
    pub fn signatures_bytes(&self) -> Result<u64, PersistenceError> {
        let length: Option<i64> = self
            .conn
            .query_row("SELECT length(CAST(value AS BLOB)) FROM app_meta WHERE key = ?1", [SIGNATURES_KEY], |row| row.get(0))
            .optional()?;
        Ok(length.and_then(|length| u64::try_from(length).ok()).unwrap_or(0))
    }

    /// Changes the catalogue, whose document is of at most `measured` bytes;
    /// the signature it added, if any.
    pub fn change_signatures(&self, change: &Change, measured: u64) -> Result<Attempt<Decided<Option<Signature>>>, PersistenceError> {
        if self.signatures_bytes()? > measured {
            return Ok(Attempt::Outgrown);
        }
        let document = match self.meta(SIGNATURES_KEY)? {
            None => Document { entries: Vec::new(), default: None },
            Some(stored) => {
                Document::parse(&stored).ok_or_else(|| PersistenceError::Conflict("the stored release signatures are invalid".to_owned()))?
            }
        };
        let (document, added) = match decide(document, change)? {
            Ok(decided) => decided,
            Err(refusal) => return Ok(Attempt::Decided(Err(refusal))),
        };
        self.set_meta(SIGNATURES_KEY, &document.text())?;
        Ok(Attempt::Decided(Ok(added)))
    }

    /// Records the signature `id` as what the operation of `claims` created;
    /// the record's own id, as a signature has no number.
    pub fn record_created_signature(&self, id: &str, claims: &Claims) -> Result<i64, PersistenceError> {
        Ok(self.conn.query_row(
            "INSERT INTO release_signature_creation_operations (signature_id, operation_id) VALUES (?1, ?2) RETURNING id",
            params![id, claims.operation_id()],
            |row| row.get(0),
        )?)
    }
}

/// The signature the record `id` of `operation_id` names, while the catalogue
/// has it. Read by the document's own text, without its other entries.
pub(super) fn created_signature(conn: &rusqlite::Connection, id: i64, operation_id: &str) -> Result<Option<Signature>, PersistenceError> {
    let mut statement = conn.prepare(
        "SELECT o.signature_id, m.value FROM release_signature_creation_operations o LEFT JOIN app_meta m ON m.key = ?3
         WHERE o.id = ?1 AND o.operation_id = ?2",
    )?;
    let mut rows = statement.query(params![id, operation_id, SIGNATURES_KEY])?;
    let Some(row) = rows.next()? else { return Ok(None) };
    let created = row.get_ref(0)?.as_str().map_err(rusqlite::Error::from)?;
    let Some(document) = row.get_ref(1)?.as_str_or_null().map_err(rusqlite::Error::from)? else { return Ok(None) };
    let invalid = || PersistenceError::Conflict("the stored release signatures are invalid".to_owned());
    json::validate(document.as_bytes(), &|| false).map_err(|_| invalid())?;
    let [listed] = Node::root(document.as_bytes()).fields(["entries"]);
    let found = listed.ok_or_else(invalid)?.elements().find_map(|entry| {
        let [id, name, body] = entry.fields(["id", "name", "body"]);
        (id?.text()? == created).then(|| Some(Signature { id: created.to_owned(), name: name?.string()?, body: body?.string()? }))
    });
    match found {
        None => Ok(None),
        Some(Some(signature)) if signature.body.len() <= BODY_BYTES => Ok(Some(signature)),
        Some(_) => Err(invalid()),
    }
}

#[cfg(test)]
mod tests;
