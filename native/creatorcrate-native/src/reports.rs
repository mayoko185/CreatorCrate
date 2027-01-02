//! Native reports of completed generated operations (EA-15, EA-P2A): the
//! immutable, session-local destination a job's owned result is published to
//! before its delivery owner acknowledges it (D3-DEC15), and the bounded
//! pages its detail is read in.
//!
//! **Ownership.** Every byte a report holds is [`Resource::Reports`] of the
//! session's one ledger:
//! - its payload;
//! - its original authorized facts ([`OriginalFacts`]);
//! - its summary;
//! - its share of the store's index.
//!
//! The reservation is made with the operation's settlement capacity, before
//! its physical authorization, and handed to the job's result owner with the
//! facts ([`ReportShare`], `crate::jobs::Execution::reserve_report`), so no
//! report ever waits for capacity after an effect. Publication builds the
//! immutable report from the sealed result and the share, keeps exactly what
//! it measures, and gives the excess back.
//!
//! A published report is shared (`Arc`): by the store's index while it is
//! retained, and by each page being read. Its reservation is its last field,
//! so it is released only after the storage it covers, when its last owner
//! drops it. Removing a report from the index ends only the index's
//! ownership: a page still being encoded keeps the report until it is done.
//!
//! **Eviction (EA-05, EA-15).** A report is eligible for eviction only once it
//! is completed (always, once published), its result was acknowledged by its
//! delivery owner (`Released::Acknowledged`), and no page of it is being read.
//! A surrendered result's report, an unacknowledged one, or one whose
//! acknowledgement is uncertain, is never evicted or expired. Eviction runs
//! only while an ordinary waiter for report bytes cannot be served
//! ([`ReportStore::relieve`]): from the engine's acknowledgement path, and from
//! its idle workers, which the store wakes through the engine's existing
//! notification whenever a report becomes eligible (acknowledged with no
//! reader, or its last reader gone); oldest published first, until what the
//! waiter asked for is actually free or nothing eligible is left. There is no
//! thread, timer or expiry interval of its own. A client may also expire an
//! eligible report's detail explicitly ([`ReportStore::expire`]); its terminal
//! summary is the client's own record.
//!
//! **Fidelity.** The facts keep what the user authorized:
//! - each selected source's full-width asset id and path, in selection order;
//! - each plan's destination and normalized settings, in plan order;
//! - the submitted project ownership token.
//!
//! Members are derived from those facts per page ([`Members::Derived`]),
//! never stored as a sources × plans graph. The payload keeps what the
//! execution actually established, per output, and its diagnostics whole;
//! long diagnostics are delivered in character-safe chunks. Nothing is
//! re-read from the catalogue, so a completed report does not change when the
//! catalogue does.

#![cfg_attr(
    not(test),
    expect(dead_code, reason = "the summary of a retained report and the number of them are read by verification alone")
)]

use std::collections::{HashMap, VecDeque};
use std::fmt::Write as _;
use std::sync::{Arc, Mutex, PoisonError};

use serde_json::{Value, json};

use crate::generated::OutputResult;
use crate::generated::result::Generated;
use crate::jobs::resources::{Ledger, REPORT_BYTES};
use crate::persistence::generated::{Captured, RegisteredIdentity};
use crate::jobs::{Need, Reservation, Resource, ResultId};
use crate::specification::{allocation, string, vec};

/// The most content bytes one page carries: what a 65,536-byte frame leaves
/// for the page beside its reply envelope (D3 bounded frame contract).
pub const PAGE_CONTENT_BYTES: usize = 61_440;

/// What one page's reply envelope may hold beside its content: type, ids,
/// result identity, section, cursor and totals, all bounded.
const PAGE_ENVELOPE_BYTES: usize = 4_096;

const _: () = assert!(PAGE_CONTENT_BYTES + PAGE_ENVELOPE_BYTES <= crate::protocol::MAX_MESSAGE_BYTES);

/// How a report's members are formed from its facts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Members {
    /// The operation has no members of its own.
    None,
    /// Nor has this one: it makes one output of every source, in their order.
    PerSource,
    /// Every plan holds every source, in selection order, named by the plan's
    /// member extension ([`crate::archive::member_name`]).
    Derived,
}

/// One plan's authorized facts: its destination, its normalized settings as
/// canonical JSON text, and the extension its members are named with.
#[derive(Debug, PartialEq, Eq)]
pub struct PlanFact {
    pub path: String,
    pub settings: String,
    pub extension: &'static str,
}

/// The original authorized facts of an accepted operation (EA-16R): its
/// selection, its plans and its submitted ownership identity, as the
/// specification established them. Immutable once made.
#[derive(Debug)]
pub struct OriginalFacts {
    pub operation: &'static str,
    pub project: i64,
    /// The project directory ownership token the operation was submitted
    /// under, if its specification carried one.
    pub owner: Option<String>,
    /// Every source path, in selection order, concatenated; `ends` holds each
    /// source's asset id and the end of its path in `paths`.
    paths: String,
    ends: Vec<(Option<i64>, u32)>,
    pub plans: Vec<PlanFact>,
    pub members: Members,
}

impl OriginalFacts {
    /// The facts of `sources` (asset id, path) and `plans`, allocated once,
    /// at exactly their sizes.
    pub fn new<'a>(
        operation: &'static str,
        project: i64,
        owner: Option<&str>,
        sources: impl ExactSizeIterator<Item = (Option<i64>, &'a str)> + Clone,
        plans: impl ExactSizeIterator<Item = (String, String, &'static str)>,
        members: Members,
    ) -> Result<OriginalFacts, String> {
        let total: usize = sources.clone().map(|(_, path)| path.len()).sum();
        let mut paths = String::new();
        paths
            .try_reserve_exact(total)
            .map_err(|_| "the report's source paths cannot be allocated".to_owned())?;
        let mut ends = Vec::new();
        ends.try_reserve_exact(sources.len())
            .map_err(|_| "the report's sources cannot be allocated".to_owned())?;
        for (id, path) in sources {
            paths.push_str(path);
            let end = u32::try_from(paths.len()).map_err(|_| "the report's source paths are too long".to_owned())?;
            ends.push((id, end));
        }
        let mut kept = Vec::new();
        kept.try_reserve_exact(plans.len())
            .map_err(|_| "the report's plans cannot be allocated".to_owned())?;
        for (path, settings, extension) in plans {
            kept.push(PlanFact {
                path: exact(&path),
                settings: exact(&settings),
                extension,
            });
        }
        Ok(OriginalFacts {
            operation,
            project,
            owner: owner.map(exact),
            paths,
            ends,
            plans: kept,
            members,
        })
    }

    pub fn sources(&self) -> usize {
        self.ends.len()
    }

    /// Source `index`: its asset id and path.
    pub fn source(&self, index: usize) -> Option<(Option<i64>, &str)> {
        let (id, end) = *self.ends.get(index)?;
        let start = if index == 0 { 0 } else { self.ends[index - 1].1 as usize };
        Some((id, &self.paths[start..end as usize]))
    }

    /// How many members the report has: every plan's members.
    pub fn member_count(&self) -> u64 {
        match self.members {
            Members::None | Members::PerSource => 0,
            Members::Derived => (self.plans.len() as u64).saturating_mul(self.sources() as u64),
        }
    }

    /// What the facts hold, by the allocation model of `crate::specification`.
    pub fn retained_bytes(&self) -> u64 {
        string(&self.paths)
            .saturating_add(vec(&self.ends))
            .saturating_add(vec(&self.plans))
            .saturating_add(self.owner.as_ref().map_or(0, string))
            .saturating_add(
                self.plans
                    .iter()
                    .map(|plan| string(&plan.path).saturating_add(string(&plan.settings)))
                    .sum::<u64>(),
            )
    }
}

/// `text` in storage of exactly its length.
fn exact(text: &str) -> String {
    let mut kept = String::with_capacity(text.len());
    kept.push_str(text);
    kept
}

/// A job's report ownership before publication: its original facts and the
/// [`Resource::Reports`] reserved for its whole report, held by the job's
/// result owner from before its physical authorization.
pub struct ReportShare {
    pub(crate) facts: OriginalFacts,
    /// The original registered identities of its committed round (REG-05),
    /// once its registration delivered them; `None` while no round committed.
    pub(crate) identities: Option<Captured>,
    /// Declared last, so it is released after the facts it covers.
    pub(crate) reservation: Reservation,
}

impl ReportShare {
    pub fn new(facts: OriginalFacts, reservation: Reservation) -> ReportShare {
        ReportShare {
            facts,
            identities: None,
            reservation,
        }
    }

