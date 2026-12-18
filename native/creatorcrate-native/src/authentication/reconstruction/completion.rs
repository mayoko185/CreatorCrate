//! The retirement-completion record (NAA-WP7-B-D09): durable, nonsecret
//! evidence, inside the reconstruction attempt's own directory
//! `authentication-retired/<S'>/`, that the attempt's retirement disposition
//! is complete and durable.
//!
//! **Object.** `reconstruction.json`: a regular, single-linked file of the
//! effective user, mode 0600, reached relative to the attempt's descriptor
//! without following a symbolic link.
//!
//! **Encoding.** Exactly the canonical bytes
//! `{"format":"creatorcrate-authentication-reconstruction-retirement","version":1,"installation":"<I>","former_store":"<S>","store":"<S'>","retirement":"retired"|"absent"}`
//! and one line feed: fixed field order, no whitespace or escape, identities
//! as 32 lowercase hex digits. `retired`: the original `authentication/`
//! existed and was renamed, durably, to `authentication-retired/<S'>/authentication`;
//! `absent`: no original directory existed, so nothing required retirement.
//!
//! **Validation.** At most [`LIMIT`] bytes are accepted (one more is read to
//! detect excess); the field table is decoded by the approved bounded
//! decoder ([`evidence::fields`]); exactly six fields, the format, version 1
//! (another integer version is unsupported), the disposition word, and byte
//! equality with the canonical re-encoding. The caller then requires the
//! record to name exactly the `reconstructing` evidence's identities and to
//! agree with the retired entry.
//!
//! **Publication** ([`publish`]). A temporary of fixed name is exclusively
//! created, written and synchronized, renamed without replacement to the
//! record's name, the attempt directory synchronized and the record read back
//! by the same object. A definitely failed rename publishes nothing; any
//! other failure is uncertain. A temporary an interrupted publication left
//! is the attempt's own and authorizes nothing: it is removed before the next
//! publication only if it is a regular, single-linked file of the effective
//! user that no one else can access.

use std::fs::File;
use std::io::Write as _;
use std::os::fd::{AsFd, OwnedFd};

use rustix::fs::{AtFlags, FileType, Mode, OFlags, RenameFlags, Stat};
use rustix::io::Errno;

use super::super::evidence::{self, Identity, rename_definite};
use super::super::layout::FileId;

/// The record's name in the attempt's directory.
pub(crate) const NAME: &str = "reconstruction.json";
/// The publication's temporary in the attempt's directory.
pub(crate) const TEMPORARY: &str = ".reconstruction.json.tmp";
const FORMAT: &str = "creatorcrate-authentication-reconstruction-retirement";
const VERSION: u64 = 1;
const FILE_MODE: u32 = 0o600;
/// The most bytes a record may hold: that of every record of the lifecycle
/// evidence, so its reading and decoding are accounted as one evidence
/// record's ([`super::super::recovery::export::RECORD_BYTES`] and the
/// field table within `RECOVERY_BYTES`).
pub(crate) const LIMIT: usize = evidence::LIMIT;

/// The retirement disposition a record establishes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Disposition {
    /// The original authentication directory was durably retired.
    Retired,
    /// No original authentication directory existed to retire.
    Absent,
}

impl Disposition {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Disposition::Retired => "retired",
            Disposition::Absent => "absent",
        }
    }
}

/// One record. Nothing here is secret.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Completion {
    pub(crate) installation: Identity,
    pub(crate) former: Identity,
    pub(crate) store: Identity,
    pub(crate) disposition: Disposition,
}

/// Why a record, or what stands at its name, is refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Defect {
    /// Not exactly a record of this format.
    Malformed,
    /// A record of another integer version.
    Unsupported,
    /// The object at the record's or the temporary's name is not one a
    /// publication creates.
    Object,
    /// It names another installation or attempt than the evidence.
    Foreign,
    /// Its disposition contradicts the retired entry.
    Contradicted,
    /// Reading it failed.
    Access(Errno),
}

/// Why a publication did not establish the record.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Unpublished {
    /// Nothing is at the record's name (the error that stopped it).
    Failed(Errno),
    /// A temporary of an earlier publication is not one it created.
    Remnant,
    /// The record may or may not be at its name, or not durably.
    Uncertain(Errno),
}

impl Completion {
    /// The canonical encoding.
    pub(crate) fn encode(&self) -> String {
        format!(
            "{{\"format\":\"{FORMAT}\",\"version\":{VERSION},\"installation\":\"{}\",\"former_store\":\"{}\",\"store\":\"{}\",\"retirement\":\"{}\"}}\n",
            self.installation.hex(),
            self.former.hex(),
            self.store.hex(),
            self.disposition.name()
        )
    }

