//! A durable Watermark on the permanent engine, as the `watermark_create` job:
//! the steps before and around its codec phases ([`super::resumable`]), from
//! its gate to its owned staging result, which the shared physical execution
//! publishes (`crate::generated::resumable`), the shared registration registers
//! in one transaction (`crate::generated::registration`) and the shared cleanup
//! settles (`crate::generated::cleanup`). Its complete result is the job's own.
//!
//! **How it waits** is how the Archive staging waits
//! (`crate::archive::resumable`): for its settlement capacity with its claims,
//! for every database command and for every codec unit it suspends holding no
//! worker, and it keeps a codec unit for one codec work alone, until that child
//! has been reaped.
//!
//! **Authority.** It takes no project grant. It reads its sources and writes its
//! destinations, and the sources it deletes, under claims of exactly those names
//! ([`WatermarkSpecification`]), so other work of the project goes on beside it.
//! What it was submitted with is verified in one transaction once the claims are
//! granted, before anything of the project is accessed (EA-16R, F5, EA-13), and
//! the project again with every admission.
//!
//! **Each output on its own, or the whole batch.** An image or archive that is
//! refused or fails leaves the others as they are, as the Archive's do. A batch
//! that deletes sources is one thing ([`super::removal`]): a source is gone only
//! once everything made of it is there and registered, and whatever keeps the
//! batch from that, every file is as it was. So such a batch ends at the first
//! output that is refused or fails, before anything is published.

use std::sync::Arc;

use serde_json::json;

use super::removal;
use super::resumable::{Context, Phase, Phases};
use super::specification::{Shared, WatermarkRequest, WatermarkSpecification};
use super::{CREATE, REMOVING};
use crate::codec::Codec;
use crate::durable::resumable::{self, Command, Operation, Prepared};
use crate::durable::{OperationSpec, Scope};
use crate::filesystem::workspace::FsError;
use crate::generated::authorization::{project_current, project_owned};
use crate::generated::cleanup::Cleanup;
use crate::generated::resumable::{Batch, Planned, Publish, Registrar};
use crate::generated::{self, Authorization, Publication, Unstaged, registration, result};
use crate::jobs::{
    Completion, Continuation, Decision, Declared, Execution, Footprint, Identity, Need, Next, Reservation, Resource,
    Specification, Wait, WriteClass, WriteOutcome, Written, codec_unit,
};
use crate::persistence::PersistenceError;
use crate::persistence::conversions::published_refusal;
use crate::persistence::records::{OperationId, PendingObligation, Write};
use crate::recovery::job::{Composition, project_marker};
use crate::reports::{Members, OriginalFacts, ReportShare, report_need};
use crate::specification::{self, Validated};

/// What the Identify transaction decided: the operation's identifier, or that
/// the project facts went stale while it waited.
enum Identified {
    Operation(OperationId),
    Stale(String),
}

/// What the Verify transaction decided, under the granted reads and before
/// anything of the project is accessed: every fact the operation was submitted
/// with still holds; one went stale; or an outstanding durable obligation of
/// another operation affects a source.
enum Verified {
    Current,
    Stale(String),
    Pending(PendingObligation),
}

/// What the continuation waits for while it is suspended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Waiting {
    Settlement,
    Verify,
    Settle,
    Identify,
    Command(Command),
    Codec,
}

/// The durable Watermark of project grant `grant` as continuation steps (see
/// the module documentation).
pub struct StageWatermarks {
    composition: Arc<Composition>,
    codec: Arc<Codec>,
    grant: String,
    /// Receives the operation once its outputs are public, where no source is
    /// deleted.
    registrar: Option<Registrar>,
    waiting: Option<Waiting>,
    specification: Option<Shared>,
    scope: Option<Arc<Scope>>,
    operation: Option<Operation>,
    phases: Option<Phases>,
    request: Option<Reservation>,
    outcomes: Option<Reservation>,
    /// The structural reservation of the shared generated chain.
    structure: Option<Reservation>,
    /// The settlement capacity granted with the reads, until the Verify
    /// transaction decides.
    granted: Option<Reservation>,
    /// The settlement epoch read before the Verify transaction was submitted.
    observed: u64,
    obligation: Option<PendingObligation>,
    unprepared: Option<FsError>,
    /// What a test watches and breaks of the publication and the removal.
    #[cfg(test)]
    pub(crate) probe: Option<generated::resumable::Probe>,
    #[cfg(test)]
    pub(crate) watch: removal::Watch,
}

