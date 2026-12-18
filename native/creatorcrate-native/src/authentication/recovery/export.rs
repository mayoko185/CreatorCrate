//! The operator's offline pepper recovery export (NAA-WP7-A-D06): the work
//! of `--export-pepper-recovery`, under the installation ownership its
//! caller established before anything here runs.
//!
//! In order, each step only after the previous one succeeded:
//!
//! 1. both destinations are resolved and refused if unsafe
//!    ([`super::publish`]), before the authority is examined;
//! 2. the installation's standing must be `Established` (which, for
//!    version-2 evidence, includes the stored pepper's agreement with its
//!    binding), and its trusted lifecycle evidence `Active` evidence naming
//!    that installation and store;
//! 3. within a ledger carrying the installation's approved allocation, the
//!    store is opened through the checked opening, the pepper alone is read
//!    in one transaction that writes nothing, and the connection's closure
//!    is confirmed;
//! 4. the pepper binding is computed; version-1 evidence is migrated to
//!    version 2 ([`super::super::evidence::bind`]), version-2 evidence is
//!    verified and never rewritten, and a mismatch is refused;
//! 5. a fresh recovery key seals the pepper; the key file is published and
//!    read back, then the export;
//! 6. both are reopened independently by path and the export is opened with
//!    the key against the trusted evidence read again; the recovered pepper
//!    must be exactly the store's.
//!
//! Nothing is retried, regenerated over an existing destination, removed or
//! cleaned up beyond a publication's own temporary. The caller settles the
//! installation's custody and releases ownership afterwards, and reports
//! physical storage independence as unconfirmed whatever happened here.

use std::fmt;
use std::path::{Path, PathBuf};

use super::super::allocation::{self, CONNECTION_BYTES, InstallationFacts};
use super::super::evidence::{self, Binding, Evidence, Identity, Record};
use super::super::layout::{DIRECTORY, FileId, RETIRED};
use super::super::service::{ServiceError, standing_bytes};
use super::super::store::{self, Outcome, Pepper, Sizes};
use super::super::{AuthError, Installation, ManagedPath, PublicationError, Standing, standing_name};
use super::publish::{self, Destination, Material, Mismatch, Refused, Unpublished, Unsafe};
use super::{EXPORT_BYTES, KEY_FILE_BYTES, RecoveryKey, Refusal, SealError, Trusted};
use crate::jobs::resources::Resource;
use crate::specification::ALLOCATION_OVERHEAD;

/// What the operator's export is for.
pub(crate) struct Request<'a> {
    /// The export file to create, absolute.
    pub(crate) export: &'a Path,
    /// The key file to create, absolute.
    pub(crate) key: &'a Path,
    /// Every configured storage location of the installation, none of
    /// which may contain a destination.
    pub(crate) configured: &'a [ManagedPath],
}

/// The lifecycle evidence's disposition.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum EvidenceOutcome {
    /// Not reached, or unchanged by a refusal.
    Unchanged,
    /// Version-2 evidence whose binding the store's pepper yields; not
    /// rewritten.
    Verified,
    /// Version-1 evidence durably replaced by version 2 and read back.
    Migrated,
    /// The migration's outcome or durability is not known; the installation
    /// is fenced until its standing is established again.
    Uncertain,
}

impl EvidenceOutcome {
    pub(crate) fn name(self) -> &'static str {
        match self {
            EvidenceOutcome::Unchanged => "unchanged",
            EvidenceOutcome::Verified => "version-2-verified",
            EvidenceOutcome::Migrated => "version-2-established",
            EvidenceOutcome::Uncertain => "uncertain",
        }
    }
}

/// What the publication of the two files established.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Disposition {
    /// No recovery file was published. A temporary holding key material may
    /// remain: see the report's remnants.
    Nothing,
    /// The key file is durable and verified; the export is not published.
    KeyOnly,
    /// The key file is durably published, but reading it back did not
    /// verify it; the export is not published.
    KeyUnverified,
    /// Whether the key file was published, or durably, is not known.
    KeyUncertain,
    /// The key file is verified; whether the export was published, or
    /// durably, is not known.
    ExportUncertain,
    /// Both files are durably published; reading the export back or
    /// independent verification of both did not succeed.
    VerificationFailed,
    /// Both files are published, durable and independently verified.
    Verified,
}

impl Disposition {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Disposition::Nothing => "nothing-published",
            Disposition::KeyOnly => "key-only",
            Disposition::KeyUnverified => "key-unverified",
            Disposition::KeyUncertain => "key-uncertain",
            Disposition::ExportUncertain => "export-uncertain",
            Disposition::VerificationFailed => "verification-failed",
            Disposition::Verified => "verified",
        }
    }
}

