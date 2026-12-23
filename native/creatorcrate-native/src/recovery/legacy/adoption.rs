//! The controlled adoption of the legacy records: which of them may be taken
//! over, when, and how much of it one transaction does. What a record becomes
//! is the parent module's classification, which [`super::transfer`] shares.
//!
//! **When.** Records are taken only from writers proven to have finished:
//!
//! - at startup ([`adopt_quiescent`]), after this process owns the
//!   installation and has refused every other holder of its database, and
//!   before it launches the web application, no outgoing writer exists;
//! - the private stage of a Restore ([`adopt_staged`]) is a copy no writer
//!   ever had open. Its records are adopted in the transaction that prepares
//!   it, before its generation is rotated, so they keep the generation they
//!   were written in and are history in the restored database;
//! - while the web application runs ([`Handing`]), its composition names the
//!   one writer that finished, by the `hold` of the gate row that writer held.
//!   That claim is not taken on trust: each transaction reads the project's
//!   gate row again, and adopts only where the row is gone, restricts without
//!   a writer or is still that very writer's ([`Lease`]). The row of any other
//!   writer, one that began since included, leaves every record of the project
//!   where it is. Age is never evidence that a writer finished.
//!
//! **How much.** Records are read one at a time, never as a cohort, and each
//! is measured before it is read and left if it is longer than an adopted
//! record may be, so the working set is [`WORKING_BYTES`] however many there
//! are. A pass commits its work in shares of about [`SHARE_ROWS`] rows, so the
//! write owner serves other requests between them; the stage of a Restore,
//! which nothing else uses, is one transaction. A group is adopted whole, with
//! all its evidence, and its gate only by the transaction that leaves no group
//! of its project behind, so at every commit each record has exactly one owner
//! and every path a legacy record protected is protected by the one or the
//! other. An interruption between shares leaves the rest under legacy
//! ownership, for the next completed writer of the project or the next
//! startup.
//!
//! **What stays.** A record that could not be kept whole, or whose meaning or
//! generation is not established ([`Unadoptable`]), is left exactly as it is,
//! alone: it holds back its project's gate, never another record. The web
//! application reports how many records stayed; it offers no action on them.
//!
//! **Where.** Nothing here runs unless the composition's [`LegacyAdoption`] is
//! `Active`, as the deployment's (`--serve`) is. An adopted record leaves the
//! legacy tables, so only a composition whose client presents native records
//! may adopt.

use std::sync::Arc;

use crate::jobs::{
    Class, Completion, Continuation, Decision, Declared, Disposition, Execution, Identity, Need, Next, Refusal,
    Resource, Wait, WriteClass, WriteOutcome,
};
use crate::persistence::legacy::{Belongs, Lease, LegacyGate, LegacyGroup, Sources, Unadoptable};
use crate::persistence::records::Write;
use crate::persistence::{PersistenceError, Store};

use super::super::decision::unsettled;
use super::super::job::{Composition, Outcome};
use super::{plan_gate, plan_group, plan_item};

/// Whether a composition takes over legacy recovery records.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LegacyAdoption {
    /// The legacy records stay in the outgoing writers' tables, untouched.
    #[default]
    Dormant,
    /// They are adopted where their writers are proven to have finished. For
    /// a composition that presents adopted records.
    Active,
}

/// The rows, groups, evidence and gates together, after which a share of a
/// pass commits.
pub const SHARE_ROWS: u32 = 256;

/// What the adoption holds in this process at most, beside what SQLite loads
/// for one record: the record read, the native record planned from it and its
/// metadata while it is composed. Measured with every value at its bound by
/// `an_adoption_stays_within_its_working_set`.
pub const WORKING_BYTES: u64 = 64 << 10;

/// Which records a pass may take.
#[derive(Clone, Copy, Debug)]
pub enum Cohort<'a> {
    /// Every record of a database no outgoing writer has.
    Quiescent,
    /// Every record of a Restore's private stage, with the live database
    /// attached to its connection as `live`.
    Staged,
    /// The records of `project`, whose writer with `hold` reported that it
    /// finished.
    Completed { project: i64, hold: &'a str },
}

