//! The authentication lifecycle evidence: a small, versioned, non-secret JSON
//! record beside (never inside) the authentication directory that names the
//! installation and the store eligible to hold its authority.
//!
//! It holds identities and standing only: never credentials, secrets,
//! sessions, usernames or the authentication mode. Decoding is strict: one
//! object with exactly the fields of its standing and version, each once, in
//! the exact canonical encoding [`Record::encode`] writes; anything else is
//! malformed, and a format version other than 1 and 2 is unsupported. The
//! decoding itself never holds more than the bounded field table
//! ([`fields`]), whatever the input.
//!
//! Version 2 (NAA-WP7-A-D04) adds the nonsecret pepper binding
//! ([`Binding`]) as the final field of every standing; version 1 never
//! carries it. Version 1 stays accepted. Only the recovery export's
//! [`bind`] turns version-1 `Active` evidence into version 2, and every other
//! transition carries the predecessor's binding into its successor, so the
//! binding, once published, is never dropped or rewritten. Builds without
//! version 2 refuse it as unsupported rather than downgrading it. The
//! emergency reconstruction's two transitions ([`reconstruct`]) exist only
//! for version 2.
//!
//! Publication writes an exclusively created private temporary sibling,
//! synchronizes it, renames it into place, synchronizes the root directory
//! and reads the result back. A first publication never replaces existing
//! evidence; a transition replaces only the verified predecessor. A failure
//! after which the published name may or may not have changed is uncertain,
//! never reported as either outcome, and is settled only once the evidence
//! and its directory are synchronized again ([`confirm_durable`]), which
//! every owner does before it relies on evidence.
//!
//! A failure that left the name unchanged reports its phase, the operation
//! that failed with its operating-system error, and whether its temporary
//! was never created, removed again, or could not be removed. A temporary
//! that may remain is never reported as removed: without evidence it makes
//! the installation's standing ambiguous until it is resolved.

use std::cell::Cell;
use std::fmt;
use std::fs::File;
use std::io::{Read as _, Write as _};
use std::os::fd::OwnedFd;

use rustix::fs::{AtFlags, FileType, Mode, OFlags, RenameFlags};
use rustix::io::Errno;
use serde::de::{self, DeserializeSeed, Deserializer, IgnoredAny, MapAccess, SeqAccess, Visitor};

use super::layout::{self, EVIDENCE, EVIDENCE_TEMPORARY_PREFIX, EVIDENCE_TEMPORARY_SUFFIX, FileId};
use super::{AuthError, Object, secrets};

const FORMAT: &str = "creatorcrate-authentication-lifecycle";
/// The version of a record without a pepper binding.
const VERSION: u64 = 1;
/// The version of a record with a pepper binding.
const BOUND_VERSION: u64 = 2;
/// Larger than any valid record, so that a read never loads an arbitrary
/// file.
pub(super) const LIMIT: usize = 1024;

/// The `replacing` standing's former binding of a version-1 predecessor,
/// which bound no pepper.
const NO_BINDING: &str = "none";

/// The domain label of the pepper binding's message (NAA-WP7-A-D04).
const BINDING_LABEL: &[u8] = b"creatorcrate-pepper-binding-v1";

/// The nonsecret pepper binding (NAA-WP7-A-D04): HMAC-SHA256 keyed by the 32
/// bytes the stored pepper's hex decodes to, over [`BINDING_LABEL`] followed
/// by the 16 installation identity bytes, written as 64 lowercase hex
/// digits. It identifies one pepper of one installation without revealing
/// it (the pepper is 256 uniformly random bits) and does not depend on the
/// store's identity, so it survives everything that keeps the pepper.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct Binding([u8; 32]);

impl Binding {
    /// The binding of the stored pepper text `pepper` to `installation`;
    /// `None` when `pepper` is not the stored form (64 lowercase hex digits).
    pub(crate) fn compute(pepper: &str, installation: Identity) -> Option<Binding> {
        let key = secrets::pepper::decoded(pepper)?;
        let mut message = [0u8; BINDING_LABEL.len() + 16];
        message[..BINDING_LABEL.len()].copy_from_slice(BINDING_LABEL);
        message[BINDING_LABEL.len()..].copy_from_slice(&installation.0);
        Some(Binding(*secrets::hmac_sha256(key.as_slice(), &message)))
    }

    pub(crate) fn parse(text: &str) -> Option<Binding> {
        Some(Binding(parse_hex::<32>(text)?))
    }

    pub(crate) fn hex(&self) -> String {
        hex(&self.0)
    }

    /// Equality in time independent of where the bindings differ.
    pub(crate) fn matches(&self, other: &Binding) -> bool {
        ctutils::CtEq::ct_eq(self.0.as_slice(), other.0.as_slice()).to_bool()
    }
}

/// Whether the stored pepper text `pepper` of `installation` agrees with a
/// record's `binding`: version 1 (`None`) binds no pepper; version 2 agrees
/// only with the pepper that yields exactly its binding, compared by
/// [`Binding::matches`]. A pepper that is not the stored form yields no
/// binding and agrees with none. The one check both the authority's opening
/// and the recovery export apply.
pub(crate) fn agrees(binding: Option<&Binding>, pepper: &str, installation: Identity) -> bool {
    match binding {
        None => true,
        Some(bound) => Binding::compute(pepper, installation).is_some_and(|computed| bound.matches(&computed)),
    }
}

impl fmt::Debug for Binding {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.hex())
    }
}