    /// The most identities its registration may deliver, which its
    /// reservation covers ([`report_need`]): an artifact and an asset per
    /// planned output.
    pub fn identity_limit(&self) -> u32 {
        u32::try_from(self.facts.plans.len().saturating_mul(IDENTITIES_PER_OUTPUT)).unwrap_or(u32::MAX)
    }
}

impl std::fmt::Debug for ReportShare {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ReportShare")
            .field("operation", &self.facts.operation)
            .field("identities", &self.identities.as_ref().map(identity_state))
            .field("reserved", &self.reservation.holds(Resource::Reports))
            .finish()
    }
}

/// The most identities one output registers: its artifact and, for a comic
/// Archive, its asset.
const IDENTITIES_PER_OUTPUT: usize = 2;

fn identity_state(captured: &Captured) -> &'static str {
    match captured {
        Captured::Unknown => "unknown",
        Captured::Recorded(_) => "recorded",
        Captured::Inconsistent(_) => "inconsistent",
    }
}

/// The fixed storage one published report holds beside its facts, outputs
/// and diagnostics: its shared allocation, its index entry in the store
/// (the map's slot at its largest growth, 3 × 16/7 buckets per entry while it
/// doubles, and its order slot), and the share box it was published from.
pub const REPORT_FIXED_BYTES: u64 = {
    let shared = 2 * std::mem::size_of::<usize>() + std::mem::size_of::<CompletedReport>();
    let bucket = std::mem::size_of::<(ResultId, Entry)>() as u64 + 1;
    (shared as u64 + crate::specification::ALLOCATION_OVERHEAD)
        + (bucket * 48).div_ceil(7)
        + 2 * std::mem::size_of::<ResultId>() as u64
        + (std::mem::size_of::<ReportShare>() as u64 + crate::specification::ALLOCATION_OVERHEAD)
};

/// How many diagnostic texts a report keeps at most: the operation's failure,
/// its registration's settlement detail, its cleanup's end detail, and each
/// condition its cleanup kept ([`CONDITIONS`]).
const DIAGNOSTICS: usize = 3 + CONDITIONS;

/// The most conditions a generated result keeps (`generated::cleanup`); the
/// others it only counts, and the summary carries that count.
const CONDITIONS: usize = 16;

/// The most bytes of one condition's text a report keeps: twice what the
/// condition's own texts hold (`generated::cleanup::CONDITION_TEXT_BYTES`),
/// which bounds its debug form's escaping of ordinary paths and details.
const CONDITION_BYTES: usize = 2 * crate::generated::cleanup::CONDITION_TEXT_BYTES;

/// The most bytes of one diagnostic text a report keeps: the generated
/// execution's failure text bound, which is larger than every other bound the
/// diagnostic sources have (`FAULT_DETAIL_BYTES`, `MAX_DETAIL_BYTES`).
pub const DIAGNOSTIC_BYTES: usize = crate::generated::result::FAILURE_TEXT_BYTES;

/// The [`Resource::Reports`] a report needs, at most, given its facts and the
/// path lengths of its planned outputs: its facts as they will be kept, one
/// output fact per plan with its path and a detail of at most
/// `MAX_DETAIL_BYTES`, [`DIAGNOSTICS`] diagnostics of at most
/// [`DIAGNOSTIC_BYTES`] and [`REPORT_FIXED_BYTES`]. Computed from the
/// specification alone, before anything physical.
pub fn report_need(facts_bytes: u64, plan_paths: impl Iterator<Item = usize>) -> Need {
    let mut outputs = 0u64;
    let mut paths = 0u64;
    for path in plan_paths {
        outputs += 1;
        paths = paths.saturating_add(allocation(path as u64));
    }
    let output_facts = allocation(outputs.saturating_mul(std::mem::size_of::<OutputFact>() as u64))
        .saturating_add(paths)
        .saturating_add(outputs.saturating_mul(allocation(crate::durable::MAX_DETAIL_BYTES as u64)));
    let diagnostics = allocation((DIAGNOSTICS * std::mem::size_of::<String>()) as u64)
        .saturating_add((DIAGNOSTICS - CONDITIONS) as u64 * allocation(DIAGNOSTIC_BYTES as u64))
        .saturating_add(CONDITIONS as u64 * allocation(CONDITION_BYTES as u64));
    // REG-05: the registration's identities, delivered by the write owner
    // into storage of exactly their number, an artifact and an asset per
    // output at most.
    let identities = allocation(
        outputs
            .saturating_mul(IDENTITIES_PER_OUTPUT as u64)
            .saturating_mul(std::mem::size_of::<RegisteredIdentity>() as u64),
    );
    Need::new(
        0,
        facts_bytes
            .saturating_add(output_facts)
            .saturating_add(diagnostics)
            .saturating_add(identities)
            .saturating_add(REPORT_FIXED_BYTES),
    )
}

const _: () = assert!(std::mem::size_of::<RegisteredIdentity>() == 16);

/// What one planned output established, as its execution recorded it.
#[derive(Debug, PartialEq, Eq)]
pub struct OutputFact {
    pub path: String,
    pub state: &'static str,
    pub size_bytes: u64,
    pub sha256: Option<[u8; 32]>,
    pub reason: Option<&'static str>,
    pub detail: Option<String>,
}