    /// Decodes `bytes` strictly (see the module documentation).
    pub(crate) fn decode(bytes: &[u8]) -> Result<Completion, Defect> {
        let damage = |damage| match damage {
            evidence::Damage::Malformed => Defect::Malformed,
            evidence::Damage::Unsupported => Defect::Unsupported,
        };
        let fields = evidence::fields(bytes, |version| version == VERSION).map_err(damage)?;
        let field = |name: &str| fields.iter().find(|(key, _)| key == name).map(|(_, value)| value);
        match field("version") {
            Some(serde_json::Value::Number(n)) => match n.as_u64() {
                Some(VERSION) => {}
                Some(_) => return Err(Defect::Unsupported),
                None => return Err(Defect::Malformed),
            },
            _ => return Err(Defect::Malformed),
        }
        let text = |name: &str| match field(name) {
            Some(serde_json::Value::String(value)) => Ok(value.as_str()),
            _ => Err(Defect::Malformed),
        };
        let identity = |name: &str| text(name).and_then(|value| Identity::parse(value).ok_or(Defect::Malformed));
        if fields.len() != 6 || text("format")? != FORMAT {
            return Err(Defect::Malformed);
        }
        let disposition = match text("retirement")? {
            "retired" => Disposition::Retired,
            "absent" => Disposition::Absent,
            _ => return Err(Defect::Malformed),
        };
        let completion = Completion {
            installation: identity("installation")?,
            former: identity("former_store")?,
            store: identity("store")?,
            disposition,
        };
        if completion.former == completion.store || completion.encode().as_bytes() != bytes {
            return Err(Defect::Malformed);
        }
        Ok(completion)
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

/// Opens the record in `attempt`, confirmed exact and the object examined.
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
pub(crate) fn read(attempt: &OwnedFd) -> Result<Option<Completion>, Defect> {
    Ok(read_with_id(attempt)?.map(|(completion, _)| completion))
}

fn read_with_id(attempt: &OwnedFd) -> Result<Option<(Completion, FileId)>, Defect> {
    let Some((file, id)) = open(attempt)? else {
        return Ok(None);
    };
    let bytes = evidence::read_limited(file, LIMIT).map_err(Defect::Access)?;
    if bytes.len() > LIMIT {
        return Err(Defect::Malformed);
    }
    Completion::decode(&bytes).map(|completion| Some((completion, id)))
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

/// Removes a temporary an interrupted publication left (see the module
/// documentation); refused if it is not one a publication creates.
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
pub(crate) fn publish(attempt: &OwnedFd, record: &Completion) -> Result<(), Unpublished> {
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
    super::stop::point(super::stop::Stop::RecordTemporary).map_err(|_| Unpublished::Failed(Errno::INTR))?;
    match rustix::fs::renameat_with(attempt, TEMPORARY, attempt, NAME, RenameFlags::NOREPLACE) {
        Ok(()) => {}
        Err(errno) if rename_definite(errno) => return Err(discard(errno)),
        Err(errno) => return Err(Unpublished::Uncertain(errno)),
    }
    #[cfg(test)]
    super::stop::point(super::stop::Stop::RecordUncertain).map_err(|_| Unpublished::Uncertain(Errno::IO))?;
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

    #[test]
    fn the_record_decodes_only_its_exact_canonical_encoding() {
        let record = Completion { installation: id('a'), former: id('b'), store: id('c'), disposition: Disposition::Absent };
        let encoded = record.encode();
        assert_eq!(Completion::decode(encoded.as_bytes()), Ok(record));
        let retired = Completion { disposition: Disposition::Retired, ..record };
        assert_eq!(Completion::decode(retired.encode().as_bytes()), Ok(retired));
        let cases: [(String, Defect); 9] = [
            (encoded.replace("\"absent\"", "\"gone\""), Defect::Malformed),
            (encoded.replace("\"version\":1", "\"version\":2"), Defect::Unsupported),
            (encoded.replace("\"version\":1", "\"version\":\"1\""), Defect::Malformed),
            (encoded.replace('\n', ""), Defect::Malformed),
            (encoded.replace(",\"store\"", ", \"store\""), Defect::Malformed),
            (encoded.replace("}\n", ",\"extra\":1}\n"), Defect::Malformed),
            (encoded.replace(&"c".repeat(32), &"b".repeat(32)), Defect::Malformed),
            (encoded.replace("absent", "abs\\u0065nt"), Defect::Malformed),
            (encoded.replace("\"retirement\":\"absent\"", "\"retirement\":[\"absent\"]"), Defect::Malformed),
        ];
        for (bytes, defect) in cases {
            assert_eq!(Completion::decode(bytes.as_bytes()), Err(defect), "{bytes}");
        }
        assert!(encoded.len() < LIMIT);
    }
}