/// `N` bytes from exactly `2N` lowercase hex digits.
pub(super) fn parse_hex<const N: usize>(text: &str) -> Option<[u8; N]> {
    let digits = text.as_bytes();
    if digits.len() != 2 * N {
        return None;
    }
    let value = |d: u8| match d {
        b'0'..=b'9' => Some(d - b'0'),
        b'a'..=b'f' => Some(d - b'a' + 10),
        _ => None,
    };
    let mut bytes = [0; N];
    for (byte, pair) in bytes.iter_mut().zip(digits.chunks(2)) {
        *byte = (value(pair[0])? << 4) | value(pair[1])?;
    }
    Some(bytes)
}

/// A 128-bit identity, independently generated from the operating system's
/// secure random source and written as 32 lowercase hex digits.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct Identity([u8; 16]);

impl Identity {
    pub(super) fn generate() -> Result<Identity, AuthError> {
        let mut bytes = [0; 16];
        random(&mut bytes)?;
        Ok(Identity(bytes))
    }

    pub(crate) fn parse(text: &str) -> Option<Identity> {
        Some(Identity(parse_hex::<16>(text)?))
    }

    /// The identity's 16 bytes.
    pub(super) fn bytes(&self) -> &[u8; 16] {
        &self.0
    }

    pub(crate) fn hex(&self) -> String {
        hex(&self.0)
    }
}

impl fmt::Debug for Identity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.hex())
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Fills `bytes` from the kernel's random device. The opened object must be
/// the Linux `urandom` character device (1:9), so a substituted file is never
/// read as randomness.
fn random(bytes: &mut [u8]) -> Result<(), AuthError> {
    let object = Object::RandomSource;
    let failed = |errno| AuthError::Access { object, errno };
    let fd = rustix::fs::open(
        "/dev/urandom",
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NOCTTY | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .map_err(failed)?;
    let stat = rustix::fs::fstat(&fd).map_err(failed)?;
    let device = stat.st_rdev;
    if FileType::from_raw_mode(stat.st_mode) != FileType::CharacterDevice
        || rustix::fs::major(device) != 1
        || rustix::fs::minor(device) != 9
    {
        return Err(failed(Errno::NODEV));
    }
    File::from(fd)
        .read_exact(bytes)
        .map_err(|error| failed(Errno::from_io_error(&error).unwrap_or(Errno::IO)))
}

/// Which operation began a preparation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Origin {
    /// Positively authorized initialization of a new installation.
    Provisioning,
    /// Conversion of an existing installation's authority
    /// ([`super::conversion`]).
    Conversion,
}

impl Origin {
    fn name(self) -> &'static str {
        match self {
            Origin::Provisioning => "provisioning",
            Origin::Conversion => "conversion",
        }
    }
}

/// The lifecycle standing the evidence records.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Evidence {
    /// A store is being prepared and is not yet eligible to hold authority.
    Preparing { installation: Identity, store: Identity, origin: Origin },
    /// The established installation and the one store eligible to hold its
    /// authority.
    Active { installation: Identity, store: Identity },
    /// The former store's authority is being replaced by a pending store.
    Reconstructing { installation: Identity, former: Identity, store: Identity },
    /// The operator declared the former store's pepper irrecoverable and an
    /// irrecoverable-pepper replacement by the pending store is committed
    /// (NAA-WP7-C-D06, C-R01): version 2 only. `former_binding` is the
    /// former evidence's pepper binding, or `None` exactly when the former
    /// evidence was version 1 and bound none; no binding is ever invented
    /// for it. The replacement's own binding does not exist until the
    /// completing transition computes it from the verified replacement.
    Replacing { installation: Identity, former: Identity, store: Identity, former_binding: Option<Binding> },
}

impl Evidence {
    /// The canonical version-1 encoding (no pepper binding).
    pub(super) fn encode(&self) -> String {
        Record { evidence: self.clone(), binding: None }.encode()
    }

    /// Decodes `bytes` strictly (see the module documentation): the
    /// standing of a record of either version.
    pub(super) fn decode(bytes: &[u8]) -> Result<Evidence, Damage> {
        Record::decode(bytes).map(|record| record.evidence)
    }

    /// The installation identity every standing names.
    pub(crate) fn installation(&self) -> Identity {
        match self {
            Evidence::Preparing { installation, .. }
            | Evidence::Active { installation, .. }
            | Evidence::Reconstructing { installation, .. }
            | Evidence::Replacing { installation, .. } => *installation,
        }
    }
}

/// One evidence record: its standing and, in version 2, the pepper binding.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Record {
    pub(crate) evidence: Evidence,
    /// `Some` exactly in a version-2 record of a standing other than
    /// `replacing`, which names its former binding itself and binds no
    /// operational pepper while it stands.
    pub(crate) binding: Option<Binding>,
}

impl Record {
    /// The record's format version: 2 with a binding or for `replacing`,
    /// otherwise 1.
    pub(crate) fn version(&self) -> u8 {
        if self.binding.is_some() || matches!(self.evidence, Evidence::Replacing { .. }) { 2 } else { 1 }
    }

