//! Legacy processing recovery: the records the Node.js Archive, Watermark,
//! Convert and Workflow Prompt writers left (`persistence::legacy`),
//! classified, adopted into native records ([`transfer`]) and then settled
//! physically, each operation by a recovery of its own ([`settling`]), and by
//! the existing scanner ([`settle_reconciled_in`]).
//!
//! **What the legacy records establish.** Every writer that holds the gate
//! also records a mutation group per item and commits the group's checkpoint
//! before any public create, replace or unlink, so a gate whose project has
//! no checkpointed group restricted nothing a later scan must accept: it is
//! resolved history. A checkpoint says only that a public mutation may have
//! begun. An evidence row names one artifact by operation and role: public
//! tracking for a published output, or a private copy in the operation's
//! fixed staging directory (`<root>/<16 hex token>.<role name>`). Its
//! lifecycle is the writer's decision: `dispensable` (holds nothing unique),
//! `recovery-critical` (kept because it may be unique) or `intent` (the
//! writer never finalized it, so the copy may be incomplete). A recorded
//! identity (device, inode and, where durable, birth time) and size describe
//! the copy CreatorCrate created; they never establish that whatever now
//! occupies its path is that copy.
//!
//! **Import is records only.** [`transfer`] translates the frozen cohort in
//! one transaction with no filesystem access, then deletes it from the
//! legacy tables, so every record has exactly one owner. A composition
//! adopts with the same classification, but one record at a time and only from
//! writers proven to have finished ([`adoption`]). One operation
//! of legacy origin per group (its ID the group's UUID where it is one), one
//! item per evidence row; a gate-only restriction becomes settled history; a
//! group with nothing left is obsolete history.
//!
//! **Representation.** The record's origin, never its label, says it was
//! adopted. Its immutable historical metadata (`legacy`) keeps the group or
//! gate, and each item's the evidence row as recorded, the full identity,
//! size and SHA-256 included; it is validated before it is interpreted, and
//! the class of an item is derived from it through the catalogue below.
//! Physical recovery state is kept in the ordinary item columns, exactly as
//! for native items. The operation's `private_dir` is its project-relative
//! staging directory, never a native workspace, and items never hold a
//! retention slot or registration. A private copy is a `capture` (an
//! original, restorable to its live target) or a `publish` (a staged output
//! for its live target), `not_applied`, with its staged name as `stage_name`
//! and its recorded size as `stage_length`; a stage without a length is never
//! removed by recovery. Public tracking is an `uncertain` `publish` (or `copy`
//! for an Originals copy) at the public path. Anything the catalogue does not
//! recognize is an `uncertain` `publish` at its recorded path and is never
//! acted on. `pending` protects public paths whose catalogue state awaits
//! reconciliation: public tracking always, and every item path of a
//! checkpointed group.
//!
//! **Mutation authority.** A staged copy is removed or restored only when
//! its metadata is valid, its role recognized, its identity and size recorded
//! and no legacy check recorded a contrary observation, and only once the
//! contained lookup of its staged name finds a regular file of that identity
//! and size; the removal or movement then checks device, inode and size again
//! on its own lookup. Matching name, type and size alone is never enough,
//! and an identity the writers treat as unknown (inode zero, or a recorded
//! zero birth time) authorizes nothing, as if none had been recorded.
//! Identities do not survive every remount or container restart, so some
//! historical copies can never be mutated automatically: they are preserved,
//! dispensable ones as reported residue and recovery-critical ones as
//! unresolved.
//!
//! **What settles automatically** ([`settling`], under the operation's
//! ownership and the project's grant): an authorized dispensable copy is removed once its operation's
//! public paths are reconciled; a recovery-critical original is restored to
//! its live target by the shared no-replace movement when that name is free,
//! after its restoration is recorded as possibly issued; dispensable data
//! confirmed absent on storage that answers settles its cleanup obligation;
//! and public paths are reconciled by the existing scanner, after which the
//! operation settles. Missing recovery-critical data, an interrupted
//! restoration and an uncertain one are recorded uncertain and protected,
//! never replayed or taken as restored. On an archived project storage is
//! only observed: nothing is mutated and no scan is requested.
//!
//! **Scanner reconciliation** ([`reconciliation_request`],
//! [`settle_reconciled_in`]) is per item: a request names the items whose
//! public-path protection awaits a scan and the footprint of each, the scan
//! exempts exactly those from their own protection and reports, per path,
//! whether it actually reconciled it, and only items whose whole footprint
//! was covered are released. A successful scan of the project proves nothing
//! about a path another hold kept it from reconciling. A path the scanner's
//! own policy keeps out of the catalogue, such as a legacy Archive's ZIP or
//! 7z output, owes no catalogue state: it is released as excluded, its output
//! preserved and its unavailable historical provenance not reconstructed.
//!
//! **What stays for a decision**: kept copies (intent copies, unpublished
//! candidates, originals that cannot be restored), unverified
//! recovery-critical data, unrecognized entries, uncertain items, a
//! checkpoint with no validated affected path (accepted only by an explicit
//! scan that reports the whole project reconciled), and every record of another database generation,
//! which its recovery only observes. [`keepable`], [`keep_in`] and
//! [`targets`] say which explicit decisions the records support. "Accept current situation"
//! ([`acceptable`], [`accept_current_situation`]) names the same kind of
//! relinquished obligations for what Keep never relinquishes, uncertain
//! restorations and missing recovery-critical data; it settles as
//! `accepted_unresolved` only once a scan has reconciled every protected path
//! of the operation. An explicit disposal ([`DisposalTarget`]) discards one
//! confirmed, verified recovery copy.
//!
//! **Records of another database generation** keep their own generation and
//! their historical physical effects are never replayed. Their public paths
//! stay protected, so only an explicit acceptance (Accept current situation,
//! or Accept current files for a checkpoint with no validated affected path)
//! reconciles them, through the same scan and settlement as the current
//! generation's.
//!
//! **Historical native records** share that acceptance, request, scan and
//! settlement: a native record of another generation is accepted by naming
//! every path of every pending item's footprint as
//! `Relinquished::Unreconciled`, and settles, in its
//! own unsettled phase, as `accepted_unresolved` only once the scan has
//! fulfilled every requested footprint; until then nothing of it is
//! released. Its retained and staged data stays where it is, unnamed and
//! untouched. Everything else here, the catalogue, checkpoints, ordinary
//! reconciliation, Keep with obligations and disposal, is for adopted
//! records only.

use std::os::unix::fs::MetadataExt as _;
use std::time::UNIX_EPOCH;

use rustix::fs::Stat;

use crate::durable::{DurableError, Scope};
use crate::filesystem::read::EntryKind;
#[cfg(test)]
use crate::filesystem::workspace::Flow;
use crate::filesystem::workspace::{FsError, FsErrorKind, InputFile};
#[cfg(test)]
use crate::jobs::Owners;
use crate::persistence::legacy::{
    HistoricalItem, HistoricalOperation, LegacyCohort, LegacyEvidence, LegacyGate, LegacyGroup,
};
use crate::persistence::records::{
    Effect, ItemOutcome, ItemRecord, ItemState, NewItem, NewOperation, OperationId,
    OperationRecord, Origin, Phase, Write,
};
use crate::persistence::{PersistenceError, Store};

use super::projection::CopyRole;
#[cfg(test)]
use super::{Acquired, Report};
use super::{Condition, KEPT, Presence, Records, facts, stage_cleared};

pub mod adoption;
pub(super) mod settling;

/// Display labels only: the origin, never the label, identifies an adopted
/// record.
const LABEL_PREFIX: &str = "legacy-";
const GATE_LABEL: &str = "legacy-gate";

const RESOLVED: &str = "legacy_resolved";
const RESOLVED_WITH_RESIDUE: &str = "legacy_resolved_with_residue";
const OBSOLETE: &str = "legacy_obsolete";
/// A checkpoint with no validated affected path whose current files were
/// explicitly accepted after a scan that reconciled the whole project.
const ACCEPTED: &str = "legacy_accepted";
/// A genuinely unresolved situation explicitly accepted as it stands
/// ("Accept current situation"): never a restoration, publication or
/// registration.
pub(super) const ACCEPTED_UNRESOLVED: &str = "accepted_unresolved";

const LIFECYCLES: [&str; 3] = ["intent", "recovery-critical", "dispensable"];
const MANUAL_SCAN_REASONS: [&str; 2] = ["manual-scan-redundant", "manual-scan-artifact-missing"];
/// Observations a legacy check recorded that contradict the row's claim on
/// the path's current content.
const CONTRARY: [&str; 3] = ["replaced", "changed", "ownership-unknown"];

/// Where an artifact class belongs once it is out of staging.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Live {
    Source,
    Destination,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Class {
    Public { copy: bool },
    Original(Live),
    Candidate(Live),
}

/// An accepted operation+role contract: its class and, for a private role,
/// the staged name it must have (`<token>.[archive-]<index>.<suffix>`).
struct Role {
    class: Class,
    archive: bool,
    suffixes: &'static [&'static str],
}