/// Why the export did not complete. Nothing here carries a secret.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Failure {
    Destination { material: Material, problem: Unsafe },
    Storage(AuthError),
    /// The installation is not established.
    Standing(Standing),
    /// The trusted lifecycle evidence is missing or not the `Active`
    /// evidence of the established installation and store: never adopted
    /// or reconstructed.
    Evidence,
    /// The trusted version-2 evidence's binding is not the one the pepper
    /// read yields: refused, never corrected. The standing examination
    /// already refuses such an installation (`Standing::MismatchedPepper`);
    /// this repeats the same check for the pepper actually read.
    IncorrectBinding,
    /// The version-2 evidence was not published.
    Migration(PublicationError),
    Resources(ServiceError),
    Random(rustix::io::Errno),
    Publication { material: Material, problem: Unpublished },
    ReadBack { material: Material, problem: Mismatch },
    /// The published export did not open against the trusted evidence.
    Opening(Refusal),
    /// The export opened, but not to the store's pepper.
    Different,
}

impl fmt::Display for Failure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Failure::Destination { material, problem } => write!(f, "the {} destination is refused: {problem}", material.name()),
            Failure::Storage(error) => write!(f, "authentication storage: {error}"),
            Failure::Standing(standing) => write!(
                f,
                "the installation is not established ({}); nothing is exported from it",
                standing_name(standing)
            ),
            Failure::Evidence => f.write_str(
                "the trusted lifecycle evidence is not the active evidence of the established store; it is never adopted or reconstructed",
            ),
            Failure::IncorrectBinding => f.write_str(
                "the lifecycle evidence's pepper binding does not match the store's pepper; nothing was changed or exported",
            ),
            Failure::Migration(error) => write!(f, "version-2 lifecycle evidence was not published: {error:?}"),
            Failure::Resources(error) => write!(f, "the export cannot be accommodated: {error:?}"),
            Failure::Random(errno) => write!(f, "the kernel's random source failed: {errno}"),
            Failure::Publication { material, problem: Unpublished::NotPublished { reason, .. } } => {
                write!(f, "the {} file was not published: {reason:?}", material.name())
            }
            Failure::Publication { material, problem: Unpublished::Uncertain { errno, .. } } => {
                write!(f, "whether the {} file was durably published is not known: {errno}", material.name())
            }
            Failure::ReadBack { material, problem } => write!(f, "the published {} file was not verified: {problem}", material.name()),
            Failure::Opening(refusal) => write!(f, "the published export did not open: {refusal}"),
            Failure::Different => f.write_str("the published export opened to a pepper other than the store's"),
        }
    }
}

/// What the export established. Nothing here is secret.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Report {
    pub(crate) installation: Option<Identity>,
    pub(crate) binding: Option<Binding>,
    pub(crate) evidence: EvidenceOutcome,
    pub(crate) publication: Disposition,
    /// Publication temporaries that could not be removed or may remain.
    pub(crate) remnants: Vec<PathBuf>,
    /// Whether the store's connection was confirmed closed (`false` also
    /// when it was never opened).
    pub(crate) closed: bool,
    pub(crate) failure: Option<Failure>,
}

/// One record-sized buffer: a record or key file read with its limit, or a
/// record's encoding, and its allocation.
pub(crate) const RECORD_BYTES: u64 = super::LIMIT as u64 + 1 + ALLOCATION_OVERHEAD;
/// One decoded record's field table ([`evidence::fields`]): a vector of at
/// most [`evidence::FIELDS`] (eight) entries, reserved at once and charged as
/// twelve, the four more covering the error of a refusal; and the names and
/// values, fewer bytes together than the record, each its own allocation.
/// The decoding bound holds this for any input, not only valid records.
pub(super) const TABLE_BYTES: u64 = 12 * size_of::<(String, serde_json::Value)>() as u64
    + 2 * ALLOCATION_OVERHEAD
    + super::LIMIT as u64
    + 2 * 8 * ALLOCATION_OVERHEAD;
/// The fixed secret and cryptographic working state: the pepper as read,
/// the recovery key, its file form, the derived key and cipher, the sealing
/// and opening buffers, the export, and the recovered pepper.
const FIXED_BYTES: u64 = (size_of::<Pepper>()
    + size_of::<RecoveryKey>()
    + KEY_FILE_BYTES
    + 2 * 32
    + size_of::<chacha20poly1305::ChaCha20Poly1305>()
    + 2 * (store::PEPPER_LEN + 16)
    + size_of::<super::Export>()
    + size_of::<super::RecoveredPepper>()) as u64;