    /// The canonical encoding: fixed field order, no insignificant
    /// whitespace, one terminating line feed; version 2 exactly when a
    /// binding is present, which is the standing's final field, or for
    /// `replacing`, whose final field is its former binding (`none` for a
    /// version-1 predecessor).
    pub(super) fn encode(&self) -> String {
        let version = if self.version() == 2 { BOUND_VERSION } else { VERSION };
        let head = format!("{{\"format\":\"{FORMAT}\",\"version\":{version}");
        let mut text = match &self.evidence {
            Evidence::Preparing { installation, store, origin } => format!(
                "{head},\"standing\":\"preparing\",\"origin\":\"{}\",\"installation\":\"{}\",\"store\":\"{}\"",
                origin.name(),
                installation.hex(),
                store.hex()
            ),
            Evidence::Active { installation, store } => format!(
                "{head},\"standing\":\"active\",\"installation\":\"{}\",\"store\":\"{}\"",
                installation.hex(),
                store.hex()
            ),
            Evidence::Reconstructing { installation, former, store } => format!(
                "{head},\"standing\":\"reconstructing\",\"installation\":\"{}\",\"former_store\":\"{}\",\"store\":\"{}\"",
                installation.hex(),
                former.hex(),
                store.hex()
            ),
            Evidence::Replacing { installation, former, store, former_binding } => format!(
                "{head},\"standing\":\"replacing\",\"installation\":\"{}\",\"former_store\":\"{}\",\"store\":\"{}\",\"former_binding\":\"{}\"",
                installation.hex(),
                former.hex(),
                store.hex(),
                former_binding.map_or_else(|| NO_BINDING.to_owned(), |binding| binding.hex())
            ),
        };
        if let Some(binding) = &self.binding {
            text.push_str(",\"pepper_binding\":\"");
            text.push_str(&binding.hex());
            text.push('"');
        }
        text.push_str("}\n");
        text
    }

    /// Decodes `bytes` strictly (see the module documentation).
    pub(super) fn decode(bytes: &[u8]) -> Result<Record, Damage> {
        let fields = fields(bytes, |version| version == VERSION || version == BOUND_VERSION)?;
        let field = |name: &str| fields.iter().find(|(key, _)| key == name).map(|(_, value)| value);
        let bound = match field("version") {
            Some(serde_json::Value::Number(n)) => match n.as_u64() {
                Some(VERSION) => false,
                Some(BOUND_VERSION) => true,
                Some(_) => return Err(Damage::Unsupported),
                None => return Err(Damage::Malformed),
            },
            _ => return Err(Damage::Malformed),
        };
        let text = |name: &str| match field(name) {
            Some(serde_json::Value::String(value)) => Ok(value.as_str()),
            _ => Err(Damage::Malformed),
        };
        let identity = |name: &str| text(name).and_then(|value| Identity::parse(value).ok_or(Damage::Malformed));
        if text("format")? != FORMAT {
            return Err(Damage::Malformed);
        }
        let (evidence, count) = match text("standing")? {
            "preparing" => {
                let origin = match text("origin")? {
                    "provisioning" => Origin::Provisioning,
                    "conversion" => Origin::Conversion,
                    _ => return Err(Damage::Malformed),
                };
                let installation = identity("installation")?;
                (Evidence::Preparing { installation, store: identity("store")?, origin }, 6)
            }
            "active" => (
                Evidence::Active { installation: identity("installation")?, store: identity("store")? },
                5,
            ),
            "reconstructing" => {
                let installation = identity("installation")?;
                let former = identity("former_store")?;
                let store = identity("store")?;
                if former == store {
                    return Err(Damage::Malformed);
                }
                (Evidence::Reconstructing { installation, former, store }, 6)
            }
            // Version 2 only: a build without the standing refuses the
            // version-2 record as unsupported, never as another standing.
            "replacing" if bound => {
                let installation = identity("installation")?;
                let former = identity("former_store")?;
                let store = identity("store")?;
                let former_binding = match text("former_binding")? {
                    NO_BINDING => None,
                    value => Some(Binding::parse(value).ok_or(Damage::Malformed)?),
                };
                if former == store {
                    return Err(Damage::Malformed);
                }
                (Evidence::Replacing { installation, former, store, former_binding }, 7)
            }
            _ => return Err(Damage::Malformed),
        };
        let replacing = matches!(evidence, Evidence::Replacing { .. });
        let binding = match bound && !replacing {
            true => Some(text("pepper_binding").and_then(|value| Binding::parse(value).ok_or(Damage::Malformed))?),
            false => None,
        };
        let record = Record { evidence, binding };
        // Every expected field was found; any other makes the count differ.
        if fields.len() != count + usize::from(bound && !replacing) || record.encode().as_bytes() != bytes {
            return Err(Damage::Malformed);
        }
        Ok(record)
    }
}

/// Why existing evidence is not accepted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Damage {
    /// Not exactly a record of this format.
    Malformed,
    /// A record of another format version.
    Unsupported,
}

/// The most fields a record of these formats has: evidence at most six, a
/// recovery export seven. The recovery working set's decoded field table is
/// accounted for exactly this many (`recovery::export::TABLE_BYTES`).
pub(super) const FIELDS: usize = 8;

/// The fields of the one JSON object `bytes` holds, in order, decoded
/// within the structural bound every approved format fits:
///
/// - at most [`FIELDS`] fields, the table reserved for them at once; a
///   further field is refused when its name is reached, which is skipped,
///   never retained;
/// - each value a string, number, boolean or null; an array or object value
///   is refused when its opening bracket is reached, before any element;
/// - no escape sequence anywhere: the parser would copy an escaped string
///   into its scratch buffer, and the canonical encodings contain none, so
///   no input with one is ever accepted.
///
/// So the table, its names and values (together fewer bytes than the
/// input), and a refusal's error hold no more than the accounted table,
/// whatever the input. Anything else is [`Damage::Malformed`], a repeated
/// name included, except that input refused for exceeding the bound after a
/// `version` field naming an integer version `supported` does not accept is
/// [`Damage::Unsupported`], as a complete record of that version is.
pub(super) fn fields(bytes: &[u8], supported: fn(u64) -> bool) -> Result<Vec<(String, serde_json::Value)>, Damage> {
    if bytes.contains(&b'\\') {
        return Err(Damage::Malformed);
    }
    let damage = Cell::new(Damage::Malformed);
    let mut deserializer = serde_json::Deserializer::from_slice(bytes);
    let table = Table { supported, damage: &damage, nested: Cell::new(false) };
    match table.deserialize(&mut deserializer).and_then(|fields| deserializer.end().map(|()| fields)) {
        Ok(fields) => Ok(fields),
        Err(_) => Err(damage.get()),
    }
}