/// The durable Watermark of project grant `grant`, whole: each part hands its
/// owned state to the next, a superseded incumbent is disposed of only once its
/// replacement's registration committed ([`generated::disposition`]), and the
/// last step installs the complete result.
pub fn create(composition: Arc<Composition>, codec: Arc<Codec>, grant: String) -> StageWatermarks {
    let cleaned: registration::Successor =
        Box::new(|registered| Box::new(Cleanup::live(registered, Arc::new(generated::disposition), result::settling())));
    StageWatermarks::new(composition, codec, grant, registration::registering(cleaned))
}

/// The items the publication of an output records at most: its publication, or
/// the capture of an incumbent and its replacement.
fn items(publication: &Publication) -> usize {
    if publication.incumbent.is_some() { 2 } else { 1 }
}

/// The settlement, structural and report capacity of `specification`, known
/// before any of its destinations is looked up.
fn needs(specification: &WatermarkSpecification) -> Vec<(Resource, Need)> {
    let request = &specification.request;
    let bound = request.publications.iter().map(items).sum::<usize>() + request.removed.len();
    let outputs = request.publications.iter().enumerate().map(|(index, publication)| Planned {
        path: request.path(index).len(),
        context: publication.context_bytes(),
        items: items(publication),
    });
    let removals = request.removed.iter().map(|removed| Planned { path: request.removed_path(removed).len(), context: 0, items: 1 });
    let mut needs =
        generated::resumable::needs::<Shared>(bound, outputs.chain(removals), request.registration.as_str().len());
    if !request.removed.is_empty() {
        needs.push((Resource::Structures, Need::new(0, removal::HELD_BYTES)));
    }
    needs.push((Resource::Reports, report(request)));
    needs
}

/// The normalized settings of output `index` as its report keeps them:
/// canonical JSON.
fn settings(request: &WatermarkRequest, index: usize) -> String {
    let deletes = |source: u32| request.removed.binary_search_by_key(&source, |removed| removed.source).is_ok();
    match (request.outputs.get(index), &request.publications[index].authorization) {
        (Some(output), Authorization::Watermark(image)) => json!({
            "deletes_source": deletes(output.source),
            "format": output.format,
            "max_dimension": output.max_dimension,
            "source": image.source.0,
            "variant": image.variant,
        }),
        _ => {
            let archive = &request.archives[index - request.outputs.len()];
            let (image, quality) = match archive.member {
                crate::archive::MemberFormat::Webp { quality, .. } => ("webp", Some(quality)),
                crate::archive::MemberFormat::Jpeg { quality } => ("jpeg", Some(quality)),
                crate::archive::MemberFormat::Png => ("png", None),
            };
            json!({
                "format": archive.container.extension(),
                "image_format": image,
                "members": archive.members(&request.sources),
                "quality": quality,
            })
        }
    }
    .to_string()
}

/// The [`Resource::Reports`] the report of `request` needs at most, from the
/// facts it will keep, measured without making them.
fn report(request: &WatermarkRequest) -> Need {
    use crate::specification::allocation;
    let sources = &request.sources;
    let paths: usize = (0..sources.len()).map(|index| sources.path(index).len()).sum();
    let plans = request.publications.len();
    let facts = allocation(paths as u64)
        + allocation((sources.len() * std::mem::size_of::<(Option<i64>, u32)>()) as u64)
        + allocation((plans * std::mem::size_of::<crate::reports::PlanFact>()) as u64)
        + allocation(sources.owner().len() as u64)
        + (0..plans)
            .map(|index| allocation(request.path(index).len() as u64) + allocation(settings(request, index).len() as u64))
            .sum::<u64>();
    report_need(facts, (0..plans).map(|index| request.path(index).len()))
}

/// The original authorized facts of `request` (EA-16R).
fn facts(request: &WatermarkRequest) -> Result<OriginalFacts, String> {
    let sources = &request.sources;
    OriginalFacts::new(
        CREATE.operation,
        request.project.id,
        Some(sources.owner()),
        (0..sources.len()).map(|index| (Some(sources.ids[index]), sources.path(index))),
        (0..request.publications.len()).map(|index| (request.path(index).to_owned(), settings(request, index), "")),
        Members::None,
    )
}