const fn public(copy: bool) -> Role {
    Role {
        class: Class::Public { copy },
        archive: false,
        suffixes: &[],
    }
}

const fn private(class: Class, archive: bool, suffixes: &'static [&'static str]) -> Role {
    Role {
        class,
        archive,
        suffixes,
    }
}

/// The accepted contracts, exactly as the writers create them
/// (`EVIDENCE_POLICY_CATALOG` in processing-recovery-evidence-service.js).
fn role(operation: &str, role: &str) -> Option<Role> {
    use Class::{Candidate, Original};
    use Live::{Destination, Source};
    Some(match (operation, role) {
        ("workflow-prompt", "stage-output") => private(Candidate(Destination), false, &["png"]),
        ("workflow-prompt", "original-backup") => private(Original(Source), false, &["original"]),
        ("watermark", "stage-output") => private(Candidate(Destination), false, &["output"]),
        ("watermark", "destination-backup") => {
            private(Original(Destination), false, &["destination"])
        }
        ("watermark", "staged-original") => private(Original(Source), false, &["original"]),
        ("archive", "archive-stage") => {
            private(Candidate(Destination), true, &["zip", "7z", "cbz", "cb7"])
        }
        ("archive", "destination-backup") => private(Original(Destination), true, &["destination"]),
        ("convert", "stage-output") => private(Candidate(Destination), false, &["output"]),
        ("convert", "original-backup") => private(Original(Source), false, &["source"]),
        ("convert", "staged-original") => private(Original(Source), false, &["original"]),
        ("convert", "originals-copy") => public(true),
        ("workflow-prompt" | "watermark" | "convert", "published-output")
        | ("archive", "published-archive") => public(false),
        _ => return None,
    })
}

/// Each operation's fixed private staging directory beneath the project.
/// Archive stages and backups share the Watermark directory.
pub fn staging_root(operation: &str) -> Option<&'static str> {
    Some(match operation {
        "workflow-prompt" => ".creatorcrate-workflow-prompts-staging",
        "watermark" | "archive" => ".creatorcrate-watermark-staging",
        "convert" => ".creatorcrate-convert-staging",
        _ => return None,
    })
}

/// Every retention reason the operation's writer records, and the subset
/// that is a disposal decision.
fn reasons(operation: &str) -> (&'static [&'static str], &'static [&'static str]) {
    match operation {
        "archive" => (
            &[
                "archive-publication-pending",
                "archive-publication-failed",
                "archive-database-failed",
                "archive-restoration-failed",
                "archive-provenance-reconciliation-failed",
                "archive-public-created-unclaimed",
                "archive-committed",
                "archive-verified-rollback",
                "archive-cleanup-residue",
            ],
            &[
                "archive-committed",
                "archive-verified-rollback",
                "archive-cleanup-residue",
            ],
        ),
        "watermark" => (
            &[
                "watermark-publication-pending",
                "watermark-publication-failed",
                "watermark-database-failed",
                "watermark-restoration-failed",
                "watermark-source-restoration-failed",
                "watermark-provenance-reconciliation-failed",
                "watermark-public-created-unclaimed",
                "watermark-committed",
                "watermark-verified-rollback",
                "watermark-cleanup-residue",
            ],
            &[
                "watermark-committed",
                "watermark-verified-rollback",
                "watermark-cleanup-residue",
            ],
        ),
        "convert" => (
            &[
                "conversion-publication-pending",
                "conversion-publication-failed",
                "conversion-database-failed",
                "conversion-restoration-failed",
                "conversion-source-restoration-failed",
                "conversion-originals-withdrawal-failed",
                "conversion-public-created-unclaimed",
                "conversion-committed",
                "conversion-verified-rollback",
                "conversion-cleanup-residue",
            ],
            &[
                "conversion-committed",
                "conversion-verified-rollback",
                "conversion-cleanup-residue",
            ],
        ),
        "workflow-prompt" => (
            &[
                "publication-pending",
                "publication-failed",
                "database-failed",
                "restoration-failed",
                "public-create-unclaimed",
                "committed",
                "rolled-back",
                "cleanup-residue",
            ],
            &["committed", "rolled-back", "cleanup-residue"],
        ),
        _ => (&[], &[]),
    }
}

fn recognized(operation: &str, reason: &str) -> bool {
    reasons(operation).0.contains(&reason) || MANUAL_SCAN_REASONS.contains(&reason)
}

fn disposal(operation: &str, reason: &str) -> bool {
    reasons(operation).1.contains(&reason) || MANUAL_SCAN_REASONS.contains(&reason)
}

fn is_index(text: &str) -> bool {
    text == "0"
        || (!text.is_empty() && !text.starts_with('0') && text.bytes().all(|b| b.is_ascii_digit()))
}

/// The staged file name of `artifact_path` if it is a direct child of the
/// operation's staging directory named as the role names its copies.
fn staged_name<'p>(operation: &str, role: &Role, artifact_path: &'p str) -> Option<&'p str> {
    let (root, name) = artifact_path.split_once('/')?;
    if Some(root) != staging_root(operation) {
        return None;
    }
    let (token, rest) = name.split_once('.')?;
    let token_ok = token.len() == 16
        && token
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
    let rest = if role.archive {
        rest.strip_prefix("archive-")?
    } else {
        rest
    };
    let (index, suffix) = rest.split_once('.')?;
    (token_ok && is_index(index) && role.suffixes.contains(&suffix)).then_some(name)
}

/// The native operation ID of a legacy group whose ID is a UUID, as every
/// writer creates them.
fn group_operation_id(group_id: &str) -> Option<OperationId> {
    let bytes = group_id.as_bytes();
    let dashed = bytes.len() == 36 && [8, 13, 18, 23].iter().all(|&i| bytes[i] == b'-');
    if !dashed {
        return None;
    }
    OperationId::parse(&group_id.replace('-', "").to_ascii_lowercase())
}

/// The group operation an adopted record's metadata names, and whether its
/// group was checkpointed. Metadata that is not a valid group names no
/// operation, so none of its items is recognized, and restricts as a
/// checkpoint does.
fn group_of(record: &OperationRecord) -> (Option<String>, bool) {
    match record
        .legacy
        .as_deref()
        .and_then(HistoricalOperation::parse)
    {
        Some(HistoricalOperation::Group {
            operation,
            checkpoint,
            ..
        }) => (Some(operation), checkpoint.is_some()),
        Some(HistoricalOperation::Gate { .. }) => (None, false),
        None => (None, true),
    }
}

/// An adopted item's validated historical evidence and the class the
/// catalogue derives from it. `None` for an item no catalogue contract
/// covers, malformed metadata, or a record inconsistent with its metadata.
fn evidence(operation: Option<&str>, item: &ItemRecord) -> Option<(Class, HistoricalItem)> {
    let operation = operation?;
    let meta = item.legacy.as_deref().and_then(HistoricalItem::parse)?;
    if !LIFECYCLES.contains(&meta.lifecycle.as_str()) {
        return None;
    }
    let accepted = role(operation, &meta.role)?;
    let consistent = match accepted.class {
        Class::Public { copy } => {
            meta.stage.is_none() && item.effect == if copy { Effect::Copy } else { Effect::Publish }
        }
        Class::Original(_) | Class::Candidate(_) => {
            let expected = match accepted.class {
                Class::Original(_) => Effect::Capture,
                _ => Effect::Publish,
            };
            let stage = meta.stage.as_deref()?;
            let artifact = format!("{}/{stage}", staging_root(operation)?);
            staged_name(operation, &accepted, &artifact) == Some(stage)
                && item.effect == expected
                && item.stage_name.as_deref().is_none_or(|name| name == stage)
        }
    };
    consistent.then_some((accepted.class, meta))
}

/// Whether the item's data may be unique: an original the writer did not
/// declare dispensable, or a staged output the writer retained as
/// recovery-critical (an Archive stage whose public archive was removed and
/// not restored, or created unclaimed). Data without valid evidence is
/// treated as unique.
fn critical(evidence: &Option<(Class, HistoricalItem)>) -> bool {
    match evidence {
        Some((Class::Original(_), meta)) => meta.lifecycle != "dispensable",
        Some((Class::Candidate(_), meta)) => meta.lifecycle == "recovery-critical",
        Some((Class::Public { .. }, _)) => false,
        None => true,
    }
}

/// The identity and size a copy must have for its recorded evidence to
/// authorize mutating it.
#[derive(Clone, Copy)]
struct Recorded {
    dev: u64,
    ino: u64,
    birth_ns: Option<u128>,
    size: u64,
}

/// The authority the records alone give a recorded copy, before anything
/// is observed: why there is none, otherwise.
fn recorded_authority(meta: &HistoricalItem, item: &ItemRecord) -> Result<Recorded, String> {
    if CONTRARY.contains(&meta.observation.as_str()) {
        return Err(format!(
            "a legacy check recorded it as {}",
            meta.observation
        ));
    }
    let identity = meta
        .identity
        .as_ref()
        .ok_or("no identity was recorded for it")?;
    let (dev, ino, birth_ns) = identity
        .exact()
        .ok_or("its recorded identity is malformed or unknown")?;
    let size = meta.size.ok_or("no size was recorded for it")?;
    if item.stage_length != Some(size) {
        return Err("its record no longer carries its recorded size".to_owned());
    }
    Ok(Recorded {
        dev,
        ino,
        birth_ns,
        size,
    })
}