/// Decodes one bounded field table ([`fields`]).
struct Table<'a> {
    supported: fn(u64) -> bool,
    /// How a refusal is classified.
    damage: &'a Cell<Damage>,
    /// Set when a value refused was an array or object.
    nested: Cell<bool>,
}

impl Table<'_> {
    /// The refusal of input beyond the structural bound, classified by the
    /// version already decoded.
    fn excess<E: de::Error>(&self, fields: &[(String, serde_json::Value)]) -> E {
        let version = fields.iter().find(|(key, _)| key == "version").and_then(|(_, value)| value.as_u64());
        if version.is_some_and(|version| !(self.supported)(version)) {
            self.damage.set(Damage::Unsupported);
        }
        E::custom("beyond the structural bound")
    }
}

impl<'de> DeserializeSeed<'de> for Table<'_> {
    type Value = Vec<(String, serde_json::Value)>;
    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<Self::Value, D::Error> {
        deserializer.deserialize_map(self)
    }
}

impl<'de> Visitor<'de> for Table<'_> {
    type Value = Vec<(String, serde_json::Value)>;
    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a JSON object")
    }
    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
        let mut fields = Vec::with_capacity(FIELDS);
        loop {
            if fields.len() == FIELDS {
                return match map.next_key::<IgnoredAny>()? {
                    Some(IgnoredAny) => Err(self.excess(&fields)),
                    None => Ok(fields),
                };
            }
            let Some(key) = map.next_key::<String>()? else {
                return Ok(fields);
            };
            if fields.iter().any(|(seen, _)| *seen == key) {
                return Err(de::Error::custom("repeated field"));
            }
            match map.next_value_seed(Scalar { nested: &self.nested }) {
                Ok(value) => fields.push((key, value)),
                Err(_) if self.nested.get() => return Err(self.excess(&fields)),
                Err(error) => return Err(error),
            }
        }
    }
}

/// One field's value as `serde_json::Value` decodes it, for a string,
/// number, boolean or null only.
struct Scalar<'a> {
    nested: &'a Cell<bool>,
}

impl<'de> DeserializeSeed<'de> for Scalar<'_> {
    type Value = serde_json::Value;
    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<Self::Value, D::Error> {
        deserializer.deserialize_any(self)
    }
}

impl<'de> Visitor<'de> for Scalar<'_> {
    type Value = serde_json::Value;
    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a string, number, boolean or null")
    }
    fn visit_str<E: de::Error>(self, value: &str) -> Result<Self::Value, E> {
        Ok(serde_json::Value::String(value.to_owned()))
    }
    fn visit_u64<E: de::Error>(self, value: u64) -> Result<Self::Value, E> {
        Ok(serde_json::Value::from(value))
    }
    fn visit_i64<E: de::Error>(self, value: i64) -> Result<Self::Value, E> {
        Ok(serde_json::Value::from(value))
    }
    fn visit_f64<E: de::Error>(self, value: f64) -> Result<Self::Value, E> {
        Ok(serde_json::Number::from_f64(value).map_or(serde_json::Value::Null, serde_json::Value::Number))
    }
    fn visit_bool<E: de::Error>(self, value: bool) -> Result<Self::Value, E> {
        Ok(serde_json::Value::Bool(value))
    }
    fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> {
        Ok(serde_json::Value::Null)
    }
    fn visit_seq<A: SeqAccess<'de>>(self, _: A) -> Result<Self::Value, A::Error> {
        self.nested.set(true);
        Err(de::Error::custom("nested value"))
    }
    fn visit_map<A: MapAccess<'de>>(self, _: A) -> Result<Self::Value, A::Error> {
        self.nested.set(true);
        Err(de::Error::custom("nested value"))
    }
}

/// Reads the evidence in `root`. `None` when there is none.
pub(super) fn read(root: &OwnedFd) -> Result<Option<(Evidence, FileId)>, AuthError> {
    Ok(read_record(root)?.map(|(record, id)| (record.evidence, id)))
}

/// Reads the evidence record in `root`, its binding included. `None` when
/// there is none.
pub(super) fn read_record(root: &OwnedFd) -> Result<Option<(Record, FileId)>, AuthError> {
    read_traced(root).map_err(|(_, error)| error)
}

/// [`read_record`], naming the operation each error came from.
fn read_traced(root: &OwnedFd) -> Result<Option<(Record, FileId)>, (Operation, AuthError)> {
    let access = |operation| move |errno| (operation, AuthError::Access { object: Object::Evidence, errno });
    checked(Operation::OpenPredecessor).map_err(access(Operation::OpenPredecessor))?;
    let opened = layout::open_file_traced(root, EVIDENCE, Object::Evidence).map_err(|(step, error)| match step {
        layout::Opening::Open => (Operation::OpenPredecessor, error),
        layout::Opening::Inspect => (Operation::InspectPredecessor, error),
    })?;
    let Some((file, id)) = opened else {
        return Ok(None);
    };
    let read = Operation::ReadPredecessor;
    let bytes = checked(read).and_then(|()| read_limited(file, LIMIT)).map_err(access(read))?;
    if bytes.len() > LIMIT {
        return Err((read, AuthError::Evidence(Damage::Malformed)));
    }
    Record::decode(&bytes).map(|record| Some((record, id))).map_err(|damage| (read, AuthError::Evidence(damage)))
}

