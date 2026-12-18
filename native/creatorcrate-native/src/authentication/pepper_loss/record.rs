//! The durable operator intent (NAA-WP7-C-D06, C-R01, as corrected by
//! NAA-WP7-C-C1 B1 and NAA-WP7-C-D11.4): nonsecret evidence, inside the replacement attempt's
//! own directory `authentication-retired/<S'>/`, of exactly what the
//! operator declared and confirmed. It is published, and made durable,
//! before `active → replacing` is published: a prepared intent beside
//! `active` evidence authorizes nothing (the original authority stays
//! authoritative and the attempt is inert); together with the `replacing`
//! evidence that names its attempt it is the committed intent every
//! resumption requires. It records no retirement: the actual retirement
//! completion is the separate retirement-completion record of the accepted
//! D09 facility (`reconstruction::completion`, `reconstruction.json`) in the
//! same attempt directory, published only once the former authority's
//! retirement is complete and durable.
//!
//! **Object.** `pepper-loss.json`: a regular, single-linked file of the
//! effective user, mode 0600, reached relative to the attempt's descriptor
//! without following a symbolic link. Never replaced, rewritten or removed.
//!
//! **Encoding.** Exactly the canonical bytes, in this field order, with no
//! whitespace or escape and one line feed:
//! `{"format":"creatorcrate-authentication-pepper-loss","version":1,`
//! `"installation":"<I>","former_store":"<S>","store":"<S'>",`
//! `"former_evidence_version":1|2,"former_binding":"<64 hex>"|"none",`
//! `"declaration":"operator","condition":"<observed condition>",`
//! `"mode":"enabled"|"disabled","operator_username":"<name>"|null,`
//! `"application_database":"<32 hex>",`
//! `"creation_generation":"<32 hex>","closure":"preserve"|"close-unexecuted",`
//! `"closure_population":"<64 hex>"|"none","closure_pending":<n>,"closure_closed":<n>}`.
//! Identities are 32 and bindings and digests 64 lowercase hex digits; the
//! username is the validated, normalized form; `"none"` is the explicit
//! absence of a former binding (version 1 bound none) and of a population
//! (closure not authorized, with both counts 0). The application database is
//! bound by its permanent logical identity (`persistence::identity`), never
//! by its device and inode, which a legitimate remount may change; the counts
//! are the
//! authorized population's pending rows and the rows previous replacements
//! had already closed in it. `declaration` records that irrecoverability is
//! the operator's declaration, kept apart from `condition`, which the system
//! observed. No password, pepper, signing secret, owner key, fingerprint or
//! operation identity is ever written.
//!
//! **Validation.** At most [`LIMIT`] bytes (one more read to detect excess);
//! a strictly positional scan of exactly that grammar, which holds nothing
//! but the record itself; a version other than 1 is unsupported; then byte
//! equality with the canonical re-encoding and the record's own consistency
//! (former version 1 exactly without a former binding, distinct stores, the
//! closure fields agreeing, the mode and username agreeing). The records of
//! the unaccepted RESUME-01 candidate (with a `retirement` field) and of the
//! unaccepted C1 candidate (with `application_device` and
//! `application_inode`) are not this grammar and are refused, never
//! migrated.
//!
//! **Publication** ([`publish`]) is the retirement-completion record's: a
//! temporary of fixed name exclusively created, written and synchronized,
//! renamed without replacement, the attempt directory synchronized and the
//! record read back by the same object; a definitely failed rename
//! publishes nothing, anything else is uncertain. A temporary an
//! interrupted publication left is removed first only if it is a regular,
//! single-linked file of the effective user that no one else can access.

use std::fs::File;
use std::io::Write as _;
use std::os::fd::{AsFd, OwnedFd};

use rustix::fs::{AtFlags, FileType, Mode, OFlags, RenameFlags, Stat};
use rustix::io::Errno;

use super::super::evidence::{self, Binding, Identity, rename_definite};
use super::super::layout::FileId;
use super::super::reconstruction::Mode as AuthenticationMode;
use super::Condition;
use crate::persistence::identity::DatabaseIdentity;

/// The record's name in the attempt's directory.
pub(crate) const NAME: &str = "pepper-loss.json";
/// The publication's temporary in the attempt's directory.
pub(crate) const TEMPORARY: &str = ".pepper-loss.json.tmp";
const FORMAT: &str = "creatorcrate-authentication-pepper-loss";
const VERSION: u64 = 1;
const FILE_MODE: u32 = 0o600;
/// The most bytes a record may hold: that of every lifecycle evidence
/// record, so its reading and re-encoding are accounted as evidence records
/// are (within `RECOVERY_BYTES`). A maximal record is shorter
/// (`the_record_decodes_only_its_exact_canonical_encoding`).
pub(crate) const LIMIT: usize = evidence::LIMIT;
const NONE: &str = "none";

