//! Archive staging executed as continuation steps on the permanent engine
//! (AP-01, AP-07, AR-01): the staging half of the durable Archive operation,
//! from its gate to the owned staging result ([`Staged`]) that the
//! operation's publication receives as the job's next continuation.
//!
//! Each plan is staged in its own workspace, in plan order: its members
//! rendered in order (the two halves of `Render`), its container encoded
//! and, for ZIP and CBZ, listed (`encode_plan`), the SHA-256 computed as the
//! stage is written. A destination the inexpensive validation refuses
//! ([`generated::eligible`]) is not rendered, and a plan whose staging fails
//! is that archive's failure alone. For its specification, its settlement
//! capacity with its claims, every database command and every codec unit it
//! suspends as a typed continuation holding no worker, and it holds
//! no project grant (below). Its specification arrives with the
//! complete claim its job was selected with
//! ([`StageArchives::specification_claim`]), so its decoding, in its first
//! step, never waits.
//!
//! **Suspension boundaries.** A codec run is never interrupted: each runs
//! whole within one step, under one unit of the one codec capacity
//! (`Resource::Codecs`), which the step gives back as soon as the run has
//! been reaped. Between codec runs the continuation waits for the next unit
//! holding only owned capabilities: the operation's held private directory
//! ([`Operation`]), the plan's staging workspace held as expendable staging
//! of that directory (`HeldWorkspace`), its partly written container input
//! ([`HeldContainerInput`]) and the next member's completed render input;
//! no codec unit is held across any wait.
//! Reading a source, framing it and finishing the container input are
//! filesystem work done in the step that ends with the codec wait.
//!
//! **Exact operation authority** (EA-02-P1 items 2 and 3; see
//! `crate::jobs`). Its job takes no project grant ([`Continuation::phased`]).
//! Its first step decodes and validates the specification, builds its
//! footprint over the request's own paths ([`ArchiveSpecification`]: every
//! member's source a read, every plan's destination a planned write) and
//! observes nothing physical; it then waits for the operation's whole
//! settlement capacity together with the footprint's reads
//! ([`Wait::Authorize`]), sized from the specification alone. Only once both
//! are granted does it open the project's scope, validate the destinations,
//! give back the capacity the refused ones do not need, and revalidate the
//! project it was authorized for (existing, not archived, its directory
//! unchanged) in the transaction that decides the operation's identifier,
//! before anything is recorded or staged. Every source is read under its
//! read claim, released once staging ends; each destination's write is
//! claimed only at its own admission (`generated::resumable`), where the
//! project is revalidated again, so private rendering claims no destination
//! early and who wins a destination stays the durable admission's. The
//! footprint is judged by its paths, not by what kinds of files they are:
//! another participant's write of a source, or of an ancestor of one, is
//! excluded while it is read. The specification names its sources by path
//! only: a source replaced in place by a caller that takes no claim (every
//! Node.js and granted native caller today) is read as it then is, and its
//! original identity is not revalidated (EA-06/G2 receiver).
//!
//! **Durable preparation.** The operation's identifier and its preparation
//! are written by the session's write owner (`resumable::identify`,
//! `Command::Prepare`) before anything is staged, and its private directory
//! is created and bound with its marker (`Operation::prepared`); every
//! staging workspace lies inside it. A stop, a failure of the whole batch
//! or the loss of the worker therefore leaves at most a `preparing` record
//! with a marker-bound directory, which recovery's preparation pass clears
//! (`durable::clear_preparation`). This composition removes its own staging
//! workspaces on a stop or a failure, but records no abandonment: settling
//! the preparation belongs to the shared generated disposal.
//!
//! **Publication.** The staging result's successor is the shared physical
//! execution of generated outputs ([`Staged::publication`], [`publishing`]),
//! which takes over every owned value and ends at the operation's
//! registration-ready boundary.
//!
//! **The whole operation** ([`create`]) is what the production composition
//! submits as `archive_create` (`crate::protocol`): staging, publication,
//! the writer-owned registration of its round, the live cleanup, and the
//! report that installs the complete result as the job's own. The job is
//! therefore admitted bearing a result, and ends failed where an archive was
//! refused or its round did not commit ([`result::settling`]), whatever else
//! of it was published and registered.
//!
//! **Private staging.** The same steps also execute the private Archive
//! staging of the gated `archive_staging` job ([`StagePrivately`]), which
//! stages in workspaces of the native area held privately, fails as a whole
//! on any plan's failure, removes every workspace and publishes, records and
//! registers nothing. The production composition submits it
//! (`crate::protocol`).

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};

use super::{
    ArchivePlan, CREATE, ContainerInput, CreateRequest, HeldContainerInput, PreparedInput, Progress,
    Render, STAGING_WORKSPACE_BYTES, StagingRequest, encode_plan,
};
use crate::codec::Codec;
use crate::durable::resumable::{self, Command, Operation, Prepared};
use crate::durable::{OperationSpec, Scope};
use crate::filesystem::workspace::{
    CHUNK_BYTES, ContainedRoot, FsError, HeldWorkspace, Stage, Workspace, WorkspaceArea,
};
use crate::generated::cleanup::Cleanup;
use crate::generated::resumable::{Batch, Candidate, Publish, Registrar};
use crate::generated::{self, Destination, Unstaged, registration, result};
use crate::jobs::authority;
use crate::jobs::{
    Binding, Completion, Continuation, Decision, Declared, Engaged, Execution, Footprint, Identity, Need,
    Next, Reservation, Resource, Specification, Wait, WriteClass, WriteOutcome, Written, codec_unit,
};
use crate::persistence::PersistenceError;
use crate::persistence::records::{Effect, OperationId, PendingObligation, Write};
use crate::recovery::job::{Composition, Project};
use crate::specification::{self, Validated};

/// Receives the owned staging result and returns the job's next
/// continuation, which the job resumes as its next step
/// ([`Completion::Resumed`]).
pub type Successor = Box<dyn FnOnce(Staged) -> Box<dyn Continuation> + Send>;

/// One staged archive, owned: its staging workspace, held as expendable
/// staging of the operation's directory and holding nothing of another
/// archive; the completed stage of exactly its bytes and their SHA-256,
/// computed as they were written; and how its destination is to be
/// published to, as the inexpensive validation found it.
#[derive(Debug)]
pub struct StagedOutput {
    pub path: String,
    #[cfg_attr(not(test), expect(dead_code, reason = "read by the tests of the staging"))]
    pub container: super::Container,
    #[cfg_attr(not(test), expect(dead_code, reason = "read by the tests of the staging"))]
    pub entries: usize,
    pub workspace: HeldWorkspace,
    pub stage: Stage,
    pub sha256: [u8; 32],
    pub destination: Destination,
}

/// What the staging of a durable Archive operation hands to its publication,
/// as owned values (see the module documentation):
/// - `operation`: the resumable operation, recorded `preparing` and owned by
///   the job, its private directory created, bound and held, with no intent
///   yet (`Operation::intend`);
/// - `outputs`: one entry per plan, in plan order: the staged archive, or
///   why it was not staged (a refused destination or a failed rendering),
///   with nothing of it public;
/// - `specification`: the shared validated request (its registration context, and
///   each plan's publication with its incumbent and business
///   authorization) with its footprint, holding exactly its measured specification
///   capacity, which ends with its last owner, the job's record of its claims included;
/// - `request` and `outcomes`: the operation's settlement capacity, reserved
///   before its first command (AR-01): its database request unit, and the
///   outcome capacity of exactly `items`, the items the staged outputs'
///   publications record, and at least one, for its cleanup's settlement;
/// - `structure`: the shared generated chain's structural reservation,
///   reserved with them from the plans' paths
///   (`generated::resumable::needs`).
///
/// No codec unit is held.
pub struct Staged {
    pub kind: &'static generated::Kind,
    pub operation: Operation,
    pub outputs: Vec<Result<StagedOutput, Unstaged>>,
    pub specification: Shared,
    pub request: Reservation,
    pub outcomes: Reservation,
    pub items: usize,
    pub structure: Reservation,
}

/// A request held inline: the width the shared execution's structural
/// capacity is sized for (`generated::resumable`), executed only under its
/// project's grant, which covers every write.
impl generated::resumable::Plan for CreateRequest {
    fn publications(&self) -> &[generated::Publication] {
        &self.publications
    }

    fn project(&self) -> &Project {
        &self.staging.project
    }

    fn claimed(&self, _: usize) -> bool {
        true
    }
}

impl Staged {
    /// The shared physical execution of this staging result
    /// ([`generated::resumable::Publish`]), which hands its
    /// registration-ready state to `registrar`. Everything is transferred as
    /// owned: the operation and its ownership, every held staging workspace
    /// and stage, the validated specification and the settlement capacity.
    pub fn publication(self, registrar: Registrar) -> Publish<Shared> {
        let outputs = self
            .outputs
            .into_iter()
            .map(|output| {
                output.map(|output| Candidate {
                    path: output.path,
                    workspace: output.workspace,
                    stage: output.stage,
                    sha256: output.sha256,
                    destination: output.destination,
                })
            })
            .collect();
        Publish::new(
            Batch {
                kind: self.kind,
                operation: self.operation,
                outputs,
                plan: Validated::shared(self.specification),
                request: self.request,
                outcomes: self.outcomes,
                items: self.items,
                structure: self.structure,
            },
            registrar,
        )
    }
}

/// The successor of [`StageArchives`] that executes what it staged
/// ([`Staged::publication`]) as the job's next continuation.
pub fn publishing(registrar: Registrar) -> Successor {
    Box::new(move |staged| Box::new(staged.publication(registrar)))
}

/// The durable Archive operation of project grant `grant`, whole (see the
/// module documentation): each part hands its owned state to the next, a
/// superseded incumbent's retained original is disposed of only once its
/// replacement's registration committed ([`generated::disposition`]), and
/// the last step installs the complete result.
pub fn create(composition: Arc<Composition>, codec: Arc<Codec>, grant: String) -> StageArchives {
    let cleaned: registration::Successor = Box::new(|registered| {
        Box::new(Cleanup::live(registered, Arc::new(generated::disposition), result::settling()))
    });
    StageArchives::new(composition, codec, grant, publishing(registration::registering(cleaned)))
}