impl Cohort<'_> {
    fn project(&self) -> Option<i64> {
        match self {
            Cohort::Completed { project, .. } => Some(*project),
            _ => None,
        }
    }
}

/// How far a pass has come: groups first, then gates, each in row order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Position {
    Groups { after: i64 },
    Gates { after: i64 },
}

impl Position {
    pub const START: Position = Position::Groups { after: 0 };
}

/// What a pass did. Counts alone, so it never grows with the records.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Adoption {
    /// Groups adopted, each as one operation.
    pub groups: u32,
    /// Gates adopted as settled history.
    pub gates: u32,
    /// Gates retired without a record of their own (`Transfer::subsumed_gates`).
    pub subsumed: u32,
    /// Of the adopted records, those of an earlier database generation.
    pub historical: u32,
    /// Records left under legacy ownership.
    pub left: u32,
    /// Why the first of those that could not be adopted was left.
    pub why: Option<Unadoptable>,
}

impl Adoption {
    fn leave(&mut self, why: Unadoptable) {
        self.left = self.left.saturating_add(1);
        self.why.get_or_insert(why);
    }

    fn add(&mut self, other: Adoption) {
        self.groups = self.groups.saturating_add(other.groups);
        self.gates = self.gates.saturating_add(other.gates);
        self.subsumed = self.subsumed.saturating_add(other.subsumed);
        self.historical = self.historical.saturating_add(other.historical);
        self.left = self.left.saturating_add(other.left);
        self.why = self.why.or(other.why);
    }

    /// Whether there was any legacy record at all.
    pub fn found(&self) -> bool {
        *self != Adoption::default()
    }
}

impl std::fmt::Display for Adoption {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{} groups and {} gates adopted ({} of an earlier generation), {} gates carried by their groups, {} records left under legacy ownership",
            self.groups, self.gates, self.historical, self.subsumed, self.left
        )?;
        match self.why {
            Some(why) => write!(f, " (first: {})", why.name()),
            None => Ok(()),
        }
    }
}

/// What one transaction's share of a pass did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Share {
    /// `next`: where the pass goes on, unless it is complete.
    Adopted { adoption: Adoption, next: Option<Position> },
    /// The project's gate row does not show that its writer finished, so
    /// nothing was taken.
    WriterActive,
}

/// Adopts from `at` on, in the caller's transaction, until about `rows` rows
/// were taken over or nothing is left to look at.
pub fn adopt_share(
    w: &Write<'_>,
    root_label: &str,
    cohort: Cohort<'_>,
    at: Position,
    rows: u32,
) -> Result<Share, PersistenceError> {
    if let Cohort::Completed { project, hold } = cohort {
        match w.writer_lease(project)? {
            Lease::Free | Lease::Unheld => {}
            Lease::Held(holder) if holder == hold => {}
            Lease::Held(_) | Lease::Unreadable => return Ok(Share::WriterActive),
        }
    }
    let staged = matches!(cohort, Cohort::Staged);
    let sources = match w.sources()? {
        // Whatever an earlier Restore of the Backup's database left
        // unrecorded, all of it is older than the generation this one gives
        // the stage.
        Sources::Unrecorded { .. } if staged => Sources::Recorded(Vec::new()),
        sources => sources,
    };
    let mut adoption = Adoption::default();
    let mut taken = 0u32;
    let mut at = at;
    loop {
        w.check_interrupted()?;
        if taken >= rows {
            return Ok(Share::Adopted { adoption, next: Some(at) });
        }
        at = match at {
            Position::Groups { after } => match w.next_group(cohort.project(), after)? {
                None => Position::Gates { after: 0 },
                Some((row, group)) => {
                    let adopted = match group.and_then(|group| {
                        let generation = earlier(&sources, Some(&group.created_at))?;
                        Ok((group, generation))
                    }) {
                        Ok((group, generation)) => adopt_group(w, root_label, &group, generation, staged)?,
                        Err(why) => Err(why),
                    };
                    match adopted {
                        Ok(Adopted { evidence, historical }) => {
                            adoption.groups = adoption.groups.saturating_add(1);
                            adoption.historical = adoption.historical.saturating_add(u32::from(historical));
                            taken = taken.saturating_add(evidence);
                        }
                        Err(why) => adoption.leave(why),
                    }
                    taken = taken.saturating_add(1);
                    Position::Groups { after: row }
                }
            },
            Position::Gates { after } => {
                let gate = match cohort.project() {
                    Some(_) if after > 0 => None,
                    Some(project) => w.project_gate(project)?,
                    None => w.next_gate(after)?,
                };
                let Some((row, gate)) = gate else {
                    return Ok(Share::Adopted { adoption, next: None });
                };
                match gate {
                    Ok(gate) => adopt_gate(w, root_label, &gate, &sources, &mut adoption)?,
                    Err(why) => adoption.leave(why),
                }
                taken = taken.saturating_add(1);
                Position::Gates { after: row }
            }
        };
    }
}