/// At most `limit + 1` bytes of `file`, in one buffer reserved for that many
/// up front, so the read never holds more than one record-sized buffer
/// whatever the file holds. More than `limit` bytes means the file is
/// larger than any valid record.
pub(super) fn read_limited(file: File, limit: usize) -> Result<Vec<u8>, Errno> {
    let mut bytes = Vec::with_capacity(limit + 1);
    file.take(limit as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| Errno::from_io_error(&error).unwrap_or(Errno::IO))?;
    Ok(bytes)
}

/// Why a publication did not establish the intended evidence.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Unpublished {
    /// First publication found evidence already present.
    Exists,
    /// The present evidence is not the predecessor the transition replaces.
    PredecessorChanged,
    /// The transition is not one this package authorizes.
    Unauthorized,
    /// Nothing changed at the evidence name: `operation` failed with `errno`.
    Failed { operation: Operation, errno: Errno },
}

/// Which publication did not succeed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Phase {
    /// The first publication of preparing evidence, which never replaces
    /// any ([`publish_first`]).
    First,
    /// A transition replacing verified evidence ([`replace`], [`bind`],
    /// [`reconstruct`], [`commit_replacement`], [`complete_replacement`]).
    Replacement,
}

/// The filesystem operation whose error left the evidence name unchanged,
/// so that an operator can tell which access the storage refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Operation {
    /// Reading the kernel random source that names the temporary.
    NameTemporary,
    /// The temporary's exclusive creation in the installation root.
    CreateTemporary,
    /// Setting the temporary's required mode.
    ModeTemporary,
    WriteTemporary,
    SyncTemporary,
    /// Identifying the written temporary.
    InspectTemporary,
    /// Opening the present evidence a transition replaces.
    OpenPredecessor,
    /// Identifying and checking the opened present evidence.
    InspectPredecessor,
    ReadPredecessor,
    /// The first publication's rename, which never replaces.
    RenameNoReplace,
    /// A transition's rename over the verified present evidence.
    RenameReplace,
}

/// What became of a failed publication's temporary.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Cleanup {
    /// The publication failed before any temporary was created.
    NoTemporary,
    /// The temporary was created and has been removed again.
    Removed,
    /// The temporary was created and its removal failed with this error: it
    /// may remain in the installation root, where the next examination finds
    /// it (it authorizes nothing).
    NotRemoved(Errno),
}

/// The outcome of a publication that did not succeed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PublicationError {
    /// The evidence name is unchanged. `reason` is what stopped the
    /// publication, never a later failure to remove its temporary, which
    /// `cleanup` reports.
    NotPublished { phase: Phase, reason: Unpublished, cleanup: Cleanup },
    /// The evidence name may hold either record, or its publication may not
    /// be durable: actual standing must be established before admission.
    Uncertain(Errno),
}

impl fmt::Display for Phase {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Phase::First => "first publication of preparing evidence",
            Phase::Replacement => "replacement publication",
        })
    }
}

impl fmt::Display for Operation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        const TEMPORARY: &str = "the evidence temporary .authentication-lifecycle.json.<random>.tmp in the installation root";
        const PRESENT: &str = "the present evidence authentication-lifecycle.json in the installation root";
        match self {
            Operation::NameTemporary => f.write_str("reading the kernel random source (/dev/urandom) to name the evidence temporary"),
            Operation::CreateTemporary => write!(f, "exclusive creation (openat O_CREAT|O_EXCL) of {TEMPORARY}"),
            Operation::ModeTemporary => write!(f, "setting mode 0600 (fchmod) on {TEMPORARY}"),
            Operation::WriteTemporary => write!(f, "writing (write) {TEMPORARY}"),
            Operation::SyncTemporary => write!(f, "synchronizing (fsync) {TEMPORARY}"),
            Operation::InspectTemporary => write!(f, "identifying (fstat) {TEMPORARY}"),
            Operation::OpenPredecessor => write!(f, "opening (openat) {PRESENT}"),
            Operation::InspectPredecessor => write!(f, "identifying (fstat) {PRESENT}"),
            Operation::ReadPredecessor => write!(f, "reading (read) {PRESENT}"),
            Operation::RenameNoReplace => write!(
                f,
                "renaming (renameat2 RENAME_NOREPLACE) the evidence temporary to authentication-lifecycle.json in the installation root"
            ),
            Operation::RenameReplace => {
                write!(f, "renaming (renameat) the evidence temporary over {PRESENT}")
            }
        }
    }
}

impl fmt::Display for Unpublished {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Unpublished::Exists => f.write_str("evidence already exists at authentication-lifecycle.json in the installation root"),
            Unpublished::PredecessorChanged => f.write_str("the present evidence is not the verified predecessor"),
            Unpublished::Unauthorized => f.write_str("the transition is not authorized"),
            Unpublished::Failed { operation, errno } => write!(f, "{operation} failed: {errno}"),
        }
    }
}

impl fmt::Display for Cleanup {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Cleanup::NoTemporary => f.write_str("no temporary was created"),
            Cleanup::Removed => f.write_str("the temporary was removed"),
            Cleanup::NotRemoved(errno) => {
                write!(f, "the temporary could not be removed ({errno}) and may remain in the installation root")
            }
        }
    }
}

/// One bounded line naming the phase, the failed operation and its target,
/// the operating system's error and the temporary's cleanup: never evidence
/// contents, identities or secrets.
impl fmt::Display for PublicationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PublicationError::NotPublished { phase, reason, cleanup } => {
                write!(f, "{phase} not published, the evidence name is unchanged: {reason}; {cleanup}")
            }
            PublicationError::Uncertain(errno) => write!(
                f,
                "outcome uncertain ({errno}): the evidence name may hold either record, or it may not be durable, until standing is established again"
            ),
        }
    }
}