/// Whether the regular file a contained lookup opened is the recorded copy.
fn verify(recorded: Recorded, file: InputFile) -> Result<(), String> {
    let metadata = file
        .into_std()
        .metadata()
        .map_err(|error| format!("its identity could not be read: {error}"))?;
    if (metadata.dev(), metadata.ino()) != (recorded.dev, recorded.ino) {
        return Err("it is not the file whose identity was recorded".to_owned());
    }
    if metadata.len() != recorded.size {
        return Err(format!("it is not of its recorded size {}", recorded.size));
    }
    if let Some(birth_ns) = recorded.birth_ns {
        let found = metadata
            .created()
            .ok()
            .and_then(|created| created.duration_since(UNIX_EPOCH).ok())
            .map(|since| since.as_nanos());
        if found != Some(birth_ns) {
            return Err("its recorded birth time does not match or cannot be read".to_owned());
        }
    }
    Ok(())
}

/// The mutation-boundary check of a verified copy, on the removal's or
/// movement's own lookup.
fn same_file(recorded: Recorded, stage: &str) -> impl FnOnce(&Stat) -> Result<(), FsError> + use<> {
    let stage = stage.to_owned();
    move |found: &Stat| {
        let same = u64::from(found.st_dev) == recorded.dev
            && u64::from(found.st_ino) == recorded.ino
            && u64::try_from(found.st_size).ok() == Some(recorded.size);
        if same {
            Ok(())
        } else {
            Err(FsError::new(
                FsErrorKind::Changed,
                format!("{stage} is no longer the file whose identity was recorded"),
            ))
        }
    }
}

/// How a legacy record was adopted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Disposition {
    /// A gate whose project had no checkpointed group: settled history.
    ResolvedHistory,
    /// A gate of a deleted project, or a group with no checkpoint and no
    /// evidence left: settled history nothing ever showed.
    Obsolete,
    /// A checkpointed group with no evidence: no affected path is known, so
    /// only an explicit scan of the project accepts its current files.
    AcceptanceRequired,
    /// A group with evidence, for its recovery ([`settling`]).
    Active,
}

#[derive(Debug)]
pub struct Adopted {
    pub operation_id: OperationId,
    /// The legacy group ID or gate key.
    pub legacy: String,
    pub disposition: Disposition,
}

/// What one transfer adopted, and what it left under legacy ownership.
#[derive(Debug, Default)]
pub struct Transfer {
    pub adopted: Vec<Adopted>,
    /// Gates retired without a record of their own: their project's
    /// checkpointed groups carry the restriction.
    pub subsumed_gates: Vec<String>,
    pub excluded_gates: Vec<String>,
}

struct Planned {
    derived: Option<OperationId>,
    legacy: String,
    label: String,
    project_id: i64,
    private_dir: String,
    history: HistoricalOperation,
    items: Vec<(NewItem, String, ItemOutcome)>,
    end: Option<&'static str>,
    disposition: Disposition,
}

fn plan_item(
    group: &LegacyGroup,
    ordinal: u32,
    evidence: &LegacyEvidence,
) -> Result<(NewItem, String, ItemOutcome), PersistenceError> {
    let accepted = role(&group.operation, &evidence.artifact_role);
    let size = evidence
        .expected_size
        .and_then(|size| u64::try_from(size).ok());
    let history = |stage: Option<&str>| {
        HistoricalItem {
            evidence: evidence.evidence_id.clone(),
            role: evidence.artifact_role.clone(),
            reason: evidence.retention_reason.clone(),
            lifecycle: evidence.lifecycle.clone(),
            observation: evidence.observation.clone(),
            stage: stage.map(str::to_owned),
            identity: evidence.identity.clone(),
            size,
            sha256: evidence.expected_sha256.clone(),
            asset: evidence.asset_id,
        }
        .to_json()
    };
    let item = |effect, path: &str, source_path: Option<&String>| NewItem {
        ordinal,
        effect,
        path: path.to_owned(),
        source_path: source_path.cloned(),
        registration_context: None,
    };
    let outcome = |state, stage_name: Option<&str>, pending, detail: &str| ItemOutcome {
        state,
        stage_name: stage_name.map(str::to_owned),
        stage_length: stage_name.and(size),
        retained_slot: None,
        retained_kind: None,
        pending,
        detail: Some(detail.to_owned()),
    };
    let unrecognized = || -> Result<(NewItem, String, ItemOutcome), PersistenceError> {
        Ok((
            item(Effect::Publish, &evidence.artifact_path, None),
            history(None)?,
            outcome(
                ItemState::Uncertain,
                None,
                false,
                "adopted legacy evidence the catalogue does not recognize",
            ),
        ))
    };
    match accepted.as_ref().map(|role| role.class) {
        Some(Class::Public { copy }) => {
            let effect = if copy { Effect::Copy } else { Effect::Publish };
            let source = copy.then_some(evidence.source_path.as_ref()).flatten();
            Ok((
                item(effect, &evidence.artifact_path, source),
                history(None)?,
                outcome(
                    ItemState::Uncertain,
                    None,
                    true,
                    "adopted legacy public tracking",
                ),
            ))
        }
        Some(class @ (Class::Original(live) | Class::Candidate(live))) => {
            let accepted = accepted.as_ref().expect("matched a role");
            let target = match live {
                Live::Source => evidence.source_path.as_ref(),
                Live::Destination => evidence.destination_path.as_ref(),
            };
            match (
                staged_name(&group.operation, accepted, &evidence.artifact_path),
                target,
            ) {
                (Some(name), Some(target)) => {
                    let effect = match class {
                        Class::Original(_) => Effect::Capture,
                        _ => Effect::Publish,
                    };
                    Ok((
                        item(effect, target, None),
                        history(Some(name))?,
                        outcome(
                            ItemState::NotApplied,
                            Some(name),
                            group.checkpoint.is_some(),
                            "adopted legacy staged copy",
                        ),
                    ))
                }
                _ => unrecognized(),
            }
        }
        None => unrecognized(),
    }
}

impl Planned {
    /// Creates its operation `id` in the `preparing` phase, of `generation`
    /// where the record belongs to an earlier one than the database's.
    fn begin(&self, w: &Write<'_>, root_label: &str, id: &OperationId, generation: Option<&str>) -> Result<(), PersistenceError> {
        w.adopt_legacy_operation_of(
            generation.unwrap_or(w.generation()),
            &NewOperation {
                id: id.clone(),
                label: self.label.clone(),
                project_id: Some(self.project_id),
                root_label: root_label.to_owned(),
                private_dir: self.private_dir.clone(),
                registration_context: None,
            },
            &self.history.to_json()?,
        )
    }

    /// Ends its adoption, once every item is adopted.
    fn end(&self, w: &Write<'_>, id: &OperationId) -> Result<(), PersistenceError> {
        match self.end {
            Some(outcome) => w.settle(id, Phase::Preparing, outcome),
            None => w.advance(id, Phase::Preparing, Phase::Attention),
        }
    }
}

/// A gate that restricts nothing its project's groups do not carry.
fn plan_gate(gate: &LegacyGate) -> Planned {
    let (end, disposition) = if gate.project_exists {
        (RESOLVED, Disposition::ResolvedHistory)
    } else {
        (OBSOLETE, Disposition::Obsolete)
    };
    Planned {
        derived: None,
        legacy: gate.key.clone(),
        label: GATE_LABEL.to_owned(),
        project_id: gate.project_id,
        // A gate names no private data; the project root stands for it.
        private_dir: ".".to_owned(),
        history: HistoricalOperation::Gate {
            key: gate.key.clone(),
            since: gate.since.clone(),
            held: gate.held,
        },
        items: Vec::new(),
        end: Some(end),
        disposition,
    }
}

/// A group, without its items; `evidenced` if it has any evidence.
fn plan_group(group: &LegacyGroup, evidenced: bool) -> Planned {
    let (end, disposition) = match (evidenced, group.checkpoint.is_some()) {
        (false, false) => (Some(OBSOLETE), Disposition::Obsolete),
        (false, true) => (None, Disposition::AcceptanceRequired),
        (true, _) => (None, Disposition::Active),
    };
    Planned {
        derived: group_operation_id(&group.group_id),
        legacy: group.group_id.clone(),
        label: format!("{LABEL_PREFIX}{}", group.operation),
        project_id: group.project_id,
        private_dir: staging_root(&group.operation).unwrap_or(".").to_owned(),
        history: HistoricalOperation::Group {
            group: group.group_id.clone(),
            operation: group.operation.clone(),
            run: group.run_id.clone(),
            item: group.item_key.clone(),
            checkpoint: group.checkpoint.clone(),
            checkpoint_at: group.checkpoint_at.clone(),
            created_at: group.created_at.clone(),
        },
        items: Vec::new(),
        end,
        disposition,
    }
}

