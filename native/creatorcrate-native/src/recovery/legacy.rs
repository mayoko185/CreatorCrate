//! Legacy processing recovery: the records the Node.js Archive, Watermark,
//! Convert and Workflow Prompt writers left (`persistence::legacy`),
//! classified, adopted into native records ([`transfer`]) and then settled
//! physically by the shared recovery pass ([`recover_legacy`]) and the
//! existing scanner ([`settle_reconciled`]).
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
//! legacy tables, so every record has exactly one owner and the legacy
//! cleanup and Manual Scan acceptance can no longer reach it. One operation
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
//! **What settles automatically** ([`recover_legacy`], under the project's
//! grant): an authorized dispensable copy is removed once its operation's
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
//! [`settle_reconciled`]) is per item: a request names the items whose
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
//! which the pass only observes. [`keepable`], [`keep`] and [`targets`] say which
//! explicit decisions the records support. "Accept current situation"
//! ([`acceptable`], [`accept_current_situation`]) names the same kind of
//! relinquished obligations for what Keep never relinquishes, uncertain
//! restorations and missing recovery-critical data; it settles as
//! `accepted_unresolved` only once a scan has reconciled every protected path
//! of the operation. [`dispose`] discards one confirmed, verified recovery
//! copy.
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

use crate::durable::{DurableError, Scope, restoration_conflict};
use crate::filesystem::movement::move_entry_checked;
use crate::filesystem::read::EntryKind;
use crate::filesystem::workspace::{ContainedRoot, Flow, FsError, FsErrorKind, InputFile};
use crate::jobs::Owners;
use crate::persistence::legacy::{
    HistoricalItem, HistoricalOperation, LegacyCohort, LegacyEvidence, LegacyGroup,
};
use crate::persistence::records::{
    Effect, ItemOutcome, ItemRecord, ItemState, NewItem, NewOperation, OperationId,
    OperationRecord, Origin, Phase,
};
use crate::persistence::{PersistenceError, Store};