/// The bounded summary of a published report, which its publication returns
/// and every status may carry.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReportSummary {
    pub operation: &'static str,
    pub project: i64,
    pub state: &'static str,
    pub outputs: usize,
    /// Outputs by state: published, replaced, not_published, stopped,
    /// uncertain, not_attempted. Every other output was left alone
    /// ([`ReportSummary::unchanged`]).
    pub counts: [usize; 6],
    pub sources: usize,
    pub members: u64,
    pub diagnostics: usize,
    /// Whether the registration committed; `None` where there was no round
    /// to register or whether it committed is unknown.
    pub registered: Option<bool>,
    /// The authoritative registration counts of the receipt (REG-05 marker):
    /// registered entities and identities captured; `None` where no receipt
    /// was read or it predates the marker.
    pub registration: Option<(u64, Option<u64>)>,
    /// What the report holds of the original registered identities:
    /// `not_registered` (no round committed), `unknown` (a receipt without
    /// the marker), `recorded` or `inconsistent` (REG-05).
    pub identities: &'static str,
    /// How many identities it holds.
    pub identity_count: usize,
    /// Retained conditions and those only counted.
    pub conditions: usize,
    pub bytes: u64,
}

const STATES: [&str; 6] = ["published", "replaced", "not_published", "stopped", "uncertain", "not_attempted"];

impl ReportSummary {
    /// Outputs there was nothing to change in
    /// ([`OutputState::Unchanged`](crate::generated::OutputState::Unchanged)),
    /// each of which says why in its detail: the outputs of no other state, so
    /// that counting them takes no more of a report's storage.
    pub fn unchanged(&self) -> usize {
        self.outputs.saturating_sub(self.counts.iter().sum())
    }

    pub fn json(&self) -> Value {
        let mut counts = serde_json::Map::new();
        for (state, count) in STATES.iter().copied().zip(self.counts).chain([("unchanged", self.unchanged())]) {
            counts.insert(state.to_owned(), count.into());
        }
        json!({
            "operation": self.operation,
            "project": self.project,
            "state": self.state,
            "outputs": self.outputs,
            "counts": counts,
            "sources": self.sources,
            "members": self.members,
            "diagnostics": self.diagnostics,
            "registered": self.registered,
            "registration": self.registration.map(|(registered, identities)| json!({
                "registered": registered,
                "identities": identities,
            })),
            "identities": { "state": self.identities, "count": self.identity_count },
            "conditions": self.conditions,
            "bytes": self.bytes,
        })
    }
}

/// A published report: immutable. Fields drop in declaration order, so the
/// storage is freed before the reservation that covers it.
pub struct CompletedReport {
    summary: ReportSummary,
    facts: OriginalFacts,
    outputs: Vec<OutputFact>,
    diagnostics: Vec<String>,
    identities: Vec<RegisteredIdentity>,
    reservation: Reservation,
}

impl std::fmt::Debug for CompletedReport {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CompletedReport").field("summary", &self.summary).finish_non_exhaustive()
    }
}

/// The REG-05 marker of a committed receipt's reply: the entities it
/// registered and, where it carries the identity marker, how many identities
/// it captured.
fn registration_marker(reply: &str) -> Option<(u64, Option<u64>)> {
    let value: Value = serde_json::from_str(reply).ok()?;
    let registered = value.get("registered")?.as_u64()?;
    let identities = value
        .get("identities")
        .filter(|marker| marker.get("version").and_then(Value::as_u64) == Some(1))
        .and_then(|marker| marker.get("count"))
        .and_then(Value::as_u64);
    Some((registered, identities))
}

fn copied_output(output: &OutputResult) -> OutputFact {
    OutputFact {
        path: exact(&output.path),
        state: output.state.name(),
        size_bytes: output.size_bytes,
        sha256: output.sha256,
        reason: output.reason.map(|reason| reason.name()),
        detail: output.detail.as_deref().map(exact),
    }
}

/// `text` within [`DIAGNOSTIC_BYTES`], cut at a character boundary and marked
/// where its source exceeded every established bound (never for a text
/// within them).
fn diagnostic(text: &str) -> String {
    bounded(text, DIAGNOSTIC_BYTES)
}

/// `text` within `limit` bytes, as [`diagnostic`] keeps it.
fn bounded(text: &str, limit: usize) -> String {
    if text.len() <= limit {
        return exact(text);
    }
    const MARK: &str = "...";
    let mut end = limit - MARK.len();
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    let mut kept = String::with_capacity(end + MARK.len());
    kept.push_str(&text[..end]);
    kept.push_str(MARK);
    kept
}