/// The validated specification of a durable Archive operation as its job's
/// footprint holds it (see "Exact operation authority" in `crate::jobs`):
/// the request, the binding its project was granted in, and claims over the
/// request's own paths, never copied. Its reads are every member's source,
/// as an index of `(plan, member)` positions sorted in the binding's order
/// ([`authority::order`]); its planned writes are the plans' destinations,
/// one replacing an authorized incumbent vacating it first. All of it is
/// counted in the validated specification's retained bytes
/// ([`ArchiveSpecification::retained_bytes`]).
pub struct ArchiveSpecification {
    pub request: CreateRequest,
    composition: Arc<Composition>,
    /// The project grant its job was admitted with.
    project: String,
    sources: Vec<(u32, u32)>,
    /// Per plan, whether its destination's write is claimed.
    writes: Box<[AtomicBool]>,
    /// How many of `writes` are claimed, so that a footprint with none
    /// engaged is passed over without walking its planned writes under the
    /// engine's lock.
    engaged: AtomicUsize,
    released: AtomicBool,
    /// The project directory ownership token the staging verified, against
    /// the bound catalogue binding and the directory's contained marker,
    /// before it accessed the project (F5); every later admission requires
    /// it still bound ([`generated::resumable::Plan::ownership`]). Held
    /// inline, so the specification's retained bytes count it.
    owner: OnceLock<[u8; TOKEN_BYTES]>,
}

/// The length of a project directory ownership token: 64 lowercase
/// hexadecimal digits.
const TOKEN_BYTES: usize = 64;

/// The validated Archive specification a live staging and its publication
/// share with their job's record of the claims it holds: its memory and its
/// specification capacity end together, with its last owner.
pub type Shared = Arc<Validated<ArchiveSpecification>>;

impl ArchiveSpecification {
    /// The footprint of `request` for a job of project grant `project` under
    /// `composition`'s binding; refused only where storage for its index
    /// cannot be allocated.
    fn new(request: CreateRequest, composition: Arc<Composition>, project: &str) -> Result<ArchiveSpecification, String> {
        let plans = &request.staging.plans;
        // Compact plans share their sources: only the first of them is
        // indexed, as every other one reads exactly those paths.
        let indexed = |index: usize, plan: &ArchivePlan| {
            plan.derived.is_none() || plans[..index].iter().all(|earlier| earlier.derived.is_none())
        };
        let members: usize = plans
            .iter()
            .enumerate()
            .filter(|(index, plan)| indexed(*index, plan))
            .map(|(_, plan)| plan.members())
            .sum();
        let mut sources = Vec::new();
        sources
            .try_reserve_exact(members)
            .map_err(|_| "the source index cannot be allocated".to_owned())?;
        for (plan, entries) in plans.iter().enumerate() {
            if !indexed(plan, entries) {
                continue;
            }
            for member in 0..entries.members() {
                let (Ok(plan), Ok(member)) = (u32::try_from(plan), u32::try_from(member)) else {
                    return Err("the specification has more members than its index can name".to_owned());
                };
                sources.push((plan, member));
            }
        }
        // Folded whatever the binding's names: one index serves the exact
        // and the folded comparison of a pair (`authority::holds`).
        let source = |&(plan, member): &(u32, u32)| plans[plan as usize].entry(member as usize).input;
        sources.sort_unstable_by(|a, b| authority::order(source(a), source(b), crate::durable::Names::Folded));
        let mut writes = Vec::new();
        writes
            .try_reserve_exact(plans.len())
            .map_err(|_| "the write claims cannot be allocated".to_owned())?;
        writes.extend(plans.iter().map(|_| AtomicBool::new(false)));
        let mut grant = String::new();
        grant
            .try_reserve_exact(project.len())
            .map_err(|_| "the project grant cannot be allocated".to_owned())?;
        grant.push_str(project);
        Ok(ArchiveSpecification {
            request,
            composition,
            project: grant,
            sources,
            writes: writes.into_boxed_slice(),
            engaged: AtomicUsize::new(0),
            released: AtomicBool::new(false),
            owner: OnceLock::new(),
        })
    }

    /// The ownership token verified for its project, once verified.
    fn owner(&self) -> Option<&str> {
        self.owner.get().and_then(|token| std::str::from_utf8(token).ok())
    }

    /// What it holds, by the allocation model of `crate::specification`:
    /// the request's heap, its index, its write states and its grant, and
    /// the shared allocation it lives in with its capacity ([`Shared`]).
    fn retained_bytes(&self) -> u64 {
        let request = self.request.retained_bytes() - std::mem::size_of::<CreateRequest>() as u64;
        let shared = 2 * std::mem::size_of::<usize>() + std::mem::size_of::<Validated<ArchiveSpecification>>();
        request
            + specification::vec(&self.sources)
            + specification::allocation((self.writes.len() * std::mem::size_of::<AtomicBool>()) as u64)
            + specification::string(&self.project)
            + specification::allocation(shared as u64)
    }

    fn source(&self, &(plan, member): &(u32, u32)) -> &str {
        self.request.staging.plans[plan as usize].entry(member as usize).input
    }
}

impl Footprint for ArchiveSpecification {
    fn binding(&self) -> Binding<'_> {
        Binding {
            project: &self.project,
            root: self.composition.root_label(),
            directory: &self.request.staging.project.directory,
            names: self.composition.names(),
        }
    }

    fn reads(&self, path: &str, beneath: bool, names: crate::durable::Names) -> bool {
        !self.released.load(Ordering::Acquire)
            && authority::holds(&self.sources, |source| self.source(source), path, beneath, names)
    }

    fn writes(&self, visit: &mut dyn FnMut(&str, bool) -> bool) -> bool {
        self.engaged.load(Ordering::Acquire) > 0
            && self.writes.iter().enumerate().any(|(index, held)| {
                held.load(Ordering::Acquire) && self.planned(index).is_some_and(|(path, vacates)| visit(path, vacates))
            })
    }

    fn planned(&self, index: usize) -> Option<(&str, bool)> {
        let plan = self.request.staging.plans.get(index)?;
        let publication = self.request.publications.get(index)?;
        Some((plan.path.as_str(), publication.incumbent.is_some()))
    }

    fn hold_write(&self, _: &Engaged, index: usize, held: bool) {
        if let Some(write) = self.writes.get(index)
            && write.swap(held, Ordering::AcqRel) != held
        {
            if held {
                self.engaged.fetch_add(1, Ordering::AcqRel);
            } else {
                self.engaged.fetch_sub(1, Ordering::AcqRel);
            }
        }
    }

    fn release_reads(&self, _: &Engaged) {
        self.released.store(true, Ordering::Release);
    }

    fn grant_reads(&self, _: &Engaged) {
        self.released.store(false, Ordering::Release);
    }
}

impl generated::resumable::Plan for Shared {
    fn publications(&self) -> &[generated::Publication] {
        &self.get().request.publications
    }

    fn project(&self) -> &Project {
        &self.get().request.staging.project
    }

    fn claimed(&self, index: usize) -> bool {
        self.get().writes.get(index).is_some_and(|held| held.load(Ordering::Acquire))
    }

    fn ownership(&self) -> Option<&str> {
        self.get().owner()
    }
}

/// What the Identify transaction decided: the operation's identifier, or
/// that the project facts the operation was authorized with went stale
/// while it waited.
enum Identified {
    Operation(OperationId),
    Stale(String),
}

/// What the Verify transaction decided, under the granted reads and before
/// anything of the project is accessed (F5, EA-13): the project is current
/// and its directory bound with this token; its facts went stale; or an
/// outstanding durable obligation of another operation affects a source
/// the staging would read.
enum Verified {
    Current(String),
    Stale(String),
    Pending(PendingObligation),
}

/// Whether a pending effect on `path` (and `source`) of `effect` mutates an
/// entry `footprint` reads, or one beneath an entry it vacates, compared as
/// its binding compares names (EA-13).
pub(crate) fn affects(footprint: &dyn Footprint, effect: Effect, path: &str, source: Option<&str>) -> bool {
    let names = footprint.binding().names;
    let mutates = |path: &str, vacates: bool| footprint.reads(path, vacates, names);
    match effect {
        Effect::Publish | Effect::Copy | Effect::Replace | Effect::CreateDirectory => mutates(path, false),
        Effect::Capture | Effect::Remove => mutates(path, true),
        Effect::Move => mutates(path, false) || source.is_some_and(|source| mutates(source, true)),
    }
}

/// The items the publication of `destination` records: its publication, or
/// the capture of the incumbent and its replacement.
fn item_count(destination: &Destination) -> usize {
    match destination {
        Destination::Free => 1,
        Destination::Incumbent(_) => 2,
    }
}

/// The settlement and structural capacity of `request` known before any of
/// its destinations is looked up: every planned output counted as eligible
/// with the most items its specification allows, two where it authorizes
/// replacing an incumbent ([`generated::eligibility`] can find one only
/// then), else one. Never less than what the outputs found eligible later
/// need.
fn spec_needs(request: &CreateRequest) -> Vec<(Resource, Need)> {
    let items = |publication: &generated::Publication| if publication.incumbent.is_some() { 2 } else { 1 };
    let bound: usize = request.publications.iter().map(items).sum();
    let planned = request
        .staging
        .plans
        .iter()
        .zip(&request.publications)
        .map(|(plan, publication)| generated::resumable::Planned {
            path: plan.path.len(),
            context: publication.context_bytes(),
            items: items(publication),
        });
    let mut needs = generated::resumable::needs::<CreateRequest>(bound, planned, request.registration.as_str().len());
    // EA-15: the whole report, with the settlement capacity, before anything
    // physical, so its publication never waits after an effect.
    needs.push((Resource::Reports, report_need(request)));
    needs
}

