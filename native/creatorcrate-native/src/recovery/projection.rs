//! The Recovery Details projection of one recorded scope: what its durable
//! recovery records say, and which explicit decisions they support, bounded
//! for one protocol message.
//!
//! **Records only.** [`project`] reads the records and nothing else: opening
//! Recovery Details never observes storage, so without a pass it claims no
//! storage availability and no physical fact beyond what the records hold
//! ([`Observation::NotObserved`]). The reports of a recovery pass just run
//! ("Check again") may be supplied; they enrich exactly the operations they
//! report with what that pass established, and nothing of that is persisted.
//!
//! **What it shows.** Unsettled operations are active recovery, in creation
//! order ([`Standing::Active`]), except that one a job owns right now, a live
//! producer or an outstanding request, is shown in progress
//! ([`OperationCondition::InProgress`]) with no decision offered: it is not
//! interrupted work. Showing that takes no ownership; a pass report distinguishes storage that did
//! not answer ([`Standing::Unavailable`]) and a genuine conflict, a
//! restoration refused such as by an occupied destination
//! ([`Standing::Conflict`]). After them come the unacknowledged resolved
//! notices, newest settlement first: settled history that the records
//! distinguish from ordinary completion (`super::acknowledgeable`), shown as
//! [`Standing::SettledAutomatically`] when the supplied pass settled it.
//! Ordinary completed operations are never shown.
//!
//! **Actions are preliminary.** Each listed action follows from the same
//! decision its execution makes ([`super::keep`],
//! [`super::retry_registration`], [`legacy::keepable`],
//! [`legacy::acceptable`], [`legacy::targets`], `legacy::reconciliation_due`,
//! `super::disposable_under` under the complete registration standing and
//! `super::withholding`, `super::restorable`), as of the records read;
//! execution re-validates the
//! records, the scope and, at its mutation boundary, storage, and may
//! legitimately refuse.
//!
//! **Bounded retrieval.** A page holds what fits `budget` bytes, estimated
//! conservatively from the exact JSON-escaped length of every string it
//! carries, so its eventual encoding fits the protocol's message limit. What
//! does not fit is never dropped: [`Page::next`] names where the next page
//! resumes, if anything remains, down to the item at which an operation was
//! split across pages. Nothing whose size grows with an operation is part of
//! an entry itself, so an entry is bounded, and its items are paged. A page
//! always holds at least one entry or item, so retrieval always progresses;
//! only that one may exceed the budget. Records that change between pages are
//! read as they are then; a refreshed first page shows everything current.
//!
//! **Encoding.** [`Page::to_json`] is the protocol form; the cost estimates
//! below bound exactly that form, so the two change together.

use std::collections::HashSet;

use serde_json::{Map, Value, json};

use crate::durable::DurableError;
use crate::persistence::records::{
    Effect, ItemRecord, ItemState, OperationId, OperationRecord, Origin, Phase, RetainedKind, UnadoptedLegacy,
};
use crate::persistence::{PersistenceError, Store};

use super::legacy::{self, Access};
use super::{
    Condition, NOTABLE, Presence, RESOLVED, Report, acknowledgeable, disposable_under, holds_entry,
    keep_refusal, restorable, returned, withholding,
};

/// A page budget whose pages are results the read service accepts
/// ([`READ_RESULT_BYTES`](crate::jobs::resources::READ_RESULT_BYTES)), so the
/// `read` reply delivers each in one 64 KiB frame. Under the schema's column
/// bounds and worst-case escaping, an
/// entry alone stays below about 19 KiB, and a continuation's summary with
/// one item, two maximal paths and its stage included, below about 58 KiB.
pub const DEFAULT_BUDGET: usize = 48 * 1024;

/// How many settled records are read per history query.
const HISTORY_BATCH: u32 = 32;
/// How many unsettled records are read per active query.
const UNSETTLED_BATCH: u32 = 32;
/// Pass diagnostics are transient, so they are shortened and capped, never
/// the records.
const MESSAGES: usize = 8;
const MESSAGE_BYTES: usize = 256;
/// Conservative allowances for what an encoding adds around the strings.
const PAGE_OVERHEAD: usize = 320;
const ENTRY_OVERHEAD: usize = 512;
const ITEM_OVERHEAD: usize = 288;
const PART_OVERHEAD: usize = 48;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Standing {
    /// Unsettled: recovery is outstanding.
    Active,
    /// Unsettled, and the supplied pass could not observe its storage.
    Unavailable,
    /// Unsettled, and the supplied pass found a restoration refused, such as
    /// by an occupied destination.
    Conflict,
    /// Settled by the supplied pass.
    SettledAutomatically,
    /// Settled history not yet acknowledged.
    Resolved,
}

/// What is known about the storage of an operation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Observation {
    /// Nothing was observed: records only.
    NotObserved,
    /// The supplied pass observed it ([`Report::observed`]).
    Answered,
    /// The supplied pass found it did not answer.
    Unavailable(String),
}

/// The recovery-copy role of an item, as its records establish it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CopyRole {
    /// A retained or staged original.
    Original,
    /// A staged output or candidate.
    Candidate,
    /// Adopted legacy tracking of a published output.
    PublicTracking,
    /// Adopted legacy evidence no verified historical authority covers.
    Unrecognized,
}