impl CompletedReport {
    /// The report of a job that ended in `state` (with `failure`, if it
    /// failed) and whose sealed result is `generated` (`None` for a result
    /// that holds only its terminal state), from the job's `share`. Refused,
    /// handing the share back, where what it measures exceeds what the share
    /// reserved, which the bound ([`report_need`]) rules out.
    pub fn build(
        state: &'static str,
        failure: Option<&str>,
        generated: Option<&Generated>,
        share: ReportShare,
    ) -> Result<CompletedReport, (ReportShare, String)> {
        let ReportShare {
            facts,
            identities: captured,
            mut reservation,
        } = share;
        let mut diagnostics = Vec::with_capacity(DIAGNOSTICS);
        let mut registered = None;
        let mut registration = None;
        let mut conditions = 0;
        let outputs: Vec<OutputFact> = match generated {
            Some(Generated::Cleaned(cleaned)) => {
                use crate::generated::registration::Settlement;
                match &cleaned.registration {
                    Settlement::Committed { reply, .. } => {
                        registered = Some(true);
                        registration = registration_marker(reply);
                    }
                    Settlement::Refused { reason, .. } => {
                        registered = Some(false);
                        diagnostics.push(diagnostic(&format!("registration refused: {reason}")));
                    }
                    Settlement::NotRequired => {}
                    // Whether it committed is for recovery to establish.
                    unknown @ (Settlement::Uncertain { .. } | Settlement::Contradicted(_)) => {
                        diagnostics.push(diagnostic(&format!("registration outcome unknown: {unknown:?}")));
                    }
                    other => {
                        registered = Some(false);
                        diagnostics.push(diagnostic(&format!("registration not committed: {other:?}")));
                    }
                }
                let end = &cleaned.end;
                if !matches!(end, crate::generated::cleanup::End::Settled { .. }) {
                    diagnostics.push(diagnostic(&format!("cleanup {}: {end:?}", end.name())));
                }
                conditions = cleaned.conditions.len() + cleaned.more;
                // N3: each kept condition's text, as the cleanup kept it.
                for condition in cleaned.conditions.iter().take(CONDITIONS) {
                    diagnostics.push(bounded(&format!("condition: {condition:?}"), CONDITION_BYTES));
                }
                cleaned.outputs.as_ref().map_or_else(Vec::new, |outputs| outputs.iter().map(copied_output).collect())
            }
            Some(Generated::Interrupted(outcome)) => {
                registered = outcome.registered;
                if let Some(refusal) = &outcome.refusal {
                    diagnostics.push(diagnostic(&format!("registration refused: {refusal}")));
                }
                if let Some(text) = &outcome.failure {
                    diagnostics.push(diagnostic(text));
                }
                outcome.outputs.iter().map(copied_output).collect()
            }
            None => Vec::new(),
        };
        if let Some(failure) = failure
            && diagnostics.len() < DIAGNOSTICS
            && !diagnostics.iter().any(|kept| kept.starts_with(failure))
        {
            diagnostics.push(diagnostic(failure));
        }
        // REG-05: the identities its committed round delivered, moved, never
        // read again from the catalogue. Contradicted records deliver none.
        let identity_state = match &captured {
            Some(captured) => identity_state(captured),
            None if registered == Some(true) => "not_delivered",
            None => "not_registered",
        };
        let mut captured = captured;
        let identities = match &mut captured {
            Some(Captured::Recorded(identities)) => std::mem::take(identities),
            Some(Captured::Inconsistent(why)) => {
                if diagnostics.len() < DIAGNOSTICS {
                    diagnostics.push(diagnostic(&format!("registration identities inconsistent: {why}")));
                }
                Vec::new()
            }
            Some(Captured::Unknown) | None => Vec::new(),
        };
        diagnostics.truncate(DIAGNOSTICS);
        let mut counts = [0usize; 6];
        for output in &outputs {
            if let Some(at) = STATES.iter().position(|state| *state == output.state) {
                counts[at] += 1;
            }
        }
        let measured = facts
            .retained_bytes()
            .saturating_add(vec(&outputs))
            .saturating_add(
                outputs
                    .iter()
                    .map(|output| string(&output.path).saturating_add(output.detail.as_ref().map_or(0, string)))
                    .sum::<u64>(),
            )
            .saturating_add(vec(&diagnostics))
            .saturating_add(diagnostics.iter().map(string).sum::<u64>())
            .saturating_add(vec(&identities))
            .saturating_add(REPORT_FIXED_BYTES);
        let held = reservation.holds(Resource::Reports).bytes;
        if measured > held {
            drop((outputs, diagnostics));
            if let Some(Captured::Recorded(kept)) = &mut captured {
                *kept = identities;
            }
            return Err((
                ReportShare {
                    facts,
                    identities: captured,
                    reservation,
                },
                format!("the report holds {measured} bytes, more than the {held} reserved for it"),
            ));
        }
        // Exactly what it holds stays reserved; the rest goes back now.
        if held > measured {
            drop(reservation.split(Resource::Reports, Need::new(0, held - measured)));
        }
        let summary = ReportSummary {
            operation: facts.operation,
            project: facts.project,
            state,
            outputs: outputs.len(),
            counts,
            sources: facts.sources(),
            members: facts.member_count(),
            diagnostics: diagnostics.len(),
            registered,
            registration,
            identities: identity_state,
            identity_count: identities.len(),
            conditions,
            bytes: measured,
        };
        Ok(CompletedReport {
            summary,
            facts,
            outputs,
            diagnostics,
            identities,
            reservation,
        })
    }

    pub fn summary(&self) -> &ReportSummary {
        &self.summary
    }

    /// What it holds of [`Resource::Reports`].
    pub fn holds(&self) -> Need {
        self.reservation.holds(Resource::Reports)
    }
}

/// Which part of a report a page is of.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Section {
    Sources,
    Artifacts,
    Members,
    Diagnostics,
    Identities,
}

impl Section {
    pub fn parse(name: &str) -> Option<Section> {
        match name {
            "sources" => Some(Section::Sources),
            "artifacts" => Some(Section::Artifacts),
            "members" => Some(Section::Members),
            "diagnostics" => Some(Section::Diagnostics),
            "identities" => Some(Section::Identities),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Section::Sources => "sources",
            Section::Artifacts => "artifacts",
            Section::Members => "members",
            Section::Diagnostics => "diagnostics",
            Section::Identities => "identities",
        }
    }
}

/// Where a page starts: an item's position and, for a diagnostic, the byte
/// offset within its text (a character boundary).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Cursor {
    pub position: u64,
    pub offset: u64,
}

/// One page of a report: its section's items from the cursor on, in order,
/// encoded as a JSON array of at most [`PAGE_CONTENT_BYTES`], the total
/// number of the section's items, and where the next page starts (`None`
/// after the last).
#[derive(Debug, PartialEq, Eq)]
pub struct Page {
    pub section: Section,
    pub items: Vec<u8>,
    pub total: u64,
    pub next: Option<Cursor>,
}

impl Page {
    /// The page as reply members: `items` parsed back into values only where
    /// a caller needs a tree (protocol replies carry the encoded text).
    pub fn json(&self) -> Value {
        json!({
            "section": self.section.name(),
            "items": serde_json::from_slice::<Value>(&self.items).unwrap_or(Value::Null),
            "total": self.total,
            "next": self.next.map(|next| json!({ "position": next.position, "offset": next.offset })),
        })
    }
}

/// Why a report request was refused. A refusal changes nothing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReportRefused {
    /// No report of that result is retained: never published, evicted or
    /// expired. Establishes nothing more.
    Unknown,
    /// The identity names another worker session.
    WrongSession,
    /// A cursor that is not one of the section's positions.
    Cursor,
    /// Expiry was asked for a report not yet eligible: its result is not
    /// acknowledged (a surrendered result's report never is), or a page of it
    /// is being read.
    Ineligible,
}

fn hex(digest: &[u8; 32]) -> String {
    let mut text = String::with_capacity(64);
    for byte in digest {
        let _ = write!(text, "{byte:02x}");
    }
    text
}

impl CompletedReport {
    fn total(&self, section: Section) -> u64 {
        match section {
            Section::Sources => self.facts.sources() as u64,
            Section::Artifacts => self.facts.plans.len().max(self.outputs.len()) as u64,
            Section::Members => self.facts.member_count(),
            Section::Diagnostics => self.diagnostics.len() as u64,
            Section::Identities => self.identities.len() as u64,
        }
    }

    fn item(&self, section: Section, position: u64) -> Option<Value> {
        let index = usize::try_from(position).ok()?;
        match section {
            Section::Sources => {
                let (id, path) = self.facts.source(index)?;
                Some(json!({ "ordinal": position, "asset_id": id, "path": path }))
            }
            Section::Artifacts => {
                let plan = self.facts.plans.get(index);
                let output = self.outputs.get(index);
                if plan.is_none() && output.is_none() {
                    return None;
                }
                let settings = plan.and_then(|plan| serde_json::from_str::<Value>(&plan.settings).ok());
                // Only an operation that makes one output of every source says
                // by an output's place which source it is of.
                let asset = match self.facts.members {
                    Members::PerSource => self.facts.source(index).and_then(|(id, _)| id),
                    Members::None | Members::Derived => None,
                };
                Some(json!({
                    "ordinal": position,
                    "asset_id": asset,
                    "path": plan.map(|plan| plan.path.as_str()).or(output.map(|output| output.path.as_str())),
                    "settings": settings,
                    "state": output.map_or("not_attempted", |output| output.state),
                    "size_bytes": output.map(|output| output.size_bytes),
                    "sha256": output.and_then(|output| output.sha256.as_ref().map(hex)),
                    "reason": output.and_then(|output| output.reason),
                    "detail": output.and_then(|output| output.detail.as_deref()),
                }))
            }
            Section::Members => {
                let sources = self.facts.sources();
                if sources == 0 || self.facts.members != Members::Derived {
                    return None;
                }
                let (plan, source) = (index / sources, index % sources);
                let plan_fact = self.facts.plans.get(plan)?;
                let (id, path) = self.facts.source(source)?;
                Some(json!({
                    "ordinal": position,
                    "plan": plan,
                    "source": source,
                    "asset_id": id,
                    "source_path": path,
                    "name": crate::archive::member_name(path, plan_fact.extension),
                }))
            }
            Section::Identities => {
                let identity = self.identities.get(index)?;
                Some(json!({
                    "ordinal": identity.ordinal,
                    "role": identity.role.name(),
                    "entity_id": identity.id,
                }))
            }
            Section::Diagnostics => None,
        }
    }