/// The earlier generation a record written at `at` belongs to, or `None` for
/// the database's own.
fn earlier<'s>(sources: &'s Sources, at: Option<&str>) -> Result<Option<&'s str>, Unadoptable> {
    match sources.of(at) {
        Belongs::Current => Ok(None),
        Belongs::Earlier(generation) => Ok(Some(generation)),
        Belongs::Unknown => Err(Unadoptable::Unattributed),
    }
}

struct Adopted {
    evidence: u32,
    historical: bool,
}

/// Adopts `group` with every one of its evidence rows, or none of it: its
/// evidence is read through once to establish that all of it can be kept
/// whole, before anything is written.
fn adopt_group(
    w: &Write<'_>,
    root_label: &str,
    group: &LegacyGroup,
    generation: Option<&str>,
    staged: bool,
) -> Result<Result<Adopted, Unadoptable>, PersistenceError> {
    let mut evidence = 0u32;
    let mut after = 0;
    while let Some((row, found)) = w.next_evidence(group, after)? {
        w.check_interrupted()?;
        after = row;
        match found {
            Ok(found) if plan_item(group, evidence, &found).is_ok() => evidence += 1,
            Ok(_) => return Ok(Err(Unadoptable::OverBound)),
            Err(why) => return Ok(Err(why)),
        }
    }
    let planned = plan_group(group, evidence > 0);
    if planned.history.to_json().is_err() {
        return Ok(Err(Unadoptable::OverBound));
    }
    let id = match &planned.derived {
        None => w.random_operation_id()?,
        Some(id) => match w.names_operation(id, staged)? {
            (true, _) => return Ok(Err(Unadoptable::Contradictory)),
            // The installation being replaced adopted the same group: that
            // record is not this one, and the workspace comparison of the two
            // databases must not take them for one operation.
            (false, true) => w.random_operation_id()?,
            (false, false) => id.clone(),
        },
    };
    planned.begin(w, root_label, &id, generation)?;
    let (mut ordinal, mut after) = (0u32, 0);
    while let Some((row, found)) = w.next_evidence(group, after)? {
        w.check_interrupted()?;
        after = row;
        let Ok(found) = found else {
            return Err(PersistenceError::Conflict(format!(
                "the evidence of legacy group {} changed while it was being transferred",
                group.group_id
            )));
        };
        let (item, history, outcome) = plan_item(group, ordinal, &found)?;
        w.adopt_legacy_item(&id, &item, &history, &outcome)?;
        ordinal += 1;
    }
    planned.end(w, &id)?;
    w.retire_group(group, ordinal as usize)?;
    Ok(Ok(Adopted { evidence: ordinal, historical: generation.is_some() }))
}