/// The record-only classification of a frozen cohort into native records.
/// Refused if any record's historical metadata cannot be represented.
fn plan(cohort: &LegacyCohort) -> Result<(Vec<Planned>, Vec<String>), PersistenceError> {
    let mut planned = Vec::new();
    let mut subsumed = Vec::new();
    for gate in &cohort.gates {
        let restricts = cohort
            .groups
            .iter()
            .any(|group| group.project_id == gate.project_id && group.checkpoint.is_some());
        if restricts {
            subsumed.push(gate.key.clone());
            continue;
        }
        planned.push(plan_gate(gate));
    }
    for group in &cohort.groups {
        planned.push(Planned {
            items: (0u32..)
                .zip(&group.evidence)
                .map(|(ordinal, evidence)| plan_item(group, ordinal, evidence))
                .collect::<Result<_, _>>()?,
            ..plan_group(group, !group.evidence.is_empty())
        });
    }
    Ok((planned, subsumed))
}

/// Transfers the legacy cohort frozen at `frozen_at` to native ownership
/// under `root_label`, the label the composition grants for project
/// directories, in one transaction: the records of legacy origin are created
/// and the legacy records deleted together, or nothing changes. No
/// filesystem access happens here. Repeating it with the same bound changes
/// nothing, and legacy records written later stay under legacy ownership. A
/// record whose historical metadata cannot be represented within its bound
/// refuses the whole transfer, naming that record.
pub fn transfer(
    store: &mut Store,
    root_label: &str,
    frozen_at: &str,
) -> Result<Transfer, PersistenceError> {
    store.write(|w| {
        let cohort = w.legacy_cohort(frozen_at)?;
        let (planned, subsumed_gates) = plan(&cohort)?;
        let mut adopted = Vec::with_capacity(planned.len());
        for planned in planned {
            let id = match &planned.derived {
                Some(id) => id.clone(),
                None => w.random_operation_id()?,
            };
            planned.begin(w, root_label, &id, None)?;
            for (item, history, outcome) in &planned.items {
                w.adopt_legacy_item(&id, item, history, outcome)?;
            }
            planned.end(w, &id)?;
            adopted.push(Adopted {
                operation_id: id,
                legacy: planned.legacy,
                disposition: planned.disposition,
            });
        }
        w.retire_legacy(&cohort)?;
        Ok(Transfer {
            adopted,
            subsumed_gates,
            excluded_gates: cohort.excluded_gates,
        })
    })
}

/// What the composition grants a pass beyond the scope: on an archived
/// project nothing is mutated and no scan is requested, while storage is
/// still observed read-only, so confirmed absences still settle their
/// cleanup obligations.
#[derive(Clone, Copy, Debug, Default)]
pub struct Access {
    pub archived: bool,
}

/// The existing scanner's catalogue reconciliation of one adopted operation,
/// or of a historical native operation being accepted, run under the project's
/// operation coordination: exactly the items whose
/// protection awaits it, each with the footprint that protection holds, are
/// exempt from their own protection for that scan, and every other hold,
/// another item's on the same path included, stays in force. For a
/// checkpoint with no validated affected path it is "Accept current files":
/// nothing is exempt, and only a scan that reports the whole project
/// reconciled ([`ProjectCoverage::Complete`]) accepts it. The scan reports
/// what it actually covered, and only then
/// does the composition settle it ([`settle_reconciled_in`]); a failed scan reports
/// nothing, and the request is simply made again.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReconciliationRequest {
    pub operation_id: OperationId,
    pub project_id: Option<i64>,
    pub root_label: String,
    /// The generation the operation's record holds, which may be an older
    /// one than the database's: a request is validated against its record,
    /// never restamped.
    pub generation: String,
    pub items: Vec<RequestedItem>,
    pub acceptance: bool,
    /// "Accept current situation" ([`accept_current_situation`]): the
    /// obligations relinquished once this scan reconciles every requested
    /// path, which then include the targets of its accepted uncertain
    /// restorations. Empty for any other reconciliation.
    pub accepted: Vec<Relinquished>,
}

impl ReconciliationRequest {
    /// The requested paths, repeated ones counted each time: what a scan's
    /// coverage holds one entry for each of, in this order.
    pub fn path_count(&self) -> usize {
        self.items.iter().map(|item| item.paths.len()).sum()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RequestedItem {
    pub ordinal: u32,
    /// The state the request was made for: a scan refuses a request whose
    /// item no longer has it.
    pub state: ItemState,
    /// The paths its protection holds: its path and, for a copy, its source.
    pub paths: Vec<String>,
}

/// What a scan established for one requested footprint path. Only the
/// first three fulfil the path's catalogue obligation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Coverage {
    /// Observed and reconciled into the catalogue.
    Reconciled,
    /// No file the scanner indexes is there: the catalogue's missing-file
    /// handling reconciled its row, if it has one.
    Missing,
    /// The scanner's own policy keeps the path out of the catalogue (generic
    /// ZIP and 7z archives, hidden or CreatorCrate-managed names, new
    /// artifact-owned outputs), so no catalogue state is owed for it. Its
    /// historical provenance is not reconstructed.
    Excluded,
    /// Another native hold protects it: it was not reconciled.
    Held,
    /// The scan did not establish its catalogue state.
    Indeterminate,
}

impl Coverage {
    /// The coverage a settlement's one-character `code` stands for.
    pub fn from_code(code: u8) -> Option<Coverage> {
        Some(match code {
            b'r' => Coverage::Reconciled,
            b'm' => Coverage::Missing,
            b'e' => Coverage::Excluded,
            b'h' => Coverage::Held,
            b'i' => Coverage::Indeterminate,
            _ => return None,
        })
    }

    /// How much an occurrence establishes for its path: nothing, that its
    /// obligation is fulfilled, or also that the scanner's policy excludes it.
    fn rank(self) -> u8 {
        match self {
            Coverage::Held | Coverage::Indeterminate => 0,
            Coverage::Reconciled | Coverage::Missing => 1,
            Coverage::Excluded => 2,
        }
    }

    fn fulfils(self) -> bool {
        self.rank() > 0
    }
}

/// Whether a scan reconciled the whole project, as the scanner reports it.
/// Only a `Complete` scan fulfils an acceptance: an empty item list or a
/// successful scan says nothing about paths it skipped.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProjectCoverage {
    /// Nothing vanished mid-traversal and no file or catalogue row was left
    /// unreconciled under another native hold.
    Complete,
    /// Some of the project was not reconciled.
    Incomplete,
}

/// What [`settle_reconciled_in`] recorded.
#[derive(Debug, PartialEq, Eq)]
pub struct Settlement {
    /// Items whose public-path protection the scan's coverage released.
    pub released: Vec<u32>,
    /// The settled outcome, if the operation settled.
    pub outcome: Option<String>,
}

/// Recovers every unsettled adopted legacy operation of `scope` in creation
/// order, one after another through `store` alone, for the records' tests:
/// the live check enters each as a job of its own ([`settling::Settling`]).
#[cfg(test)]
pub fn recover_legacy(
    store: &mut Store,
    scope: &Scope,
    access: Access,
    decide: &mut dyn FnMut() -> Flow,
    owners: &dyn Owners,
) -> Result<Vec<Report>, PersistenceError> {
    let records = store.unsettled(scope.project_id(), scope.root_label())?;
    let mut reports = Vec::new();
    for enumerated in records
        .into_iter()
        .filter(|record| record.origin == Origin::Legacy)
    {
        if decide() == Flow::Stop {
            break;
        }
        let (_owned, record) = match super::acquire(store, owners, &enumerated.id)? {
            Acquired::Owned(owned, record) => (owned, record),
            Acquired::InProgress(job) => {
                reports.push(super::in_progress(&enumerated, job));
                continue;
            }
            Acquired::Settled => continue,
            Acquired::Retired => break,
        };
        let mut recovery = settling::Reconciling::new(record.id.clone(), access, None);
        settling::alone(store, scope, &mut recovery, decide)?;
        let current = store.operation(&record.id)?.unwrap_or(record);
        reports.push(Report {
            operation_id: current.id,
            phase: current.phase,
            outcome: current.outcome,
            conditions: recovery.conditions,
            observed: recovery.observed,
        });
        if recovery.stopped {
            break;
        }
    }
    Ok(reports)
}

/// Whether the item's protection awaits the scanner's reconciliation, which
/// releases it. An uncertain or possibly issued movement keeps its
/// protection whatever a scan finds.
fn awaits_reconciliation(item: &ItemRecord, evidence: &Option<(Class, HistoricalItem)>) -> bool {
    item.pending
        && (matches!(evidence, Some((Class::Public { .. }, _)))
            || !matches!(item.state, ItemState::Planned | ItemState::Uncertain))
}

/// Whether an adopted checkpoint has no validated affected path: no item has
/// valid evidence the catalogue recognizes, however many entries it records.
/// Only "Accept current files" reconciles it; until then it restricts the
/// project's processing admission and cannot be kept.
fn needs_acceptance(record: &OperationRecord, items: &[ItemRecord]) -> bool {
    let (operation, checkpointed) = group_of(record);
    checkpointed
        && !items
            .iter()
            .any(|item| evidence(operation.as_deref(), item).is_some())
}