/// The transitions performed here: completion of a provisioning or
/// conversion preparation of the same installation and store.
fn authorized(predecessor: &Evidence, successor: &Evidence) -> bool {
    matches!(
        (predecessor, successor),
        (
            Evidence::Preparing { installation: a, store: s, origin: Origin::Provisioning | Origin::Conversion },
            Evidence::Active { installation: b, store: t },
        ) if a == b && s == t
    )
}

/// A written, synchronized temporary sibling. A failure after its creation
/// that left the evidence name unchanged removes it through
/// [`Temporary::discard`], which reports the removal's outcome; after an
/// uncertain rename it is left alone, since it may already be the evidence.
struct Temporary<'a> {
    root: &'a OwnedFd,
    name: String,
    id: Option<FileId>,
    /// Renamed into place, or its removal already attempted and reported.
    settled: bool,
}

impl<'a> Temporary<'a> {
    fn write(root: &'a OwnedFd, contents: &[u8], phase: Phase) -> Result<Temporary<'a>, PublicationError> {
        let before = |operation| {
            move |errno| PublicationError::NotPublished {
                phase,
                reason: Unpublished::Failed { operation, errno },
                cleanup: Cleanup::NoTemporary,
            }
        };
        let mut suffix = [0; 8];
        checked(Operation::NameTemporary)
            .and_then(|()| {
                random(&mut suffix).map_err(|error| match error {
                    AuthError::Access { errno, .. } => errno,
                    _ => Errno::IO,
                })
            })
            .map_err(before(Operation::NameTemporary))?;
        let name = format!("{EVIDENCE_TEMPORARY_PREFIX}{}{EVIDENCE_TEMPORARY_SUFFIX}", hex(&suffix));
        let flags = OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        let fd = checked(Operation::CreateTemporary)
            .and_then(|()| rustix::fs::openat(root, name.as_str(), flags, Mode::from_raw_mode(layout::FILE_MODE)))
            .map_err(before(Operation::CreateTemporary))?;
        // From here on the temporary is removed again if anything fails.
        let mut temporary = Temporary { root, name, id: None, settled: false };
        let written = (move || -> Result<FileId, Unpublished> {
            let failed = |operation| move |errno| Unpublished::Failed { operation, errno };
            let io = |error: std::io::Error| Errno::from_io_error(&error).unwrap_or(Errno::IO);
            // The creation mode is narrowed by the umask; the required mode
            // is set exactly.
            checked(Operation::ModeTemporary)
                .and_then(|()| rustix::fs::fchmod(&fd, Mode::from_raw_mode(layout::FILE_MODE)))
                .map_err(failed(Operation::ModeTemporary))?;
            let mut file = File::from(fd);
            checked(Operation::WriteTemporary)
                .and_then(|()| file.write_all(contents).map_err(io))
                .map_err(failed(Operation::WriteTemporary))?;
            checked(Operation::SyncTemporary)
                .and_then(|()| file.sync_all().map_err(io))
                .map_err(failed(Operation::SyncTemporary))?;
            let stat = checked(Operation::InspectTemporary)
                .and_then(|()| rustix::fs::fstat(&file))
                .map_err(failed(Operation::InspectTemporary))?;
            Ok(FileId::of(&stat))
        })();
        match written {
            Ok(id) => {
                temporary.id = Some(id);
                Ok(temporary)
            }
            Err(reason) => Err(temporary.discard(phase, reason)),
        }
    }

    /// Removes the temporary after `reason` stopped the publication, and
    /// reports both: a failed removal never replaces the original reason.
    fn discard(mut self, phase: Phase, reason: Unpublished) -> PublicationError {
        self.settled = true;
        let cleanup = match checked_cleanup().and_then(|()| rustix::fs::unlinkat(self.root, self.name.as_str(), AtFlags::empty())) {
            Ok(()) => Cleanup::Removed,
            Err(errno) => Cleanup::NotRemoved(errno),
        };
        PublicationError::NotPublished { phase, reason, cleanup }
    }
}

impl Drop for Temporary<'_> {
    /// Reached unsettled only by unwinding; nothing is left to report to.
    fn drop(&mut self) {
        if !self.settled {
            let _ = rustix::fs::unlinkat(self.root, self.name.as_str(), AtFlags::empty());
        }
    }
}

/// Test-only failures of the publication's own operations, armed per thread
/// so parallel tests stay apart. An armed operation fails once with its
/// error instead of being performed.
#[cfg(test)]
pub(crate) mod fault {
    use std::cell::Cell;

    use rustix::io::Errno;

    use super::Operation;

    thread_local! {
        static OPERATION: Cell<Option<(Operation, Errno)>> = const { Cell::new(None) };
        /// The next removal of a temporary fails with this error, leaving it.
        static CLEANUP: Cell<Option<Errno>> = const { Cell::new(None) };
    }

    pub(crate) fn fail(operation: Operation, errno: Errno) {
        OPERATION.with(|armed| armed.set(Some((operation, errno))));
    }

    pub(crate) fn fail_cleanup(errno: Errno) {
        CLEANUP.with(|armed| armed.set(Some(errno)));
    }

    pub(crate) fn armed() -> bool {
        OPERATION.with(Cell::get).is_some() || CLEANUP.with(Cell::get).is_some()
    }

    pub(super) fn hit(operation: Operation) -> Result<(), Errno> {
        OPERATION.with(|armed| match armed.get() {
            Some((armed_operation, errno)) if armed_operation == operation => {
                armed.set(None);
                Err(errno)
            }
            _ => Ok(()),
        })
    }

    pub(super) fn cleanup() -> Result<(), Errno> {
        CLEANUP.with(|armed| armed.take()).map_or(Ok(()), Err)
    }
}

#[cfg(test)]
use fault::{cleanup as checked_cleanup, hit as checked};