/// Adopts `gate`, or retires it where adopted groups carry its restriction;
/// left while any legacy group of its project is.
fn adopt_gate(
    w: &Write<'_>,
    root_label: &str,
    gate: &LegacyGate,
    sources: &Sources,
    adoption: &mut Adoption,
) -> Result<(), PersistenceError> {
    if w.has_groups(gate.project_id)? {
        // Held back by groups that were already counted, with their reason.
        adoption.left = adoption.left.saturating_add(1);
        return Ok(());
    }
    let generation = match earlier(sources, gate.since.as_deref()) {
        Ok(generation) => generation,
        Err(why) => {
            adoption.leave(why);
            return Ok(());
        }
    };
    if w.restricted_by_adopted(gate.project_id)? {
        adoption.subsumed = adoption.subsumed.saturating_add(1);
    } else {
        let planned = plan_gate(gate);
        if planned.history.to_json().is_err() {
            adoption.leave(Unadoptable::OverBound);
            return Ok(());
        }
        let id = w.random_operation_id()?;
        planned.begin(w, root_label, &id, generation)?;
        planned.end(w, &id)?;
        adoption.gates = adoption.gates.saturating_add(1);
        adoption.historical = adoption.historical.saturating_add(u32::from(generation.is_some()));
    }
    w.retire_gate(gate)
}

/// Adopts every legacy record of `store`'s database, whose outgoing writers
/// have all ended, in shares, until `stop` says to: what was adopted, and the
/// failure that ended it, if one did. Whatever is not adopted then is adopted
/// by the next startup.
pub fn adopt_quiescent(
    store: &mut Store,
    root_label: &str,
    stop: &mut dyn FnMut() -> bool,
) -> (Adoption, Result<(), PersistenceError>) {
    let mut adoption = Adoption::default();
    let mut at = Some(Position::START);
    while let Some(from) = at {
        if stop() {
            break;
        }
        match store.write(|w| adopt_share(w, root_label, Cohort::Quiescent, from, SHARE_ROWS)) {
            Ok(Share::Adopted { adoption: share, next }) => {
                adoption.add(share);
                at = next;
            }
            Ok(Share::WriterActive) => break,
            Err(error) => return (adoption, Err(error)),
        }
    }
    (adoption, Ok(()))
}

/// Adopts every legacy record of a Restore's private stage in the caller's
/// one transaction, `w` naming the Backup's generation, which every adopted
/// record keeps. `None` once `stop` says to: the caller then rolls the stage
/// back.
pub(crate) fn adopt_staged(
    w: &Write<'_>,
    root_label: &str,
    stop: &dyn Fn() -> bool,
) -> Result<Option<Adoption>, PersistenceError> {
    let mut adoption = Adoption::default();
    let mut at = Some(Position::START);
    while let Some(from) = at {
        if stop() {
            return Ok(None);
        }
        let Share::Adopted { adoption: share, next } = adopt_share(w, root_label, Cohort::Staged, from, SHARE_ROWS)? else {
            break;
        };
        adoption.add(share);
        at = next;
    }
    Ok(Some(adoption))
}

/// The handoff of one finished outgoing writer's project: a recovery job on
/// the records alone, whose every share is attempted by the session's write
/// owner while the job holds no worker. It acts on no existing operation, so
/// it owns none and takes no project grant; what it may take is decided in
/// each transaction from the project's gate row (see the module
/// documentation).
pub struct Handing {
    composition: Arc<Composition>,
    generation: Arc<str>,
    project: i64,
    hold: String,
    at: Position,
    adoption: Adoption,
}

impl Handing {
    pub(in crate::recovery) fn new(composition: &Arc<Composition>, project: i64, hold: String) -> Handing {
        Handing {
            composition: Arc::clone(composition),
            generation: Arc::from(composition.generation()),
            project,
            hold,
            at: Position::START,
            adoption: Adoption::default(),
        }
    }