impl StageWatermarks {
    pub fn new(composition: Arc<Composition>, codec: Arc<Codec>, grant: String, registrar: Registrar) -> StageWatermarks {
        StageWatermarks {
            composition,
            codec,
            grant,
            registrar: Some(registrar),
            waiting: None,
            specification: None,
            scope: None,
            operation: None,
            phases: None,
            request: None,
            outcomes: None,
            structure: None,
            granted: None,
            observed: 0,
            obligation: None,
            unprepared: None,
            #[cfg(test)]
            probe: None,
            #[cfg(test)]
            watch: removal::Watch::default(),
        }
    }

    /// What its durable operation is recorded as.
    fn kind_of(request: &WatermarkRequest) -> &'static generated::Kind {
        if request.removed.is_empty() { &CREATE } else { &REMOVING }
    }

    fn wait(mut self: Box<Self>, waiting: Waiting, wait: Wait) -> Next {
        self.waiting = Some(waiting);
        Next::Await(self, wait)
    }

    fn send(mut self: Box<Self>, waiting: Waiting) -> Next {
        let Some(reservation) = self.request.take() else {
            return Next::Done(Err("the staging holds no database request unit".to_owned()));
        };
        let class = match waiting {
            Waiting::Command(command) => command.class(),
            _ => WriteClass::Ordinary,
        };
        self.wait(waiting, Wait::Write { class, reservation })
    }

    /// The first step: decodes and validates the specification within the
    /// claim its job was selected with, keeps exactly what it retains, and
    /// waits for its whole settlement capacity together with its claims. It
    /// observes nothing physical: what it looked up before its claims could
    /// change before they are granted. A specification whose every output the
    /// planner skipped has nothing to render, publish or register.
    fn authorized(mut self: Box<Self>, execution: &Execution<'_>, specification: Specification) -> Next {
        let Specification { declared, bytes, reservation: Some(storage), .. } = specification else {
            return Next::Done(Err("the specification holds no specification capacity".to_owned()));
        };
        let decoded = WatermarkRequest::decode(&bytes, &self.grant, self.composition.names(), &|| execution.stop_requested());
        drop(bytes);
        let request = match decoded {
            Ok(Some(request)) if !execution.stop_requested() => request,
            Ok(_) => return self.stopped(),
            Err(error) => return Next::Done(Err(error)),
        };
        let affected = request.affected_paths();
        if affected > declared.paths {
            return Next::Done(Err(format!(
                "the specification affects {affected} paths, more than the {} it declared",
                declared.paths
            )));
        }
        if request.publications.is_empty() {
            return Next::Done(Ok(()));
        }
        let validated = WatermarkSpecification::new(request, Arc::clone(&self.composition), &self.grant);
        let retained = validated.retained_bytes();
        match Validated::keep(validated, retained, storage) {
            Ok(validated) => self.specification = Some(Arc::new(validated)),
            Err(error) => return Next::Done(Err(error)),
        }
        self.authorize()
    }

    /// Asks for the settlement capacity and the claims, whole; again after an
    /// obligation another job owned was settled.
    fn authorize(mut self: Box<Self>) -> Next {
        let Some(specification) = self.specification.as_ref() else {
            return Next::Done(Err("the staging holds no validated specification".to_owned()));
        };
        let needs = needs(specification.get());
        let footprint: Arc<dyn Footprint> = specification.clone();
        self.obligation = None;
        self.wait(Waiting::Settlement, Wait::Authorize { needs, footprint })
    }

    /// The capacity and the claims are granted: one transaction verifies what
    /// the operation was submitted with, before the project is accessed.
    fn verify(mut self: Box<Self>, execution: &Execution<'_>, mut reservation: Reservation) -> Next {
        if execution.stop_requested() {
            drop(reservation);
            return self.stopped();
        }
        let Ok(request) = reservation.split(Resource::DatabaseRequests, Need::count(1)) else {
            return Next::Done(Err("the reservation holds no database request unit".to_owned()));
        };
        self.observed = execution.settlement_epoch();
        self.granted = Some(reservation);
        self.request = Some(request);
        self.send(Waiting::Verify)
    }

    /// An obligation on a source is waited for where a job owns it, holding
    /// neither claims nor capacity; one that no job owns cannot settle in this
    /// session without a recovery, and ends the staging (EA-13).
    fn verified(mut self: Box<Self>, execution: &Execution<'_>, decision: Decision) -> Next {
        match decision.take::<Verified>() {
            Some(Verified::Current) => self.executing(execution),
            Some(Verified::Stale(stale)) => Next::Done(Err(stale)),
            Some(Verified::Pending(obligation)) => {
                drop((self.granted.take(), self.request.take()));
                execution.release_footprint();
                let wait = Wait::Settle {
                    generation: obligation.generation.as_str().into(),
                    operation: obligation.operation_id.as_str().into(),
                    observed: self.observed,
                };
                self.obligation = Some(obligation);
                self.wait(Waiting::Settle, wait)
            }
            None => Next::Done(Err("the verification committed without its decision".to_owned())),
        }
    }

    fn unresolved(self: Box<Self>) -> Next {
        Next::Done(Err(match &self.obligation {
            Some(obligation) => format!(
                "unresolved recovery dependency: item {} of operation {} of generation {} is pending and no job owns the operation; a recovery must settle it before this Watermark can read its sources (nothing was recorded or staged)",
                obligation.ordinal,
                obligation.operation_id.as_str(),
                obligation.generation
            ),
            None => "unresolved recovery dependency: an outstanding obligation affects the sources".to_owned(),
        }))
    }

    /// Everything submitted still holds: only now the project is opened, its
    /// ownership marker compared with the submitted token, the managed Watermark
    /// opened, and the destinations looked up. The report's capacity passes to
    /// the job's result owner with the operation's original facts, before
    /// anything physical (EA-15).
    fn executing(mut self: Box<Self>, execution: &Execution<'_>) -> Next {
        let (Some(specification), Some(mut reservation)) = (self.specification.as_ref(), self.granted.take()) else {
            return Next::Done(Err("the staging holds no settlement capacity".to_owned()));
        };
        let request = &specification.get().request;
        let scope = match self.composition.project_scope(&request.project, generated::WORKSPACE_BYTES) {
            Ok(scope) => Arc::new(scope),
            Err(error) => return Next::Done(Err(error)),
        };
        match project_marker(scope.root()) {
            Ok(Ok(marker)) if marker == request.sources.owner() => {}
            Ok(Ok(_)) => {
                return Next::Done(Err("stale authorization: the project directory's ownership marker names another owner".to_owned()));
            }
            Ok(Err(why)) => {
                return Next::Done(Err(format!("stale authorization: the project directory's ownership marker {why}")));
            }
            Err(error) => return Next::Done(Err(format!("the project directory's ownership marker cannot be read: {error}"))),
        }
        let watermark = match self.composition.open_watermark(&request.watermark) {
            Ok(watermark) => watermark,
            Err(error) => return Next::Done(Err(error)),
        };
        let destinations = match generated::eligible(scope.root(), &CREATE, request.destinations(), execution) {
            Ok(Some(destinations)) => destinations,
            Ok(None) => return self.stopped(),
            Err(error) => return Next::Done(Err(error)),
        };
        if !request.removed.is_empty()
            && let Some(Unstaged { detail, .. }) = destinations.iter().find_map(|found| found.as_ref().err())
        {
            return Next::Done(Err(detail.clone()));
        }
        let held = reservation.holds(Resource::Reports);
        let Ok(reports) = reservation.split(Resource::Reports, held) else {
            unreachable!("split exactly what it holds");
        };
        let share = match facts(request) {
            Ok(facts) => Box::new(ReportShare::new(facts, reports)),
            Err(error) => return Next::Done(Err(error)),
        };
        if execution.reserve_report(share).is_err() {
            return Next::Done(Err("the operation's report ownership could not be handed to its result".to_owned()));
        }
        let held = reservation.holds(Resource::Structures);
        let Ok(structure) = reservation.split(Resource::Structures, held) else {
            unreachable!("split exactly what it holds");
        };
        self.structure = Some(structure);
        self.outcomes = Some(reservation);
        self.phases = Some(Phases::new(watermark, destinations));
        self.scope = Some(scope);
        self.send(Waiting::Identify)
    }

    fn written(mut self: Box<Self>, execution: &Execution<'_>, waiting: Waiting, written: Written) -> Next {
        self.request = Some(written.reservation);
        let decision = match written.outcome {
            WriteOutcome::Committed(decision) => decision,
            not_committed => {
                let why = match not_committed {
                    WriteOutcome::Failed(fault) | WriteOutcome::Unsettled(fault) => fault.detail,
                    WriteOutcome::NotAttempted(refusal) => format!("not attempted: {refusal:?}"),
                    WriteOutcome::Committed(_) => unreachable!("matched above"),
                };
                // Nothing is staged before the preparation commits: a failure
                // leaves at most a record in `preparing` without a directory,
                // which recovery reconciles.
                return match waiting {
                    Waiting::Command(Command::Unprepared) => self.failed_preparation(),
                    _ => Next::Done(Err(format!("the operation could not be recorded ({waiting:?}): {why}"))),
                };
            }
        };
        match waiting {
            Waiting::Verify => self.verified(execution, decision),
            Waiting::Identify => self.identified(execution, decision),
            Waiting::Command(Command::Prepare) => match self.operation.as_mut().map(Operation::prepared) {
                Some(Prepared::Ready) if execution.stop_requested() => self.stopped(),
                Some(Prepared::Ready) => self.step(execution, |phases, cx| phases.start(cx, execution)),
                Some(Prepared::Failed { error, settle }) => {
                    self.unprepared = Some(error);
                    if settle { self.send(Waiting::Command(Command::Unprepared)) } else { self.failed_preparation() }
                }
                None => Next::Done(Err("no operation was prepared".to_owned())),
            },
            Waiting::Command(Command::Unprepared) => self.failed_preparation(),
            other => Next::Done(Err(format!("a write completed that the staging did not wait for: {other:?}"))),
        }
    }

    /// The operation's identifier is decided: the job takes its ownership
    /// before anything of it is recorded, and records its preparation.
    fn identified(mut self: Box<Self>, execution: &Execution<'_>, decision: Decision) -> Next {
        let id = match decision.take::<Identified>() {
            Some(Identified::Operation(id)) => id,
            Some(Identified::Stale(stale)) => return Next::Done(Err(stale)),
            None => return Next::Done(Err("the operation's identifier was not decided".to_owned())),
        };
        let (Some(specification), Some(scope)) = (self.specification.as_ref(), self.scope.as_ref()) else {
            return Next::Done(Err("the staging holds no project scope".to_owned()));
        };
        let request = &specification.get().request;
        let generation = self.composition.generation();
        // A fresh identifier is owned by nobody; a refusal means only that
        // the session is retiring.
        let authority = match execution.own(&generation, id.as_str()) {
            Ok(owned) => owned.into_authority(),
            Err(refused) => return Next::Done(Err(format!("the operation could not be owned: {refused:?}"))),
        };
        let spec = OperationSpec {
            id,
            label: Self::kind_of(request).label.to_owned(),
            registration_context: Some(request.registration.as_str().to_owned()),
        };
        match Operation::preparing(Arc::clone(scope), generation, spec, generated::WORKSPACE_BYTES, authority) {
            Ok(operation) => self.operation = Some(operation),
            Err(error) => return Next::Done(Err(error.to_string())),
        }
        self.send(Waiting::Command(Command::Prepare))
    }

    fn failed_preparation(mut self: Box<Self>) -> Next {
        Next::Done(Err(self
            .unprepared
            .take()
            .map_or_else(|| "the private directory was not created".to_owned(), |error| error.to_string())))
    }

    /// Runs `step` of the codec phases in the operation's directory and acts on
    /// what it established.
    fn step(mut self: Box<Self>, execution: &Execution<'_>, step: impl FnOnce(Phases, &Context<'_>) -> Phase) -> Next {
        let phase = match (
            self.phases.take(),
            self.specification.as_ref(),
            self.scope.as_ref(),
            self.operation.as_ref().and_then(Operation::area),
        ) {
            (Some(phases), Some(specification), Some(scope), Some(area)) => {
                let request = &specification.get().request;
                step(phases, &Context { area, sources: scope.root(), codec: &self.codec, request })
            }
            _ => Phase::Failed("the staging holds no prepared operation".to_owned()),
        };
        match phase {
            Phase::Codec(phases) => {
                self.phases = Some(phases);
                self.wait(Waiting::Codec, codec_unit())
            }
            Phase::Staged(outputs) => self.complete(execution, outputs),
            Phase::Stopped => self.ended(None),
            Phase::Failed(error) => self.ended(Some(error)),
        }
    }

    /// Every output has its outcome: no source is read any more, so the reads
    /// are given up, and the shared physical execution receives the batch.
    fn complete(mut self: Box<Self>, execution: &Execution<'_>, outputs: Vec<Result<generated::resumable::Candidate, Unstaged>>) -> Next {
        execution.release_reads();
        let (Some(operation), Some(specification), Some(request), Some(outcomes), Some(structure), Some(registrar)) = (
            self.operation.take(),
            self.specification.take(),
            self.request.take(),
            self.outcomes.take(),
            self.structure.take(),
            self.registrar.take(),
        ) else {
            return Next::Done(Err("the staging result is incomplete".to_owned()));
        };
        let planned = &specification.get().request;
        let kind = Self::kind_of(planned);
        let removes = planned.removed.len();
        let staged: usize = planned
            .publications
            .iter()
            .zip(&outputs)
            .filter(|(_, output)| output.is_ok())
            .map(|(publication, _)| items(publication))
            .sum();
        let shared = Arc::clone(&specification);
        let batch =
            Batch { kind, operation, outputs, plan: Validated::shared(specification), request, outcomes, items: staged + removes, structure };
        #[cfg(test)]
        let watch = std::mem::take(&mut self.watch);
        let registrar: Registrar = if removes == 0 {
            registrar
        } else {
            Box::new(move |ready| {
                let removing = removal::Removing::new(ready, shared);
                #[cfg(test)]
                let removing = removing.watched(watch);
                Box::new(removing)
            })
        };
        let publish = Publish::new(batch, registrar);
        #[cfg(test)]
        let publish = match self.probe.take() {
            Some(probe) => publish.probed(probe),
            None => publish,
        };
        Next::Await(Box::new(publish), Wait::Yield)
    }

    /// Ends the job before anything was published: a stop (`None`) or `error`.
    /// Its phases removed what they staged; the operation's record stays
    /// `preparing` with its marker-bound directory, which recovery clears.
    fn ended(self: Box<Self>, error: Option<String>) -> Next {
        if let Some(operation) = &self.operation {
            use std::io::Write as _;
            let _ = writeln!(
                std::io::stderr(),
                "creatorcrate-native-worker: {} {}: staging {}; its preparation is left to recovery",
                CREATE.operation,
                operation.id().as_str(),
                if error.is_some() { "failed" } else { "stopped" },
            );
        }
        Next::Done(error.map_or(Ok(()), Err))
    }

    fn stopped(self: Box<Self>) -> Next {
        self.ended(None)
    }

    /// What the Verify transaction finds of everything the operation was
    /// submitted with, as `w` reads it.
    fn verification(&self, w: &Write<'_>, specification: &WatermarkSpecification) -> Result<Verified, PersistenceError> {
        let request = &specification.request;
        let project = &request.project;
        if let Err(stale) = project_current(w, project)? {
            return Ok(Verified::Stale(stale));
        }
        if let Err(stale) = project_owned(w, project, request.sources.owner())? {
            return Ok(Verified::Stale(stale));
        }
        if let Err(stale) = crate::archive::resumable::selection_current(w, project.id, &request.sources)? {
            return Ok(Verified::Stale(stale));
        }
        let deleted = request.removed.iter().map(|removed| request.sources.ids[removed.source as usize]);
        let published = w.published_assets(project.id, deleted)?;
        if !published.is_empty() {
            return Ok(Verified::Stale(published_refusal(&published)));
        }
        let pending = w.first_pending_effect(Some(project.id), self.composition.root_label(), &mut |effect, path, source| {
            crate::archive::resumable::affects(specification, effect, path, source)
        })?;
        Ok(pending.map_or(Verified::Current, Verified::Pending))
    }
}