/// What the records establish about an adopted item, for presentation:
/// its recovery-copy role, whether its data may be unique, and whether its
/// protection awaits the scanner's reconciliation.
pub(super) fn describe(record: &OperationRecord, item: &ItemRecord) -> (CopyRole, bool, bool) {
    let (operation, _) = group_of(record);
    let evidence = evidence(operation.as_deref(), item);
    let role = match &evidence {
        Some((Class::Public { .. }, _)) => CopyRole::PublicTracking,
        Some((Class::Original(_), _)) => CopyRole::Original,
        Some((Class::Candidate(_), _)) => CopyRole::Candidate,
        None => CopyRole::Unrecognized,
    };
    (
        role,
        critical(&evidence),
        awaits_reconciliation(item, &evidence),
    )
}

/// When the legacy restriction began, as its writer recorded it: the
/// group's creation, or the gate's `since`.
pub(super) fn since(record: &OperationRecord) -> Option<String> {
    match record
        .legacy
        .as_deref()
        .and_then(HistoricalOperation::parse)?
    {
        HistoricalOperation::Group { created_at, .. } => Some(created_at),
        HistoricalOperation::Gate { since, .. } => since,
    }
}

/// The paths an item's protection holds, as the pending-path reader
/// projects them.
fn footprint(item: &ItemRecord) -> impl Iterator<Item = &String> {
    std::iter::once(&item.path).chain(&item.source_path)
}

/// The reconciliation the records ask of the scanner now: the items whose
/// protection awaits it, or the acceptance of a checkpoint with no validated
/// affected path. With `accepted`, the items of its accepted uncertain
/// restorations are requested too, and for a historical native record
/// exactly the pending items its acceptance names.
fn request_for(
    record: &OperationRecord,
    items: &[ItemRecord],
    accepted: &[Relinquished],
) -> ReconciliationRequest {
    ReconciliationRequest {
        operation_id: record.id.clone(),
        project_id: record.project_id,
        root_label: record.root_label.clone(),
        generation: record.generation.clone(),
        items: requested_items(record, items, accepted)
            .map(|item| RequestedItem {
                ordinal: item.ordinal,
                state: item.state,
                paths: footprint(item).cloned().collect(),
            })
            .collect(),
        acceptance: accepts_files(record, items),
        accepted: accepted.to_vec(),
    }
}

/// The items [`request_for`] requests, in ordinal order.
fn requested_items<'a>(
    record: &'a OperationRecord,
    items: &'a [ItemRecord],
    accepted: &'a [Relinquished],
) -> impl Iterator<Item = &'a ItemRecord> {
    let (operation, _) = group_of(record);
    let native = record.origin == Origin::Native;
    items.iter().filter(move |item| {
        (!native && awaits_reconciliation(item, &evidence(operation.as_deref(), item)))
            || accepted_only(record, accepted, item.ordinal)
    })
}

/// Whether the reconciliation of `record` is "Accept current files".
fn accepts_files(record: &OperationRecord, items: &[ItemRecord]) -> bool {
    record.origin != Origin::Native && needs_acceptance(record, items)
}

/// Whether `request` is exactly what [`request_for`] makes of the records
/// for the obligations it accepts. Compared in place: a request holds as many
/// paths as a settlement carries, so building the current one to compare
/// would hold a second copy of all of them.
fn still_requested(
    record: &OperationRecord,
    items: &[ItemRecord],
    request: &ReconciliationRequest,
) -> bool {
    let ReconciliationRequest {
        operation_id,
        project_id,
        root_label,
        generation,
        items: requested,
        acceptance,
        accepted,
    } = request;
    let mut current = requested_items(record, items, accepted);
    *operation_id == record.id
        && *project_id == record.project_id
        && *root_label == record.root_label
        && *generation == record.generation
        && *acceptance == accepts_files(record, items)
        && requested.iter().all(|RequestedItem { ordinal, state, paths }| {
            current.next().is_some_and(|item| {
                item.ordinal == *ordinal && item.state == *state && footprint(item).eq(paths)
            })
        })
        && current.next().is_none()
}

/// Whether `accepted` names the item `ordinal` as an obligation that only its
/// acceptance releases: an accepted uncertain restoration, or a pending item
/// of a historical native record, which never awaits a scan on its own. Such
/// an item is released only together with the settled acceptance, so a
/// partial scan never releases protection that no decision replaced.
/// `accepted` is in ordinal order, as [`relinquishable`] derives it.
fn accepted_only(record: &OperationRecord, accepted: &[Relinquished], ordinal: u32) -> bool {
    let first = accepted.partition_point(|relinquished| relinquished.ordinal() < ordinal);
    accepted[first..]
        .iter()
        .take_while(|relinquished| relinquished.ordinal() == ordinal)
        .any(|relinquished| match relinquished {
            Relinquished::Uncertain { .. } => true,
            Relinquished::Unreconciled { .. } => record.origin == Origin::Native,
            _ => false,
        })
}

/// A native record of another database generation than `generation`: its
/// pass only observes it, and only "Accept current situation" reconciles its
/// protected paths.
fn historical_native(generation: &str, record: &OperationRecord) -> bool {
    record.origin == Origin::Native && record.generation != generation
}

/// A recorded stage recovery will never remove that holds nothing unique:
/// reported residue, which never keeps the operation from settling.
fn spent(item: &ItemRecord, evidence: &Option<(Class, HistoricalItem)>) -> bool {
    item.stage_name.is_some()
        && item.stage_length.is_none()
        && item.state == ItemState::NotApplied
        && !critical(evidence)
}

/// Whether the item still keeps its operation from settling: an
/// unreconciled public path, an uncertain or possibly issued movement, a
/// kept or due stage, data that may be unique, or an entry no verified
/// authority covers.
fn unresolved(item: &ItemRecord, evidence: &Option<(Class, HistoricalItem)>) -> bool {
    if item.pending {
        return true;
    }
    match evidence {
        Some((Class::Public { .. }, _)) => false,
        None => true,
        Some(_) => {
            matches!(item.state, ItemState::Planned | ItemState::Uncertain)
                || (item.stage_name.is_some() && !spent(item, evidence))
        }
    }
}

/// The project root a decision is granted for, as its records name it. A
/// records-only decision needs no more of a [`Scope`], and so no project
/// storage.
#[derive(Clone, Copy)]
pub struct Granted<'g> {
    pub project_id: Option<i64>,
    pub root_label: &'g str,
}

impl<'g> From<&'g Scope> for Granted<'g> {
    fn from(scope: &'g Scope) -> Granted<'g> {
        Granted {
            project_id: scope.project_id(),
            root_label: scope.root_label(),
        }
    }
}

impl Granted<'_> {
    fn owns(self, record: &OperationRecord) -> bool {
        record.project_id == self.project_id && record.root_label == self.root_label
    }
}

/// The adopted record `id` and its group operation, for the explicit
/// decisions below.
fn adopted_record(records: &impl Records, id: &OperationId) -> Result<OperationRecord, DurableError> {
    let refused = |why: &str| DurableError::Refused(format!("{}: {why}", id.as_str()));
    let record = records
        .operation(id)?
        .ok_or_else(|| refused("no such operation"))?;
    if record.origin != Origin::Legacy {
        return Err(refused("not an adopted legacy operation"));
    }
    Ok(record)
}

/// The record `id` for "Accept current situation": an adopted record, or a
/// historical native one.
fn acceptance_record(records: &impl Records, id: &OperationId) -> Result<OperationRecord, DurableError> {
    let record = records
        .operation(id)?
        .ok_or_else(|| DurableError::Refused(format!("{}: no such operation", id.as_str())))?;
    if historical_native(records.generation(), &record) {
        return Ok(record);
    }
    adopted_record(records, id)
}

/// The record `id` as an operation of `granted` awaiting reconciliation,
/// which alone a reconciliation applies to: an adopted one that needs
/// attention or, when `accepting` its current situation, a historical native
/// one in whatever unsettled phase its own generation left it. What is
/// granted is the composition's current root; the record keeps whatever
/// generation it holds.
fn reconcilable(
    records: &impl Records,
    granted: Granted<'_>,
    id: &OperationId,
    accepting: bool,
) -> Result<OperationRecord, DurableError> {
    let refused = |why: &str| DurableError::Refused(format!("{}: {why}", id.as_str()));
    let record = if accepting {
        acceptance_record(records, id)?
    } else {
        adopted_record(records, id)?
    };
    if !granted.owns(&record) {
        return Err(refused(
            "the record does not belong to the granted project root",
        ));
    }
    let awaiting = match record.origin {
        Origin::Legacy => record.phase == Phase::Attention,
        Origin::Native => record.phase != Phase::Settled,
    };
    if !awaiting {
        return Err(refused("the operation is not awaiting reconciliation"));
    }
    Ok(record)
}