/// The normalized settings of `plan` as its report keeps them: canonical
/// JSON of its container and member format.
fn plan_settings(plan: &ArchivePlan) -> String {
    let mut settings = serde_json::json!({ "format": plan.container.extension() });
    match plan.member {
        super::MemberFormat::Jpeg { quality } => {
            settings["image_format"] = "jpeg".into();
            settings["quality"] = quality.into();
        }
        super::MemberFormat::Webp { quality, lossless } => {
            settings["image_format"] = "webp".into();
            settings["quality"] = quality.into();
            settings["lossless"] = lossless.into();
        }
        super::MemberFormat::Png => settings["image_format"] = "png".into(),
    }
    settings.to_string()
}

/// The extension a plan's members are named with; `""` for a plan that
/// lists its own entries, whose report keeps no derived members.
fn plan_extension(plan: &ArchivePlan) -> &'static str {
    plan.derived.as_ref().map_or("", |derived| derived.extension)
}

/// The original authorized facts of `request` (EA-16R): its selected
/// sources (a compact specification's ids and paths; none for one whose
/// plans list their entries), its plans' destinations and settings, and its
/// submitted ownership token.
fn original_facts(request: &CreateRequest) -> Result<crate::reports::OriginalFacts, String> {
    let sources = request.staging.sources().map(|sources| &**sources);
    let count = sources.map_or(0, super::Sources::len);
    let selection = (0..count).map(move |index| {
        let sources = sources.expect("counted from it");
        (Some(sources.ids[index]), sources.path(index))
    });
    crate::reports::OriginalFacts::new(
        CREATE.operation,
        request.staging.project.id,
        request.owner(),
        selection,
        request
            .staging
            .plans
            .iter()
            .map(|plan| (plan.path.clone(), plan_settings(plan), plan_extension(plan))),
        if sources.is_some() { crate::reports::Members::Derived } else { crate::reports::Members::None },
    )
}

/// The [`Resource::Reports`] the report of `request` needs at most
/// ([`crate::reports::report_need`]), from the facts it will keep, measured
/// with the same model as they are kept, without making them.
fn report_need(request: &CreateRequest) -> Need {
    use crate::specification::allocation;
    let sources = request.staging.sources().map(|sources| &**sources);
    let (count, paths) = sources.map_or((0, 0), |sources| {
        (sources.len(), (0..sources.len()).map(|index| sources.path(index).len()).sum::<usize>())
    });
    let plans = &request.staging.plans;
    let facts = allocation(paths as u64)
        .saturating_add(allocation((count * std::mem::size_of::<(Option<i64>, u32)>()) as u64))
        .saturating_add(allocation((plans.len() * std::mem::size_of::<crate::reports::PlanFact>()) as u64))
        .saturating_add(request.owner().map_or(0, |owner| allocation(owner.len() as u64)))
        .saturating_add(
            plans
                .iter()
                .map(|plan| allocation(plan.path.len() as u64).saturating_add(allocation(plan_settings(plan).len() as u64)))
                .sum::<u64>(),
        );
    crate::reports::report_need(facts, plans.iter().map(|plan| plan.path.len()))
}

/// EA-16R: the accepted operation's original selection, revalidated at its
/// execution under the existing product rules, before any source is read:
/// every selected asset is still in the project, at the path it was selected
/// at, and present. A change of the content at that path is not stale
/// authorization; the source is read as it then is. One prepared statement
/// serves the whole selection, and a stop of the write is observed between
/// sources, so the transaction rolls back within one lookup of it.
pub(crate) fn selection_current(w: &Write<'_>, project: i64, sources: &super::Sources) -> Result<Result<(), String>, PersistenceError> {
    let mut selected = w.catalogue_selected_assets()?;
    for index in 0..sources.len() {
        w.check_interrupted()?;
        let (id, path) = (sources.ids[index], sources.path(index));
        match selected.get(project, id)? {
            None => return Ok(Err(format!("stale authorization: selected asset {id} is no longer in the project"))),
            Some((_, false)) => return Ok(Err(format!("stale authorization: selected asset {id} is marked missing"))),
            Some((current, true)) if current.replace('\\', "/") != path => {
                return Ok(Err(format!(
                    "stale authorization: selected asset {id} is no longer at {:?}",
                    specification::shown(path)
                )));
            }
            Some(_) => {}
        }
    }
    Ok(Ok(()))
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

/// The plan being staged, held between its codec runs.
struct Current {
    index: usize,
    workspace: HeldWorkspace,
    /// The container input, until its last member is rendered.
    input: Option<HeldContainerInput>,
    /// The member whose render input `framed` is.
    member: usize,
    framed: Option<Stage>,
    /// The completed container input, once every member is rendered.
    prepared: Option<PreparedInput>,
}

/// A plan whose archive is staged: its workspace, held again, and the
/// completed stage of exactly the archive's bytes with their SHA-256.
struct Completed {
    workspace: HeldWorkspace,
    stage: Stage,
    sha256: [u8; 32],
}

/// What one step of a plan established.
enum Stepped {
    /// The plan's next codec run waits for a codec unit.
    Codec(Current),
    Staged(usize, Completed),
    /// The plan failed alone ([`Holding::Expendable`]); its staging was
    /// removed or left as residue its operation's directory accounts for.
    Failed(usize, Unstaged),
    /// The plan failed, which fails its batch ([`Holding::Private`]): its
    /// workspace was removed, or why it was not.
    Abandoned(usize, String, Option<String>),
    /// A stop was observed; what plan `usize` holds is returned for removal.
    Stopped(usize, Option<HeldWorkspace>),
    /// The batch cannot go on.
    Halted(String),
}

/// How the staging holds its workspaces between codec runs, which decides
/// what a plan's failure means.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Holding {
    /// Expendable staging of a durable operation's marker-bound directory
    /// ([`StageArchives`]): a plan fails alone, and residue its removal
    /// leaves at a verified name is the operation's to account for.
    Expendable,
    /// Private staging of the native area that publishes nothing
    /// ([`StagePrivately`]): a plan's failure fails the batch, and the
    /// staging removes every workspace it holds.
    Private,
}

/// What one step of a plan works with: the area its workspaces are of, the
/// project's sources, the codec, the validated plans and the job.
struct Step<'a, 'e> {
    area: &'a WorkspaceArea,
    sources: &'a ContainedRoot,
    codec: &'a Codec,
    plans: &'a [ArchivePlan],
    holding: Holding,
    execution: &'a Execution<'e>,
}

impl Step<'_, '_> {
    fn stopped(&self) -> bool {
        self.execution.stop_requested()
    }