/// Performs nothing: only tests arm publication failures ([`fault`]).
#[cfg(not(test))]
fn checked(_: Operation) -> Result<(), Errno> {
    Ok(())
}

#[cfg(not(test))]
fn checked_cleanup() -> Result<(), Errno> {
    Ok(())
}

/// Errors after which a failed rename certainly did not happen.
pub(super) fn rename_definite(errno: Errno) -> bool {
    [
        Errno::EXIST,
        Errno::NOENT,
        Errno::ACCESS,
        Errno::PERM,
        Errno::INVAL,
        Errno::NOSYS,
        Errno::XDEV,
        Errno::ISDIR,
        Errno::NOTDIR,
        Errno::ROFS,
        Errno::LOOP,
        Errno::NAMETOOLONG,
        Errno::BUSY,
        Errno::NOSPC,
        Errno::DQUOT,
    ]
    .contains(&errno)
}

/// Synchronizes the installation root directory, making the entries renamed
/// into it durable.
fn sync_root(root: &OwnedFd) -> Result<(), Errno> {
    #[cfg(test)]
    if super::tests::fault::take(super::tests::fault::Fault::RootSyncFails) {
        return Err(Errno::IO);
    }
    rustix::fs::fsync(root)
}

/// Confirms the durability of whatever the evidence name now holds: the
/// evidence file, if there is one, and the root directory are synchronized.
/// Every examination does this before reading the evidence, so a
/// publication whose outcome or durability was not confirmed, by this owner
/// or an earlier one, is never relied on before it is durable.
///
/// Reading the evidence back cannot settle such a publication: a rename
/// is visible before it is durable, so the record read could still be lost
/// and the predecessor return. Only a successful synchronization makes what
/// is read authoritative.
pub(super) fn confirm_durable(root: &OwnedFd) -> Result<(), PublicationError> {
    let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::NOCTTY | OFlags::CLOEXEC;
    match rustix::fs::openat(root, EVIDENCE, flags, Mode::empty()) {
        Ok(fd) => {
            let stat = rustix::fs::fstat(&fd).map_err(PublicationError::Uncertain)?;
            // Only a regular file is synchronized; anything else is
            // refused by the examination that follows.
            if FileType::from_raw_mode(stat.st_mode) == FileType::RegularFile {
                rustix::fs::fsync(&fd).map_err(PublicationError::Uncertain)?;
            }
        }
        // Nothing there, or nothing the examination that follows accepts
        // (a symbolic link, a socket, an object this user cannot open).
        Err(Errno::NOENT | Errno::LOOP | Errno::NXIO | Errno::ACCESS | Errno::PERM) => {}
        Err(errno) => return Err(PublicationError::Uncertain(errno)),
    }
    sync_root(root).map_err(PublicationError::Uncertain)
}

/// After the rename: makes it durable and reads back exactly `record` from
/// the renamed temporary.
fn confirm(root: &OwnedFd, record: &Record, id: Option<FileId>) -> Result<(), PublicationError> {
    sync_root(root).map_err(PublicationError::Uncertain)?;
    #[cfg(test)]
    if super::tests::fault::take(super::tests::fault::Fault::PublicationUnconfirmed) {
        return Err(PublicationError::Uncertain(Errno::IO));
    }
    match read_record(root) {
        Ok(Some((found, found_id))) if found == *record && Some(found_id) == id => Ok(()),
        _ => Err(PublicationError::Uncertain(Errno::IO)),
    }
}

/// Publishes `evidence` where there is none, never replacing any.
pub(super) fn publish_first(root: &OwnedFd, evidence: &Evidence) -> Result<(), PublicationError> {
    let phase = Phase::First;
    let record = Record { evidence: evidence.clone(), binding: None };
    let mut temporary = Temporary::write(root, record.encode().as_bytes(), phase)?;
    let operation = Operation::RenameNoReplace;
    let renamed = checked(operation)
        .and_then(|()| rustix::fs::renameat_with(root, temporary.name.as_str(), root, EVIDENCE, RenameFlags::NOREPLACE));
    match renamed {
        Ok(()) => {}
        Err(Errno::EXIST) => return Err(temporary.discard(phase, Unpublished::Exists)),
        Err(errno) if rename_definite(errno) => return Err(temporary.discard(phase, Unpublished::Failed { operation, errno })),
        Err(errno) => {
            temporary.settled = true;
            return Err(PublicationError::Uncertain(errno));
        }
    }
    temporary.settled = true;
    confirm(root, &record, temporary.id)
}

/// Replaces the verified `predecessor` with `successor`, for an authorized
/// transition only. The successor keeps the predecessor's pepper binding:
/// a transition never drops a published binding or downgrades version 2.
pub(super) fn replace(root: &OwnedFd, predecessor: &Evidence, successor: &Evidence) -> Result<(), PublicationError> {
    if !authorized(predecessor, successor) {
        return Err(refused(Unpublished::Unauthorized));
    }
    transition(root, |present| {
        (present.evidence == *predecessor).then(|| Record { evidence: successor.clone(), binding: present.binding })
    })
}

/// Turns version-1 `active` evidence into version 2 carrying `binding`
/// (NAA-WP7-A-D04), for the recovery export only: the present record must be
/// exactly `active` without a binding. Evidence that already carries a
/// binding is never rewritten here.
pub(super) fn bind(root: &OwnedFd, active: &Evidence, binding: Binding) -> Result<(), PublicationError> {
    if !matches!(active, Evidence::Active { .. }) {
        return Err(refused(Unpublished::Unauthorized));
    }
    let predecessor = Record { evidence: active.clone(), binding: None };
    transition(root, |present| {
        (*present == predecessor).then(|| Record { evidence: active.clone(), binding: Some(binding) })
    })
}