/// An operation-wide condition a pass reported.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OperationCondition {
    UnadoptedDirectory,
    RegistrationDue { round: u32 },
    RegistrationRefused { round: u32 },
    /// The round's registration failed for a database reason, not a
    /// refusal (REG-01, [`Condition::RegistrationUnresolved`]).
    RegistrationUnresolved {
        round: u32,
        failure: &'static str,
        recoverable: bool,
        uncertain: bool,
        detail: String,
    },
    PrivateDataMissing,
    Residue(String),
    Refused(String),
    /// [`Condition::DatabaseFailure`].
    DatabaseFailure {
        failure: &'static str,
        recoverable: bool,
        detail: String,
    },
    AcceptanceRequired,
    Archived,
    /// A job owns the operation now: it is live work, or a decision about it
    /// is under way, not interrupted work.
    InProgress,
}

/// An item condition a pass reported.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ItemCondition {
    Uncertain,
    Retained,
    RestorationRefused(String),
    KeptStage,
    CandidateDue,
    Unauthorized,
    /// The directory a category creation made awaits, or did not complete,
    /// its empty-only compensation after its registration was refused.
    CompensationDue,
}

/// A preliminarily eligible explicit decision. Which items a restoration or
/// a disposal concerns is on each item ([`ItemView::restorable`],
/// [`ItemView::disposable`]), so an entry stays bounded however many items
/// its operation has.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    /// A recovery pass, which also restores the restorable originals where
    /// it still may and delivers the registration rounds it finds due.
    CheckAgain,
    /// The retry of a definitively refused registration round, unchanged
    /// under its permit ([`super::retry_registration`]).
    RetryRegistration,
    Keep,
    /// "Accept current situation" ([`legacy::accept_current_situation`]).
    AcceptCurrentSituation,
    /// "Accept current files": the acceptance scan of a checkpoint with no
    /// validated affected path ([`legacy::reconciliation_request`]).
    AcceptCurrentFiles,
    /// "Rescan affected files": the scan of the items whose protection
    /// awaits the scanner's reconciliation ([`legacy::reconciliation_request`]).
    Rescan,
    /// The explicit disposal of a disposable recovery copy.
    Dispose,
    Acknowledge,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ItemView {
    pub ordinal: u32,
    pub effect: Effect,
    pub path: String,
    pub source_path: Option<String>,
    /// Its recorded stage, which an explicit legacy disposal confirms
    /// together with its path (`legacy::DisposalTarget`).
    pub stage: Option<String>,
    pub state: ItemState,
    /// Whether its paths are protected from other writers.
    pub pending: bool,
    /// Whether it records private data: a stage or a retained entry.
    pub staged: bool,
    pub role: Option<CopyRole>,
    /// Whether its data may be unique.
    pub critical: bool,
    /// Whether its protection awaits the scanner's reconciliation.
    pub awaiting_scan: bool,
    /// Whether "Check again" would attempt to restore it: never what the pass
    /// reported here could not confirm as CreatorCrate's own.
    pub restorable: bool,
    /// Whether an explicit disposal may discard it.
    pub disposable: bool,
    /// The recorded kind of a disposable retained original, which its
    /// explicit disposal names and `Retained::dispose` enforces.
    pub retained_kind: Option<RetainedKind>,
    pub conditions: Vec<ItemCondition>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub operation_id: OperationId,
    pub label: String,
    pub origin: Origin,
    pub phase: Phase,
    pub outcome: Option<String>,
    /// When an adopted legacy restriction began, as its writer recorded it.
    pub since: Option<String>,
    pub created_at: i64,
    pub updated_at: i64,
    pub other_generation: bool,
    pub standing: Standing,
    pub storage: Observation,
    pub conditions: Vec<OperationCondition>,
    pub actions: Vec<Action>,
    pub items: Vec<ItemView>,
    /// This entry continues one an earlier page began, which carried its
    /// conditions and actions.
    pub continued: bool,
    /// Every remaining item of the operation is listed here.
    pub complete: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Section {
    Active,
    History,
}

/// Where the next page resumes: the operation keyed by `key` (creation time
/// in the active section, settlement time in history) and `operation_id`,
/// from its beginning, or with `item`, continuing at that item ordinal.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Cursor {
    pub section: Section,
    pub key: i64,
    pub operation_id: OperationId,
    pub item: Option<u32>,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Page {
    /// Whether an unsettled record restricts the project's processing.
    pub processing_restricted: bool,
    /// What of the former writers' records recovery has not taken over, which
    /// are no entries here.
    pub unadopted_legacy: UnadoptedLegacy,
    pub entries: Vec<Entry>,
    pub next: Option<Cursor>,
}

/// The projection page of the recorded scope `project_id` and `root_label`
/// that resumes at `after` (the first page without one), enriched by
/// `reports` of a pass just run, if any. `live` names the operations a job
/// owns as the page is read (`crate::jobs::Engine::owned_operations`). `access` is what the composition
/// grants the project: on an archived project no physical mutation or scan
/// is offered, and "Check again" only where its pass observes without
/// mutating (adopted legacy records), while records-only decisions and
/// acknowledgement are.
pub fn project(
    store: &Store,
    project_id: Option<i64>,
    root_label: &str,
    access: Access,
    reports: &[Report],
    live: &HashSet<String>,
    after: Option<&Cursor>,
    budget: usize,
) -> Result<Page, PersistenceError> {
    let mut builder = Builder {
        store,
        access,
        reports,
        live,
        budget,
        spent: PAGE_OVERHEAD,
        page: Page {
            processing_restricted: legacy::processing_restricted(store, project_id, root_label)?,
            unadopted_legacy: store.unadopted_legacy(project_id)?,
            entries: Vec::new(),
            next: None,
        },
    };
    let history = after.filter(|cursor| cursor.section == Section::History);
    if history.is_none() {
        // From the cursor's own operation, which the page resumes inside.
        let mut from = after.map(|cursor| (cursor.key, cursor.operation_id.clone()));
        let mut including = true;
        loop {
            let batch = store.unsettled_batch(
                project_id,
                root_label,
                from.as_ref().map(|(key, id)| (*key, id)),
                including,
                UNSETTLED_BATCH,
            )?;
            including = false;
            let exhausted = batch.len() < UNSETTLED_BATCH as usize;
            for record in batch {
                let resume = after
                    .filter(|cursor| {
                        (cursor.key, cursor.operation_id.as_str())
                            == (record.created_at, record.id.as_str())
                    })
                    .and_then(|cursor| cursor.item);
                from = Some((record.created_at, record.id.clone()));
                if !builder.place(record, Section::Active, resume)? {
                    return Ok(builder.page);
                }
            }
            if exhausted {
                break;
            }
        }
    }
    let mut last = None;
    if let Some(cursor) = history {
        last = Some((cursor.key, cursor.operation_id.clone()));
        if let Some(record) = store.operation(&cursor.operation_id)?
            && record.project_id == project_id
            && record.root_label == root_label
            && record.updated_at == cursor.key
            && acknowledgeable(&record, &store.items(&record.id)?)
            && !builder.place(record, Section::History, cursor.item)?
        {
            return Ok(builder.page);
        }
    }
    loop {
        let after = last.as_ref().map(|(key, id)| (*key, id));
        let batch = store.notices(
            project_id,
            root_label,
            &NOTABLE,
            RESOLVED,
            after,
            HISTORY_BATCH,
        )?;
        let exhausted = batch.len() < HISTORY_BATCH as usize;
        for record in batch {
            last = Some((record.updated_at, record.id.clone()));
            // The query only narrows; the records decide.
            if acknowledgeable(&record, &store.items(&record.id)?)
                && !builder.place(record, Section::History, None)?
            {
                return Ok(builder.page);
            }
        }
        if exhausted {
            return Ok(builder.page);
        }
    }
}

struct Builder<'s> {
    store: &'s Store,
    access: Access,
    reports: &'s [Report],
    live: &'s HashSet<String>,
    budget: usize,
    spent: usize,
    page: Page,
}