    fn render<'r>(&'r self, workspace: &'r Workspace<'_>, index: usize, member: usize) -> Render<'r, 'r> {
        Render {
            sources: self.sources,
            workspace,
            codec: self.codec,
            member: self.plans[index].member,
            stage: format!("render-{index}-{member}"),
        }
    }

    fn held<'w>(&self, workspace: Workspace<'w>) -> Result<HeldWorkspace, Workspace<'w>> {
        match self.holding {
            Holding::Expendable => workspace.hold_expendable(),
            Holding::Private => workspace.hold_private(),
        }
    }

    /// Creates the staging workspace of plan `index` in the area and starts
    /// the plan in it.
    fn begin(&self, index: usize) -> Stepped {
        match self.area.create() {
            Ok(workspace) => self.start(workspace, index),
            Err(error) => Stepped::Failed(index, Unstaged::failed(&self.plans[index].path, error.to_string())),
        }
    }

    /// Creates the container input of plan `index` in `workspace`, which
    /// holds nothing of another plan, and frames its first member.
    fn start(&self, workspace: Workspace<'_>, index: usize) -> Stepped {
        let input = match ContainerInput::create(&workspace, &format!("input-{index}")) {
            Ok(input) => input,
            Err(error) => return self.failed(workspace, index, error),
        };
        let framed = self.frame(&workspace, input, index, 0);
        self.framed(workspace, framed, index, 0)
    }

    /// Frames member `member` of plan `index` into `workspace`, consuming
    /// `input`, which is held with the framed member: the filesystem half of
    /// the member's rendering. `None` once a stop was observed.
    fn frame(
        &self,
        workspace: &Workspace<'_>,
        input: ContainerInput<'_>,
        index: usize,
        member: usize,
    ) -> Result<Option<(HeldContainerInput, Stage)>, String> {
        if self.stopped() {
            return Ok(None);
        }
        let entry = self.plans[index].entry(member);
        let mut buffer = vec![0u8; CHUNK_BYTES];
        let Some(framed) = self.render(workspace, index, member).frame(entry.input, &mut buffer, self.execution)? else {
            return Ok(None);
        };
        let input = input.hold().map_err(|e| e.to_string())?;
        Ok(Some((input, framed)))
    }

    /// Holds what the next codec run of plan `index` needs once its member
    /// `member` is framed.
    fn framed(
        &self,
        workspace: Workspace<'_>,
        framed: Result<Option<(HeldContainerInput, Stage)>, String>,
        index: usize,
        member: usize,
    ) -> Stepped {
        match framed {
            Ok(Some((input, framed))) => self.hold(workspace, index, |workspace| Current {
                index,
                workspace,
                input: Some(input),
                member,
                framed: Some(framed),
                prepared: None,
            }),
            Ok(None) => Stepped::Stopped(index, self.held(workspace).ok()),
            Err(error) => self.failed(workspace, index, error),
        }
    }

    /// Holds `workspace` into the plan's next wait.
    fn hold(
        &self,
        workspace: Workspace<'_>,
        index: usize,
        current: impl FnOnce(HeldWorkspace) -> Current,
    ) -> Stepped {
        match self.held(workspace) {
            Ok(held) => Stepped::Codec(current(held)),
            Err(workspace) => self.failed(workspace, index, "its staging workspace could not be held".to_owned()),
        }
    }

    /// Plan `index` failed. Held privately, its failure fails the batch and
    /// its workspace is removed at once. Otherwise it failed alone: its
    /// workspace is removed, or left at its verified name as residue its
    /// operation's directory accounts for, which protects no public path; a
    /// workspace that cannot be accounted for halts the batch.
    fn failed(&self, workspace: Workspace<'_>, index: usize, error: String) -> Stepped {
        if self.holding == Holding::Private {
            return Stepped::Abandoned(index, error, workspace.remove().err().map(|e| e.to_string()));
        }
        let path = &self.plans[index].path;
        match workspace.remove() {
            Ok(()) => Stepped::Failed(index, Unstaged::failed(path, error)),
            Err(cleanup) if self.area.residue().is_none() => Stepped::Failed(
                index,
                Unstaged::failed(path, format!("{error}; its private staging is left as residue: {cleanup}")),
            ),
            Err(cleanup) => Stepped::Halted(format!(
                "archive {path:?}: {error}; its private staging could not be accounted for: {cleanup}"
            )),
        }
    }

    /// Runs the next codec work of the plan `current` under `unit`: renders
    /// its framed member into its container input, or encodes and lists its
    /// completed container, and gives the unit back as soon as that codec
    /// work has ended, before any further work.
    fn run(&self, mut current: Current, progress: &mut Progress, unit: Reservation) -> Stepped {
        let index = current.index;
        let plan = &self.plans[index];
        let workspace = match current.workspace.attach(self.area) {
            Ok(workspace) => workspace,
            Err(held) => {
                drop(held);
                return Stepped::Halted(format!(
                    "archive {:?}: its staging workspace is not of the staging's area",
                    plan.path
                ));
            }
        };
        let stopped = || self.stopped();
        if let Some(prepared) = current.prepared.take() {
            let encoded = encode_plan(&workspace, self.codec, plan.container, &prepared, index, &stopped);
            drop(unit);
            let encoded = match encoded {
                Ok(Some(encoded)) => encoded,
                Ok(None) => return Stepped::Stopped(index, self.held(workspace).ok()),
                Err(error) => return self.failed(workspace, index, error),
            };
            // Nonessential: whatever stays goes with the workspace.
            let _ = workspace.discard(prepared.stage);
            return match self.held(workspace) {
                Ok(held) => Stepped::Staged(
                    index,
                    Completed {
                        workspace: held,
                        stage: encoded.stage,
                        sha256: encoded.sha256,
                    },
                ),
                Err(workspace) => self.failed(workspace, index, "its staging workspace could not be held".to_owned()),
            };
        }
        let (Some(input), Some(framed)) = (current.input.take(), current.framed.take()) else {
            drop(unit);
            return self.failed(workspace, index, "the plan holds no member to render".to_owned());
        };
        let mut input = match input.attach(&workspace) {
            Ok(input) => input,
            Err(input) => {
                drop((unit, input));
                return Stepped::Halted(format!(
                    "archive {:?}: its container input is not of its staging workspace",
                    plan.path
                ));
            }
        };
        let member = current.member;
        let entry = plan.entry(member);
        let rendered = self.render(&workspace, index, member).render(entry.input, framed, &mut input, self.execution);
        drop(unit);
        match rendered {
            Ok(Some(_)) => {}
            Ok(None) => {
                drop(input);
                return Stepped::Stopped(index, self.held(workspace).ok());
            }
            Err(error) => {
                drop(input);
                return self.failed(workspace, index, error);
            }
        }
        input.end_member(&entry.name);
        progress.advance(self.execution);
        if member + 1 < plan.members() {
            let framed = self.frame(&workspace, input, index, member + 1);
            return self.framed(workspace, framed, index, member + 1);
        }
        let prepared = match input.finish() {
            Ok(prepared) => prepared,
            Err(error) => return self.failed(workspace, index, error),
        };
        self.hold(workspace, index, |workspace| Current {
            index,
            workspace,
            input: None,
            member,
            framed: None,
            prepared: Some(prepared),
        })
    }
}

/// The staging of a durable Archive operation of project grant `grant` as
/// continuation steps (see the module documentation).
pub struct StageArchives {
    composition: Arc<Composition>,
    codec: Arc<Codec>,
    grant: String,
    successor: Option<Successor>,
    waiting: Option<Waiting>,
    specification: Option<Shared>,
    scope: Option<Arc<Scope>>,
    /// Per plan, as the inexpensive validation found its destination.
    destinations: Vec<Result<Destination, Option<Unstaged>>>,
    operation: Option<Operation>,
    request: Option<Reservation>,
    outcomes: Option<Reservation>,
    outputs: Vec<Option<Result<StagedOutput, Unstaged>>>,
    current: Option<Current>,
    next_plan: usize,
    progress: Progress,
    unprepared: Option<FsError>,
    /// The shared generated chain's structural reservation, reserved with
    /// the settlement capacity (`generated::resumable::needs`).
    structure: Option<Reservation>,
    /// The settlement capacity granted with the reads, held while the
    /// Verify transaction decides whether the project may be accessed.
    granted: Option<Reservation>,
    /// The settlement epoch read before the Verify transaction was
    /// submitted ([`Execution::settlement_epoch`]).
    observed: u64,
    /// The outstanding durable obligation the staging waits for (EA-13).
    obligation: Option<PendingObligation>,
}

impl StageArchives {
    pub fn new(
        composition: Arc<Composition>,
        codec: Arc<Codec>,
        grant: String,
        successor: Successor,
    ) -> StageArchives {
        StageArchives {
            composition,
            codec,
            grant,
            successor: Some(successor),
            waiting: None,
            specification: None,
            scope: None,
            destinations: Vec::new(),
            operation: None,
            request: None,
            outcomes: None,
            outputs: Vec::new(),
            current: None,
            next_plan: 0,
            progress: Progress { done: 0, total: 0 },
            unprepared: None,
            structure: None,
            granted: None,
            observed: 0,
            obligation: None,
        }
    }

    fn wait(mut self: Box<Self>, waiting: Waiting, wait: Wait) -> Next {
        self.waiting = Some(waiting);
        Next::Await(self, wait)
    }

    /// The first step, with the delivered specification and its complete
    /// claim, reserved since the job's selection
    /// ([`StageArchives::specification_claim`]): decodes and validates it
    /// within that claim, asking for nothing more, builds its footprint over
    /// the request's own paths ([`ArchiveSpecification`]), keeps exactly what
    /// both hold and releases the rest, and waits for the operation's whole
    /// settlement capacity with the footprint's reads ([`Wait::Authorize`]).
    /// It observes nothing physical: the job holds no project grant and no
    /// claim, so anything it looked up now could change before the grant.
    /// The capacity is sized from the specification alone, as if every
    /// destination were eligible ([`spec_needs`]), and reduced once the
    /// destinations are validated under the claims
    /// ([`StageArchives::executing`]). A stop is observed before the
    /// decoding and at bounded intervals during it; a stop, a refused
    /// specification or a failed allocation drops the bytes and whatever
    /// was decoded, then the claim, and leaves nothing recorded.
    fn authorized(mut self: Box<Self>, execution: &Execution<'_>, specification: Specification) -> Next {
        let Specification {
            declared,
            bytes,
            reservation: Some(storage),
            ..
        } = specification
        else {
            return Next::Done(Err("the specification holds no specification capacity".to_owned()));
        };
        if execution.stop_requested() {
            drop(bytes);
            drop(storage);
            return self.stopped();
        }
        let decoded = CreateRequest::decode(&bytes, &self.grant, &|| execution.stop_requested());
        drop(bytes);
        let request = match decoded {
            Ok(Some(request)) => request,
            Ok(None) => return self.stopped(),
            Err(error) => return Next::Done(Err(error)),
        };
        let affected = request.staging.affected_paths();
        if affected > declared.paths {
            return Next::Done(Err(format!(
                "the specification affects {affected} paths, more than the {} it declared",
                declared.paths
            )));
        }
        // Built beside the decoded request only, the delivered bytes and the
        // decoding's own storage already dropped, within the claim.
        let footprint = match ArchiveSpecification::new(request, Arc::clone(&self.composition), &self.grant) {
            Ok(footprint) => footprint,
            Err(error) => return Next::Done(Err(error)),
        };
        let retained = footprint.retained_bytes();
        let validated = match Validated::keep(footprint, retained, storage) {
            Ok(validated) => Arc::new(validated),
            Err(error) => return Next::Done(Err(error)),
        };
        if execution.stop_requested() {
            return self.stopped();
        }
        let needs = spec_needs(&validated.get().request);
        let footprint: Arc<dyn Footprint> = validated.clone();
        self.specification = Some(validated);
        self.wait(Waiting::Settlement, Wait::Authorize { needs, footprint })
    }

    /// The execution boundary: the settlement capacity `reservation`, sized
    /// from the specification, was granted together with the project's
    /// exact authority. Before anything of the project is accessed, one
    /// transaction verifies, under the granted reads (F5, EA-13): the
    /// project still exists unarchived with the directory authorized, its
    /// directory ownership is bound, and no outstanding durable obligation
    /// of another operation affects a source this staging would read. No
    /// write affecting those sources can be admitted after it while the
    /// reads are held: a participant's claim is refused or waits, so the
    /// observation holds until the reads are released.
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