/// What the export holds beyond the store's connection and opened
/// authority, from the evidence migration to the end of verification. The
/// largest overlap is independent verification: the export and key files as
/// read, the export's field table, its canonical re-encoding and its
/// associated data, beside the fixed working state. The evidence migration
/// and each publication's read-back hold less, one after the other.
/// Measured against the counting allocator by
/// `the_recovery_working_set_stays_within_its_reservation`.
pub(crate) const RECOVERY_BYTES: u64 = 4 * RECORD_BYTES + TABLE_BYTES + FIXED_BYTES;

const _: () = assert!(EXPORT_BYTES < super::LIMIT && KEY_FILE_BYTES < super::LIMIT);

/// Runs the export for `request` on the installation `installation` owns
/// (see the module documentation).
pub(crate) fn export(installation: &Installation, request: Request<'_>) -> Report {
    let mut report = Report {
        installation: None,
        binding: None,
        evidence: EvidenceOutcome::Unchanged,
        publication: Disposition::Nothing,
        remnants: Vec::new(),
        closed: false,
        failure: None,
    };
    if let Err(failure) = run(installation, &request, &mut report) {
        report.failure = Some(failure);
    }
    report
}

fn run(installation: &Installation, request: &Request<'_>, report: &mut Report) -> Result<(), Failure> {
    installation.admissible().map_err(Failure::Storage)?;
    let (key_destination, export_destination) = destinations(installation, request)?;

    let (identity, store_identity) = match installation.standing().map_err(Failure::Storage)? {
        Standing::Established { installation, store } => (installation, store),
        other => return Err(Failure::Standing(other)),
    };
    report.installation = Some(identity);
    let active = Evidence::Active { installation: identity, store: store_identity };
    let trusted = match evidence::read_record(&installation.root).map_err(Failure::Storage)? {
        Some((record, _)) if record.evidence == active => record,
        _ => return Err(Failure::Evidence),
    };

    let (pepper, _reservation) = read_pepper(installation, identity, report)?;
    let binding = Binding::compute(pepper.as_str(), identity).ok_or(Failure::Storage(AuthError::Inconsistent))?;
    report.binding = Some(binding);
    after_closure(installation, &trusted, &pepper, [&key_destination, &export_destination], report)
}

/// Resolves both destinations, refusing anything inside the installation
/// root, its reserved names or a configured storage location.
fn destinations(installation: &Installation, request: &Request<'_>) -> Result<(Destination, Destination), Failure> {
    let mut refused = Refused::default();
    if let Some(root) = installation.directory_path.parent() {
        refused.add(root);
        for name in [DIRECTORY, RETIRED] {
            refused.add(&root.join(name));
        }
    }
    for managed in request.configured {
        refused.add(&managed.path);
    }
    let resolve = |material, path: &Path| {
        Destination::resolve(path, &refused).map_err(|problem| Failure::Destination { material, problem })
    };
    let key = resolve(Material::Key, request.key)?;
    let export = resolve(Material::Export, request.export)?;
    if key.same(&export) {
        return Err(Failure::Destination { material: Material::Export, problem: Unsafe::Same });
    }
    Ok((key, export))
}

/// Reads the pepper alone, within the installation's approved allocation,
/// and confirms the connection's closure. The reservation is held until the
/// export ends.
fn read_pepper(
    installation: &Installation,
    identity: Identity,
    report: &mut Report,
) -> Result<(Pepper, crate::jobs::resources::Reservation), Failure> {
    let read = (|| {
        // The authority's size, from its record header, within the
        // allocation of an empty authority: the store is validated with an
        // opening limit of zero, so the authority is refused unread.
        let header = allocation::held(InstallationFacts { sizes: Sizes::default(), installed: 0 }, CONNECTION_BYTES)
            .map_err(Failure::Resources)?;
        installation.limit_opening(Some(0));
        let authority = match installation.open() {
            Err(AuthError::Oversized { bytes }) => bytes,
            Ok(store) => {
                store.close().map_err(Failure::Storage)?;
                0
            }
            Err(error) => return Err(Failure::Storage(error)),
        };
        drop(header);
        let unsupported = Failure::Resources(ServiceError::Unsupported { resource: Resource::Authentication });
        let need = CONNECTION_BYTES
            .checked_add(standing_bytes(authority))
            .and_then(|bytes| bytes.checked_add(RECOVERY_BYTES))
            .ok_or(unsupported)?;
        let facts = InstallationFacts { sizes: Sizes { authority, ..Sizes::default() }, installed: 0 };
        let reservation = allocation::held(facts, need).map_err(Failure::Resources)?;
        installation.limit_opening(Some(authority));
        let mut opened = installation.open().map_err(Failure::Storage)?;
        if opened.opened_authority().installation != identity {
            let _ = opened.close();
            return Err(Failure::Storage(AuthError::Inconsistent));
        }
        // The read writes nothing: an uncertain end of it has no effect to
        // reconcile, and the store's own fence keeps it from further use.
        let pepper = match opened.transact(|tx| store::read_pepper(tx)) {
            Outcome::Committed(pepper) => Ok(pepper),
            Outcome::RolledBack(error) | Outcome::Uncertain(error) => Err(Failure::Storage(error)),
        };
        let closed = opened.close().map_err(Failure::Storage);
        report.closed = closed.is_ok();
        closed?;
        Ok((pepper?, reservation))
    })();
    installation.limit_opening(None);
    read
}