/// The confirmed closure selection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Closure {
    /// Every accepted unresolved record preserved (the default).
    Preserve,
    /// The separately confirmed closure of exactly this population:
    /// `pending` rows to close, `closed` rows previous replacements had
    /// already closed in it (the baseline, never closed again).
    Close { population: [u8; 32], pending: u64, closed: u64 },
}

/// One loss record. Nothing here is secret.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct LossRecord {
    pub(crate) installation: Identity,
    pub(crate) former: Identity,
    pub(crate) store: Identity,
    /// `None` exactly for a version-1 predecessor.
    pub(crate) former_binding: Option<Binding>,
    /// The condition observed when the operator confirmed.
    pub(crate) condition: Condition,
    pub(crate) mode: AuthenticationMode,
    /// The application database's permanent logical identity.
    pub(crate) database: DatabaseIdentity,
    pub(crate) generation: String,
    pub(crate) closure: Closure,
}

/// Why a record, or what stands at its name, is refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Defect {
    /// No intent where `replacing` evidence requires one.
    Missing,
    Malformed,
    Unsupported,
    /// The object at the record's or the temporary's name is not one a
    /// publication creates.
    Object,
    /// It names another installation or attempt than the evidence.
    Foreign,
    Access(Errno),
}

/// Why a publication did not establish the record.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Unpublished {
    Failed(Errno),
    Remnant,
    Uncertain(Errno),
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

impl LossRecord {
    /// The canonical encoding.
    pub(crate) fn encode(&self) -> String {
        let (mode, username) = match &self.mode {
            AuthenticationMode::Enabled { username } => ("enabled", format!("\"{username}\"")),
            AuthenticationMode::Disabled => ("disabled", "null".to_owned()),
        };
        let (closure, population, pending, closed) = match self.closure {
            Closure::Preserve => ("preserve", NONE.to_owned(), 0, 0),
            Closure::Close { population, pending, closed } => ("close-unexecuted", hex(&population), pending, closed),
        };
        format!(
            "{{\"format\":\"{FORMAT}\",\"version\":{VERSION},\"installation\":\"{}\",\"former_store\":\"{}\",\"store\":\"{}\",\
             \"former_evidence_version\":{},\"former_binding\":\"{}\",\"declaration\":\"operator\",\"condition\":\"{}\",\
             \"mode\":\"{mode}\",\"operator_username\":{username},\"application_database\":\"{}\",\
             \"creation_generation\":\"{}\",\"closure\":\"{closure}\",\
             \"closure_population\":\"{population}\",\"closure_pending\":{pending},\"closure_closed\":{closed}}}\n",
            self.installation.hex(),
            self.former.hex(),
            self.store.hex(),
            if self.former_binding.is_some() { 2 } else { 1 },
            self.former_binding.map_or_else(|| NONE.to_owned(), |binding| binding.hex()),
            self.condition.name(),
            self.database.hex().as_str(),
            self.generation,
        )
    }