    /// What the Verify transaction decided. A current project goes on to
    /// the project's access with the verified token. A stale one ends the
    /// job with nothing recorded. An outstanding obligation another job owns
    /// makes the staging give up its reads and capacity and wait for that
    /// operation's settlement (EA-13), holding only its specification, then
    /// ask for its authority again; one no job owns cannot settle in this
    /// session unless a recovery is requested, so the staging ends with a
    /// typed unresolved recovery dependency, nothing recorded and the
    /// obligation's protection untouched.
    fn verified(mut self: Box<Self>, execution: &Execution<'_>, decision: Decision) -> Next {
        match decision.take::<Verified>() {
            Some(Verified::Current(token)) => {
                let (Some(mut reservation), Some(request)) = (self.granted.take(), self.request.take()) else {
                    return Next::Done(Err("the staging holds no settlement capacity".to_owned()));
                };
                if reservation.merge(request).is_err() {
                    return Next::Done(Err("the request unit is not of the settlement capacity".to_owned()));
                }
                self.executing(execution, reservation, &token)
            }
            Some(Verified::Stale(stale)) => Next::Done(Err(stale)),
            Some(Verified::Pending(obligation)) => {
                drop(self.granted.take());
                drop(self.request.take());
                execution.release_footprint();
                let wait = Wait::Settle {
                    generation: obligation.generation.as_str().into(),
                    operation: obligation.operation_id.as_str().into(),
                    observed: self.observed,
                };
                self.obligation = Some(obligation);
                self.wait(Waiting::Settle, wait)
            }
            None => Next::Done(Err("the project's verification committed without its decision".to_owned())),
        }
    }

    /// After a wait for an obligation's settlement: ask for the exact
    /// authority and settlement capacity again, whole, then verify again
    /// (nothing is taken as settled from the wake itself).
    fn authorize_again(mut self: Box<Self>) -> Next {
        let Some(validated) = self.specification.as_ref() else {
            return Next::Done(Err("the staging holds no validated specification".to_owned()));
        };
        let needs = spec_needs(&validated.get().request);
        let footprint: Arc<dyn Footprint> = validated.clone();
        self.obligation = None;
        self.wait(Waiting::Settlement, Wait::Authorize { needs, footprint })
    }

    /// The unresolved recovery dependency the staging ends with (EA-13).
    fn unresolved(self: Box<Self>) -> Next {
        let detail = match &self.obligation {
            Some(obligation) => format!(
                "unresolved recovery dependency: item {} of operation {} of generation {} is pending and no job owns the operation; a recovery must settle it before this Archive can read its sources (nothing was recorded or staged)",
                obligation.ordinal,
                obligation.operation_id.as_str(),
                obligation.generation
            ),
            None => "unresolved recovery dependency: an outstanding obligation affects the sources".to_owned(),
        };
        Next::Done(Err(detail))
    }