/// What the records support for one operation, decided once per placement
/// from the decisions execution makes.
#[derive(Default)]
struct Eligibility {
    actions: Vec<Action>,
    restore: Vec<u32>,
    dispose: Vec<u32>,
}

impl Builder<'_> {
    /// Adds the operation, from its beginning or, with `resume`, continuing
    /// at that item, as far as the budget allows. Returns `false` once the
    /// page is full; `next` then says where the next one resumes. Only what
    /// a page would otherwise not progress by, a lone entry or the first
    /// item of a continuation, may exceed the budget, never both, so every
    /// page stays within the message limit even then.
    fn place(
        &mut self,
        record: OperationRecord,
        section: Section,
        resume: Option<u32>,
    ) -> Result<bool, PersistenceError> {
        let key = match section {
            Section::Active => record.created_at,
            Section::History => record.updated_at,
        };
        let items = self.store.items(&record.id)?;
        let reports = self.reports;
        let report = reports
            .iter()
            .find(|report| report.operation_id == record.id);
        let continued = resume.is_some();
        // Live work is offered no decision; executing one would find the
        // operation owned and refuse anyway.
        let live = section == Section::Active && self.live.contains(record.id.as_str());
        let eligibility = if live {
            Eligibility::default()
        } else {
            self.eligibility(&record, &items, section)?
        };
        let mut entry = self.entry(&record, section, report, continued, &eligibility);
        if live && !continued && !entry.conditions.contains(&OperationCondition::InProgress) {
            entry.conditions.insert(0, OperationCondition::InProgress);
        }
        let next = |item: Option<u32>| Cursor {
            section,
            key,
            operation_id: record.id.clone(),
            item,
        };
        let empty = self.page.entries.is_empty();
        let header = entry_cost(&entry);
        if !empty && self.spent + header > self.budget {
            self.page.next = Some(next(resume));
            return Ok(false);
        }
        self.spent += header;
        let mut alone = empty && continued;
        let from = resume.unwrap_or(0);
        for item in items.iter().filter(|item| item.ordinal >= from) {
            let view = self.item(&record, item, report, &eligibility);
            let cost = item_cost(&view);
            if !alone && self.spent + cost > self.budget {
                self.page.next = Some(next(Some(item.ordinal)));
                entry.complete = false;
                self.page.entries.push(entry);
                return Ok(false);
            }
            alone = false;
            self.spent += cost;
            entry.items.push(view);
        }
        self.page.entries.push(entry);
        Ok(true)
    }

    fn entry(
        &self,
        record: &OperationRecord,
        section: Section,
        report: Option<&Report>,
        continued: bool,
        eligibility: &Eligibility,
    ) -> Entry {
        let conditions = report.map_or(&[][..], |report| &report.conditions[..]);
        let unavailable = conditions.iter().find_map(|condition| match condition {
            Condition::Unavailable(error)
            | Condition::OtherGeneration(Presence::Unobservable(error)) => Some(bounded(error)),
            _ => None,
        });
        let storage = match (report, unavailable) {
            (Some(_), Some(error)) => Observation::Unavailable(error),
            (Some(report), None) if report.observed => Observation::Answered,
            // A pass that concluded from the records alone, such as for a
            // checkpoint awaiting acceptance, claims nothing about storage.
            _ => Observation::NotObserved,
        };
        let standing = match section {
            Section::History if report.is_some_and(|report| report.phase == Phase::Settled) => {
                Standing::SettledAutomatically
            }
            Section::History => Standing::Resolved,
            Section::Active if matches!(storage, Observation::Unavailable(_)) => {
                Standing::Unavailable
            }
            Section::Active
                if conditions
                    .iter()
                    .any(|condition| matches!(condition, Condition::RestorationRefused { .. })) =>
            {
                Standing::Conflict
            }
            Section::Active => Standing::Active,
        };
        let (conditions, actions) = if continued {
            (Vec::new(), Vec::new())
        } else {
            (
                operation_conditions(conditions),
                eligibility.actions.clone(),
            )
        };
        Entry {
            operation_id: record.id.clone(),
            label: record.label.clone(),
            origin: record.origin,
            phase: record.phase,
            outcome: record.outcome.clone(),
            since: match record.origin {
                Origin::Legacy => legacy::since(record),
                Origin::Native => None,
            },
            created_at: record.created_at,
            updated_at: record.updated_at,
            other_generation: record.generation != self.store.generation(),
            standing,
            storage,
            conditions,
            actions,
            items: Vec::new(),
            continued,
            complete: true,
        }
    }

    fn item(
        &self,
        record: &OperationRecord,
        item: &ItemRecord,
        report: Option<&Report>,
        eligibility: &Eligibility,
    ) -> ItemView {
        let (role, critical, awaiting_scan) = match record.origin {
            Origin::Legacy => {
                let (role, critical, awaiting) = legacy::describe(record, item);
                (Some(role), critical, awaiting)
            }
            Origin::Native if holds_entry(item) => (Some(CopyRole::Original), true, false),
            Origin::Native if item.stage_name.is_some() => {
                (Some(CopyRole::Candidate), false, false)
            }
            Origin::Native => (None, false, false),
        };
        let conditions = report
            .map(|report| item_conditions(&report.conditions, item.ordinal))
            .unwrap_or_default();
        let disposable = eligibility.dispose.contains(&item.ordinal);
        ItemView {
            ordinal: item.ordinal,
            effect: item.effect,
            path: item.path.clone(),
            source_path: item.source_path.clone(),
            stage: item.stage_name.clone(),
            state: item.state,
            pending: item.pending,
            staged: item.stage_name.is_some() || item.retained_slot.is_some(),
            role,
            critical,
            awaiting_scan,
            // What the last pass could not confirm as its own it does not put
            // back either, although the records alone would have it do so.
            restorable: eligibility.restore.contains(&item.ordinal)
                && !conditions.contains(&ItemCondition::Unauthorized),
            disposable,
            retained_kind: item.retained_kind.filter(|_| disposable),
            conditions,
        }
    }

    /// The explicit decisions the records support now, each from the
    /// decision its execution makes.
    fn eligibility(
        &self,
        record: &OperationRecord,
        items: &[ItemRecord],
        section: Section,
    ) -> Result<Eligibility, PersistenceError> {
        if section == Section::History {
            return Ok(Eligibility {
                actions: vec![Action::Acknowledge],
                ..Eligibility::default()
            });
        }
        let store = self.store;
        let archived = self.access.archived;
        let mutable = record.generation == store.generation() && !archived;
        // The native pass restores, disposes of and removes whatever its
        // records authorize and has no archived mode; only the legacy pass
        // observes an archived project without mutating it or requesting a
        // scan.
        let mut eligibility = Eligibility {
            actions: (!archived || record.origin == Origin::Legacy)
                .then_some(Action::CheckAgain)
                .into_iter()
                .collect(),
            ..Eligibility::default()
        };
        match record.origin {
            Origin::Native => {
                // The complete registration standing, as the actions decide:
                // evidence contradicting it anywhere offers no retry,
                // restoration or disposal.
                let standings = store.standings(&record.id)?;
                // Malformed category evidence offers no retry, restoration or
                // disposal: nothing acts on it (RC-02 Finding 3). A category
                // deletion offers, from the records alone, only what its
                // binding (L2-D2) still authorizes: a versioned one whose
                // original directory or ownership the catalogue no longer
                // holds offers no restoration and no disposal, and a
                // historical one, which recorded no binding, never a
                // restoration (its committed disposal acts in its own
                // private directory). The contained marker is the executed
                // action's to verify.
                use crate::persistence::category::Identified;
                let (malformed, restorable_binding, disposable_binding) = match store.identified(&record.id)? {
                    Some(Identified::Malformed(_)) => (true, false, false),
                    Some(Identified::Category(binding)) => match store.original_bound(&binding)? {
                        Some(bound) => (false, bound, bound),
                        None => (false, false, true),
                    },
                    // A category creation retains nothing to restore or
                    // dispose of: its settlement registers or compensates it.
                    Some(Identified::Creation(_)) => (false, false, false),
                    Some(Identified::Generic) | None => (false, true, true),
                };
                if mutable && !malformed && withholding(&standings).is_none() {
                    let committed = |round: u32| standings.committed(round);
                    // Outside `registering`, an unconfirmed round is one that
                    // was definitively refused, and only it is retried; a
                    // removal round is closed and its entries restored
                    // instead, never retried.
                    let round = record.registration_round;
                    let reversed = record.registration_closed().then_some(round);
                    if record.phase == Phase::Attention
                        && round > 0
                        && !committed(round)
                        && reversed.is_none()
                        && !store.removal_round(&record.id, round)?
                    {
                        eligibility.actions.push(Action::RetryRegistration);
                    }
                    for (index, item) in items.iter().enumerate() {
                        if restorable_binding && (restorable(items, index) || returned(item, reversed)) {
                            eligibility.restore.push(item.ordinal);
                        }
                        if disposable_binding && disposable_under(item, &committed) {
                            eligibility.dispose.push(item.ordinal);
                        }
                    }
                }
                if keep_refusal(store, record, items)?.is_none() {
                    eligibility.actions.push(Action::Keep);
                }
                // Only a historical record's pending paths are accepted.
                if eligible(legacy::acceptable(store, &record.id, self.access))?.is_some() {
                    eligibility.actions.push(Action::AcceptCurrentSituation);
                }
            }
            Origin::Legacy => {
                let id = &record.id;
                let targets =
                    eligible(legacy::targets(store, id, self.access))?.unwrap_or_default();
                eligibility.restore = targets.restore;
                eligibility.dispose = targets.dispose;
                if eligible(legacy::keepable(store, id))?.is_some() {
                    eligibility.actions.push(Action::Keep);
                }
                if eligible(legacy::acceptable(store, id, self.access))?.is_some() {
                    eligibility.actions.push(Action::AcceptCurrentSituation);
                }
                if let Some(request) = eligible(legacy::reconciliation_due(
                    store.generation(),
                    record,
                    items,
                    self.access,
                ))? {
                    eligibility.actions.push(if request.acceptance {
                        Action::AcceptCurrentFiles
                    } else {
                        Action::Rescan
                    });
                }
            }
        }
        if !eligibility.dispose.is_empty() {
            eligibility.actions.push(Action::Dispose);
        }
        Ok(eligibility)
    }
}