    /// The page of `section` starting at `cursor`: as many whole items as fit
    /// [`PAGE_CONTENT_BYTES`], at least one; a diagnostic is cut at
    /// character boundaries into chunks that fit. Encodes only the items it
    /// returns, never the whole report. A cursor past the section, an offset
    /// outside a diagnostic's text, or an offset at the section's end is
    /// refused: nothing restarts the section from a cursor it did not give.
    pub fn page(&self, section: Section, cursor: Cursor) -> Result<Page, ReportRefused> {
        let total = self.total(section);
        let offset_valid = match section {
            Section::Diagnostics => cursor.offset == 0 || cursor.position < total,
            _ => cursor.offset == 0,
        };
        if cursor.position > total || !offset_valid {
            return Err(ReportRefused::Cursor);
        }
        let mut items = Vec::with_capacity(1024);
        items.push(b'[');
        let mut position = cursor.position;
        let mut next = None;
        if section == Section::Diagnostics {
            let mut offset = cursor.offset as usize;
            while let Some(text) = self.diagnostics.get(position as usize) {
                if (offset > 0 && offset >= text.len()) || !text.is_char_boundary(offset) {
                    return Err(ReportRefused::Cursor);
                }
                // What is left of the page for this chunk's text, beside its
                // members and separators.
                let room = PAGE_CONTENT_BYTES.saturating_sub(items.len() + 160);
                let (end, escaped) = chunk(text, offset, room);
                if end == offset && offset < text.len() {
                    next = Some(Cursor { position, offset: offset as u64 });
                    break;
                }
                if items.len() > 1 {
                    items.push(b',');
                }
                let complete = end == text.len();
                let _ = write!(
                    Bytes(&mut items),
                    "{{\"index\":{position},\"offset\":{offset},\"length\":{},\"complete\":{complete},\"text\":{escaped}}}",
                    text.len()
                );
                if complete {
                    position += 1;
                    offset = 0;
                } else {
                    next = Some(Cursor { position, offset: end as u64 });
                    break;
                }
            }
        } else {
            while position < total {
                let Some(item) = self.item(section, position) else {
                    return Err(ReportRefused::Cursor);
                };
                let encoded = serde_json::to_vec(&item).map_err(|_| ReportRefused::Cursor)?;
                let separator = usize::from(items.len() > 1);
                if items.len() + separator + encoded.len() + 1 > PAGE_CONTENT_BYTES && items.len() > 1 {
                    next = Some(Cursor { position, offset: 0 });
                    break;
                }
                if separator == 1 {
                    items.push(b',');
                }
                items.extend_from_slice(&encoded);
                position += 1;
            }
        }
        items.push(b']');
        Ok(Page { section, items, total, next })
    }
}

/// The longest prefix of `text[offset..]` whose JSON string encoding fits
/// `room` bytes, ending at a character boundary: its end and its encoding.
fn chunk(text: &str, offset: usize, room: usize) -> (usize, String) {
    let mut escaped = String::with_capacity(room.min(2 + 6 * (text.len() - offset)));
    escaped.push('"');
    let mut end = offset;
    let mut piece = [0u8; 4];
    for character in text[offset..].chars() {
        let encoded = serde_json::to_string(character.encode_utf8(&mut piece)).unwrap_or_default();
        let inner = &encoded[1..encoded.len() - 1];
        if escaped.len() + inner.len() + 1 > room {
            break;
        }
        escaped.push_str(inner);
        end += character.len_utf8();
    }
    escaped.push('"');
    (end, escaped)
}

struct Bytes<'a>(&'a mut Vec<u8>);

impl std::fmt::Write for Bytes<'_> {
    fn write_str(&mut self, text: &str) -> std::fmt::Result {
        self.0.extend_from_slice(text.as_bytes());
        Ok(())
    }
}

/// One retained report in the store's index.
struct Entry {
    report: Arc<CompletedReport>,
    /// Its result was acknowledged by its delivery owner as consumed
    /// (EA-05, EA-15). A surrendered result, or one whose acknowledgement is
    /// uncertain, never sets it.
    acknowledged: bool,
    /// Pages of it being read now; each holds its own `Arc` until it gives
    /// its count back.
    readers: usize,
}

impl Entry {
    /// Completed (always, once published), acknowledged, unpinned, and held
    /// by nothing but the index, so removing it releases its capacity.
    fn eligible(&self) -> bool {
        self.acknowledged && self.readers == 0 && Arc::strong_count(&self.report) == 1
    }
}

/// The session's reports, indexed by their result's identity (see the module
/// documentation). Lock order: the engine's table, then this store; the store
/// never calls into the engine, and nothing is dropped under its lock. When a
/// report becomes eligible for eviction it calls `eligible`, with no lock of
/// its own held: the engine's existing notification of its capacity waiters,
/// so a waiter short of report bytes is reconsidered (no timer or thread).
pub struct ReportStore {
    ledger: Arc<Ledger>,
    inner: Mutex<Inner>,
    eligible: Box<dyn Fn() + Send + Sync>,
}

struct Inner {
    reports: HashMap<ResultId, Entry>,
    /// Publication order, oldest first, for eviction.
    order: VecDeque<ResultId>,
}

impl std::fmt::Debug for ReportStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ReportStore").finish_non_exhaustive()
    }
}

/// A page being read: the report it is read from, shared, and the reader
/// count it holds in the index, given back when it is dropped, only after
/// its own share of the report is gone.
pub struct Reading<'s> {
    store: &'s ReportStore,
    result: ResultId,
    report: Option<Arc<CompletedReport>>,
}

impl Reading<'_> {
    pub fn report(&self) -> &CompletedReport {
        self.report.as_deref().unwrap_or_else(|| unreachable!("held until the reading is dropped"))
    }
}