    /// Decodes `bytes` strictly (see the module documentation).
    pub(crate) fn decode(bytes: &[u8]) -> Result<LossRecord, Defect> {
        if bytes.len() > LIMIT {
            return Err(Defect::Malformed);
        }
        let mut scan = Scan { bytes, at: 0 };
        scan.literal(&format!("{{\"format\":\"{FORMAT}\",\"version\":"))?;
        if scan.number()? != VERSION {
            return Err(Defect::Unsupported);
        }
        scan.literal(",\"installation\":")?;
        let installation = scan.identity()?;
        scan.literal(",\"former_store\":")?;
        let former = scan.identity()?;
        scan.literal(",\"store\":")?;
        let store = scan.identity()?;
        scan.literal(",\"former_evidence_version\":")?;
        let former_version = scan.number()?;
        scan.literal(",\"former_binding\":")?;
        let former_binding = match scan.text()? {
            NONE => None,
            text => Some(Binding::parse(text).ok_or(Defect::Malformed)?),
        };
        scan.literal(",\"declaration\":\"operator\",\"condition\":")?;
        let condition = Condition::parse(scan.text()?).ok_or(Defect::Malformed)?;
        scan.literal(",\"mode\":")?;
        let mode = scan.text()?;
        scan.literal(",\"operator_username\":")?;
        let username = if scan.peek(b'n') {
            scan.literal("null")?;
            None
        } else {
            Some(scan.text()?)
        };
        let mode = match (mode, username) {
            ("enabled", Some(username)) => AuthenticationMode::parse("enabled", Some(username)).map_err(|_| Defect::Malformed)?,
            ("disabled", None) => AuthenticationMode::Disabled,
            _ => return Err(Defect::Malformed),
        };
        scan.literal(",\"application_database\":")?;
        let database = DatabaseIdentity::parse(scan.text()?).ok_or(Defect::Malformed)?;
        scan.literal(",\"creation_generation\":")?;
        let generation = scan.text()?;
        if generation.len() != 32 || !generation.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
            return Err(Defect::Malformed);
        }
        let generation = generation.to_owned();
        scan.literal(",\"closure\":")?;
        let closure = scan.text()?;
        scan.literal(",\"closure_population\":")?;
        let population = scan.text()?;
        scan.literal(",\"closure_pending\":")?;
        let pending = scan.number()?;
        scan.literal(",\"closure_closed\":")?;
        let closed = scan.number()?;
        let closure = match (closure, population) {
            ("preserve", NONE) if pending == 0 && closed == 0 => Closure::Preserve,
            ("close-unexecuted", population) => {
                Closure::Close { population: evidence::parse_hex::<32>(population).ok_or(Defect::Malformed)?, pending, closed }
            }
            _ => return Err(Defect::Malformed),
        };
        scan.literal("}\n")?;
        if scan.at != bytes.len() {
            return Err(Defect::Malformed);
        }
        let record = LossRecord { installation, former, store, former_binding, condition, mode, database, generation, closure };
        let consistent = former != store && (former_version == 2) == record.former_binding.is_some() && matches!(former_version, 1 | 2);
        if !consistent || record.encode().as_bytes() != bytes {
            return Err(Defect::Malformed);
        }
        Ok(record)
    }
}

/// A strictly positional scan over a record's bytes.
struct Scan<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl<'a> Scan<'a> {
    fn literal(&mut self, expected: &str) -> Result<(), Defect> {
        let end = self.at + expected.len();
        if self.bytes.get(self.at..end) != Some(expected.as_bytes()) {
            return Err(Defect::Malformed);
        }
        self.at = end;
        Ok(())
    }

    fn peek(&self, byte: u8) -> bool {
        self.bytes.get(self.at) == Some(&byte)
    }

    /// A quoted word of `a-z`, `0-9`, `.`, `_` and `-`, at most 64 bytes:
    /// every value the record holds, and nothing an escape could hide.
    fn text(&mut self) -> Result<&'a str, Defect> {
        self.literal("\"")?;
        let start = self.at;
        while let Some(&byte) = self.bytes.get(self.at) {
            if byte == b'"' {
                break;
            }
            if !(byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'.' | b'_' | b'-')) || self.at - start == 64 {
                return Err(Defect::Malformed);
            }
            self.at += 1;
        }
        let text = std::str::from_utf8(&self.bytes[start..self.at]).map_err(|_| Defect::Malformed)?;
        self.literal("\"")?;
        if text.is_empty() {
            return Err(Defect::Malformed);
        }
        Ok(text)
    }

    fn identity(&mut self) -> Result<Identity, Defect> {
        Identity::parse(self.text()?).ok_or(Defect::Malformed)
    }

    /// A decimal integer without sign or leading zero, at most 20 digits.
    fn number(&mut self) -> Result<u64, Defect> {
        let start = self.at;
        while self.bytes.get(self.at).is_some_and(u8::is_ascii_digit) && self.at - start < 20 {
            self.at += 1;
        }
        let digits = &self.bytes[start..self.at];
        if digits.is_empty() || (digits.len() > 1 && digits[0] == b'0') {
            return Err(Defect::Malformed);
        }
        std::str::from_utf8(digits).ok().and_then(|text| text.parse().ok()).ok_or(Defect::Malformed)
    }
}

fn lookup(dir: impl AsFd, name: &str) -> Result<Option<Stat>, Errno> {
    match rustix::fs::statat(dir, name, AtFlags::SYMLINK_NOFOLLOW) {
        Ok(stat) => Ok(Some(stat)),
        Err(Errno::NOENT) => Ok(None),
        Err(errno) => Err(errno),
    }
}

/// Exactly a record as a publication leaves it.
fn exact(stat: &Stat) -> bool {
    FileType::from_raw_mode(stat.st_mode) == FileType::RegularFile
        && stat.st_nlink == 1
        && stat.st_uid == rustix::process::geteuid().as_raw()
        && stat.st_mode & 0o7777 == FILE_MODE
}