/// An eligibility decision: its value, `None` when it refuses, and an error
/// only when the records could not be read.
fn eligible<T>(decision: Result<T, DurableError>) -> Result<Option<T>, PersistenceError> {
    match decision {
        Ok(value) => Ok(Some(value)),
        Err(DurableError::Persistence(error)) => Err(error),
        Err(DurableError::Refused(_) | DurableError::Filesystem(_)) => Ok(None),
    }
}

/// The operation-wide conditions of a report. Unavailable storage is its
/// observation, a due reconciliation is each item's `awaiting_scan`, and a
/// registration request is presented without its permit.
fn operation_conditions(conditions: &[Condition]) -> Vec<OperationCondition> {
    let mut shown = Vec::new();
    let mut messages = 0;
    for condition in conditions {
        let condition = match condition {
            Condition::UnadoptedDirectory => OperationCondition::UnadoptedDirectory,
            Condition::RegistrationDue(request) => OperationCondition::RegistrationDue {
                round: request.round,
            },
            Condition::RegistrationRefused { round } => {
                OperationCondition::RegistrationRefused { round: *round }
            }
            Condition::RegistrationUnresolved {
                round,
                failure,
                recoverable,
                uncertain,
                detail,
            } => OperationCondition::RegistrationUnresolved {
                round: *round,
                failure,
                recoverable: *recoverable,
                uncertain: *uncertain,
                detail: bounded(detail),
            },
            Condition::PrivateDataMissing | Condition::OtherGeneration(Presence::Absent) => {
                OperationCondition::PrivateDataMissing
            }
            Condition::Residue(message) | Condition::Refused(message) => {
                messages += 1;
                if messages > MESSAGES {
                    continue;
                }
                match condition {
                    Condition::Residue(_) => OperationCondition::Residue(bounded(message)),
                    _ => OperationCondition::Refused(bounded(message)),
                }
            }
            Condition::AcceptanceRequired => OperationCondition::AcceptanceRequired,
            Condition::Archived => OperationCondition::Archived,
            Condition::InProgress { .. } => OperationCondition::InProgress,
            Condition::DatabaseFailure {
                failure,
                recoverable,
                detail,
            } => OperationCondition::DatabaseFailure {
                failure,
                recoverable: *recoverable,
                detail: bounded(detail),
            },
            Condition::Unavailable(_)
            | Condition::OtherGeneration(Presence::Present | Presence::Unobservable(_))
            | Condition::ReconciliationDue(_)
            | Condition::Uncertain { .. }
            | Condition::Retained { .. }
            | Condition::RestorationRefused { .. }
            | Condition::KeptStage { .. }
            | Condition::CompensationDue { .. }
            | Condition::CandidateDue { .. }
            | Condition::Unauthorized { .. }
            | Condition::Deferred { .. } => continue,
        };
        if !shown.contains(&condition) {
            shown.push(condition);
        }
    }
    shown
}