/// Why `request` cannot reconcile `record` by its generation, if it cannot.
/// The request must name the record's own generation. A record of another
/// generation than the database's is reconciled only for an explicit
/// acceptance: its pass never requests a scan, and accepting the record's
/// unresolved history never establishes its catalogue state by itself.
fn generation_refusal(
    generation: &str,
    record: &OperationRecord,
    request: &ReconciliationRequest,
) -> Option<&'static str> {
    if request.generation != record.generation {
        return Some("the request names another generation than its record");
    }
    let explicit = request.acceptance || !request.accepted.is_empty();
    (record.generation != generation && !explicit).then_some(
        "a record of another database generation is reconciled only by an explicit acceptance",
    )
}

/// The scanner reconciliation the adopted operation `id` needs now, for the
/// composition to run under the project's coordination. Refused while the
/// project is archived, for a record of another project root, for a record
/// of another generation unless it is a checkpoint awaiting "Accept current
/// files", and when nothing of it awaits a scan: missing recovery-critical
/// data and uncertain or possibly issued movements are never scan
/// obligations.
pub fn reconciliation_request<'g>(
    records: &impl Records,
    granted: impl Into<Granted<'g>>,
    id: &OperationId,
    access: Access,
) -> Result<ReconciliationRequest, DurableError> {
    let record = reconcilable(records, granted.into(), id, false)?;
    reconciliation_due(records.generation(), &record, &records.items(id)?, access)
}

/// The decision [`reconciliation_request`] makes for an adopted `record` of
/// the granted project root, whose `items` are given, from the records
/// alone. The projection offers "Rescan affected files" and "Accept current
/// files" by this same decision, so it never differs from what the request
/// then admits.
pub(super) fn reconciliation_due(
    generation: &str,
    record: &OperationRecord,
    items: &[ItemRecord],
    access: Access,
) -> Result<ReconciliationRequest, DurableError> {
    let refused = |why: &str| DurableError::Refused(format!("{}: {why}", record.id.as_str()));
    if record.phase != Phase::Attention {
        return Err(refused("the operation is not awaiting reconciliation"));
    }
    if access.archived {
        return Err(refused("scans are withheld while the project is archived"));
    }
    let request = request_for(record, items, &[]);
    if let Some(why) = generation_refusal(generation, record, &request) {
        return Err(refused(why));
    }
    if !request.acceptance && request.items.is_empty() {
        return Err(refused("nothing of it awaits reconciliation by a scan"));
    }
    Ok(request)
}

/// The records of `request`'s operation, where they still ask for exactly it.
fn asked_records(
    records: &impl Records,
    granted: Granted<'_>,
    request: &ReconciliationRequest,
) -> Result<(OperationRecord, Vec<ItemRecord>), DurableError> {
    let id = &request.operation_id;
    let refused = |why: &str| DurableError::Refused(format!("{}: {why}", id.as_str()));
    let record = reconcilable(records, granted, id, !request.accepted.is_empty())?;
    if let Some(why) = generation_refusal(records.generation(), &record, request) {
        return Err(refused(why));
    }
    let items = records.items(id)?;
    if !request.accepted.is_empty()
        && !still_relinquishes(records.generation(), &record, &items, &request.accepted)
    {
        return Err(refused(
            "the obligations to relinquish are not the ones accepted",
        ));
    }
    if !still_requested(&record, &items, request) {
        return Err(refused(
            "the reconciliation request is not the one its records ask for now",
        ));
    }
    Ok((record, items))
}

/// Whether the records still ask for exactly `request`, as its settlement
/// requires ([`settle_reconciled_in`]): the scan that carries it out lifts
/// the protection of the items it names only then.
pub(crate) fn still_asked(
    records: &impl Records,
    granted: Granted<'_>,
    request: &ReconciliationRequest,
) -> Result<(), DurableError> {
    asked_records(records, granted, request).map(|_| ())
}

/// Settles what a successful scan for `request` actually covered:
/// `coverage` holds one entry per requested path, in the request's own item
/// and path order, so it names no path itself and nothing here copies the
/// request's. The request must be exactly the one the records ask for now
/// (the operation, its generation, project root, eligible items, their states
/// and footprints), so a stale or ineligible target changes nothing. An
/// item's protection is released only when every path of its footprint is
/// fulfilled; anything held by another hold or indeterminate keeps it, so a
/// partial scan settles only what it covered. A path requested more than once
/// is fulfilled everywhere once one of its entries fulfils it.
/// Missing recovery-critical data and uncertain or possibly issued movements
/// are never requested, and keep their protection.
///
/// A record of another generation settles here only for an explicit
/// acceptance, under the same coverage rules, and a native one only for
/// "Accept current situation", in the unsettled phase it holds.
///
/// For an acceptance, a scan the scanner reports as `project`-wide
/// [`ProjectCoverage::Complete`] accepts the project's current files: the
/// operation settles as accepted once nothing of it is still protected.
/// Otherwise the checkpoint stays unresolved, and processing restricted,
/// whatever items the scan covered. Unrecognized entries stay as they are;
/// acceptance never deletes. The operation otherwise settles once nothing
/// else is unresolved; `project` does not bear on that.
///
/// For "Accept current situation" (`request.accepted`), the accepted
/// obligations must still be exactly what the records support accepting.
/// Only a scan that fulfils every requested footprint releases the accepted
/// uncertain items, and every item of a historical native record, and
/// settles the operation as `accepted_unresolved`, their state unchanged;
/// otherwise only the items that awaited reconciliation on their own are
/// released as covered, and nothing is accepted.
///
/// The records are read, compared with the request and changed in the
/// caller's transaction `w`, so nothing can have changed between them; a
/// refusal is decided before anything is recorded. `coverage` has had its
/// repeated paths shared ([`share_repeated`]).
pub fn settle_reconciled_in(
    w: &Write<'_>,
    granted: Granted<'_>,
    request: &ReconciliationRequest,
    coverage: &[Coverage],
    project: ProjectCoverage,
) -> Result<Settlement, DurableError> {
    let id = &request.operation_id;
    let refused = |why: &str| DurableError::Refused(format!("{}: {why}", id.as_str()));
    let (record, items) = asked_records(w, granted, request)?;
    if coverage.len() != request.path_count() {
        return Err(refused(
            "the coverage does not hold exactly one entry per requested path",
        ));
    }
    let (operation, _) = group_of(&record);
    let accepting = !request.accepted.is_empty() && coverage.iter().all(|how| how.fulfils());
    let mut released = Vec::new();
    let (mut pending, mut open, mut residue) = (false, false, false);
    // The request holds a subsequence of the items, both in ordinal order,
    // and the coverage follows it, so all three advance together.
    let mut requested = request.items.iter().peekable();
    let mut uncounted = coverage;
    for item in items {
        w.check_interrupted()?;
        let accepted_uncertain = accepted_only(&record, &request.accepted, item.ordinal);
        let fulfilled = requested
            .next_if(|requested| requested.ordinal == item.ordinal)
            .map(|requested| {
                let (own, rest) = uncounted.split_at(requested.paths.len());
                uncounted = rest;
                own
            })
            .filter(|own| own.iter().all(|how| how.fulfils()))
            .filter(|_| accepting || !accepted_uncertain);
        let item = match fulfilled {
            Some(own) => {
                let mut outcome = facts(&item).released();
                outcome.detail = Some(if accepted_uncertain {
                    "accepted as it stands, its outcome unknown; its path was reconciled by scan".to_owned()
                } else if own.contains(&Coverage::Excluded) {
                    "reconciled by scan: the scanner's policy keeps it out of the catalogue, and its historical provenance is not reconstructed".to_owned()
                } else {
                    "reconciled by scan".to_owned()
                });
                w.record_item(id, item.ordinal, &outcome)?;
                released.push(item.ordinal);
                ItemRecord {
                    pending: false,
                    detail: outcome.detail,
                    ..item
                }
            }
            None => item,
        };
        let evidence = evidence(operation.as_deref(), &item);
        pending |= item.pending;
        open |= unresolved(&item, &evidence);
        residue |= spent(&item, &evidence);
    }
    let outcome = if !request.accepted.is_empty() {
        accepting.then_some(ACCEPTED_UNRESOLVED)
    } else if request.acceptance {
        (project == ProjectCoverage::Complete && !pending).then_some(ACCEPTED)
    } else if open {
        None
    } else if residue {
        Some(RESOLVED_WITH_RESIDUE)
    } else {
        Some(RESOLVED)
    };
    if let Some(outcome) = outcome {
        w.settle(id, record.phase, outcome)?;
    }
    Ok(Settlement {
        released,
        outcome: outcome.map(str::to_owned),
    })
}

/// Whether the transaction that decided `settlement` for `request` committed,
/// from the records `w` reads, where its confirmation was lost: the job owns
/// the operation without interruption, and each settlement commits whole, so
/// the settled outcome or the first released item tells. A settlement that
/// changed nothing is as good as decided again.
pub fn settled_as(w: &Write<'_>, request: &ReconciliationRequest, settlement: &Settlement) -> Result<bool, PersistenceError> {
    let id = &request.operation_id;
    if let Some(outcome) = &settlement.outcome {
        return Ok(w
            .operation(id)?
            .is_some_and(|record| record.phase == Phase::Settled && record.outcome.as_ref() == Some(outcome)));
    }
    let Some(&released) = settlement.released.first() else {
        return Ok(false);
    };
    Ok(w.items_in(id, released, released + 1)?.first().is_some_and(|item| !item.pending))
}