fn open(attempt: &OwnedFd) -> Result<Option<(File, FileId)>, Defect> {
    let Some(found) = lookup(attempt, NAME).map_err(Defect::Access)? else {
        return Ok(None);
    };
    if !exact(&found) {
        return Err(Defect::Object);
    }
    let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::NOCTTY | OFlags::CLOEXEC;
    let fd = rustix::fs::openat(attempt, NAME, flags, Mode::empty()).map_err(Defect::Access)?;
    let opened = rustix::fs::fstat(&fd).map_err(Defect::Access)?;
    if FileId::of(&opened) != FileId::of(&found) || !exact(&opened) {
        return Err(Defect::Object);
    }
    Ok(Some((File::from(fd), FileId::of(&opened))))
}

/// The record in `attempt`; `None` when none is published. Reading changes
/// nothing.
pub(crate) fn read(attempt: &OwnedFd) -> Result<Option<LossRecord>, Defect> {
    Ok(read_with_id(attempt)?.map(|(record, _)| record))
}

fn read_with_id(attempt: &OwnedFd) -> Result<Option<(LossRecord, FileId)>, Defect> {
    let Some((file, id)) = open(attempt)? else {
        return Ok(None);
    };
    let bytes = evidence::read_limited(file, LIMIT).map_err(Defect::Access)?;
    if bytes.len() > LIMIT {
        return Err(Defect::Malformed);
    }
    LossRecord::decode(&bytes).map(|record| Some((record, id)))
}

/// Makes a published record durable before anything relies on it: the
/// record, then the attempt's directory, the namespace and the root.
pub(crate) fn synchronize(root: &OwnedFd, namespace: &OwnedFd, attempt: &OwnedFd) -> Result<(), Errno> {
    let (file, _) = open(attempt)
        .map_err(|defect| if let Defect::Access(errno) = defect { errno } else { Errno::IO })?
        .ok_or(Errno::NOENT)?;
    rustix::fs::fsync(&file)?;
    rustix::fs::fsync(attempt)?;
    rustix::fs::fsync(namespace)?;
    rustix::fs::fsync(root)
}

fn remove_remnant(attempt: &OwnedFd) -> Result<(), Unpublished> {
    let Some(stat) = lookup(attempt, TEMPORARY).map_err(Unpublished::Failed)? else {
        return Ok(());
    };
    let own = FileType::from_raw_mode(stat.st_mode) == FileType::RegularFile
        && stat.st_nlink == 1
        && stat.st_uid == rustix::process::geteuid().as_raw()
        && stat.st_mode & 0o077 == 0;
    if !own {
        return Err(Unpublished::Remnant);
    }
    rustix::fs::unlinkat(attempt, TEMPORARY, AtFlags::empty()).map_err(Unpublished::Failed)?;
    rustix::fs::fsync(attempt).map_err(Unpublished::Failed)
}