/// The conditions a report holds for the item `ordinal`.
fn item_conditions(conditions: &[Condition], ordinal: u32) -> Vec<ItemCondition> {
    conditions
        .iter()
        .filter_map(|condition| match condition {
            Condition::Uncertain { ordinal: of, .. } if *of == ordinal => {
                Some(ItemCondition::Uncertain)
            }
            Condition::Retained { ordinal: of, .. } if *of == ordinal => {
                Some(ItemCondition::Retained)
            }
            Condition::RestorationRefused {
                ordinal: of, error, ..
            } if *of == ordinal => Some(ItemCondition::RestorationRefused(bounded(error))),
            Condition::KeptStage { ordinal: of, .. } if *of == ordinal => {
                Some(ItemCondition::KeptStage)
            }
            Condition::CompensationDue { ordinal: of, .. } if *of == ordinal => {
                Some(ItemCondition::CompensationDue)
            }
            Condition::CandidateDue { ordinal: of, .. } if *of == ordinal => {
                Some(ItemCondition::CandidateDue)
            }
            Condition::Unauthorized { ordinal: of, .. } if *of == ordinal => {
                Some(ItemCondition::Unauthorized)
            }
            _ => None,
        })
        .collect()
}

impl Page {
    /// The protocol form of the page, which the page's budget bounds.
    pub fn to_json(&self) -> Value {
        json!({
            "processing_restricted": self.processing_restricted,
            "unadopted_legacy": {
                "groups": self.unadopted_legacy.groups,
                "files": self.unadopted_legacy.files,
                "gated": self.unadopted_legacy.gated,
            },
            "entries": self.entries.iter().map(Entry::to_json).collect::<Vec<_>>(),
            "next": self.next.as_ref().map(Cursor::to_json),
        })
    }
}