impl Drop for Reading<'_> {
    fn drop(&mut self) {
        // The reader's own share first, with no lock held: while it lasts
        // the count it holds keeps the report from eviction, so the index's
        // share is never counted as the last while this one remains. Where
        // the index no longer holds the report (the session ended), this is
        // its last owner and its capacity returns here.
        drop(self.report.take());
        let eligible = {
            let mut inner = self.store.lock();
            inner.reports.get_mut(&self.result).is_some_and(|entry| {
                entry.readers = entry.readers.saturating_sub(1);
                entry.eligible()
            })
        };
        if eligible {
            (self.store.eligible)();
        }
    }
}

impl ReportStore {
    /// A store whose reports are charged to `ledger`; `eligible` is called,
    /// with no store lock held, whenever a report becomes eligible.
    pub fn new(ledger: Arc<Ledger>, eligible: impl Fn() + Send + Sync + 'static) -> ReportStore {
        ReportStore {
            ledger,
            inner: Mutex::new(Inner {
                reports: HashMap::new(),
                order: VecDeque::new(),
            }),
            eligible: Box::new(eligible),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The summary of the report of `result`, if one is retained.
    pub fn summary(&self, result: ResultId) -> Option<ReportSummary> {
        self.lock().reports.get(&result).map(|entry| entry.report.summary().clone())
    }

    /// Publishes `report` as the report of `result`, once: a second report of
    /// the same result is refused and handed back, the first kept.
    pub fn publish(&self, result: ResultId, report: CompletedReport) -> Result<ReportSummary, CompletedReport> {
        let summary = report.summary().clone();
        let mut inner = self.lock();
        if inner.reports.contains_key(&result) {
            drop(inner);
            return Err(report);
        }
        // The index's storage is charged to each report ([`REPORT_FIXED_BYTES`]),
        // which bounds how many there can be; growth cannot fail here.
        inner.order.push_back(result);
        inner.reports.insert(
            result,
            Entry {
                report: Arc::new(report),
                acknowledged: false,
                readers: 0,
            },
        );
        Ok(summary)
    }

    /// Records that `result` was acknowledged by its delivery owner
    /// (`Released::Acknowledged`, confirmed by the engine), which makes its
    /// report eligible for eviction once no page of it is read. Nothing else
    /// does: a surrendered result's report, or one whose acknowledgement is
    /// uncertain, stays.
    pub fn acknowledged(&self, result: ResultId) {
        let eligible = self.lock().reports.get_mut(&result).is_some_and(|entry| {
            entry.acknowledged = true;
            entry.eligible()
        });
        if eligible {
            (self.eligible)();
        }
    }

    /// Begins reading a page of `result`'s report.
    pub fn read(&self, result: ResultId) -> Result<Reading<'_>, ReportRefused> {
        let mut inner = self.lock();
        let entry = inner.reports.get_mut(&result).ok_or(ReportRefused::Unknown)?;
        entry.readers += 1;
        Ok(Reading {
            store: self,
            result,
            report: Some(Arc::clone(&entry.report)),
        })
    }

    /// The page of `section` from `cursor` of `result`'s report, encoded with
    /// no store lock held.
    pub fn page(&self, result: ResultId, section: Section, cursor: Cursor) -> Result<(ReportSummary, Page), ReportRefused> {
        let reading = self.read(result)?;
        let page = reading.report().page(section, cursor)?;
        Ok((reading.report().summary().clone(), page))
    }

    /// Expires the detail of `result`'s report now: refused while it is not
    /// eligible ([`ReportRefused::Ineligible`]). What the index held is
    /// dropped with no lock held; its capacity returns with its last owner.
    pub fn expire(&self, result: ResultId) -> Result<(), ReportRefused> {
        let removed = {
            let mut inner = self.lock();
            let entry = inner.reports.get(&result).ok_or(ReportRefused::Unknown)?;
            if !entry.eligible() {
                return Err(ReportRefused::Ineligible);
            }
            inner.order.retain(|held| *held != result);
            inner.reports.remove(&result)
        };
        drop(removed);
        Ok(())
    }

    /// Evicts eligible reports, oldest published first, one at a time, until
    /// `wanted` bytes of [`Resource::Reports`] are free in the ledger or none
    /// eligible is left: what an ordinary waiter for report bytes asked for.
    /// Each is dropped with no lock held, as its last owner, before the free
    /// capacity is read again, so only capacity actually returned is counted.
    /// Returns how many were evicted.
    pub fn relieve(&self, wanted: u64) -> usize {
        let capacity = self.ledger.capacities().get(Resource::Reports).total.bytes;
        let mut count = 0;
        while wanted > 0 && capacity.saturating_sub(self.ledger.in_use(Resource::Reports).bytes) < wanted {
            let evicted = {
                let mut inner = self.lock();
                let Some(index) = inner
                    .order
                    .iter()
                    .position(|result| inner.reports.get(result).is_some_and(Entry::eligible))
                else {
                    break;
                };
                let result = inner.order.remove(index);
                result.and_then(|result| inner.reports.remove(&result))
            };
            drop(evicted);
            count += 1;
        }
        count
    }

    /// How many reports the index holds.
    pub fn len(&self) -> usize {
        self.lock().reports.len()
    }
}

/// The approved report capacity is what [`Resource::Reports`] is reserved
/// from; a report larger than it can never be reserved.
pub const CAPACITY: u64 = REPORT_BYTES;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::generated::{CreateOutcome, OutputState};
    use crate::jobs::resources::{Capacities, Capacity, Class};

    fn ledger(bytes: u64) -> Arc<Ledger> {
        Arc::new(Ledger::new(
            Capacities::new([(
                Resource::Reports,
                Capacity {
                    total: Need::new(0, bytes),
                    protected: Need::default(),
                },
            )]),
            || {},
        ))
    }