    /// The project facts are verified and its directory's ownership bound
    /// with `token`: only now the project's scope is opened, its contained
    /// ownership marker compared with the token (F5), and the destinations
    /// validated (the facts the specification authorized, revalidated where
    /// nothing can have changed them since without this job seeing it); the
    /// capacity is reduced to what the eligible outputs need, the excess
    /// given back, and the operation is identified. A stop, a scope that
    /// cannot be opened, a marker that is not the bound one or a failed
    /// validation ends the job with nothing recorded.
    fn executing(mut self: Box<Self>, execution: &Execution<'_>, mut reservation: Reservation, token: &str) -> Next {
        if execution.stop_requested() {
            drop(reservation);
            return self.stopped();
        }
        let Some(validated) = self.specification.as_ref() else {
            return Next::Done(Err("the staging holds no validated specification".to_owned()));
        };
        let scope = match self
            .composition
            .project_scope(&validated.get().request.staging.project, STAGING_WORKSPACE_BYTES)
        {
            Ok(scope) => Arc::new(scope),
            Err(error) => return Next::Done(Err(error)),
        };
        match crate::recovery::job::project_marker(scope.root()) {
            Ok(Ok(marker)) if marker == token => {}
            Ok(Ok(_)) => {
                return Next::Done(Err(
                    "stale authorization: the project directory's ownership marker names another owner".to_owned(),
                ));
            }
            Ok(Err(why)) => {
                return Next::Done(Err(format!("stale authorization: the project directory's ownership marker {why}")));
            }
            Err(error) => {
                return Next::Done(Err(format!("the project directory's ownership marker cannot be read: {error}")));
            }
        }
        let mut owner = [0u8; TOKEN_BYTES];
        if token.len() != TOKEN_BYTES {
            return Next::Done(Err("the project's ownership token is malformed".to_owned()));
        }
        owner.copy_from_slice(token.as_bytes());
        if validated.get().owner.set(owner).is_err() && validated.get().owner() != Some(token) {
            return Next::Done(Err("stale authorization: the project's directory is bound to another owner".to_owned()));
        }
        let request = &validated.get().request;
        let destinations = generated::eligible(
            scope.root(),
            &CREATE,
            request
                .staging
                .plans
                .iter()
                .zip(&request.publications)
                .map(|(plan, publication)| (plan.path.as_str(), publication.incumbent.as_ref())),
            execution,
        );
        let destinations = match destinations {
            Ok(Some(destinations)) => destinations,
            Ok(None) => return self.stopped(),
            Err(error) => return Next::Done(Err(error)),
        };
        let bound: usize = destinations.iter().flatten().map(item_count).sum();
        let planned = request
            .staging
            .plans
            .iter()
            .zip(&request.publications)
            .zip(&destinations)
            .map(|((plan, publication), destination)| generated::resumable::Planned {
                path: plan.path.len(),
                context: publication.context_bytes(),
                items: destination.as_ref().map_or(0, item_count),
            });
        let needs =
            generated::resumable::needs::<CreateRequest>(bound, planned, request.registration.as_str().len());
        // EA-15: the report's bytes, reserved with the settlement capacity,
        // pass with the operation's original facts to the job's result owner
        // before anything physical; a job bearing no result drops them.
        let report = reservation.holds(Resource::Reports);
        let report = match reservation.split(Resource::Reports, report) {
            Ok(report) => report,
            Err(_) => unreachable!("split exactly what it holds"),
        };
        let facts = match original_facts(request) {
            Ok(facts) => facts,
            Err(error) => return Next::Done(Err(error)),
        };
        let share = Box::new(crate::reports::ReportShare::new(facts, report));
        if let Err(refused) = execution.reserve_report(share) {
            drop(refused);
            return Next::Done(Err("the operation's report ownership could not be handed to its result".to_owned()));
        }
        // What the specification-sized grant holds beyond the eligible
        // outputs' needs goes back at once. It can never hold less: every
        // need grows with an output's items, and validation gives an output
        // at most the items its specification allows (`spec_needs`).
        let wanted = crate::jobs::resources::wanted(&needs);
        for resource in Resource::ALL {
            let (held, want) = (reservation.holds(resource), wanted[resource.index()]);
            if want.count > held.count || want.bytes > held.bytes {
                return Next::Done(Err(format!(
                    "the operation's settlement capacity of {} was granted short of its eligible outputs",
                    resource.name()
                )));
            }
            let excess = Need::new(held.count - want.count, held.bytes - want.bytes);
            if excess != Need::default() {
                match reservation.split(resource, excess) {
                    Ok(excess) => drop(excess),
                    Err(_) => unreachable!("checked against what it holds"),
                }
            }
        }
        self.progress = Progress::of(
            request
                .staging
                .plans
                .iter()
                .zip(&destinations)
                .filter(|(_, destination)| destination.is_ok())
                .map(|(plan, _)| plan),
        );
        self.outputs = destinations.iter().map(|_| None).collect();
        self.destinations = destinations.into_iter().map(|found| found.map_err(Some)).collect();
        self.scope = Some(scope);
        // AR-01: the whole settlement capacity before the first command, for
        // every item a staged output can need, the cleanup's outcome and the
        // generated chain's structural reservation, all at once.
        let structure = reservation.holds(Resource::Structures);
        match (
            reservation.split(Resource::DatabaseRequests, Need::count(1)),
            reservation.split(Resource::Structures, structure),
        ) {
            (Ok(request), Ok(structure)) => {
                self.request = Some(request);
                self.structure = Some(structure);
                self.outcomes = Some(reservation);
                self.send(Waiting::Identify)
            }
            _ => Next::Done(Err("the reservation holds no database request unit".to_owned())),
        }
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

    fn written(mut self: Box<Self>, execution: &Execution<'_>, waiting: Option<Waiting>, written: Written) -> Next {
        self.request = Some(written.reservation);
        let decision = match written.outcome {
            WriteOutcome::Committed(decision) => decision,
            not_committed => {
                let why = match not_committed {
                    WriteOutcome::Failed(fault) | WriteOutcome::Unsettled(fault) => fault.detail,
                    WriteOutcome::NotAttempted(refusal) => format!("not attempted: {refusal:?}"),
                    WriteOutcome::Committed(_) => unreachable!("matched above"),
                };
                // Nothing is staged before the preparation commits: a
                // failure leaves at most a record in `preparing` without a
                // directory, which recovery reconciles.
                return match waiting {
                    Some(Waiting::Verify) => Next::Done(Err(format!("the project could not be verified: {why}"))),
                    Some(Waiting::Identify) => Next::Done(Err(format!(
                        "the operation's identifier could not be decided: {why}"
                    ))),
                    Some(Waiting::Command(Command::Unprepared)) => self.failed_preparation(),
                    _ => Next::Done(Err(format!("the operation could not be recorded: {why}"))),
                };
            }
        };
        match waiting {
            Some(Waiting::Verify) => self.verified(execution, decision),
            Some(Waiting::Identify) => self.identified(execution, decision),
            Some(Waiting::Command(Command::Prepare)) => {
                let Some(operation) = self.operation.as_mut() else {
                    return Next::Done(Err("no operation was prepared".to_owned()));
                };
                match operation.prepared() {
                    Prepared::Ready => self.next_plan(execution),
                    Prepared::Failed { error, settle } => {
                        self.unprepared = Some(error);
                        if settle {
                            self.send(Waiting::Command(Command::Unprepared))
                        } else {
                            self.failed_preparation()
                        }
                    }
                }
            }
            Some(Waiting::Command(Command::Unprepared)) => self.failed_preparation(),
            other => Next::Done(Err(format!("a write completed that staging did not wait for: {other:?}"))),
        }
    }

    /// The operation's identifier is decided: the job takes its ownership
    /// before anything of it is recorded, and records its preparation.
    fn identified(mut self: Box<Self>, execution: &Execution<'_>, decision: Decision) -> Next {
        let id = match decision.take::<Identified>() {
            Some(Identified::Operation(id)) => Some(id),
            // Gone stale while it waited: nothing was recorded or staged.
            Some(Identified::Stale(stale)) => return Next::Done(Err(stale)),
            None => None,
        };
        let (Some(id), Some(specification), Some(scope)) = (
            id,
            self.specification.as_ref(),
            self.scope.as_ref(),
        ) else {
            return Next::Done(Err("the operation's identifier was not decided".to_owned()));
        };
        let generation = self.composition.generation().to_owned();
        // A fresh identifier is owned by nobody; a refusal means only that
        // the session is retiring.
        let authority = match execution.own(&generation, id.as_str()) {
            Ok(owned) => owned.into_authority(),
            Err(refused) => {
                return Next::Done(Err(format!("the operation could not be owned: {refused:?}")));
            }
        };
        let spec = OperationSpec {
            id,
            label: CREATE.label.to_owned(),
            registration_context: Some(specification.get().request.registration.as_str().to_owned()),
        };
        match Operation::preparing(Arc::clone(scope), generation, spec, generated::WORKSPACE_BYTES, authority) {
            Ok(operation) => self.operation = Some(operation),
            Err(error) => return Next::Done(Err(error.to_string())),
        }
        self.send(Waiting::Command(Command::Prepare))
    }

    /// The preparation's directory was not created: the job fails, with the
    /// record settled or left to recovery.
    fn failed_preparation(mut self: Box<Self>) -> Next {
        let error = self
            .unprepared
            .take()
            .map_or_else(|| "the private directory was not created".to_owned(), |error| error.to_string());
        Next::Done(Err(error))
    }

    /// Starts the next plan whose destination was not refused, in plan
    /// order, or hands the staging result to the successor once every plan
    /// has its outcome.
    fn next_plan(mut self: Box<Self>, execution: &Execution<'_>) -> Next {
        loop {
            if execution.stop_requested() {
                return self.stopped();
            }
            let index = self.next_plan;
            let Some(found) = self.destinations.get_mut(index) else {
                return self.complete(execution);
            };
            self.next_plan += 1;
            if let Err(refused) = found {
                if let Some(refused) = refused.take() {
                    self.outputs[index] = Some(Err(refused));
                }
                continue;
            }
            let stepped = match self.step(execution) {
                Some(step) => step.begin(index),
                None => Stepped::Halted("the staging holds no prepared operation".to_owned()),
            };
            match self.settle(execution, stepped) {
                Ok(next) => return next,
                Err(this) => self = this,
            }
        }
    }

    fn step<'a, 'e>(&'a self, execution: &'a Execution<'e>) -> Option<Step<'a, 'e>> {
        Some(Step {
            area: self.operation.as_ref()?.area()?,
            sources: self.scope.as_deref()?.root(),
            codec: &self.codec,
            plans: &self.specification.as_ref()?.get().request.staging.plans,
            holding: Holding::Expendable,
            execution,
        })
    }

    /// The staged output of plan `index`, as the inexpensive validation
    /// found its destination; its workspace back if that plan was not to be
    /// staged.
    fn output(&self, index: usize, completed: Completed) -> Result<StagedOutput, HeldWorkspace> {
        let plan = self.specification.as_ref().map(|specification| &specification.get().request.staging.plans[index]);
        let destination = self.destinations.get(index).and_then(|found| found.as_ref().ok());
        let (Some(plan), Some(destination)) = (plan, destination) else {
            return Err(completed.workspace);
        };
        Ok(StagedOutput {
            path: plan.path.clone(),
            container: plan.container,
            entries: plan.members(),
            workspace: completed.workspace,
            stage: completed.stage,
            sha256: completed.sha256,
            destination: *destination,
        })
    }

    /// Acts on what a plan's step established; `Err` hands the continuation
    /// back to go on with the next plan.
    fn settle(mut self: Box<Self>, execution: &Execution<'_>, stepped: Stepped) -> Result<Next, Box<Self>> {
        match stepped {
            Stepped::Codec(current) => {
                self.current = Some(current);
                Ok(self.wait(Waiting::Codec, codec_unit()))
            }
            Stepped::Staged(index, completed) => match self.output(index, completed) {
                Ok(output) => {
                    self.progress.advance(execution);
                    self.outputs[index] = Some(Ok(output));
                    Err(self)
                }
                Err(held) => {
                    let residue = self.remove(held).err();
                    Ok(self.ended(
                        Some(format!("plan {index} was staged although its destination was refused")),
                        residue.into_iter().collect(),
                    ))
                }
            },
            Stepped::Failed(index, unstaged) => {
                self.outputs[index] = Some(Err(unstaged));
                Err(self)
            }
            // Only private staging abandons its batch for one plan.
            Stepped::Abandoned(_, error, residue) => Ok(self.ended(Some(error), residue.into_iter().collect())),
            Stepped::Stopped(_, held) => {
                let residue = held.and_then(|held| self.remove(held).err());
                Ok(self.ended(None, residue.into_iter().collect()))
            }
            Stepped::Halted(error) => Ok(self.ended(Some(error), Vec::new())),
        }
    }

    /// A codec unit is granted: runs the plan's next codec work whole, gives
    /// the unit back, and goes on to the plan's next wait or the next plan.
    fn codec_granted(mut self: Box<Self>, execution: &Execution<'_>, unit: Reservation) -> Next {
        let Some(current) = self.current.take() else {
            return self.ended(Some("a codec unit was granted to no plan".to_owned()), Vec::new());
        };
        if execution.stop_requested() {
            drop(unit);
            let Current { workspace, input, .. } = current;
            drop(input);
            let residue = self.remove(workspace).err();
            return self.ended(None, residue.into_iter().collect());
        }
        let mut progress = std::mem::replace(&mut self.progress, Progress { done: 0, total: 0 });
        let stepped = match self.step(execution) {
            Some(step) => step.run(current, &mut progress, unit),
            None => Stepped::Halted("the staging holds no prepared operation".to_owned()),
        };
        self.progress = progress;
        match self.settle(execution, stepped) {
            Ok(next) => next,
            Err(this) => this.next_plan(execution),
        }
    }

    /// Every plan has its outcome: no source is read any more, so the
    /// footprint's reads are given up; the outcome capacity is reduced to
    /// the items the staged outputs' publications record, and the owned
    /// result is handed to the successor, which the job resumes next.
    fn complete(mut self: Box<Self>, execution: &Execution<'_>) -> Next {
        execution.release_reads();
        if execution.stop_requested() {
            return self.stopped();
        }
        let outputs: Option<Vec<Result<StagedOutput, Unstaged>>> = self.outputs.drain(..).collect();
        let (Some(outputs), Some(operation), Some(specification), Some(request), Some(mut outcomes), Some(successor), Some(structure)) = (
            outputs,
            self.operation.take(),
            self.specification.take(),
            self.request.take(),
            self.outcomes.take(),
            self.successor.take(),
            self.structure.take(),
        ) else {
            return self.ended(Some("the staging result is incomplete".to_owned()), Vec::new());
        };
        let items: usize = outputs
            .iter()
            .flatten()
            .map(|output| item_count(&output.destination))
            .sum();
        let held = outcomes.holds(Resource::Outcomes);
        // At least one outcome stays, for the cleanup's settlement, even
        // where nothing was staged (`generated::resumable::needs`).
        let kept = resumable::needs(items.max(1))
            .into_iter()
            .find(|(resource, _)| *resource == Resource::Outcomes)
            .map_or(Need::default(), |(_, need)| need);
        drop(outcomes.split(
            Resource::Outcomes,
            Need::new(held.count.saturating_sub(kept.count), held.bytes.saturating_sub(kept.bytes)),
        ));
        let staged = Staged {
            kind: &CREATE,
            operation,
            outputs,
            specification,
            request,
            outcomes,
            items,
            structure,
        };
        Next::Await(successor(staged), Wait::Yield)
    }

    /// Attaches `held` to the operation's area again and removes it with
    /// what it holds; one that cannot be attached is dropped, which removes
    /// its contents through its own handle.
    fn remove(&self, held: HeldWorkspace) -> Result<(), String> {
        match self.operation.as_ref().and_then(Operation::area) {
            Some(area) => match held.attach(area) {
                Ok(workspace) => workspace.remove().map_err(|e| e.to_string()),
                Err(held) => {
                    let name = held.name().to_owned();
                    drop(held);
                    Err(format!("staging workspace {name} is not of the operation's directory"))
                }
            },
            None => Ok(()),
        }
    }

    /// Ends the job before its result was handed over: a stop (`None`) or
    /// `error`. Every staging workspace it still holds is removed; the
    /// operation's record stays `preparing` with its marker-bound directory,
    /// for recovery's preparation pass, and nothing is published or
    /// registered.
    fn ended(mut self: Box<Self>, error: Option<String>, mut residue: Vec<String>) -> Next {
        let mut held: Vec<HeldWorkspace> = self.current.take().map(|current| current.workspace).into_iter().collect();
        held.extend(self.outputs.iter_mut().filter_map(|output| match output.take() {
            Some(Ok(output)) => Some(output.workspace),
            _ => None,
        }));
        residue.extend(held.into_iter().filter_map(|held| self.remove(held).err()));
        if let Some(operation) = &self.operation {
            use std::io::Write as _;
            let _ = writeln!(
                std::io::stderr(),
                "creatorcrate-native-worker: archive_create {}: staging {}; its preparation is left to recovery{}",
                operation.id().as_str(),
                if error.is_some() { "failed" } else { "stopped" },
                if residue.is_empty() { String::new() } else { format!(", with residue: {}", residue.join("; ")) },
            );
        }
        match error {
            None => Next::Done(Ok(())),
            Some(error) if residue.is_empty() => Next::Done(Err(error)),
            Some(error) => Next::Done(Err(format!("{error}; its private staging is left to recovery: {}", residue.join("; ")))),
        }
    }

    fn stopped(self: Box<Self>) -> Next {
        self.ended(None, Vec::new())
    }
}

impl Continuation for StageArchives {
    fn kind(&self) -> &'static str {
        CREATE.operation
    }