/// [`settle_reconciled_in`] in a transaction of its own, for the records'
/// tests.
#[cfg(test)]
pub fn settle_reconciled(
    store: &mut Store,
    scope: &Scope,
    request: &ReconciliationRequest,
    mut coverage: Vec<Coverage>,
    project: ProjectCoverage,
) -> Result<Settlement, DurableError> {
    if coverage.len() == request.path_count() {
        share_repeated(request, &mut coverage);
    }
    store.write(|w| super::decided(settle_reconciled_in(w, scope.into(), request, &coverage, project)))?
}

/// One occurrence of a requested path, by its places in the request and in
/// the coverage. Never the path: a request may hold 60 000 long ones.
struct Occurrence {
    item: u32,
    path: u32,
    entry: u32,
}

/// Gives every occurrence of a repeated path the entry that establishes most
/// for it, so each entry then speaks for its path alone. Only a `coverage`
/// that mixes ranks can differ between occurrences, and only it is indexed,
/// transiently and within 12 bytes per requested path.
pub(super) fn share_repeated(request: &ReconciliationRequest, coverage: &mut [Coverage]) {
    if coverage.windows(2).all(|pair| pair[0].rank() == pair[1].rank()) {
        return;
    }
    let mut occurrences = Vec::with_capacity(coverage.len());
    let paths = request
        .items
        .iter()
        .zip(0u32..)
        .flat_map(|(item, n)| (0u32..).take(item.paths.len()).map(move |path| (n, path)));
    occurrences.extend(
        paths
            .zip(0u32..)
            .map(|((item, path), entry)| Occurrence { item, path, entry }),
    );
    let path = |at: &Occurrence| &request.items[at.item as usize].paths[at.path as usize];
    occurrences.sort_unstable_by(|a, b| path(a).cmp(path(b)));
    for same in occurrences.chunk_by(|a, b| path(a) == path(b)) {
        let entries = || same.iter().map(|at| at.entry as usize);
        let Some(best) = entries().map(|at| coverage[at]).max_by_key(|how| how.rank()) else {
            continue;
        };
        for at in entries() {
            if coverage[at].rank() < best.rank() {
                coverage[at] = best;
            }
        }
    }
}

/// Whether the project's processing admission stays closed: an unsettled
/// adopted checkpoint with no validated affected path awaits "Accept current
/// files". No other legacy condition restricts processing; paths are
/// protected per item.
pub fn processing_restricted(
    store: &Store,
    project_id: Option<i64>,
    root_label: &str,
) -> Result<bool, PersistenceError> {
    for record in store.unsettled(project_id, root_label)? {
        if record.origin == Origin::Legacy && needs_acceptance(&record, &store.items(&record.id)?) {
            return Ok(true);
        }
    }
    Ok(false)
}

/// An obligation that keeping an adopted operation, or accepting its
/// current situation, relinquishes. Its data stays where it is; recovery only
/// stops acting on it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Relinquished {
    /// A kept staged copy is no longer restored, removed or reported.
    KeptStage { ordinal: u32, stage: String },
    /// An entry no verified historical authority covers is no longer
    /// reported.
    Unauthorized { ordinal: u32, path: String },
    /// Accepting only: an uncertain or possibly issued restoration, or
    /// missing recovery-critical data, is no longer resolved. Its item stays
    /// recorded as it is, never as restored.
    Uncertain { ordinal: u32, path: String },
    /// Accepting only: the historical outcome of a protected path of a
    /// record of another database generation, which its records can never
    /// establish here, is no longer resolved. The path stays protected until
    /// the acceptance scan covers it.
    Unreconciled { ordinal: u32, path: String },
}

impl Relinquished {
    /// The item whose obligation it is.
    fn ordinal(&self) -> u32 {
        match self {
            Relinquished::KeptStage { ordinal, .. }
            | Relinquished::Unauthorized { ordinal, .. }
            | Relinquished::Uncertain { ordinal, .. }
            | Relinquished::Unreconciled { ordinal, .. } => *ordinal,
        }
    }
}

/// What keeping the adopted operation `id` would relinquish, or why it
/// cannot be kept. Keep never stands in for a reconciliation, a restoration
/// or an acceptance: it is refused while a public path awaits the scanner's
/// reconciliation, while a movement is uncertain or possibly issued
/// (missing recovery-critical data and interrupted restorations included),
/// and for a checkpoint with no validated affected path, which only
/// "Accept current files" ([`settle_reconciled_in`] after a scan) settles.
pub fn keepable(records: &impl Records, id: &OperationId) -> Result<Vec<Relinquished>, DurableError> {
    let record = adopted_record(records, id)?;
    let items = records.items(id)?;
    relinquishable(records.generation(), &record, &items, false)
        .map_err(|why| DurableError::Refused(format!("{}: {why}", id.as_str())))
}

/// The obligations a decision on the adopted operation `record` names: for
/// Keep (`accept` false), or for "Accept current situation" (`accept`),
/// which also relinquishes uncertain or possibly issued restorations and
/// missing recovery-critical data and, for a record of another generation,
/// the historical outcomes of its protected paths. Accepting never releases
/// a protected path: its scan ([`accept_current_situation`]) reconciles it.
/// Neither ever settles a checkpoint with no validated
/// affected path, and accepting is refused when nothing is genuinely
/// unresolved, because Keep then applies.
///
/// A historical native `record` is only accepted, naming every path of every
/// pending item's footprint as unreconciled; its retained and staged data are
/// not obligations here.
fn relinquishable(
    generation: &str,
    record: &OperationRecord,
    items: &[ItemRecord],
    accept: bool,
) -> Result<Vec<Relinquished>, &'static str> {
    let mut relinquished = Vec::new();
    each_relinquished(generation, record, items, accept, &mut |one| relinquished.push(one))?;
    Ok(relinquished)
}

/// Whether accepting `record` relinquishes exactly `accepted` now. Compared
/// one obligation at a time, never against a second list of them all.
fn still_relinquishes(
    generation: &str,
    record: &OperationRecord,
    items: &[ItemRecord],
    accepted: &[Relinquished],
) -> bool {
    let mut accepted = accepted.iter();
    let mut same = true;
    each_relinquished(generation, record, items, true, &mut |one| {
        same = same && accepted.next() == Some(&one);
    })
    .is_ok()
        && same
        && accepted.next().is_none()
}

/// Hands `each` what [`relinquishable`] lists, in ordinal order. What it was
/// handed counts only if this then succeeds.
fn each_relinquished(
    generation: &str,
    record: &OperationRecord,
    items: &[ItemRecord],
    accept: bool,
    each: &mut dyn FnMut(Relinquished),
) -> Result<(), &'static str> {
    if record.origin == Origin::Native {
        if !accept || !historical_native(generation, record) {
            return Err("only a native operation of another database generation is accepted");
        }
        if record.phase == Phase::Settled {
            return Err("the operation is already settled");
        }
        // Every path the item's protection holds is named, a copy's or
        // movement's source included, so the confirmation lists all of it.
        if !items.iter().any(|item| item.pending) {
            return Err("nothing of it is genuinely unresolved; keep it instead");
        }
        for item in items.iter().filter(|item| item.pending) {
            for path in footprint(item) {
                each(Relinquished::Unreconciled {
                    ordinal: item.ordinal,
                    path: path.clone(),
                });
            }
        }
        return Ok(());
    }
    if record.phase != Phase::Attention {
        return Err("only an operation that needs attention can be kept or accepted");
    }
    if needs_acceptance(record, items) {
        return Err(
            "a checkpoint with no validated affected path is settled only by accepting the current files",
        );
    }
    let current = record.generation == generation;
    let (operation, _) = group_of(record);
    let mut unresolved = false;
    for item in items {
        let (ordinal, path) = (item.ordinal, item.path.clone());
        let evidence = evidence(operation.as_deref(), item);
        let public = matches!(evidence, Some((Class::Public { .. }, _)));
        if evidence.is_some()
            && !public
            && matches!(item.state, ItemState::Planned | ItemState::Uncertain)
        {
            if !accept {
                return Err(
                    "an uncertain restoration or missing recovery-critical data is never relinquished by keeping",
                );
            }
            unresolved = true;
            each(Relinquished::Uncertain { ordinal, path });
            continue;
        }
        if item.pending {
            if !accept {
                return Err("protected paths await reconciliation by a scan");
            }
            if !current {
                unresolved = true;
                each(Relinquished::Unreconciled {
                    ordinal,
                    path: path.clone(),
                });
            }
        }
        if evidence.is_none() {
            each(Relinquished::Unauthorized { ordinal, path });
            continue;
        }
        if public {
            continue;
        }
        if let Some(stage) = &item.stage_name
            && !spent(item, &evidence)
        {
            each(Relinquished::KeptStage {
                ordinal,
                stage: stage.clone(),
            });
        }
    }
    if accept && !unresolved {
        return Err("nothing of it is genuinely unresolved; keep it instead");
    }
    Ok(())
}