/// Everything after the store is closed: the evidence binding, sealing,
/// publication and independent verification.
pub(super) fn after_closure(
    installation: &Installation,
    trusted: &Record,
    pepper: &Pepper,
    [key_destination, export_destination]: [&Destination; 2],
    report: &mut Report,
) -> Result<(), Failure> {
    let identity = trusted.evidence.installation();
    let binding = Binding::compute(pepper.as_str(), identity).ok_or(Failure::Storage(AuthError::Inconsistent))?;
    match &trusted.binding {
        Some(found) if evidence::agrees(Some(found), pepper.as_str(), identity) => report.evidence = EvidenceOutcome::Verified,
        Some(_) => return Err(Failure::IncorrectBinding),
        None => {
            let published = installation.published(evidence::bind(&installation.root, &trusted.evidence, binding));
            match published {
                Ok(()) => report.evidence = EvidenceOutcome::Migrated,
                Err(AuthError::Publication(error)) => {
                    if matches!(error, PublicationError::Uncertain(_)) {
                        report.evidence = EvidenceOutcome::Uncertain;
                    }
                    return Err(Failure::Migration(error));
                }
                Err(error) => return Err(Failure::Storage(error)),
            }
        }
    }

    let key = RecoveryKey::generate().map_err(|error| Failure::Random(error.0))?;
    let export = super::seal(pepper.as_str(), identity, &key).map_err(|error| match error {
        SealError::Pepper => Failure::Storage(AuthError::Inconsistent),
        SealError::Random(error) => Failure::Random(error.0),
    })?;
    let key_file = key.file();
    drop(key);
    let export_file = export.encode();

    let key_id = publish_one(key_destination, key_file.as_slice(), Material::Key, report)?;
    drop(key_file);
    let export_id = publish_one(export_destination, export_file.as_bytes(), Material::Export, report)?;
    drop(export_file);

    // Independent verification: both files reopened by path, the export
    // opened against the trusted evidence as it now is.
    report.publication = Disposition::VerificationFailed;
    let reopened = |destination: &Destination, id, material| {
        publish::reopen(&destination.path, id).map_err(|problem| Failure::ReadBack { material, problem })
    };
    let key_bytes = reopened(key_destination, key_id, Material::Key)?;
    let export_bytes = reopened(export_destination, export_id, Material::Export)?;
    let now = match evidence::read_record(&installation.root) {
        Ok(Some((record, _))) => record,
        _ => return Err(Failure::Evidence),
    };
    let trusted = match (now.evidence == trusted.evidence, now.binding) {
        (true, Some(binding)) => Trusted { installation: identity, binding },
        _ => return Err(Failure::Evidence),
    };
    let recovered = super::open(&export_bytes, &key_bytes, &trusted).map_err(Failure::Opening)?;
    if !recovered.matches(pepper.as_str()) {
        return Err(Failure::Different);
    }
    report.publication = Disposition::Verified;
    Ok(())
}

/// Publishes one file and reads it back, recording the disposition the
/// failure leaves.
fn publish_one(destination: &Destination, contents: &[u8], material: Material, report: &mut Report) -> Result<FileId, Failure> {
    let id = match publish::publish(destination, contents, material) {
        Ok(id) => id,
        Err(problem) => {
            match &problem {
                Unpublished::NotPublished { remnant, .. } => report.remnants.extend(remnant.iter().cloned()),
                Unpublished::Uncertain { temporary, .. } => {
                    report.remnants.push(temporary.clone());
                    report.publication = match material {
                        Material::Key => Disposition::KeyUncertain,
                        Material::Export => Disposition::ExportUncertain,
                    };
                }
            }
            return Err(Failure::Publication { material, problem });
        }
    };
    // Published and durable; verified only once read back.
    let (unverified, verified) = match material {
        Material::Key => (Disposition::KeyUnverified, Disposition::KeyOnly),
        Material::Export => (Disposition::VerificationFailed, Disposition::VerificationFailed),
    };
    report.publication = unverified;
    publish::read_back(destination, id, contents).map_err(|problem| Failure::ReadBack { material, problem })?;
    report.publication = verified;
    Ok(id)
}