    /// The complete claim of an Archive specification of the declared size
    /// ([`specification::archive_claim`]): its incoming buffer and everything
    /// its decoding and validation hold at once, so the first step decodes it
    /// without asking for more.
    fn specification_claim(&self, declared: Declared) -> u64 {
        specification::archive_claim(declared.bytes)
    }

    /// Phase-specific authority (see the module documentation): no project
    /// grant; the project's exact authority with the settlement capacity.
    fn phased(&self) -> bool {
        true
    }

    fn identity(&self) -> Identity {
        let operation = self.operation.as_ref();
        Identity {
            generation: Some(self.composition.generation().into()),
            operation: operation.map(|operation| operation.id().as_str().into()),
            phase: match self.waiting {
                Some(Waiting::Settlement) => "authorizing",
                Some(Waiting::Verify) => "verify",
                Some(Waiting::Settle) => "awaiting_settlement",
                Some(Waiting::Identify) => "identify",
                Some(Waiting::Command(command)) => command.name(),
                Some(Waiting::Codec) => "codec",
                None => "staging",
            },
            item: self.current.as_ref().map(|current| current.index as u64),
        }
    }

    fn resume(mut self: Box<Self>, execution: &Execution<'_>, completion: Completion) -> Next {
        let waiting = self.waiting.take();
        match (waiting, completion) {
            (None, Completion::Authorized(specification)) => self.authorized(execution, specification),
            (_, Completion::Started | Completion::Resumed | Completion::Authorized(_)) => {
                Next::Done(Err("an Archive staging is admitted only gated".to_owned()))
            }
            (Some(Waiting::Settlement), Completion::Reserved(reservation)) => self.verify(execution, reservation),
            (Some(Waiting::Settle), Completion::Settled) => self.authorize_again(),
            (Some(Waiting::Settle), Completion::Unowned) => self.unresolved(),
            (Some(Waiting::Settlement), Completion::Unauthorized) => {
                self.ended(Some("the staging's claims can never be granted as asked".to_owned()), Vec::new())
            }
            (Some(Waiting::Codec), Completion::Reserved(unit)) => self.codec_granted(execution, unit),
            (Some(waiting), Completion::Unreservable(exhausted)) => {
                let what = match waiting {
                    Waiting::Settlement => "the operation's settlement capacity",
                    _ => "a codec unit",
                };
                self.ended(Some(format!("{what} can never be reserved: {exhausted}")), Vec::new())
            }
            // A stop or the session's retirement ended a capacity wait
            // before the work it waited for began.
            (Some(_), Completion::Stopped | Completion::Retired) => self.stopped(),
            (waiting @ Some(_), Completion::Written(written)) => self.written(execution, waiting, written),
            (waiting, completion) => Next::Done(Err(format!(
                "staging waited for {waiting:?} and resumed with {completion:?}"
            ))),
        }
    }

    fn write(&self, w: &Write<'_>) -> Result<Decision, PersistenceError> {
        match self.waiting {
            // Under the granted reads and before anything of the project is
            // accessed: the catalogue, the ownership binding, then the
            // outstanding durable obligations on the sources.
            Some(Waiting::Verify) => {
                let Some(specification) = self.specification.as_ref() else {
                    return Err(PersistenceError::Conflict("staging has no specification".to_owned()));
                };
                let footprint = specification.get();
                let project = &footprint.request.staging.project;
                if let Err(stale) = generated::authorization::project_current(w, project)? {
                    return Ok(Decision::new(Verified::Stale(stale)));
                }
                let token = match w.project_ownership(project.id)? {
                    Some((token, true)) => token,
                    Some((_, false)) => {
                        let stale = "stale authorization: the project's directory ownership is not bound".to_owned();
                        return Ok(Decision::new(Verified::Stale(stale)));
                    }
                    None => {
                        let stale = "stale authorization: the project's directory has no ownership binding".to_owned();
                        return Ok(Decision::new(Verified::Stale(stale)));
                    }
                };
                if footprint.owner().is_some_and(|verified| verified != token) {
                    let stale = "stale authorization: the project's directory is bound to another owner".to_owned();
                    return Ok(Decision::new(Verified::Stale(stale)));
                }
                // EA-16R: the ownership the operation was submitted under,
                // and its original selection, before any source is read.
                if footprint.request.owner().is_some_and(|submitted| submitted != token) {
                    let stale =
                        "stale authorization: the project's directory ownership changed since the operation was submitted"
                            .to_owned();
                    return Ok(Decision::new(Verified::Stale(stale)));
                }
                if let Some(sources) = footprint.request.staging.sources().map(|sources| &**sources)
                    && let Err(stale) = selection_current(w, project.id, sources)?
                {
                    return Ok(Decision::new(Verified::Stale(stale)));
                }
                let pending = w.first_pending_effect(Some(project.id), self.composition.root_label(), &mut |effect, path, source| {
                    affects(footprint, effect, path, source)
                })?;
                Ok(Decision::new(match pending {
                    Some(obligation) => Verified::Pending(obligation),
                    None => Verified::Current(token),
                }))
            }
            // The project facts are revalidated first, under the claims and
            // before anything of the operation is recorded or staged.
            Some(Waiting::Identify) => {
                let Some(specification) = self.specification.as_ref() else {
                    return Err(PersistenceError::Conflict("staging has no specification".to_owned()));
                };
                let project = &specification.get().request.staging.project;
                if let Err(stale) = generated::authorization::project_current(w, project)? {
                    return Ok(Decision::new(Identified::Stale(stale)));
                }
                if let Some(token) = specification.get().owner()
                    && let Err(stale) = generated::authorization::project_owned(w, project, token)?
                {
                    return Ok(Decision::new(Identified::Stale(stale)));
                }
                let id = resumable::identify(w)?
                    .take::<OperationId>()
                    .ok_or_else(|| PersistenceError::Conflict("no identifier was decided".to_owned()))?;
                Ok(Decision::new(Identified::Operation(id)))
            }
            Some(Waiting::Command(command)) => match self.operation.as_ref() {
                Some(operation) => operation.write(command, None, w),
                None => Err(PersistenceError::Conflict("staging has no operation".to_owned())),
            },
            _ => Err(PersistenceError::Conflict("staging has no pending command".to_owned())),
        }
    }
}

/// The private Archive staging of project grant `grant`, the gated
/// `archive_staging` job, as continuation steps: every planned archive is
/// staged in its own private workspace of the native area, those workspaces
/// are removed, and nothing is published, recorded or registered.
///
/// It keeps the contract of the synchronous body it replaces. The
/// specification delivered at the gate ([`StagingRequest`]) is validated
/// against the paths it declared, and the composition's scope grant of its
/// project taken; one workspace per plan is created before any plan is
/// staged. Plans are staged in order with the shared steps of
/// [`StageArchives`] (sources read without following a link, rendering,
/// encoding and listing, member order and names, stage names and the
/// SHA-256 computed as each archive is written), each staged archive is
/// reported to diagnostics, and every workspace is removed before the job
/// ends. Any plan's failure fails the job; a stop ends it once what it holds
/// is removed, which settles it as cancelled; a removal failure is returned
/// as an error, even after a stop.
///
/// What differs is how it waits: for each codec unit it suspends holding no
/// worker ([`codec_unit`]), with its validated specification, its scope
/// grant and its workspaces held privately ([`Workspace::hold_private`]),
/// and gives the unit back as soon as the codec run has been reaped. It
/// holds no unit across any other wait. Its specification arrives with the
/// complete claim of an Archive specification, which covers the staging
/// request's decoding ([`specification::archive_claim`]). Ended for any
/// reason, even dropped by an unwinding step, it removes every workspace it
/// still holds.
pub struct StagePrivately {
    composition: Arc<Composition>,
    codec: Arc<Codec>,
    grant: String,
    /// Whether it is suspended for a codec unit.
    waiting: bool,
    specification: Option<Validated<StagingRequest>>,
    scope: Option<Scope>,
    /// One per plan, held privately, except while its plan is `current`.
    workspaces: Vec<Option<HeldWorkspace>>,
    /// Per plan once staged: its stage and the SHA-256 of its bytes.
    staged: Vec<Option<(Stage, [u8; 32])>>,
    current: Option<Current>,
    next_plan: usize,
    progress: Progress,
}

impl StagePrivately {
    pub fn new(composition: Arc<Composition>, codec: Arc<Codec>, grant: String) -> StagePrivately {
        StagePrivately {
            composition,
            codec,
            grant,
            waiting: false,
            specification: None,
            scope: None,
            workspaces: Vec::new(),
            staged: Vec::new(),
            current: None,
            next_plan: 0,
            progress: Progress { done: 0, total: 0 },
        }
    }

    /// The first step, with the delivered specification and its complete
    /// claim: decodes and validates it within that claim, keeps exactly what
    /// the validated request holds, takes the project's scope grant and
    /// creates and holds every plan's workspace, then stages the first plan.
    fn authorized(mut self: Box<Self>, execution: &Execution<'_>, specification: Specification) -> Next {
        let Specification {
            declared,
            bytes,
            reservation: Some(storage),
            ..
        } = specification
        else {
            return Next::Done(Err("the specification holds no specification capacity".to_owned()));
        };
        if execution.stop_requested() {
            drop(bytes);
            drop(storage);
            return self.finish(Ok(false), None);
        }
        let decoded = StagingRequest::decode(&bytes, &self.grant, &|| execution.stop_requested());
        drop(bytes);
        let request = match decoded {
            Ok(Some(request)) => request,
            Ok(None) => return self.finish(Ok(false), None),
            Err(error) => return Next::Done(Err(error)),
        };
        let affected = request.affected_paths();
        if affected > declared.paths {
            return Next::Done(Err(format!(
                "the specification affects {affected} paths, more than the {} it declared",
                declared.paths
            )));
        }
        let retained = request.retained_bytes();
        let validated = match Validated::keep(request, retained, storage) {
            Ok(validated) => validated,
            Err(error) => return Next::Done(Err(error)),
        };
        let scope = match self
            .composition
            .project_scope(&validated.get().project, STAGING_WORKSPACE_BYTES)
        {
            Ok(scope) => scope,
            Err(error) => return Next::Done(Err(error)),
        };
        let plans = validated.get().plans.len();
        self.progress = Progress::of(validated.get().plans.iter());
        self.specification = Some(validated);
        self.staged = (0..plans).map(|_| None).collect();
        let area = self.scope.insert(scope).native();
        let mut failure = None;
        for _ in 0..plans {
            let held = area.create().map_err(super::fs).and_then(|workspace| {
                workspace
                    .hold_private()
                    .map_err(|_| "a staging workspace could not be held".to_owned())
            });
            match held {
                Ok(held) => self.workspaces.push(Some(held)),
                Err(error) => {
                    failure = Some(error);
                    break;
                }
            }
        }
        match failure {
            Some(error) => self.finish(Err(error), None),
            None => self.next_plan(execution),
        }
    }