impl Continuation for StageWatermarks {
    fn kind(&self) -> &'static str {
        CREATE.operation
    }

    /// The complete claim of a specification of the declared size, by the bound
    /// of an Archive's, which holds for it too ([`super::specification`]).
    fn specification_claim(&self, declared: Declared) -> u64 {
        specification::archive_claim(declared.bytes)
    }

    /// No project grant: claims of the names it reads and writes.
    fn phased(&self) -> bool {
        true
    }

    fn identity(&self) -> Identity {
        Identity {
            generation: Some(self.composition.generation().into()),
            operation: self.operation.as_ref().map(|operation| operation.id().as_str().into()),
            phase: match self.waiting {
                Some(Waiting::Settlement) => "authorizing",
                Some(Waiting::Verify) => "verify",
                Some(Waiting::Settle) => "awaiting_settlement",
                Some(Waiting::Identify) => "identify",
                Some(Waiting::Command(command)) => command.name(),
                Some(Waiting::Codec) => self.phases.as_ref().map_or("codec", Phases::phase),
                None => "staging",
            },
            item: self.phases.as_ref().and_then(Phases::item),
        }
    }

    fn resume(mut self: Box<Self>, execution: &Execution<'_>, completion: Completion) -> Next {
        match (self.waiting.take(), completion) {
            (None, Completion::Authorized(specification)) => self.authorized(execution, specification),
            (Some(Waiting::Settlement), Completion::Reserved(reservation)) => self.verify(execution, reservation),
            (Some(Waiting::Settlement), Completion::Unauthorized) => {
                self.ended(Some("the staging's claims can never be granted as asked".to_owned()))
            }
            (Some(Waiting::Settle), Completion::Settled) => self.authorize(),
            (Some(Waiting::Settle), Completion::Unowned) => self.unresolved(),
            (Some(Waiting::Codec), Completion::Reserved(unit)) => self.step(execution, |phases, cx| phases.granted(cx, execution, unit)),
            (Some(Waiting::Codec), Completion::Unreservable(exhausted)) => {
                self.step(execution, |phases, cx| phases.failed(cx, format!("a codec unit can never be reserved: {exhausted}")))
            }
            (Some(Waiting::Codec), Completion::Stopped | Completion::Retired) => self.step(execution, |phases, cx| phases.stopped(cx)),
            (Some(_), Completion::Unreservable(exhausted)) => {
                self.ended(Some(format!("the operation's settlement capacity can never be reserved: {exhausted}")))
            }
            (Some(_), Completion::Stopped | Completion::Retired) => self.stopped(),
            (Some(waiting), Completion::Written(written)) => self.written(execution, waiting, written),
            (None, _) => Next::Done(Err("a Watermark is admitted only gated".to_owned())),
            (waiting, completion) => self.ended(Some(format!("the staging waited for {waiting:?} and resumed with {completion:?}"))),
        }
    }

    fn write(&self, w: &Write<'_>) -> Result<Decision, PersistenceError> {
        let Some(specification) = self.specification.as_ref() else {
            return Err(PersistenceError::Conflict("the staging has no specification".to_owned()));
        };
        let specification = specification.get();
        match self.waiting {
            Some(Waiting::Verify) => self.verification(w, specification).map(Decision::new),
            // The project facts are revalidated under the claims, before
            // anything of the operation is recorded or staged.
            Some(Waiting::Identify) => {
                let request = &specification.request;
                if let Err(stale) = project_current(w, &request.project)? {
                    return Ok(Decision::new(Identified::Stale(stale)));
                }
                if let Err(stale) = project_owned(w, &request.project, request.sources.owner())? {
                    return Ok(Decision::new(Identified::Stale(stale)));
                }
                let id = resumable::identify(w)?
                    .take::<OperationId>()
                    .ok_or_else(|| PersistenceError::Conflict("no identifier was decided".to_owned()))?;
                Ok(Decision::new(Identified::Operation(id)))
            }
            Some(Waiting::Command(command)) => match self.operation.as_ref() {
                Some(operation) => operation.write(command, None, w),
                None => Err(PersistenceError::Conflict("the staging has no operation".to_owned())),
            },
            _ => Err(PersistenceError::Conflict("the staging has no pending command".to_owned())),
        }
    }
}

#[cfg(test)]
mod tests;