/// The two reconstruction transitions (NAA-WP7-B-D05), version 2 only:
/// `active{I,S}` to `reconstructing{I, former S, store S'}` with a different
/// `S'` (the commitment), and `reconstructing{I, S, S'}` to `active{I,S'}`
/// (the completion). The present record must be exactly `predecessor` bound
/// to `binding`, which the successor carries unchanged: a binding is never
/// recomputed from an export or dropped.
pub(super) fn reconstruct(
    root: &OwnedFd,
    predecessor: &Evidence,
    successor: &Evidence,
    binding: Binding,
) -> Result<(), PublicationError> {
    let authorized = match (predecessor, successor) {
        (Evidence::Active { installation: a, store: s }, Evidence::Reconstructing { installation: b, former, store: t }) => {
            a == b && s == former && t != s
        }
        (Evidence::Reconstructing { installation: a, store: t, .. }, Evidence::Active { installation: b, store: u }) => {
            a == b && t == u
        }
        _ => false,
    };
    if !authorized {
        return Err(refused(Unpublished::Unauthorized));
    }
    let expected = Record { evidence: predecessor.clone(), binding: Some(binding) };
    transition(root, |present| {
        (*present == expected).then(|| Record { evidence: successor.clone(), binding: Some(binding) })
    })
}

/// The irrecoverable-pepper replacement's commitment (NAA-WP7-C-D06, C-R02
/// step D): exactly the `active{I,S}` record `predecessor`, of either
/// version, replaced by `replacing{I, former S, store S', former binding}`
/// with a different `S'` whose former binding is exactly the predecessor's
/// (`None` for version 1). The point of no return; nothing here invents or
/// carries a binding.
pub(super) fn commit_replacement(root: &OwnedFd, predecessor: &Record, successor: &Evidence) -> Result<(), PublicationError> {
    let authorized = match (&predecessor.evidence, successor) {
        (
            Evidence::Active { installation: a, store: s },
            Evidence::Replacing { installation: b, former, store: t, former_binding },
        ) => a == b && s == former && t != s && *former_binding == predecessor.binding,
        _ => false,
    };
    if !authorized {
        return Err(refused(Unpublished::Unauthorized));
    }
    let expected = predecessor.clone();
    transition(root, |present| (*present == expected).then(|| Record { evidence: successor.clone(), binding: None }))
}

/// The irrecoverable-pepper replacement's completion (NAA-WP7-C-D06, C-R02
/// step I): exactly `replacing{I,S,S',b}` replaced by version-2
/// `active{I,S'}` bound to `binding`, the binding computed from the
/// verified replacement's own pepper. The only transition that changes an
/// installation's operational binding; a binding equal to the former one is
/// refused, since it would be no replacement.
pub(super) fn complete_replacement(root: &OwnedFd, predecessor: &Evidence, successor: &Evidence, binding: Binding) -> Result<(), PublicationError> {
    let authorized = match (predecessor, successor) {
        (Evidence::Replacing { installation: a, store: t, former_binding, .. }, Evidence::Active { installation: b, store: u }) => {
            a == b && t == u && !former_binding.is_some_and(|former| former.matches(&binding))
        }
        _ => false,
    };
    if !authorized {
        return Err(refused(Unpublished::Unauthorized));
    }
    let expected = Record { evidence: predecessor.clone(), binding: None };
    transition(root, |present| {
        (*present == expected).then(|| Record { evidence: successor.clone(), binding: Some(binding) })
    })
}

/// A transition refused before any temporary was created.
fn refused(reason: Unpublished) -> PublicationError {
    PublicationError::NotPublished { phase: Phase::Replacement, reason, cleanup: Cleanup::NoTemporary }
}

/// Replaces the present record with the one `successor` makes of it, once
/// it is verified (`None`: it is not the expected predecessor).
fn transition(root: &OwnedFd, successor: impl FnOnce(&Record) -> Option<Record>) -> Result<(), PublicationError> {
    let phase = Phase::Replacement;
    let (present, successor) = match read_traced(root) {
        Ok(Some((found, id))) => match successor(&found) {
            Some(successor) => (id, successor),
            None => return Err(refused(Unpublished::PredecessorChanged)),
        },
        Ok(None) | Err((_, AuthError::Evidence(_) | AuthError::Questionable { .. })) => {
            return Err(refused(Unpublished::PredecessorChanged));
        }
        Err((operation, AuthError::Access { errno, .. })) => return Err(refused(Unpublished::Failed { operation, errno })),
        Err((operation, _)) => return Err(refused(Unpublished::Failed { operation, errno: Errno::IO })),
    };
    let mut temporary = Temporary::write(root, successor.encode().as_bytes(), phase)?;
    // Under installation ownership no cooperating writer changes the
    // evidence between this check and the rename.
    match layout::lookup(root, EVIDENCE, Object::Evidence) {
        Ok(Some(stat)) if FileId::of(&stat) == present => {}
        _ => return Err(temporary.discard(phase, Unpublished::PredecessorChanged)),
    }
    let operation = Operation::RenameReplace;
    match checked(operation).and_then(|()| rustix::fs::renameat(root, temporary.name.as_str(), root, EVIDENCE)) {
        Ok(()) => {}
        Err(errno) if rename_definite(errno) => return Err(temporary.discard(phase, Unpublished::Failed { operation, errno })),
        Err(errno) => {
            temporary.settled = true;
            return Err(PublicationError::Uncertain(errno));
        }
    }
    temporary.settled = true;
    #[cfg(test)]
    if super::tests::fault::take(super::tests::fault::Fault::TransitionUnconfirmed) {
        return Err(PublicationError::Uncertain(Errno::IO));
    }
    confirm(root, &successor, temporary.id)
}