    fn step<'a, 'e>(&'a self, execution: &'a Execution<'e>) -> Option<Step<'a, 'e>> {
        let scope = self.scope.as_ref()?;
        Some(Step {
            area: scope.native(),
            sources: scope.root(),
            codec: &self.codec,
            plans: &self.specification.as_ref()?.get().plans,
            holding: Holding::Private,
            execution,
        })
    }

    /// Starts the next plan in its workspace, or ends the job once every
    /// plan is staged.
    fn next_plan(mut self: Box<Self>, execution: &Execution<'_>) -> Next {
        loop {
            if execution.stop_requested() {
                return self.finish(Ok(false), None);
            }
            let index = self.next_plan;
            if index >= self.workspaces.len() {
                return self.finish(Ok(true), None);
            }
            self.next_plan += 1;
            let held = self.workspaces[index].take();
            let stepped = match (self.step(execution), held) {
                (Some(step), Some(held)) => match held.attach(step.area) {
                    Ok(workspace) => step.start(workspace, index),
                    Err(held) => {
                        let name = held.name().to_owned();
                        drop(held);
                        Stepped::Halted(format!("staging workspace {name} is not of the native area"))
                    }
                },
                _ => Stepped::Halted(format!("the staging holds no workspace for plan {index}")),
            };
            match self.settle(execution, stepped) {
                Ok(next) => return next,
                Err(this) => self = this,
            }
        }
    }

    /// Acts on what a plan's step established; `Err` hands the continuation
    /// back to go on with the next plan.
    fn settle(mut self: Box<Self>, execution: &Execution<'_>, stepped: Stepped) -> Result<Next, Box<Self>> {
        match stepped {
            Stepped::Codec(current) => {
                self.current = Some(current);
                self.waiting = true;
                Ok(Next::Await(self, codec_unit()))
            }
            Stepped::Staged(index, Completed { workspace, stage, sha256 }) => {
                self.progress.advance(execution);
                self.workspaces[index] = Some(workspace);
                self.staged[index] = Some((stage, sha256));
                Err(self)
            }
            Stepped::Abandoned(index, error, cleanup) => Ok(self.finish(Err(error), Some((index, cleanup)))),
            // Private steps abandon the batch instead.
            Stepped::Failed(_, unstaged) => Ok(self.finish(Err(unstaged.detail), None)),
            Stepped::Stopped(index, held) => {
                if let Some(held) = held {
                    self.workspaces[index] = Some(held);
                }
                Ok(self.finish(Ok(false), None))
            }
            Stepped::Halted(error) => Ok(self.finish(Err(error), None)),
        }
    }

    /// A codec unit is granted: runs the plan's next codec work whole, gives
    /// the unit back, and goes on to the plan's next wait or the next plan.
    /// A stop accepted meanwhile launches nothing.
    fn codec_granted(mut self: Box<Self>, execution: &Execution<'_>, unit: Reservation) -> Next {
        let Some(current) = self.current.take() else {
            drop(unit);
            return self.finish(Err("a codec unit was granted to no plan".to_owned()), None);
        };
        if execution.stop_requested() {
            drop(unit);
            let Current { index, workspace, input, .. } = current;
            drop(input);
            self.workspaces[index] = Some(workspace);
            return self.finish(Ok(false), None);
        }
        let mut progress = std::mem::replace(&mut self.progress, Progress { done: 0, total: 0 });
        let stepped = match self.step(execution) {
            Some(step) => step.run(current, &mut progress, unit),
            None => Stepped::Halted("the staging holds no scope".to_owned()),
        };
        self.progress = progress;
        match self.settle(execution, stepped) {
            Ok(next) => next,
            Err(this) => this.next_plan(execution),
        }
    }

    /// Removes every workspace it holds, in plan order: the bytes they were
    /// written, and each removal's outcome.
    fn remove_all(&mut self) -> (u64, Vec<(usize, Result<(), String>)>) {
        let mut held: Vec<(usize, HeldWorkspace)> = self
            .workspaces
            .iter_mut()
            .enumerate()
            .filter_map(|(index, held)| held.take().map(|held| (index, held)))
            .collect();
        if let Some(Current { index, workspace, input, .. }) = self.current.take() {
            drop(input);
            held.push((index, workspace));
        }
        held.sort_by_key(|(index, _)| *index);
        let Some(area) = self.scope.as_ref().map(Scope::native) else {
            return (0, Vec::new());
        };
        let mut used = 0;
        let mut removed = Vec::with_capacity(held.len());
        for (index, held) in held {
            match held.attach(area) {
                Ok(workspace) => {
                    used += workspace.used();
                    removed.push((index, workspace.remove().map_err(|e| e.to_string())));
                }
                Err(held) => {
                    let name = held.name().to_owned();
                    drop(held);
                    removed.push((index, Err(format!("staging workspace {name} is not of the native area"))));
                }
            }
        }
        (used, removed)
    }

    /// Ends the job: removes every workspace it holds and settles as the
    /// synchronous body did. `outcome` is whether every plan was staged
    /// (`false` after a stop) or the error that ended it; `abandoned` the
    /// removal outcome of a failed plan's workspace, already removed. The
    /// first removal failure in plan order is reported.
    fn finish(mut self: Box<Self>, outcome: Result<bool, String>, abandoned: Option<(usize, Option<String>)>) -> Next {
        let (used, mut removed) = self.remove_all();
        if let Some((index, cleanup)) = abandoned {
            removed.push((index, cleanup.map_or(Ok(()), Err)));
            removed.sort_by_key(|(index, _)| *index);
        }
        let cleanup = removed.into_iter().find_map(|(_, removed)| removed.err());
        let staged = match (outcome, cleanup) {
            (Ok(staged), None) => staged,
            (Err(error), None) => return Next::Done(Err(error)),
            (Ok(_), Some(cleanup)) => {
                return Next::Done(Err(format!("archive staging ended, but cleanup failed: {cleanup}")));
            }
            (Err(error), Some(cleanup)) => return Next::Done(Err(format!("{error}; cleanup failed: {cleanup}"))),
        };
        use std::io::Write as _;
        let mut log = std::io::stderr();
        if staged && let Some(specification) = &self.specification {
            for (plan, (stage, sha256)) in specification
                .get()
                .plans
                .iter()
                .zip(&self.staged)
                .filter_map(|(plan, staged)| Some((plan, staged.as_ref()?)))
            {
                let _ = writeln!(
                    log,
                    "creatorcrate-native-worker: archive_staging: staged {:?} ({}, {} members): {} bytes, sha256 {}",
                    plan.path,
                    plan.container.extension(),
                    plan.entries.len(),
                    stage.len(),
                    generated::hex(sha256),
                );
            }
        }
        let _ = writeln!(
            log,
            "creatorcrate-native-worker: archive_staging: {used} workspace bytes written; {}; workspaces removed, nothing published",
            if staged { "every planned archive staged" } else { "stopped" },
        );
        Next::Done(Ok(()))
    }
}

impl Drop for StagePrivately {
    // A continuation dropped without ending, as an unwinding step drops it,
    // still removes what it holds, as a synchronous body's workspaces are
    // removed when they are dropped.
    fn drop(&mut self) {
        let _ = self.remove_all();
    }
}

impl Continuation for StagePrivately {
    fn kind(&self) -> &'static str {
        "archive_staging"
    }

    /// The complete claim of an Archive specification of the declared size
    /// ([`specification::archive_claim`]): a staging request is decoded by
    /// the same plan decoding as the staging part of an `archive_create`
    /// specification, without its contexts and authorizations, so that
    /// claim holds its decoding too.
    fn specification_claim(&self, declared: Declared) -> u64 {
        specification::archive_claim(declared.bytes)
    }

    fn identity(&self) -> Identity {
        Identity {
            generation: None,
            operation: None,
            phase: if self.waiting { "codec" } else { "staging" },
            item: self.current.as_ref().map(|current| current.index as u64),
        }
    }

    fn resume(mut self: Box<Self>, execution: &Execution<'_>, completion: Completion) -> Next {
        let waiting = std::mem::take(&mut self.waiting);
        match (waiting, completion) {
            (false, Completion::Authorized(specification)) => self.authorized(execution, specification),
            (false, Completion::Started | Completion::Resumed) => {
                Next::Done(Err("an Archive staging is admitted only gated".to_owned()))
            }
            (true, Completion::Reserved(unit)) => self.codec_granted(execution, unit),
            (true, Completion::Unreservable(exhausted)) => {
                self.finish(Err(format!("a codec unit can never be reserved: {exhausted}")), None)
            }
            // A stop or the session's retirement ended the codec wait before
            // the codec run began.
            (true, Completion::Stopped | Completion::Retired) => self.finish(Ok(false), None),
            (waiting, completion) => self.finish(
                Err(format!("staging (codec wait: {waiting}) resumed with {completion:?}")),
                None,
            ),
        }
    }
}