impl Cursor {
    pub fn to_json(&self) -> Value {
        json!({
            "section": match self.section {
                Section::Active => "active",
                Section::History => "history",
            },
            "key": self.key,
            "operation_id": self.operation_id.as_str(),
            "item": self.item,
        })
    }

    /// A cursor as [`Cursor::to_json`] wrote it. It only says where to
    /// resume: the records decide what the next page holds.
    pub fn parse(value: &Value) -> Option<Cursor> {
        let cursor: &Map<String, Value> = value.as_object()?;
        let section = match cursor.get("section")?.as_str()? {
            "active" => Section::Active,
            "history" => Section::History,
            _ => return None,
        };
        let item = match cursor.get("item")? {
            Value::Null => None,
            item => Some(u32::try_from(item.as_u64()?).ok()?),
        };
        Some(Cursor {
            section,
            key: cursor.get("key")?.as_i64()?,
            operation_id: OperationId::parse(cursor.get("operation_id")?.as_str()?)?,
            item,
        })
    }
}

impl Entry {
    fn to_json(&self) -> Value {
        let storage = match &self.storage {
            Observation::NotObserved => json!({ "state": "not_observed" }),
            Observation::Answered => json!({ "state": "answered" }),
            Observation::Unavailable(error) => json!({ "state": "unavailable", "error": error }),
        };
        json!({
            "operation_id": self.operation_id.as_str(),
            "label": self.label,
            "origin": self.origin.as_str(),
            "phase": self.phase.as_str(),
            "outcome": self.outcome,
            "since": self.since,
            "created_at": self.created_at,
            "updated_at": self.updated_at,
            "other_generation": self.other_generation,
            "standing": match self.standing {
                Standing::Active => "active",
                Standing::Unavailable => "unavailable",
                Standing::Conflict => "conflict",
                Standing::SettledAutomatically => "settled_automatically",
                Standing::Resolved => "resolved",
            },
            "storage": storage,
            "conditions": self.conditions.iter().map(|condition| match condition {
                OperationCondition::UnadoptedDirectory => json!("unadopted_directory"),
                OperationCondition::RegistrationDue { round } => json!(["registration_due", round]),
                OperationCondition::RegistrationRefused { round } => {
                    json!(["registration_refused", round])
                }
                OperationCondition::RegistrationUnresolved {
                    round,
                    failure,
                    recoverable,
                    uncertain,
                    detail,
                } => json!(["registration_unresolved", round, failure, recoverable, uncertain, detail]),
                OperationCondition::PrivateDataMissing => json!("private_data_missing"),
                OperationCondition::Residue(message) => json!(["residue", message]),
                OperationCondition::Refused(message) => json!(["refused", message]),
                OperationCondition::DatabaseFailure {
                    failure,
                    recoverable,
                    detail,
                } => json!(["database_failure", failure, recoverable, detail]),
                OperationCondition::AcceptanceRequired => json!("acceptance_required"),
                OperationCondition::Archived => json!("archived"),
                OperationCondition::InProgress => json!("in_progress"),
            }).collect::<Vec<_>>(),
            "actions": self.actions.iter().map(|action| match action {
                Action::CheckAgain => "check_again",
                Action::RetryRegistration => "retry_registration",
                Action::Keep => "keep",
                Action::AcceptCurrentSituation => "accept_current_situation",
                Action::AcceptCurrentFiles => "accept_current_files",
                Action::Rescan => "rescan",
                Action::Dispose => "dispose",
                Action::Acknowledge => "acknowledge",
            }).collect::<Vec<_>>(),
            "items": self.items.iter().map(ItemView::to_json).collect::<Vec<_>>(),
            "continued": self.continued,
            "complete": self.complete,
        })
    }
}