    fn facts(sources: &[(i64, &str)], plans: &[(&str, &'static str)]) -> OriginalFacts {
        OriginalFacts::new(
            "archive_create",
            7,
            Some(&"a".repeat(64)),
            sources.iter().map(|(id, path)| (Some(*id), *path)),
            plans
                .iter()
                .map(|(path, extension)| ((*path).to_owned(), format!("{{\"extension\":\"{extension}\"}}"), *extension)),
            Members::Derived,
        )
        .unwrap()
    }

    fn output(path: &str, state: OutputState, detail: Option<String>) -> OutputResult {
        OutputResult {
            path: path.to_owned(),
            state,
            size_bytes: 10,
            sha256: Some([0xab; 32]),
            reason: None,
            detail,
        }
    }

    fn interrupted(outputs: Vec<OutputResult>, failure: Option<String>) -> Generated {
        Generated::Interrupted(CreateOutcome {
            kind: &crate::archive::CREATE,
            operation_id: "0".repeat(32),
            outputs,
            registered: None,
            refusal: None,
            phase: None,
            failure,
            unrecorded: None,
        })
    }

    fn share(ledger: &Arc<Ledger>, facts: OriginalFacts) -> ReportShare {
        let need = report_need(facts.retained_bytes(), facts.plans.iter().map(|plan| plan.path.len()));
        let reservation = ledger.reserve(Class::Ordinary, &[(Resource::Reports, need)]).unwrap();
        ReportShare::new(facts, reservation)
    }

    fn counting() -> (Arc<std::sync::atomic::AtomicUsize>, impl Fn() + Send + Sync + 'static) {
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counted = Arc::clone(&calls);
        (calls, move || {
            counted.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        })
    }

    const ID: ResultId = ResultId { session: 1, job: 2 };

    /// A report keeps exactly what it measures of its reservation, and is
    /// evicted only once acknowledged and unpinned: never while unreleased,
    /// read, or held by any owner but the index. Each change that makes it
    /// eligible is notified; eviction counts only capacity actually returned.
    #[test]
    fn a_report_keeps_exactly_what_it_measures_until_its_last_owner() {
        let ledger = ledger(CAPACITY);
        let facts = facts(&[(1, "a/x.png"), (9_007_199_254_740_991, "b/é.jpeg")], &[("out.zip", "jpg")]);
        let share = share(&ledger, facts);
        let reserved = ledger.in_use(Resource::Reports).bytes;
        let generated = interrupted(vec![output("out.zip", OutputState::Published, None)], Some("boom".to_owned()));
        let report = CompletedReport::build("failed", Some("boom"), Some(&generated), share).unwrap();
        let kept = report.holds().bytes;
        assert!(kept <= reserved && kept == report.summary().bytes);
        assert_eq!(ledger.in_use(Resource::Reports).bytes, kept, "the excess went back at once");
        let (notified, eligible) = counting();
        let store = ReportStore::new(Arc::clone(&ledger), eligible);
        let summary = store.publish(ID, report).unwrap();
        assert_eq!((summary.outputs, summary.counts[0], summary.diagnostics, summary.members), (1, 1, 1, 2));
        // Unacknowledged: never expired or evicted.
        assert_eq!(store.expire(ID), Err(ReportRefused::Ineligible));
        assert_eq!(store.relieve(CAPACITY), 0);
        // Pinned by a page being read: acknowledged, still not evicted.
        let reading = store.read(ID).unwrap();
        store.acknowledged(ID);
        assert_eq!(notified.load(std::sync::atomic::Ordering::SeqCst), 0, "not eligible while read");
        assert_eq!(store.relieve(CAPACITY), 0);
        assert_eq!(store.expire(ID), Err(ReportRefused::Ineligible));
        // The last reader's release makes it eligible, and says so.
        drop(reading);
        assert_eq!(notified.load(std::sync::atomic::Ordering::SeqCst), 1, "the last reader notified");
        // Another owner of the report than the index: not counted as freed.
        let reading = store.read(ID).unwrap();
        let held = Arc::clone(reading.report.as_ref().unwrap());
        drop(reading);
        assert_eq!(store.relieve(CAPACITY), 0, "removing it would return nothing");
        drop(held);
        assert_eq!(store.relieve(CAPACITY), 1);
        assert_eq!(store.len(), 0);
        assert_eq!(ledger.in_use(Resource::Reports), Need::default(), "returned by the eviction itself");
        assert!(matches!(store.page(ID, Section::Sources, Cursor::default()), Err(ReportRefused::Unknown)));
    }

    /// Without an acknowledgement (a surrendered result, or one whose
    /// acknowledgement is uncertain) a report is never evicted or expired,
    /// whatever the demand; an acknowledged one is evicted only for actual
    /// demand, oldest first, and expired explicitly only once eligible.
    #[test]
    fn only_acknowledged_unpinned_reports_are_evicted() {
        let ledger = ledger(CAPACITY);
        let (notified, eligible) = counting();
        let store = ReportStore::new(Arc::clone(&ledger), eligible);
        let ids: Vec<ResultId> = (1..=3).map(|job| ResultId { session: 1, job }).collect();
        for id in &ids {
            let report = CompletedReport::build("succeeded", None, None, share(&ledger, facts(&[(1, "x.png")], &[]))).unwrap();
            store.publish(*id, report).unwrap();
        }
        let one = ledger.in_use(Resource::Reports).bytes / 3;
        // Demand that fits needs no eviction.
        assert_eq!(store.relieve(one), 0);
        store.acknowledged(ids[1]);
        assert_eq!(notified.load(std::sync::atomic::Ordering::SeqCst), 1);
        assert_eq!(store.relieve(CAPACITY), 1, "only the acknowledged one");
        assert_eq!(store.len(), 2);
        assert_eq!(store.expire(ids[0]), Err(ReportRefused::Ineligible), "unacknowledged (surrendered or uncertain)");
        store.acknowledged(ids[2]);
        assert_eq!(store.expire(ids[2]), Ok(()));
        assert_eq!(store.len(), 1);
        assert_eq!(ledger.in_use(Resource::Reports).bytes, one);
    }

    /// The identities a committed round delivered are kept as delivered and
    /// paged with their ordinal and role; a marker-less receipt keeps them
    /// unknown, contradicted records deliver none and say why, and a round
    /// that did not commit has none.
    #[test]
    fn registration_identities_are_reported_as_delivered() {
        use crate::persistence::generated::Role;
        let ledger = ledger(CAPACITY);
        let mut kept = share(&ledger, facts(&[(1, "x.png")], &[("a.cbz", "jpg"), ("b.cbz", "jpg")]));
        assert_eq!(kept.identity_limit(), 4);
        kept.identities = Some(Captured::Recorded(vec![
            RegisteredIdentity { ordinal: 0, role: Role::Artifact, id: 9_007_199_254_740_991 },
            RegisteredIdentity { ordinal: 0, role: Role::Asset, id: 12 },
            RegisteredIdentity { ordinal: 2, role: Role::Artifact, id: 5 },
        ]));
        let report = CompletedReport::build("succeeded", None, None, kept).unwrap();
        assert_eq!((report.summary().identities, report.summary().identity_count), ("recorded", 3));
        let page = report.page(Section::Identities, Cursor::default()).unwrap();
        assert_eq!(
            serde_json::from_slice::<Value>(&page.items).unwrap(),
            json!([
                { "ordinal": 0, "role": "artifact", "entity_id": 9_007_199_254_740_991i64 },
                { "ordinal": 0, "role": "asset", "entity_id": 12 },
                { "ordinal": 2, "role": "artifact", "entity_id": 5 },
            ])
        );
        for (captured, state) in [
            (Some(Captured::Unknown), "unknown"),
            (Some(Captured::Inconsistent("contradicted")), "inconsistent"),
            (None, "not_registered"),
        ] {
            let mut kept = share(&ledger, facts(&[(1, "x.png")], &[("a.cbz", "jpg")]));
            kept.identities = captured;
            let report = CompletedReport::build("succeeded", None, None, kept).unwrap();
            assert_eq!((report.summary().identities, report.summary().identity_count), (state, 0), "{state}");
            assert_eq!(report.page(Section::Identities, Cursor::default()).unwrap().total, 0);
            assert_eq!(report.summary().diagnostics, usize::from(state == "inconsistent"));
        }
    }

    /// Cursors a page never gave are refused, never restarted from: an
    /// offset outside a diagnostic, or at the section's end.
    #[test]
    fn cursors_are_validated_strictly() {
        let ledger = ledger(CAPACITY);
        let generated = interrupted(vec![], Some("abc".to_owned()));
        let report =
            CompletedReport::build("failed", None, Some(&generated), share(&ledger, facts(&[(1, "x.png")], &[]))).unwrap();
        for cursor in [Cursor { position: 1, offset: 1 }, Cursor { position: 0, offset: 3 }, Cursor { position: 2, offset: 0 }] {
            assert_eq!(report.page(Section::Diagnostics, cursor), Err(ReportRefused::Cursor), "{cursor:?}");
        }
        assert_eq!(report.page(Section::Sources, Cursor { position: 0, offset: 1 }), Err(ReportRefused::Cursor));
        assert_eq!(report.page(Section::Diagnostics, Cursor { position: 1, offset: 0 }).unwrap().items, b"[]");
    }

    /// Facts are kept as authorized, with full-width ids, and members are
    /// derived per page from them; a later catalogue change cannot reach a
    /// completed report, which holds no catalogue reference.
    #[test]
    fn pages_derive_members_and_keep_original_facts() {
        let ledger = ledger(CAPACITY);
        let sources: Vec<(i64, String)> = (0..300).map(|n| (i64::MAX - n, format!("dir/ß{n}.webp"))).collect();
        let borrowed: Vec<(i64, &str)> = sources.iter().map(|(id, path)| (*id, path.as_str())).collect();
        let facts = facts(&borrowed, &[("a.zip", "jpg"), ("b.7z", "png")]);
        let report = CompletedReport::build("succeeded", None, None, share(&ledger, facts)).unwrap();
        assert_eq!(report.summary().members, 600);
        let mut cursor = Cursor::default();
        let mut seen = Vec::new();
        loop {
            let page = report.page(Section::Members, cursor).unwrap();
            assert!(page.items.len() <= PAGE_CONTENT_BYTES);
            let items: Vec<Value> = serde_json::from_slice(&page.items).unwrap();
            seen.extend(items);
            match page.next {
                Some(next) => cursor = next,
                None => break,
            }
        }
        assert_eq!(seen.len(), 600);
        assert_eq!(seen[0]["name"], "dir/ß0.jpg");
        assert_eq!(seen[0]["asset_id"], json!(i64::MAX));
        assert_eq!(seen[300]["name"], "dir/ß0.png");
        assert_eq!(seen[599]["source_path"], "dir/ß299.webp");
        let sources = report.page(Section::Sources, Cursor { position: 299, offset: 0 }).unwrap();
        assert_eq!(sources.json()["items"][0]["asset_id"], json!(i64::MAX - 299));
        assert_eq!(report.page(Section::Sources, Cursor { position: 301, offset: 0 }), Err(ReportRefused::Cursor));
    }

    /// A long diagnostic of escaping-heavy Unicode is delivered whole, in
    /// character-safe chunks within the page bound.
    #[test]
    fn long_diagnostics_are_chunked_losslessly() {
        let ledger = ledger(CAPACITY);
        // Mostly a control character, escaped as six bytes each: far more
        // than one page once encoded, within the diagnostic bound raw.
        let unit = "\u{1}\u{1}\u{1}\u{1}\u{1}\u{1}\"é€😀";
        let text: String = std::iter::repeat(unit).take(DIAGNOSTIC_BYTES / unit.len()).collect();
        let encoded = serde_json::to_string(&text).unwrap().len();
        assert!(text.len() <= DIAGNOSTIC_BYTES && encoded > PAGE_CONTENT_BYTES, "{} raw, {encoded} encoded", text.len());
        let generated = interrupted(vec![], Some(text.clone()));
        let report =
            CompletedReport::build("failed", None, Some(&generated), share(&ledger, facts(&[(1, "x.png")], &[])))
                .unwrap();
        let mut cursor = Cursor::default();
        let mut joined = String::new();
        let mut pages = 0;
        loop {
            let page = report.page(Section::Diagnostics, cursor).unwrap();
            assert!(page.items.len() <= PAGE_CONTENT_BYTES, "{}", page.items.len());
            let items: Vec<Value> = serde_json::from_slice(&page.items).unwrap();
            for item in items {
                joined.push_str(item["text"].as_str().unwrap());
            }
            pages += 1;
            match page.next {
                Some(next) => cursor = next,
                None => break,
            }
        }
        assert!(pages > 1, "{pages} page(s) for {} bytes", text.len());
        assert_eq!(joined, text);
        assert_eq!(
            report.page(Section::Diagnostics, Cursor { position: 0, offset: 13 }),
            Err(ReportRefused::Cursor),
            "inside a character"
        );
    }

    /// The bound of a maximal Archive report fits the approved capacity on
    /// its own, at either extreme of how a 32 MiB specification can be
    /// spent: 60,000 plans (the affected-path limit) whose paths take the
    /// rest of the text, each with a maximal detail, and one source; or one
    /// plan and a selection of the densest sources (a one-digit id and a
    /// five-byte path, ten bytes of text each). Three maximal diagnostics and
    /// the longest settings are counted either way.
    #[test]
    fn a_maximal_report_fits_the_approved_capacity() {
        const SPECIFICATION: u64 = 32 << 20;
        const SETTINGS: u64 = 80;
        let facts = |sources: u64, source_paths: u64, plans: u64, plan_path: u64| {
            allocation(source_paths)
                + allocation(sources * std::mem::size_of::<(Option<i64>, u32)>() as u64)
                + allocation(plans * std::mem::size_of::<PlanFact>() as u64)
                + allocation(64)
                + plans * (allocation(plan_path) + allocation(SETTINGS))
        };
        // A plan takes at least 90 bytes of text beside its path.
        let plan_path = SPECIFICATION / 60_000 - 90;
        let many_plans = report_need(facts(1, 5, 60_000, plan_path), std::iter::repeat_n(plan_path as usize, 60_000));
        let sources = SPECIFICATION / 10;
        let many_sources = report_need(facts(sources, sources * 5, 1, 64), std::iter::once(64));
        for (name, need) in [("60,000 plans", many_plans), ("densest selection", many_sources)] {
            assert!(need.bytes <= CAPACITY, "{name}: {} > {CAPACITY}", need.bytes);
            println!("maximal report bound, {name}: {} of {CAPACITY}", need.bytes);
        }
    }

    /// A same-result publication is refused and the first report kept.
    #[test]
    fn a_report_is_published_once() {
        let ledger = ledger(CAPACITY);
        let store = ReportStore::new(Arc::clone(&ledger), || {});
        let first = CompletedReport::build("succeeded", None, None, share(&ledger, facts(&[(1, "x.png")], &[]))).unwrap();
        let second = CompletedReport::build("succeeded", None, None, share(&ledger, facts(&[(1, "x.png")], &[]))).unwrap();
        store.publish(ID, first).unwrap();
        let refused = store.publish(ID, second).unwrap_err();
        drop(refused);
        assert_eq!(store.len(), 1);
        assert_eq!(store.summary(ID).unwrap().sources, 1);
    }
}