/// Publishes `record` in `attempt`, where none is (see the module
/// documentation).
pub(crate) fn publish(attempt: &OwnedFd, record: &LossRecord) -> Result<(), Unpublished> {
    remove_remnant(attempt)?;
    let flags = OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let fd = rustix::fs::openat(attempt, TEMPORARY, flags, Mode::from_raw_mode(FILE_MODE)).map_err(Unpublished::Failed)?;
    let discard = |errno| {
        let _ = rustix::fs::unlinkat(attempt, TEMPORARY, AtFlags::empty());
        Unpublished::Failed(errno)
    };
    // The creation mode is narrowed by the umask; the exact mode is set on
    // the object just created.
    rustix::fs::fchmod(&fd, Mode::from_raw_mode(FILE_MODE)).map_err(discard)?;
    let mut file = File::from(fd);
    let io = |error: std::io::Error| Errno::from_io_error(&error).unwrap_or(Errno::IO);
    file.write_all(record.encode().as_bytes()).map_err(|error| discard(io(error)))?;
    file.sync_all().map_err(|error| discard(io(error)))?;
    let created = FileId::of(&rustix::fs::fstat(&file).map_err(discard)?);
    drop(file);
    #[cfg(test)]
    super::stop::point(super::stop::Stop::IntentTemporary).map_err(|_| Unpublished::Failed(Errno::INTR))?;
    match rustix::fs::renameat_with(attempt, TEMPORARY, attempt, NAME, RenameFlags::NOREPLACE) {
        Ok(()) => {}
        Err(errno) if rename_definite(errno) => return Err(discard(errno)),
        Err(errno) => return Err(Unpublished::Uncertain(errno)),
    }
    #[cfg(test)]
    super::stop::point(super::stop::Stop::IntentUncertain).map_err(|_| Unpublished::Uncertain(Errno::IO))?;
    rustix::fs::fsync(attempt).map_err(Unpublished::Uncertain)?;
    match read_with_id(attempt) {
        Ok(Some((found, id))) if found == *record && id == created => Ok(()),
        _ => Err(Unpublished::Uncertain(Errno::IO)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(byte: char) -> Identity {
        Identity::parse(&byte.to_string().repeat(32)).unwrap()
    }

    fn sample(mode: AuthenticationMode, closure: Closure, former_binding: Option<Binding>) -> LossRecord {
        LossRecord {
            installation: id('a'),
            former: id('b'),
            store: id('c'),
            former_binding,
            condition: Condition::Inconsistent,
            mode,
            database: DatabaseIdentity::parse(DATABASE).unwrap(),
            generation: "0123456789abcdef0123456789abcdef".to_owned(),
            closure,
        }
    }

    const DATABASE: &str = "5a5a5a5a0123456789abcdef5a5a5a5a";

    #[test]
    fn the_record_decodes_only_its_exact_canonical_encoding() {
        let binding = Binding::parse(&"d".repeat(64)).unwrap();
        let longest = AuthenticationMode::parse("enabled", Some(&"u".repeat(64))).unwrap();
        let maximal = sample(longest, Closure::Close { population: [0xee; 32], pending: u64::MAX, closed: u64::MAX }, Some(binding));
        assert!(maximal.encode().len() < LIMIT, "a maximal record is {} bytes", maximal.encode().len());
        for record in [
            maximal,
            sample(AuthenticationMode::Disabled, Closure::Preserve, None),
            sample(AuthenticationMode::parse("enabled", Some("operator")).unwrap(), Closure::Preserve, Some(binding)),
            sample(AuthenticationMode::Disabled, Closure::Close { population: [1; 32], pending: 0, closed: 0 }, None),
        ] {
            assert_eq!(LossRecord::decode(record.encode().as_bytes()), Ok(record));
        }
        let encoded = sample(AuthenticationMode::Disabled, Closure::Preserve, None).encode();
        assert!(encoded.contains(&format!("\"application_database\":\"{DATABASE}\",")), "{encoded}");
        let opening = encoded.replace("}\n", ",\"retirement\":\"retired\"}\n");
        let device_inode = encoded.replace(&format!("\"application_database\":\"{DATABASE}\""), "\"application_device\":2049,\"application_inode\":131077");
        let cases: [(String, Defect); 18] = [
            (encoded.replace("\"version\":1", "\"version\":2"), Defect::Unsupported),
            (encoded.replace("\"version\":1", "\"version\":01"), Defect::Malformed),
            (encoded.replace('\n', ""), Defect::Malformed),
            (encoded.replace(",\"store\"", ", \"store\""), Defect::Malformed),
            (encoded.replace("}\n", ",\"extra\":1}\n"), Defect::Malformed),
            (encoded.replace(&"c".repeat(32), &"b".repeat(32)), Defect::Malformed),
            (encoded.replace("operator\"", "system\""), Defect::Malformed),
            (encoded.replace("\"former_evidence_version\":1", "\"former_evidence_version\":2"), Defect::Malformed),
            (encoded.replace("\"closure_pending\":0", "\"closure_pending\":1"), Defect::Malformed),
            (encoded.replace("\"closure_closed\":0", "\"closure_closed\":1"), Defect::Malformed),
            (encoded.replace("disabled", "dis\\u0061bled"), Defect::Malformed),
            (encoded.replace("\"operator_username\":null", "\"operator_username\":\"op\""), Defect::Malformed),
            (encoded.replace("authority-inconsistent", "not-recorded"), Defect::Malformed),
            (encoded.replace(DATABASE, &DATABASE.to_uppercase()), Defect::Malformed),
            (encoded.replace(DATABASE, &DATABASE[..30]), Defect::Malformed),
            (encoded.replace(&format!("\"{DATABASE}\""), "\"none\""), Defect::Malformed),
            // The unaccepted RESUME-01 form (a retirement claim) is refused.
            (opening, Defect::Malformed),
            // The unaccepted C1 form (device and inode) is refused, never
            // migrated.
            (device_inode, Defect::Malformed),
        ];
        for (bytes, defect) in cases {
            assert_eq!(LossRecord::decode(bytes.as_bytes()), Err(defect), "{bytes}");
        }
    }
}