/// What "Accept current situation" of the adopted or historical native
/// operation `id` would relinquish now, or why it cannot be accepted
/// ([`relinquishable`]). An acceptance is delivered with a scan, which is
/// withheld while the project is archived.
pub fn acceptable(
    records: &impl Records,
    id: &OperationId,
    access: Access,
) -> Result<Vec<Relinquished>, DurableError> {
    let refused = |why: &str| DurableError::Refused(format!("{}: {why}", id.as_str()));
    let record = acceptance_record(records, id)?;
    let items = records.items(id)?;
    let accepted = relinquishable(records.generation(), &record, &items, true).map_err(refused)?;
    if access.archived {
        return Err(refused("scans are withheld while the project is archived"));
    }
    Ok(accepted)
}

/// "Accept current situation": the explicit, non-destructive disposition of
/// a genuinely unresolved adopted or historical native operation of `scope`,
/// relinquishing
/// exactly `accepted`, which must be what [`acceptable`] reports now, so a
/// stale confirmation never relinquishes a different obligation. Nothing is
/// mutated, and an uncertain item stays recorded as uncertain.
///
/// Returns the scan that must reconcile every protected path of the
/// operation, including the targets of the accepted uncertain restorations,
/// before [`settle_reconciled_in`] settles it as `accepted_unresolved`, whatever
/// generation its record holds. Until then nothing is released.
pub fn accept_current_situation<'g>(
    records: &impl Records,
    granted: impl Into<Granted<'g>>,
    id: &OperationId,
    accepted: &[Relinquished],
    access: Access,
) -> Result<ReconciliationRequest, DurableError> {
    let refused = |why: &str| DurableError::Refused(format!("{}: {why}", id.as_str()));
    let record = acceptance_record(records, id)?;
    if !granted.into().owns(&record) {
        return Err(refused(
            "the record does not belong to the granted project root",
        ));
    }
    if acceptable(records, id, access)? != accepted {
        return Err(refused(
            "the obligations to relinquish are not the ones accepted",
        ));
    }
    let items = records.items(id)?;
    Ok(request_for(&record, &items, accepted))
}

/// Keeps the adopted operation `id` as it stands, relinquishing exactly what
/// [`keepable`] reports in the caller's transaction `w`, once `confirmed`
/// finds that to be what the decision named: the decision names the
/// obligations it gives up, so a changed list relinquishes nothing. Nothing
/// is mutated, registered or recorded as restored, and the data stays where
/// it is.
pub fn keep_in(
    w: &Write<'_>,
    id: &OperationId,
    confirmed: impl FnOnce(&[Relinquished]) -> Result<(), DurableError>,
) -> Result<(), DurableError> {
    confirmed(&keepable(w, id)?)?;
    w.settle(id, Phase::Attention, KEPT)?;
    Ok(())
}

/// [`keep_in`] in a transaction of its own, for the records' tests.
#[cfg(test)]
pub fn keep(store: &mut Store, id: &OperationId, accepted: &[Relinquished]) -> Result<(), DurableError> {
    let confirmed = |current: &[Relinquished]| {
        if current == accepted {
            return Ok(());
        }
        Err(DurableError::Refused(format!(
            "{}: the obligations to relinquish are not the ones accepted",
            id.as_str()
        )))
    };
    store.write(|w| super::decided(keep_in(w, id, confirmed)))?
}

/// The items of an adopted operation that a restoration ("Check again", the
/// pass) or an explicit [`dispose`] may act on, from the records alone: a
/// current-generation operation that needs attention on a project that is
/// not archived, and a staged copy whose evidence is valid and whose
/// identity and size are recorded with no contrary observation. This is
/// preliminary eligibility, never mutation authority: the action still
/// verifies that identity at its mutation boundary, through the shared
/// restoration and single-issue removal, and preserves anything else.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Targets {
    /// Recovery-critical originals with a recognized reason.
    pub restore: Vec<u32>,
    /// Staged outputs, and copies the writer declared dispensable, once no
    /// public path of the operation awaits reconciliation.
    pub dispose: Vec<u32>,
}

pub fn targets(records: &impl Records, id: &OperationId, access: Access) -> Result<Targets, DurableError> {
    let record = adopted_record(records, id)?;
    let mut targets = Targets::default();
    let (Some(operation), _) = group_of(&record) else {
        return Ok(targets);
    };
    if record.generation != records.generation()
        || record.phase != Phase::Attention
        || access.archived
    {
        return Ok(targets);
    }
    let items = records.items(id)?;
    let reconciled = !items
        .iter()
        .any(|item| awaits_reconciliation(item, &evidence(Some(operation.as_str()), item)));
    for item in &items {
        let Some((class, meta)) = evidence(Some(operation.as_str()), item) else {
            continue;
        };
        let staged = item.state == ItemState::NotApplied && item.stage_name.is_some();
        if !staged || recorded_authority(&meta, item).is_err() {
            continue;
        }
        match class {
            Class::Original(_)
                if meta.lifecycle == "recovery-critical"
                    && recognized(&operation, &meta.reason) =>
            {
                targets.restore.push(item.ordinal);
            }
            Class::Candidate(_) if reconciled => targets.dispose.push(item.ordinal),
            Class::Original(_) if reconciled && meta.lifecycle == "dispensable" => {
                targets.dispose.push(item.ordinal);
            }
            _ => {}
        }
    }
    Ok(targets)
}

/// The one recovery copy an explicit disposal was confirmed for: the item,
/// its live target and its staged name as they were presented.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DisposalTarget {
    pub ordinal: u32,
    pub path: String,
    pub stage: String,
}

/// Discards the specifically identified recovery copy `target` of the
/// adopted operation `id` of `scope`, on explicit, confirmed direction,
/// through `store` alone, for the records' tests. The live disposal is the
/// recovery restricted to that one copy ([`settling::Settling`]): the records
/// must still name it and [`targets`] still list it, now, for a
/// current-generation operation of the scope on a project that is not
/// archived; then it is removed exactly as a dispensable copy is, only once
/// the contained lookup verifies its recorded identity and size, through the
/// single-issue checked removal, withdrawn before it is issued and never
/// issued again. A copy that is not the recorded one is preserved, and a
/// missing one is recorded as the recovery records it. Nothing else of the
/// operation is touched; the next check settles it.
#[cfg(test)]
pub fn dispose(
    store: &mut Store,
    scope: &Scope,
    id: &OperationId,
    target: &DisposalTarget,
    access: Access,
    decide: &mut dyn FnMut() -> Flow,
) -> Result<Vec<Condition>, DurableError> {
    let mut recovery = settling::Reconciling::new(id.clone(), access, Some(target.clone()));
    match settling::alone(store, scope, &mut recovery, decide)? {
        settling::Ended::Refused(why) => Err(DurableError::Refused(why)),
        _ => Ok(recovery.conditions),
    }
}

/// One entry of a legacy staging directory that no adopted record names.
#[derive(Debug, PartialEq, Eq)]
pub struct UnrecordedEntry {
    pub namespace: &'static str,
    pub name: String,
    pub kind: EntryKind,
}

/// What the legacy staging directories of `scope`'s project hold beyond the
/// adopted records: observed only, never adopted or removed. A directory
/// that does not answer is reported in `unavailable`.
#[derive(Debug, Default)]
pub struct Residue {
    pub entries: Vec<UnrecordedEntry>,
    pub unavailable: Vec<(&'static str, String)>,
}

pub fn observe_residue(store: &Store, scope: &Scope) -> Result<Residue, PersistenceError> {
    let recorded = store.legacy_stages(scope.project_id(), scope.root_label())?;
    let mut residue = Residue::default();
    let mut namespaces: Vec<&'static str> = ["workflow-prompt", "watermark", "convert"]
        .into_iter()
        .filter_map(staging_root)
        .collect();
    namespaces.dedup();
    for namespace in namespaces {
        let staging = match scope.root().open_directory_nofollow(namespace) {
            Ok(staging) => staging,
            Err(error) if error.kind == FsErrorKind::Missing => continue,
            Err(error) => {
                residue.unavailable.push((namespace, error.to_string()));
                continue;
            }
        };
        let entries = match staging.entries() {
            Ok(entries) => entries,
            Err(error) => {
                residue.unavailable.push((namespace, error.to_string()));
                continue;
            }
        };
        for entry in entries {
            match entry {
                Ok(entry) => {
                    let name = entry.name().to_string_lossy().into_owned();
                    let named = recorded
                        .iter()
                        .any(|(dir, stage)| dir == namespace && *stage == name);
                    if !named {
                        residue.entries.push(UnrecordedEntry {
                            namespace,
                            name,
                            kind: entry.kind(),
                        });
                    }
                }
                Err(error) => {
                    residue.unavailable.push((namespace, error.to_string()));
                    break;
                }
            }
        }
    }
    Ok(residue)
}

#[cfg(test)]
mod tests;