    fn end(self: Box<Self>, execution: &Execution<'_>, outcome: Outcome) -> Next {
        let ended = match &outcome {
            Outcome::Refused(why) => Err(format!("refused: {why}")),
            Outcome::Unsettled { reason: None, disposition: "not_applied" } | Outcome::Adopted { complete: false, .. } => Ok(()),
            Outcome::Unsettled { disposition, .. } => {
                Err(format!("the legacy records were not all taken over ({disposition}); the rest stay under legacy ownership"))
            }
            _ => {
                execution.complete();
                Ok(())
            }
        };
        execution.retain(Arc::new(outcome));
        Next::Done(ended)
    }

    /// Nothing more is taken over; what the committed shares took stays so.
    fn withdraw(self: Box<Self>, execution: &Execution<'_>) -> Next {
        let adoption = self.adoption;
        let outcome = if adoption.found() {
            Outcome::Adopted { adoption, complete: false }
        } else {
            unsettled(Disposition::NotApplied(None))
        };
        self.end(execution, outcome)
    }
}

impl Continuation for Handing {
    fn kind(&self) -> &'static str {
        "recovery"
    }

    fn identity(&self) -> Identity {
        Identity {
            generation: Some(Arc::clone(&self.generation)),
            operation: None,
            phase: "adopt",
            item: None,
        }
    }

    /// Its client authorizes it with no specification.
    fn specification_claim(&self, _: Declared) -> u64 {
        0
    }

    fn phased(&self) -> bool {
        true
    }

    fn resume(mut self: Box<Self>, execution: &Execution<'_>, completion: Completion) -> Next {
        match completion {
            Completion::Started | Completion::Authorized(_) => {
                if execution.stop_requested() {
                    return Next::Done(Ok(()));
                }
                if self.composition.legacy_adoption() != LegacyAdoption::Active {
                    let why = "this composition leaves the legacy recovery records with the application";
                    return self.end(execution, Outcome::Refused(why.to_owned()));
                }
                let needs = vec![(Resource::DatabaseRequests, Need::count(1)), (Resource::Structures, Need::new(0, WORKING_BYTES))];
                Next::Await(self, Wait::Reserve { class: Class::Ordinary, needs })
            }
            Completion::Reserved(reservation) => Next::Await(self, Wait::Write { class: WriteClass::Ordinary, reservation }),
            Completion::Written(written) => {
                let disposition = written.disposition();
                match written.outcome {
                    WriteOutcome::Committed(decision) => match decision.take::<Share>() {
                        Some(Share::Adopted { adoption, next }) => {
                            self.adoption.add(adoption);
                            match next {
                                None => {
                                    let adoption = self.adoption;
                                    self.end(execution, Outcome::Adopted { adoption, complete: true })
                                }
                                Some(_) if execution.stop_requested() => self.withdraw(execution),
                                Some(next) => {
                                    self.at = next;
                                    let reservation = written.reservation;
                                    Next::Await(self, Wait::Write { class: WriteClass::Ordinary, reservation })
                                }
                            }
                        }
                        Some(Share::WriterActive) => {
                            let why = "the project's recovery gate does not show that its writer finished; its records stay with the application";
                            self.end(execution, Outcome::Refused(why.to_owned()))
                        }
                        None => Next::Done(Err("the adoption decided nothing".to_owned())),
                    },
                    WriteOutcome::NotAttempted(Refusal::Retired) if !written.uncertain => self.withdraw(execution),
                    _ => self.end(execution, unsettled(disposition)),
                }
            }
            Completion::Resumed | Completion::Joined => Next::Done(Err("the adoption resumed unexpectedly".to_owned())),
            _ => self.withdraw(execution),
        }
    }

    /// Repeating a share whose commit was uncertain adopts what is still
    /// legacy from the same position on, so nothing is adopted twice.
    fn write(&self, w: &Write<'_>) -> Result<Decision, PersistenceError> {
        let cohort = Cohort::Completed { project: self.project, hold: &self.hold };
        adopt_share(w, self.composition.root_label(), cohort, self.at, SHARE_ROWS).map(Decision::new)
    }
}