impl ItemView {
    fn to_json(&self) -> Value {
        json!({
            "ordinal": self.ordinal,
            "effect": self.effect.as_str(),
            "path": self.path,
            "source_path": self.source_path,
            "stage": self.stage,
            "state": self.state.as_str(),
            "pending": self.pending,
            "staged": self.staged,
            "role": self.role.map(|role| match role {
                CopyRole::Original => "original",
                CopyRole::Candidate => "candidate",
                CopyRole::PublicTracking => "public_tracking",
                CopyRole::Unrecognized => "unrecognized",
            }),
            "critical": self.critical,
            "awaiting_scan": self.awaiting_scan,
            "restorable": self.restorable,
            "disposable": self.disposable,
            "retained_kind": self.retained_kind.map(RetainedKind::as_str),
            "conditions": self.conditions.iter().map(|condition| match condition {
                ItemCondition::Uncertain => json!("uncertain"),
                ItemCondition::Retained => json!("retained"),
                ItemCondition::RestorationRefused(error) => json!(["restoration_refused", error]),
                ItemCondition::KeptStage => json!("kept_stage"),
                ItemCondition::CandidateDue => json!("candidate_due"),
                ItemCondition::Unauthorized => json!("unauthorized"),
                ItemCondition::CompensationDue => json!("compensation_due"),
            }).collect::<Vec<_>>(),
        })
    }
}

/// A diagnostic shortened at a character boundary.
fn bounded(message: &str) -> String {
    if message.len() <= MESSAGE_BYTES {
        return message.to_owned();
    }
    let mut end = MESSAGE_BYTES - 3;
    while !message.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}...", &message[..end])
}

/// The exact length of `text` as a JSON string.
fn text(text: &str) -> usize {
    serde_json::to_string(text).map_or(text.len() * 6 + 2, |escaped| escaped.len())
}

fn optional(value: Option<&str>) -> usize {
    value.map_or(0, text)
}

fn entry_cost(entry: &Entry) -> usize {
    let storage = match &entry.storage {
        Observation::Unavailable(error) => text(error),
        _ => 0,
    };
    let conditions: usize = entry
        .conditions
        .iter()
        .map(|condition| {
            PART_OVERHEAD
                + match condition {
                    OperationCondition::Residue(message) | OperationCondition::Refused(message) => {
                        text(message)
                    }
                    _ => 0,
                }
        })
        .sum();
    let actions = PART_OVERHEAD * entry.actions.len();
    ENTRY_OVERHEAD
        + text(&entry.label)
        + optional(entry.outcome.as_deref())
        + optional(entry.since.as_deref())
        + storage
        + conditions
        + actions
}