use super::projection::CopyRole;
use super::{Acquired, Attempt, Condition, KEPT, Pass, Presence, Report, facts, stage_cleared};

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
    /// A group with evidence, for [`recover_legacy`].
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
        let (end, disposition) = if gate.project_exists {
            (RESOLVED, Disposition::ResolvedHistory)
        } else {
            (OBSOLETE, Disposition::Obsolete)
        };
        planned.push(Planned {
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
        });
    }
    for group in &cohort.groups {
        let (end, disposition) = match (group.evidence.is_empty(), group.checkpoint.is_some()) {
            (true, false) => (Some(OBSOLETE), Disposition::Obsolete),
            (true, true) => (None, Disposition::AcceptanceRequired),
            (false, _) => (None, Disposition::Active),
        };
        planned.push(Planned {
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
            items: (0u32..)
                .zip(&group.evidence)
                .map(|(ordinal, evidence)| plan_item(group, ordinal, evidence))
                .collect::<Result<_, _>>()?,
            end,
            disposition,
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
            let id = match planned.derived {
                Some(id) => id,
                None => w.random_operation_id()?,
            };
            w.adopt_legacy_operation(
                &NewOperation {
                    id: id.clone(),
                    label: planned.label,
                    project_id: Some(planned.project_id),
                    root_label: root_label.to_owned(),
                    private_dir: planned.private_dir,
                    registration_context: None,
                },
                &planned.history.to_json()?,
            )?;
            for (item, history, outcome) in &planned.items {
                w.adopt_legacy_item(&id, item, history, outcome)?;
            }
            match planned.end {
                Some(outcome) => w.settle(&id, Phase::Preparing, outcome)?,
                None => w.advance(&id, Phase::Preparing, Phase::Attention)?,
            }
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
/// does the composition call [`settle_reconciled`]; a failed scan reports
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
    fn fulfils(self) -> bool {
        matches!(
            self,
            Coverage::Reconciled | Coverage::Missing | Coverage::Excluded
        )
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

/// What [`settle_reconciled`] recorded.
#[derive(Debug, PartialEq, Eq)]
pub struct Settlement {
    /// Items whose public-path protection the scan's coverage released.
    pub released: Vec<u32>,
    /// The settled outcome, if the operation settled.
    pub outcome: Option<String>,
}

/// Reconciles every unsettled adopted legacy operation of `scope`, in
/// creation order, with the shared recovery pass. Repeatable. As for
/// `recover`, each operation is reconciled only under its ownership, taken
/// from `owners` with its record read again under it, and one another job
/// owns, such as one whose reconciliation request is outstanding, is
/// reported in progress and left alone.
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
        // Held until this operation's report is taken, and no longer.
        let (owned, record) = match super::acquire(store, owners, &enumerated.id)? {
            Acquired::Owned(owned, record) => (owned, record),
            Acquired::InProgress(job) => {
                reports.push(super::in_progress(&enumerated, job));
                continue;
            }
            Acquired::Settled => continue,
            Acquired::Retired => break,
        };
        let mut pass =
            Pass::new(store, scope, 0, decide, record.id.clone()).settled_by(owned.settler());
        pass.archived = access.archived;
        pass.legacy_operation(&record)?;
        let stopped = pass.stopped;
        reports.push(pass.report()?);
        if stopped {
            break;
        }
    }
    Ok(reports)
}

/// How the pass found an operation's staging directory.
enum Staging {
    Present(ContainedRoot),
    /// Absent beneath a project root that answers.
    Absent,
    /// Unobservable or refused: nothing private is concluded or touched.
    Withheld,
}

impl Pass<'_, '_> {
    fn legacy_operation(&mut self, record: &OperationRecord) -> Result<(), PersistenceError> {
        if record.generation != self.store.generation() {
            // An older snapshot's records are only observed.
            let presence = match self
                .scope
                .root()
                .open_directory_nofollow(&record.private_dir)
            {
                Ok(_) => Presence::Present,
                Err(error) if error.kind == FsErrorKind::Missing => Presence::Absent,
                Err(error) => Presence::Unobservable(error.to_string()),
            };
            self.other_generation(presence);
            return Ok(());
        }
        if record.phase != Phase::Attention {
            self.condition(Condition::Refused(format!(
                "a legacy record in phase {} is not reconciled here",
                record.phase.as_str()
            )));
            return Ok(());
        }
        let (operation, checkpointed) = group_of(record);
        let operation = operation.as_deref();
        let items = self.store.items(&record.id)?;
        if needs_acceptance(record, &items) {
            // Whatever entries it records, none validates an affected path.
            self.condition(Condition::AcceptanceRequired);
            for item in &items {
                self.condition(Condition::Unauthorized {
                    ordinal: item.ordinal,
                    path: item.path.clone(),
                });
            }
            if self.archived {
                self.condition(Condition::Archived);
            }
            return Ok(());
        }
        if items.is_empty() && !checkpointed {
            self.store
                .write(|w| w.settle(&record.id, Phase::Attention, RESOLVED))?;
            return Ok(());
        }
        // A restoration recorded as possibly issued whose outcome was never
        // recorded is never replayed: its outcome is unknown.
        for item in items.iter().filter(|item| item.state == ItemState::Planned) {
            let detail = "interrupted: the restoration may have been issued, with unknown outcome";
            self.record(item, &facts(item).uncertain(detail.to_owned()))?;
        }
        let items = self.store.items(&record.id)?;
        // The public paths of an unreconciled checkpoint are protected:
        // nothing private is disposed of until they are reconciled.
        let mut reconciled = !items
            .iter()
            .any(|item| awaits_reconciliation(item, &evidence(operation, item)));
        let staged =
            |item: &ItemRecord| item.stage_name.is_some() && item.state == ItemState::NotApplied;
        if items.iter().any(staged) {
            match self.staging(record, operation) {
                Staging::Present(staging) => {
                    for item in items.iter().filter(|item| staged(item)) {
                        if self.stopped || self.unavailable {
                            break;
                        }
                        let operation = operation.unwrap_or_default();
                        if self.staged_copy(operation, &staging, item, reconciled, false)? {
                            reconciled = false;
                        }
                    }
                }
                Staging::Absent => {
                    for item in items.iter().filter(|item| staged(item)) {
                        self.copy_missing(operation, item)?;
                    }
                }
                Staging::Withheld => {}
            }
        }
        self.legacy_conclude(record, operation)
    }

    fn staging(&mut self, record: &OperationRecord, operation: Option<&str>) -> Staging {
        if operation.and_then(staging_root) != Some(record.private_dir.as_str()) {
            self.condition(Condition::Refused(format!(
                "{} is not the staging directory of the record's operation",
                record.private_dir
            )));
            return Staging::Withheld;
        }
        match self
            .scope
            .root()
            .open_directory_nofollow(&record.private_dir)
        {
            Ok(staging) => {
                self.answered();
                Staging::Present(staging)
            }
            Err(error) if error.kind == FsErrorKind::Missing => {
                self.answered();
                Staging::Absent
            }
            Err(error) if error.kind == FsErrorKind::Unavailable => {
                self.not_answering(&error);
                Staging::Withheld
            }
            // A link or other entry in its place is not the staging namespace.
            Err(error) => {
                self.condition(Condition::Refused(error.to_string()));
                Staging::Withheld
            }
        }
    }

    /// A staged copy confirmed absent on storage that answers. Dispensable
    /// data's cleanup obligation is settled, while a public path of a
    /// checkpoint it protects stays protected until it is reconciled; missing
    /// data that may be unique becomes uncertain, keeping its recorded
    /// location and protecting its live target, because where it is now is
    /// not established.
    fn copy_missing(
        &mut self,
        operation: Option<&str>,
        item: &ItemRecord,
    ) -> Result<(), PersistenceError> {
        if !critical(&evidence(operation, item)) {
            return self.record(item, &stage_cleared(item, "copy confirmed absent"));
        }
        self.condition(Condition::PrivateDataMissing);
        let stage = item.stage_name.as_deref().unwrap_or_default();
        let detail =
            format!("the copy {stage} is missing; where its data is now is not established");
        self.record(item, &facts(item).uncertain(detail))
    }

    /// Acts on one staged copy that is still recorded `not_applied`. Returns
    /// whether it attempted a restoration, whose live target then awaits
    /// reconciliation. `directed` is an explicit disposal ([`dispose`]): the
    /// verified copy is removed whatever its lifecycle, exactly as an
    /// automatic removal is.
    fn staged_copy(
        &mut self,
        operation: &str,
        staging: &ContainedRoot,
        item: &ItemRecord,
        reconciled: bool,
        directed: bool,
    ) -> Result<bool, PersistenceError> {
        let stage = item.stage_name.clone().unwrap_or_default();
        let evidence = evidence(Some(operation), item);
        let critical = critical(&evidence);
        let (ordinal, path) = (item.ordinal, item.path.clone());
        let opened = match staging.open_regular_file_nofollow(&stage) {
            Err(error) if error.kind == FsErrorKind::Missing => {
                return self.copy_missing(Some(operation), item).map(|()| false);
            }
            Err(error) if error.kind == FsErrorKind::Unavailable => {
                self.not_answering(&error);
                return Ok(false);
            }
            Err(error) => Err(error.to_string()),
            Ok(file) => Ok(file),
        };
        if item.stage_length.is_none() {
            // Never removed by recovery: dispensable data is residue, data
            // that may be unique stays unresolved.
            if critical {
                self.condition(Condition::Unauthorized { ordinal, path });
            }
            return Ok(false);
        }
        let Some((class, meta)) = evidence else {
            let why = "its historical evidence is not recognized";
            return self.unverified(item, critical, why).map(|()| false);
        };
        let verified = recorded_authority(&meta, item)
            .and_then(|recorded| verify(recorded, opened?).map(|()| recorded));
        let recorded = match verified {
            Ok(recorded) => recorded,
            Err(why) => return self.unverified(item, critical, &why).map(|()| false),
        };
        if directed || (meta.lifecycle == "dispensable" && disposal(operation, &meta.reason)) {
            if !reconciled {
                return Ok(false);
            }
            if self.archived {
                self.condition(Condition::Archived);
                return Ok(false);
            }
            if self.remove_stage_once(item, staging, &stage, same_file(recorded, &stage))? {
                let detail = if directed {
                    "disposed of on explicit direction"
                } else {
                    "removed"
                };
                self.record(item, &stage_cleared(item, detail))?;
            }
            return Ok(false);
        }
        let restorable = matches!(class, Class::Original(_))
            && meta.lifecycle == "recovery-critical"
            && recognized(operation, &meta.reason);
        if !restorable {
            self.condition(Condition::KeptStage { ordinal, path });
            return Ok(false);
        }
        if self.archived {
            self.condition(Condition::Archived);
            self.condition(Condition::KeptStage { ordinal, path });
            return Ok(false);
        }
        self.restore_original(staging, item, recorded)?;
        Ok(true)
    }

    /// A present copy that no verified historical authority covers is
    /// preserved and never mutated. Dispensable data's length is withdrawn,
    /// so recovery never removes it and it stays only as reported residue;
    /// data that may be unique stays unresolved.
    fn unverified(
        &mut self,
        item: &ItemRecord,
        critical: bool,
        why: &str,
    ) -> Result<(), PersistenceError> {
        if critical {
            self.condition(Condition::Unauthorized {
                ordinal: item.ordinal,
                path: item.path.clone(),
            });
            return Ok(());
        }
        let mut withdrawn = facts(item);
        withdrawn.stage_length = None;
        withdrawn.detail = Some(format!(
            "not verified as the recorded copy, so never removed: {why}"
        ));
        self.record(item, &withdrawn)
    }

    /// Restores a recovery-critical original to its live target with the
    /// shared no-replace movement, never replacing anything there. The
    /// restoration is recorded as possibly issued, protecting its target,
    /// before it is attempted, and the shared decision then records what the
    /// attempt established. A restored target awaits the scanner's
    /// reconciliation.
    fn restore_original(
        &mut self,
        staging: &ContainedRoot,
        item: &ItemRecord,
        recorded: Recorded,
    ) -> Result<(), PersistenceError> {
        let stage = item.stage_name.clone().unwrap_or_default();
        let mut planned = facts(item);
        planned.state = ItemState::Planned;
        planned.pending = true;
        planned.detail = Some("its restoration to its live target may have been issued".to_owned());
        // Admitted against the other operations' pending effects in the
        // same transaction that records it as possibly issued.
        let scope = self.scope;
        let conflict = self.store.write(|w| {
            let conflict = restoration_conflict(w, scope, &item.operation_id, &item.path)?;
            if conflict.is_none() {
                w.record_item(&item.operation_id, item.ordinal, &planned)?;
            }
            Ok(conflict)
        })?;
        if let Some(conflict) = conflict {
            let error = FsError::new(FsErrorKind::NotAdmitted, conflict.to_string());
            return self.settle_restoration(item, false, Attempt::Refused(error), facts(item));
        }
        let decide = &mut *self.decide;
        let moved = move_entry_checked(
            staging,
            &stage,
            self.scope.root(),
            &item.path,
            EntryKind::File,
            same_file(recorded, &stage),
            || decide(),
        );
        let mut restored = facts(item);
        restored.state = ItemState::Applied;
        restored.stage_name = None;
        restored.stage_length = None;
        restored.pending = true;
        restored.detail = Some("restored to its live target".to_owned());
        self.settle_restoration(item, true, Attempt::from(moved), restored)
    }

    /// Reports what stays unresolved and settles the operation once nothing
    /// does.
    fn legacy_conclude(
        &mut self,
        record: &OperationRecord,
        operation: Option<&str>,
    ) -> Result<(), PersistenceError> {
        let items = self.store.items(&record.id)?;
        let mut open = false;
        let mut residue = false;
        let mut due = false;
        for item in &items {
            let evidence = evidence(operation, item);
            due |= awaits_reconciliation(item, &evidence);
            let (ordinal, path) = (item.ordinal, item.path.clone());
            match &evidence {
                None => self.condition(Condition::Unauthorized {
                    ordinal,
                    path: path.clone(),
                }),
                Some((Class::Public { .. }, _)) => {}
                Some(_) if matches!(item.state, ItemState::Planned | ItemState::Uncertain) => {
                    self.condition(Condition::Uncertain { ordinal, path });
                }
                Some(_) => {}
            }
            if spent(item, &evidence) {
                residue = true;
                let stage = item.stage_name.as_deref().unwrap_or_default();
                self.condition(Condition::Residue(format!("{stage}: not removed")));
            }
            open |= unresolved(item, &evidence);
        }
        if due {
            if self.archived {
                self.condition(Condition::Archived);
            } else if !self.unavailable && !self.stopped {
                self.condition(Condition::ReconciliationDue(request_for(
                    record,
                    &items,
                    &[],
                )));
            }
        }
        if open || self.unavailable || self.stopped {
            return Ok(());
        }
        let outcome = if residue {
            RESOLVED_WITH_RESIDUE
        } else {
            RESOLVED
        };
        self.store
            .write(|w| w.settle(&record.id, Phase::Attention, outcome))
    }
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
fn footprint(item: &ItemRecord) -> Vec<String> {
    std::iter::once(item.path.clone())
        .chain(item.source_path.clone())
        .collect()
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
    let (operation, _) = group_of(record);
    let native = record.origin == Origin::Native;
    let named = |ordinal: u32| accepted_only(record, accepted, ordinal);
    ReconciliationRequest {
        operation_id: record.id.clone(),
        project_id: record.project_id,
        root_label: record.root_label.clone(),
        generation: record.generation.clone(),
        items: items
            .iter()
            .filter(|item| {
                (!native && awaits_reconciliation(item, &evidence(operation.as_deref(), item)))
                    || named(item.ordinal)
            })
            .map(|item| RequestedItem {
                ordinal: item.ordinal,
                state: item.state,
                paths: footprint(item),
            })
            .collect(),
        acceptance: !native && needs_acceptance(record, items),
        accepted: accepted.to_vec(),
    }
}

/// Whether `accepted` names the item `ordinal` as an obligation that only its
/// acceptance releases: an accepted uncertain restoration, or a pending item
/// of a historical native record, which never awaits a scan on its own. Such
/// an item is released only together with the settled acceptance, so a
/// partial scan never releases protection that no decision replaced.
fn accepted_only(record: &OperationRecord, accepted: &[Relinquished], ordinal: u32) -> bool {
    accepted.iter().any(|relinquished| match relinquished {
        Relinquished::Uncertain { ordinal: named, .. } => *named == ordinal,
        Relinquished::Unreconciled { ordinal: named, .. } => {
            record.origin == Origin::Native && *named == ordinal
        }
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

/// The adopted record `id` and its group operation, for the explicit
/// decisions below.
fn adopted_record(store: &Store, id: &OperationId) -> Result<OperationRecord, DurableError> {
    let refused = |why: &str| DurableError::Refused(format!("{}: {why}", id.as_str()));
    let record = store
        .operation(id)?
        .ok_or_else(|| refused("no such operation"))?;
    if record.origin != Origin::Legacy {
        return Err(refused("not an adopted legacy operation"));
    }
    Ok(record)
}

/// The record `id` for "Accept current situation": an adopted record, or a
/// historical native one.
fn acceptance_record(store: &Store, id: &OperationId) -> Result<OperationRecord, DurableError> {
    let record = store
        .operation(id)?
        .ok_or_else(|| DurableError::Refused(format!("{}: no such operation", id.as_str())))?;
    if historical_native(store.generation(), &record) {
        return Ok(record);
    }
    adopted_record(store, id)
}

/// The record `id` as an operation of `scope` awaiting reconciliation, which
/// alone a reconciliation applies to: an adopted one that needs attention or,
/// when `accepting` its current situation, a historical native one in
/// whatever unsettled phase its own generation left it. The scope is the
/// composition's current grant; the record keeps whatever generation it
/// holds.
fn reconcilable(
    store: &Store,
    scope: &Scope,
    id: &OperationId,
    accepting: bool,
) -> Result<OperationRecord, DurableError> {
    let refused = |why: &str| DurableError::Refused(format!("{}: {why}", id.as_str()));
    let record = if accepting {
        acceptance_record(store, id)?
    } else {
        adopted_record(store, id)?
    };
    if record.project_id != scope.project_id() || record.root_label != scope.root_label() {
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
    store: &Store,
    record: &OperationRecord,
    request: &ReconciliationRequest,
) -> Option<&'static str> {
    if request.generation != record.generation {
        return Some("the request names another generation than its record");
    }
    let explicit = request.acceptance || !request.accepted.is_empty();
    (record.generation != store.generation() && !explicit).then_some(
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
pub fn reconciliation_request(
    store: &Store,
    scope: &Scope,
    id: &OperationId,
    access: Access,
) -> Result<ReconciliationRequest, DurableError> {
    let record = reconcilable(store, scope, id, false)?;
    reconciliation_due(store, &record, &store.items(id)?, access)
}

/// The decision [`reconciliation_request`] makes for an adopted `record` of
/// the granted project root, whose `items` are given, from the records
/// alone. The projection offers "Rescan affected files" and "Accept current
/// files" by this same decision, so it never differs from what the request
/// then admits.
pub(super) fn reconciliation_due(
    store: &Store,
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
    if let Some(why) = generation_refusal(store, record, &request) {
        return Err(refused(why));
    }
    if !request.acceptance && request.items.is_empty() {
        return Err(refused("nothing of it awaits reconciliation by a scan"));
    }
    Ok(request)
}

/// Settles what a successful scan for `request` actually covered. The
/// request must be exactly the one the records ask for now (the operation,
/// its generation, project root, eligible items, their states and
/// footprints), so a stale or ineligible target changes nothing. An item's
/// protection is released only when every path of its footprint is in
/// `coverage` as fulfilled; anything held by another hold, indeterminate or
/// not reported keeps it, so a partial scan settles only what it covered.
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
pub fn settle_reconciled(
    store: &mut Store,
    scope: &Scope,
    request: &ReconciliationRequest,
    coverage: &[(String, Coverage)],
    project: ProjectCoverage,
) -> Result<Settlement, DurableError> {
    let id = &request.operation_id;
    let refused = |why: &str| DurableError::Refused(format!("{}: {why}", id.as_str()));
    let record = reconcilable(store, scope, id, !request.accepted.is_empty())?;
    if let Some(why) = generation_refusal(store, &record, request) {
        return Err(refused(why));
    }
    let items = store.items(id)?;
    if !request.accepted.is_empty()
        && relinquishable(store.generation(), &record, &items, true).as_deref()
            != Ok(request.accepted.as_slice())
    {
        return Err(refused(
            "the obligations to relinquish are not the ones accepted",
        ));
    }
    if request_for(&record, &items, &request.accepted) != *request {
        return Err(refused(
            "the reconciliation request is not the one its records ask for now",
        ));
    }
    let requested = |path: &String| request.items.iter().any(|item| item.paths.contains(path));
    if coverage.iter().any(|(path, _)| !requested(path)) {
        return Err(refused("the coverage names a path that was not requested"));
    }
    let covered = |path: &String| {
        coverage
            .iter()
            .any(|(covered, how)| covered == path && how.fulfils())
    };
    let excluded = |paths: &[String]| {
        coverage
            .iter()
            .any(|(path, how)| *how == Coverage::Excluded && paths.contains(path))
    };
    let (operation, _) = group_of(&record);
    let accepting = !request.accepted.is_empty()
        && request
            .items
            .iter()
            .all(|requested| requested.paths.iter().all(covered));
    let accepted_uncertain = |ordinal: u32| accepted_only(&record, &request.accepted, ordinal);
    Ok(store.write(|w| {
        let mut released = Vec::new();
        let mut current = Vec::with_capacity(items.len());
        for item in items {
            let fulfilled = request
                .items
                .iter()
                .find(|requested| requested.ordinal == item.ordinal)
                .filter(|requested| requested.paths.iter().all(covered))
                .filter(|_| accepting || !accepted_uncertain(item.ordinal));
            let item = match fulfilled {
                Some(requested) => {
                    let mut outcome = facts(&item).released();
                    outcome.detail = Some(if accepted_uncertain(item.ordinal) {
                        "accepted as it stands, its outcome unknown; its path was reconciled by scan"
                            .to_owned()
                    } else if excluded(requested.paths.as_slice()) {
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
            current.push((item, evidence));
        }
        let outcome = if !request.accepted.is_empty() {
            accepting.then_some(ACCEPTED_UNRESOLVED)
        } else if request.acceptance {
            (project == ProjectCoverage::Complete && !current.iter().any(|(item, _)| item.pending))
                .then_some(ACCEPTED)
        } else if current
            .iter()
            .any(|(item, evidence)| unresolved(item, evidence))
        {
            None
        } else if current.iter().any(|(item, evidence)| spent(item, evidence)) {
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
    })?)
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

/// What keeping the adopted operation `id` would relinquish, or why it
/// cannot be kept. Keep never stands in for a reconciliation, a restoration
/// or an acceptance: it is refused while a public path awaits the scanner's
/// reconciliation, while a movement is uncertain or possibly issued
/// (missing recovery-critical data and interrupted restorations included),
/// and for a checkpoint with no validated affected path, which only
/// "Accept current files" ([`settle_reconciled`] after a scan) settles.
pub fn keepable(store: &Store, id: &OperationId) -> Result<Vec<Relinquished>, DurableError> {
    let record = adopted_record(store, id)?;
    let items = store.items(id)?;
    relinquishable(store.generation(), &record, &items, false)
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
    if record.origin == Origin::Native {
        if !accept || !historical_native(generation, record) {
            return Err("only a native operation of another database generation is accepted");
        }
        if record.phase == Phase::Settled {
            return Err("the operation is already settled");
        }
        // Every path the item's protection holds is named, a copy's or
        // movement's source included, so the confirmation lists all of it.
        let relinquished: Vec<_> = items
            .iter()
            .filter(|item| item.pending)
            .flat_map(|item| {
                footprint(item)
                    .into_iter()
                    .map(|path| Relinquished::Unreconciled {
                        ordinal: item.ordinal,
                        path,
                    })
            })
            .collect();
        if relinquished.is_empty() {
            return Err("nothing of it is genuinely unresolved; keep it instead");
        }
        return Ok(relinquished);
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
    let mut relinquished = Vec::new();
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
            relinquished.push(Relinquished::Uncertain { ordinal, path });
            continue;
        }
        if item.pending {
            if !accept {
                return Err("protected paths await reconciliation by a scan");
            }
            if !current {
                unresolved = true;
                relinquished.push(Relinquished::Unreconciled {
                    ordinal,
                    path: path.clone(),
                });
            }
        }
        if evidence.is_none() {
            relinquished.push(Relinquished::Unauthorized { ordinal, path });
            continue;
        }
        if public {
            continue;
        }
        if let Some(stage) = &item.stage_name
            && !spent(item, &evidence)
        {
            relinquished.push(Relinquished::KeptStage {
                ordinal,
                stage: stage.clone(),
            });
        }
    }
    if accept && !unresolved {
        return Err("nothing of it is genuinely unresolved; keep it instead");
    }
    Ok(relinquished)
}

/// What "Accept current situation" of the adopted or historical native
/// operation `id` would relinquish now, or why it cannot be accepted
/// ([`relinquishable`]). An acceptance is delivered with a scan, which is
/// withheld while the project is archived.
pub fn acceptable(
    store: &Store,
    id: &OperationId,
    access: Access,
) -> Result<Vec<Relinquished>, DurableError> {
    let refused = |why: &str| DurableError::Refused(format!("{}: {why}", id.as_str()));
    let record = acceptance_record(store, id)?;
    let items = store.items(id)?;
    let accepted = relinquishable(store.generation(), &record, &items, true).map_err(refused)?;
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
/// before [`settle_reconciled`] settles it as `accepted_unresolved`, whatever
/// generation its record holds. Until then nothing is released.
pub fn accept_current_situation(
    store: &mut Store,
    scope: &Scope,
    id: &OperationId,
    accepted: &[Relinquished],
    access: Access,
) -> Result<ReconciliationRequest, DurableError> {
    let refused = |why: &str| DurableError::Refused(format!("{}: {why}", id.as_str()));
    let record = acceptance_record(store, id)?;
    if record.project_id != scope.project_id() || record.root_label != scope.root_label() {
        return Err(refused(
            "the record does not belong to the granted project root",
        ));
    }
    if acceptable(store, id, access)? != accepted {
        return Err(refused(
            "the obligations to relinquish are not the ones accepted",
        ));
    }
    let items = store.items(id)?;
    Ok(request_for(&record, &items, accepted))
}

/// Keeps the adopted operation `id` as it stands, relinquishing exactly
/// `accepted`, which must be what [`keepable`] reports now: the decision
/// names the obligations it gives up. Nothing is mutated, registered or
/// recorded as restored, and the data stays where it is.
pub fn keep(
    store: &mut Store,
    id: &OperationId,
    accepted: &[Relinquished],
) -> Result<(), DurableError> {
    if keepable(store, id)? != accepted {
        return Err(DurableError::Refused(format!(
            "{}: the obligations to relinquish are not the ones accepted",
            id.as_str()
        )));
    }
    store.write(|w| w.settle(id, Phase::Attention, KEPT))?;
    Ok(())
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

pub fn targets(store: &Store, id: &OperationId, access: Access) -> Result<Targets, DurableError> {
    let record = adopted_record(store, id)?;
    let mut targets = Targets::default();
    let (Some(operation), _) = group_of(&record) else {
        return Ok(targets);
    };
    if record.generation != store.generation()
        || record.phase != Phase::Attention
        || access.archived
    {
        return Ok(targets);
    }
    let items = store.items(id)?;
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
/// adopted operation `id` of `scope`, on explicit, confirmed direction. The
/// records must still name that copy and [`targets`] still list it, now, for
/// a current-generation operation of the scope on a project that is not
/// archived; then it is removed exactly as the pass removes a dispensable
/// copy: only once the contained lookup verifies its recorded identity and
/// size, through the single-issue checked removal, withdrawn before it is
/// issued and never issued again. A copy that is not the recorded one is
/// preserved, and a missing one is recorded as the pass records it. Nothing
/// else of the operation is touched; the next pass settles it.
pub fn dispose(
    store: &mut Store,
    scope: &Scope,
    id: &OperationId,
    target: &DisposalTarget,
    access: Access,
    decide: &mut dyn FnMut() -> Flow,
) -> Result<Vec<Condition>, DurableError> {
    let refused = |why: &str| {
        DurableError::Refused(format!("{} item {}: {why}", id.as_str(), target.ordinal))
    };
    let record = reconcilable(store, scope, id, false)?;
    if access.archived {
        return Err(refused(
            "mutations are withheld while the project is archived",
        ));
    }
    if !targets(store, id, access)?
        .dispose
        .contains(&target.ordinal)
    {
        return Err(refused("the records do not authorize its disposal now"));
    }
    let items = store.items(id)?;
    let item = items
        .iter()
        .find(|item| item.ordinal == target.ordinal)
        .ok_or_else(|| refused("no such item"))?;
    if item.path != target.path || item.stage_name.as_deref() != Some(target.stage.as_str()) {
        return Err(refused(
            "the confirmation names another copy than the records",
        ));
    }
    let (operation, _) = group_of(&record);
    let operation = operation.as_deref();
    let mut pass = Pass::new(store, scope, 0, decide, id.clone());
    match pass.staging(&record, operation) {
        Staging::Present(staging) => {
            pass.staged_copy(operation.unwrap_or_default(), &staging, item, true, true)?;
        }
        Staging::Absent => pass.copy_missing(operation, item)?,
        Staging::Withheld => {}
    }
    Ok(pass.report.conditions)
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