fn item_cost(item: &ItemView) -> usize {
    let conditions: usize = item
        .conditions
        .iter()
        .map(|condition| {
            PART_OVERHEAD
                + match condition {
                    ItemCondition::RestorationRefused(error) => text(error),
                    _ => 0,
                }
        })
        .sum();
    ITEM_OVERHEAD
        + text(&item.path)
        + optional(item.source_path.as_deref())
        + optional(item.stage.as_deref())
        + conditions
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A string of `chars` characters that JSON escapes as `\u0001` each.
    fn escaped(chars: usize) -> String {
        "\u{1}".repeat(chars)
    }

    fn entry(conditions: Vec<OperationCondition>) -> Entry {
        Entry {
            operation_id: OperationId::parse(&"f".repeat(32)).unwrap(),
            label: escaped(200),
            origin: Origin::Legacy,
            phase: Phase::Registering,
            outcome: Some(escaped(64)),
            since: Some(escaped(64)),
            created_at: i64::MIN,
            updated_at: i64::MIN,
            other_generation: false,
            standing: Standing::SettledAutomatically,
            storage: Observation::Unavailable(bounded(&escaped(MESSAGE_BYTES))),
            conditions,
            actions: vec![
                Action::CheckAgain,
                Action::RetryRegistration,
                Action::Keep,
                Action::AcceptCurrentSituation,
                Action::AcceptCurrentFiles,
                Action::Rescan,
                Action::Dispose,
                Action::Acknowledge,
            ],
            items: Vec::new(),
            continued: false,
            complete: false,
        }
    }

    fn item(path: usize) -> ItemView {
        ItemView {
            ordinal: u32::MAX,
            effect: Effect::Replace,
            path: escaped(path),
            source_path: Some(escaped(path)),
            stage: Some(escaped(255)),
            state: ItemState::NotApplied,
            pending: false,
            staged: false,
            role: Some(CopyRole::PublicTracking),
            critical: false,
            awaiting_scan: false,
            restorable: false,
            disposable: false,
            retained_kind: Some(RetainedKind::Directory),
            conditions: vec![
                ItemCondition::Uncertain,
                ItemCondition::Retained,
                ItemCondition::RestorationRefused(bounded(&escaped(MESSAGE_BYTES))),
                ItemCondition::KeptStage,
                ItemCondition::CandidateDue,
                ItemCondition::Unauthorized,
                ItemCondition::CompensationDue,
            ],
        }
    }

    fn encoded(value: &Value) -> usize {
        serde_json::to_vec(value).unwrap().len()
    }

    #[test]
    fn the_encoding_stays_within_the_estimates_that_bound_a_page() {
        let message = bounded(&escaped(MESSAGE_BYTES));
        let mut conditions = vec![
            OperationCondition::UnadoptedDirectory,
            OperationCondition::RegistrationDue { round: u32::MAX },
            OperationCondition::RegistrationRefused { round: u32::MAX },
            OperationCondition::PrivateDataMissing,
            OperationCondition::AcceptanceRequired,
            OperationCondition::Archived,
        ];
        for n in 0..MESSAGES {
            conditions.push(if n % 2 == 0 {
                OperationCondition::Residue(message.clone())
            } else {
                OperationCondition::Refused(message.clone())
            });
        }
        let header = entry(conditions);
        // The separator a list adds counts against the element.
        assert!(encoded(&header.to_json()) + 1 <= entry_cost(&header));
        for path in [0, 1, 4096] {
            let item = item(path);
            assert!(encoded(&item.to_json()) + 1 <= item_cost(&item), "{path}");
        }
        assert_eq!(item(0).to_json()["retained_kind"], "directory");
        assert!(
            header.to_json()["actions"]
                .as_array()
                .unwrap()
                .contains(&json!("rescan"))
        );

        // The worst page that may exceed its budget, a continuation holding
        // one item with two maximal paths, is still a result the read
        // service accepts, which its `read` reply then delivers in one
        // frame.
        let mut continued = entry(Vec::new());
        continued.actions.clear();
        continued.continued = true;
        continued.items.push(item(4096));
        let page = Page {
            processing_restricted: false,
            unadopted_legacy: UnadoptedLegacy { groups: u64::MAX, files: u64::MAX, gated: false },
            entries: vec![continued],
            next: Some(Cursor {
                section: Section::History,
                key: i64::MIN,
                operation_id: OperationId::parse(&"f".repeat(32)).unwrap(),
                item: Some(u32::MAX),
            }),
        };
        let result = json!({ "type": "recovery_view", "page": page.to_json() });
        let estimate =
            PAGE_OVERHEAD + entry_cost(&page.entries[0]) + item_cost(&page.entries[0].items[0]);
        assert!(encoded(&result) <= estimate, "{} > {estimate}", encoded(&result));
        // What a page carries around its entries stays within its own allowance.
        let around = json!({ "type": "recovery_view", "page": Page { entries: Vec::new(), ..page }.to_json() });
        assert!(encoded(&around) <= PAGE_OVERHEAD, "{}", encoded(&around));
        assert!(
            estimate as u64 <= crate::jobs::resources::READ_RESULT_BYTES,
            "{estimate}"
        );
    }

    #[test]
    fn a_cursor_survives_its_protocol_form_and_nothing_else_is_one() {
        let cursor = Cursor {
            section: Section::Active,
            key: 1_700_000_000_000,
            operation_id: OperationId::parse(&"a".repeat(32)).unwrap(),
            item: Some(3),
        };
        assert_eq!(Cursor::parse(&cursor.to_json()), Some(cursor.clone()));
        let none = Cursor {
            item: None,
            ..cursor
        };
        assert_eq!(Cursor::parse(&none.to_json()), Some(none));
        for invalid in [
            json!(null),
            json!({ "section": "other", "key": 1, "operation_id": "a".repeat(32), "item": null }),
            json!({ "section": "active", "key": "1", "operation_id": "a".repeat(32), "item": null }),
            json!({ "section": "active", "key": 1, "operation_id": "../x", "item": null }),
            json!({ "section": "active", "key": 1, "operation_id": "a".repeat(32), "item": -1 }),
            json!({ "section": "active", "key": 1, "operation_id": "a".repeat(32) }),
        ] {
            assert_eq!(Cursor::parse(&invalid), None, "{invalid}");
        }
    }
}
