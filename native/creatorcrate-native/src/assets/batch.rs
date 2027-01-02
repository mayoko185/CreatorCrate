//! What is done with the files of several assets of a project at once: they are
//! moved, copied, deleted or renamed. An operation of the kind of
//! [`super`], whose job hands over to [`Batching`].
//!
//! **Whole or not at all.** Every file is looked at before anything is
//! recorded. Then all of it is recorded in one transaction, the files go their
//! steps, and one transaction registers all of it. Where any of that fails, the
//! files go back from the last step to the first, and nothing was changed.
//! No transaction is open while storage is asked for anything.
//!
//! **What stands aside.** The files of a deletion wait in a private directory
//! until their assets are deleted, and only then go for good. A copy is made
//! whole there before it gets a name anyone can see. Of files that are to have
//! each other's names, one steps aside there ([`ordered`]). The directory is
//! hidden directly in the project's, so nothing indexes what is in it.
//!
//! **What it holds up** is what a single change does: nothing but what concerns
//! the same names, which it claims at once or not at all ([`Several`]). It gives
//! up its worker after every [`SLICE`], within a file that is copied too, and
//! waits for nothing meanwhile.
//!
//! **Interrupted** at any point, its record says all that
//! [`recovery`](super::recovery::batch) needs to take it back, or, once its
//! assets are deleted, to finish it.

use std::sync::Arc;
use std::time::{Duration, Instant};

use base64::Engine as _;
use serde_json::{Value, json};

use super::storage::{self, Cleared, Copying, Discarded, Found, Moved, Returned};
use super::numbering::{self, Survey};
use super::{KIND, UNBOUND, detail, read};
use crate::authentication::{fill_random, lower_hex};
use crate::durable::Names;
use crate::filesystem::workspace::{Flow, flush_directory};
use crate::jobs::authority::{Binding, Engaged, Footprint, Relation, relation};
use crate::jobs::{
    Authority, Class, Completion, Continuation, Decision, Disposition, Execution, Identity, IssueAction, IssueScope, Need, Next, Reservation,
    Resource, Retained, Wait, WriteClass, WriteOutcome, Written,
};
use crate::persistence::assets::batch::{AskedBatch, Batched, FILE_UNSAFE, Kind, Leg, MEMBERS, PlannedBatch, Step, UNSAFE, private};
use crate::persistence::assets::numbering::{AskedNumbering, STALE_PLAN};
use crate::persistence::assets::{BUSY, CONFLICT, DIRECTORY_UNSAFE, Ending, Facts};
use crate::persistence::category::management::MAX_SAFE_INTEGER;
use crate::persistence::creation::Decided;
use crate::persistence::missing::Listed;
use crate::persistence::records::{OperationId, Write};
use crate::persistence::{PersistenceError, Store};
use crate::recovery::job::Composition;
use crate::scan::root::Root;
use crate::specification::json::Node;

/// How long a batch goes on before it gives other work a turn.
pub(super) const SLICE: Duration = Duration::from_millis(25);
/// The storage a file is copied through.
const BUFFER_BYTES: usize = 256 * 1024;
/// What a job holds beside what grows with its batch: that storage, its
/// statements, and the ids and codes it tells, as they are made, kept and told.
const FIXED_BYTES: u64 = (BUFFER_BYTES + 6 * 64 * 1024 + 128 * 1024) as u64;

/// The operation that only tells whether each of a renaming's files can have its
/// new name.
const PLAN: &str = "plan_rename";
/// The records could not be changed, and the files are where they were.
const DELETE_UNRECORDED: &str = "DELETE_DATABASE_OPERATION_FAILED";

/// What of a batch is asked for.
#[derive(Debug)]
pub(super) struct Request {
    asked: AskedBatch,
    /// Nothing is to be changed.
    plan: bool,
}

impl Request {
    fn name(&self) -> &'static str {
        match (&self.asked.numbering, self.plan) {
            (Some(_), true) => numbering::REVIEW,
            (Some(_), false) => numbering::APPLY,
            (None, true) => PLAN,
            (None, false) => self.asked.kind.name(),
        }
    }
}

/// The batch `root` asks for as `operation`; `None` where that is none.
pub(super) fn parse(root: Node<'_>, operation: &str) -> Option<Result<Request, String>> {
    let (kind, plan, numbered) = match operation {
        PLAN => (Kind::Rename, true, false),
        numbering::REVIEW => (Kind::Rename, true, true),
        numbering::APPLY => (Kind::Rename, false, true),
        _ => (Kind::named(operation)?, false, false),
    };
    Some(asked(root, kind, numbered.then_some(plan)).map(|asked| Request { asked, plan }))
}

/// `numbered`: it is an Auto Rename, which is only reviewed or not.
fn asked(root: Node<'_>, kind: Kind, numbered: Option<bool>) -> Result<AskedBatch, String> {
    let [project, assets, category, names, reviewed, selected] = root.fields(["project", "assets", "category", "names", "reviewed", "selected"]);
    let id = |node: Node<'_>, name: &str| {
        (!node.is_object() && !node.is_array())
            .then(|| node.value().as_i64())
            .flatten()
            .filter(|id| (1..=MAX_SAFE_INTEGER).contains(id))
            .ok_or_else(|| format!("\"{name}\" must be a positive safe integer"))
    };
    let listed = |list: Option<Node<'_>>, name: &str| -> Result<Vec<i64>, String> {
        let list = list.filter(Node::is_array).ok_or_else(|| format!("\"{name}\" must be a list"))?;
        let count = list.elements().count();
        if !(1..=MEMBERS).contains(&count) {
            return Err(format!("\"{name}\" must name from 1 to {MEMBERS} assets"));
        }
        let mut ids = Vec::with_capacity(count);
        for asset in list.elements() {
            ids.push(id(asset, &format!("{name}[]"))?);
        }
        Ok(ids)
    };
    let ids = listed(assets, "assets")?;
    let count = ids.len();
    let texts = |list: Option<Node<'_>>, name: &str| -> Result<Vec<String>, String> {
        let list = list.filter(Node::is_array).filter(|list| list.elements().count() == count);
        let list = list.ok_or_else(|| format!("\"{name}\" must be a list of one for each asset"))?;
        let mut texts = Vec::with_capacity(count);
        for text in list.elements() {
            texts.push(text.is_string().then(|| text.string()).flatten().ok_or_else(|| format!("\"{name}[]\" must be a string"))?);
        }
        Ok(texts)
    };
    let into = match (kind, category) {
        (Kind::Move | Kind::Copy, None) => return Err("\"category\" is missing".to_owned()),
        (Kind::Move | Kind::Copy, Some(category)) if !category.value().is_null() => Some(id(category, "category")?),
        _ => None,
    };
    let numbering = match numbered {
        None => None,
        Some(plan) => Some(AskedNumbering {
            category: id(category.ok_or("\"category\" is missing")?, "category")?,
            selected: selected.map(|selected| listed(Some(selected), "selected")).transpose()?,
            reviewed: match reviewed {
                _ if plan => None,
                Some(reviewed) if reviewed.is_string() => reviewed.string(),
                _ => return Err("\"reviewed\" must be a string".to_owned()),
            },
        }),
    };
    Ok(AskedBatch {
        kind,
        project: id(project.ok_or("\"project\" is missing")?, "project")?,
        assets: ids,
        into,
        names: if kind == Kind::Rename && numbering.is_none() { texts(names, "names")? } else { Vec::new() },
        reviewed: if kind == Kind::Delete && reviewed.is_some() { texts(reviewed, "reviewed")? } else { Vec::new() },
        numbering,
    })
}

/// The claim of the names a batch concerns: those its files leave, or, of
/// copies, are read from, and those they take.
pub(super) struct Several {
    project: String,
    root: String,
    names: Names,
    batch: Arc<Batched>,
}

impl Several {
    /// Claims the names of `batch` for the job of `execution`, or not at all;
    /// whether it did.
    fn engage(execution: &Execution<'_>, composition: &Composition, batch: &Arc<Batched>) -> bool {
        let several = Several {
            project: batch.project.to_string(),
            root: composition.root_label().to_owned(),
            names: composition.names(),
            batch: Arc::clone(batch),
        };
        execution.engage(Arc::new(several), &crate::ownership::recovery::grant(batch.project))
    }
}

impl Footprint for Several {
    fn binding(&self) -> Binding<'_> {
        Binding { project: &self.project, root: &self.root, directory: &self.batch.directory, names: self.names }
    }

    fn reads(&self, path: &str, beneath: bool, names: Names) -> bool {
        self.batch.kind == Kind::Copy
            && self.batch.run(path, beneath, |member, new| {
                let from = &self.batch.members[member as usize].from;
                !new && matches!(relation(from, path, names), Relation::Same | Relation::Descendant)
            })
    }

    fn writes(&self, visit: &mut dyn FnMut(&str, bool) -> bool) -> bool {
        let leaves = self.batch.kind != Kind::Copy;
        self.batch.members.iter().any(|member| leaves && visit(&member.from, true) || !member.to.is_empty() && visit(&member.to, false))
    }

    /// All are held from the claim until it is given up.
    fn planned(&self, _: usize) -> Option<(&str, bool)> {
        None
    }

    fn hold_write(&self, _: &Engaged, _: usize, _: bool) {}

    fn release_reads(&self, _: &Engaged) {}
}

/// The steps of a renaming, so that every name is free once a file is to take
/// it. A file whose new name another one has goes after that one; of files that
/// wait for each other in a circle, one steps aside first and takes its name
/// last. No two members are to have one name.
pub(super) fn ordered(batch: &Batched) -> Vec<Step> {
    let count = batch.members.len();
    let mut steps = Vec::with_capacity(2 * count);
    let mut placed = vec![false; count];
    let mut waiting: Vec<u32> = Vec::new();
    for first in 0..count as u32 {
        let mut next = (!placed[first as usize]).then_some(first);
        let mut circle = false;
        while let Some(member) = next {
            placed[member as usize] = true;
            waiting.push(member);
            next = batch.waits_for(member);
            // One name is taken by one file, so whoever closes a circle waits
            // for the one it began with.
            circle = next == Some(first);
            next = next.filter(|next| !placed[*next as usize]);
        }
        if circle && waiting.len() > 1 {
            steps.push(Step { member: first, leg: Leg::Aside });
            steps.extend(waiting.drain(1..).rev().map(|member| Step { member, leg: Leg::Whole }));
            steps.push(Step { member: first, leg: Leg::Back });
            waiting.clear();
        } else {
            steps.extend(waiting.drain(..).rev().map(|member| Step { member, leg: Leg::Whole }));
        }
    }
    steps
}

/// What a batch established.
#[derive(Debug)]
pub(super) struct Told {
    operation: &'static str,
    /// `done`, `refused`, `failed`, `recovery_required` or `unknown`.
    outcome: &'static str,
    code: Option<&'static str>,
    assets: Listed,
    /// Of a plan, what keeps each file from its new name: by one byte each, 0
    /// for nothing, or else a place among `legend` counted from 1.
    codes: Option<(String, Vec<&'static str>)>,
    /// What was reviewed, or is applied, of an Auto Rename.
    numbered: Option<numbering::Told>,
    generation: String,
    /// For the log of the worker alone.
    detail: Option<String>,
}

const _: () = assert!(MEMBERS.div_ceil(3) * 4 + 8 * 1024 <= crate::protocol::MAX_MESSAGE_BYTES);

/// The retained result of a batch as the job reply reports it.
pub(super) fn summary(retained: &Retained) -> Option<Value> {
    let told = retained.0.downcast_ref::<Told>()?;
    Some(json!({ KIND: {
        "operation": told.operation, "outcome": told.outcome, "code": told.code,
        "count": told.assets.count, "ids": told.assets.ids,
        "codes": told.codes.as_ref().map(|(codes, _)| codes), "legend": told.codes.as_ref().map(|(_, legend)| legend),
        "numbered": told.numbered.as_ref().filter(|_| told.outcome == "done").map(numbering::Told::summary),
        "generation": told.generation,
    } }))
}

/// The transaction the job waits for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Pending {
    /// Records what is about to be done.
    Admit,
    /// Records what each copy is recognized by.
    Stage,
    /// Registers that it is done.
    Register,
    /// Records that all of it was taken back, or how far.
    End,
    /// Records that nothing of the deleted files is left.
    Finish,
}

/// What the job does with one file after another, from [`Batching::at`] on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Doing {
    /// Looks at what each file is, and, but for a renaming, at its new name.
    Look,
    /// Looks at the new names of a renaming, once all of its files are known.
    LookThere,
    /// Copies each to its private name.
    Copy,
    /// Has each take its step.
    Shift,
    /// Takes the steps back, from the last.
    Undo,
    /// Takes away the copies that are left, with their directory.
    Clear,
    /// Takes the deleted files away for good.
    Remove,
}

/// A batch, as a job.
pub(super) struct Batching {
    composition: Arc<Composition>,
    generation: Arc<str>,
    request: Request,
    told: Told,
    pending: Option<Pending>,
    /// What it holds, for its release alone.
    held: Option<Reservation>,
    /// The unit each transaction takes in turn.
    unit: Option<Reservation>,
    id: Option<OperationId>,
    /// Ends with the job: an operation nobody owns was interrupted.
    authority: Option<Authority>,
    root: Option<Root>,
    batch: Option<Arc<Batched>>,
    /// An Auto Rename whose files are still being looked at and named.
    survey: Option<Box<Survey>>,
    /// Each file, or the copy of it, as it was seen last.
    files: Vec<Facts>,
    /// Of a renaming, why a file cannot have its new name.
    codes: Vec<Option<&'static str>>,
    steps: Vec<Step>,
    aside: String,
    /// The private directory was made.
    parted: bool,
    doing: Doing,
    at: usize,
    copying: Option<Copying>,
    /// How many files have their new names for good.
    finished: u64,
    /// The step that could not be taken, or as many as there are.
    failed: usize,
    endings: Vec<(u32, Ending)>,
    /// Something the batch made could not be taken away.
    left: bool,
}

impl Batching {
    /// Takes over the job of `request`, whose specification `reservation` covered.
    pub(super) fn begin(composition: Arc<Composition>, generation: Arc<str>, request: Request, reservation: Option<Reservation>, execution: &Execution<'_>) -> Next {
        let told = Told {
            operation: request.name(),
            outcome: "failed",
            code: None,
            assets: Listed::default(),
            codes: None,
            numbered: None,
            generation: generation.to_string(),
            detail: None,
        };
        let mut this = Box::new(Batching {
            composition,
            generation,
            request,
            told,
            pending: None,
            held: None,
            unit: None,
            id: None,
            authority: None,
            root: None,
            batch: None,
            survey: None,
            files: Vec::new(),
            codes: Vec::new(),
            steps: Vec::new(),
            aside: String::new(),
            parted: false,
            doing: Doing::Look,
            at: 0,
            copying: None,
            finished: 0,
            failed: 0,
            endings: Vec::new(),
            left: false,
        });
        if !this.request.plan {
            let mut id = [0u8; 16];
            let Some(id) = fill_random(&mut id).ok().and_then(|()| OperationId::parse(&lower_hex(&id))) else {
                return this.fail(execution, "no random bytes could be had");
            };
            // Owned before it is recorded, so that its record is never taken for
            // an interrupted one.
            match execution.own(&this.generation, id.as_str()) {
                Ok(owned) => this.authority = Some(owned.into_authority()),
                Err(refused) => return this.fail(execution, &format!("the operation could not be owned: {refused:?}")),
            }
            this.aside = this.request.asked.kind.aside(&id);
            this.id = Some(id);
        }
        let asked = &this.request.asked;
        let need = match read(&this.composition, &this.generation, |store| store.asset_batch_bytes(asked)) {
            Ok(recorded) => FIXED_BYTES + asked.held_bytes(recorded),
            Err(error) => return this.fail(execution, &error.to_string()),
        };
        drop(reservation);
        // The memory is held for as long as the job is.
        Next::Await(
            this,
            Wait::Reserve { class: Class::Ordinary, needs: vec![(Resource::DatabaseRequests, Need::count(1)), (Resource::Structures, Need::new(0, need))] },
        )
    }

    fn send(mut self: Box<Self>, execution: &Execution<'_>, pending: Pending) -> Next {
        let Some(reservation) = self.unit.take() else { return self.fail(execution, "the job holds no database request unit") };
        self.pending = Some(pending);
        let class = if pending == Pending::Admit { WriteClass::Ordinary } else { WriteClass::Settlement };
        Next::Await(self, Wait::Write { class, reservation })
    }

    /// Ends as what it tells says.
    fn end(mut self: Box<Self>, execution: &Execution<'_>) -> Next {
        // The names are anyone's again before the answer is told.
        execution.release_footprint();
        self.authority = None;
        let Batching { told, held, unit, .. } = *self;
        drop((held, unit));
        let settled = execution.settle_processing(
            &format!("asset {}", told.operation),
            matches!(told.outcome, "done" | "refused"),
            told.detail.as_deref().filter(|_| told.outcome != "refused"),
            || Some(format!("the assets' {} ended {}", told.operation, told.outcome)),
        );
        execution.retain_held(Arc::new(told));
        Next::Done(settled)
    }

    /// Nothing was changed, for no reason of the request's.
    fn fail(mut self: Box<Self>, execution: &Execution<'_>, why: &str) -> Next {
        self.told.outcome = "failed";
        self.told.detail = Some(detail(why));
        self.end(execution)
    }

    fn unknown(mut self: Box<Self>, execution: &Execution<'_>, why: &str) -> Next {
        self.told.outcome = "unknown";
        self.told.detail = Some(detail(why));
        self.end(execution)
    }

    fn refused(&mut self, code: &'static str) {
        let applying = self.request.asked.numbering.is_some() && !self.request.plan;
        self.told.outcome = "refused";
        self.told.code = Some(if applying { numbering::applied(code) } else { code });
    }

    fn refuse(mut self: Box<Self>, execution: &Execution<'_>, code: &'static str) -> Next {
        self.refused(code);
        self.end(execution)
    }

    /// Decides the batch, claims its names and proves the project's directory.
    fn prepare(mut self: Box<Self>, execution: &Execution<'_>) -> Next {
        let asked = &self.request.asked;
        let project = asked.project;
        let planned = match read(&self.composition, &self.generation, |store| store.plan_asset_batch(asked)) {
            Ok(Ok(planned)) => planned,
            Ok(Err(refusal)) => return self.refuse(execution, refusal.code),
            Err(error) => return self.fail(execution, &error.to_string()),
        };
        let prove = |directory: &str, owner: &str| {
            Root::open(self.composition.projects(), project, directory, owner).map_err(|code| {
                // One whose directory was renamed since the decision has it under
                // the name its record gives it now.
                let now = read(&self.composition, &self.generation, |store| store.project_standing(project));
                let same = now.is_ok_and(|now| now.directory.as_deref() == Some(directory) && now.owner.as_deref() == Some(owner));
                if same { code } else { BUSY }
            })
        };
        let (batch, code, codes) = match planned {
            PlannedBatch::Unowned { directory } => return self.refuse(execution, if directory { UNBOUND } else { UNSAFE }),
            PlannedBatch::Refused { directory, owner, code } => {
                let code = prove(&directory, &owner).err().unwrap_or(code);
                return self.refuse(execution, code);
            }
            PlannedBatch::Numbered { directory, owner, members, codes, numbering } => {
                let root = match prove(&directory, &owner) {
                    Ok(root) => root,
                    Err(code) => return self.refuse(execution, code),
                };
                self.survey = Some(Box::new(Survey::new(project, (directory, owner), members, codes, numbering)));
                self.root = Some(root);
                return self.go_on(execution);
            }
            PlannedBatch::Batch { batch, code, codes } => (Arc::new(batch), code, codes),
        };
        if !self.request.plan && !Several::engage(execution, &self.composition, &batch) {
            return self.refuse(execution, BUSY);
        }
        let root = match prove(&batch.directory, &batch.owner) {
            Ok(root) => root,
            Err(code) => return self.refuse(execution, code),
        };
        let into = batch.into.as_ref().map(|into| storage::look(&root.directory, &into.slug));
        let code = match into {
            None | Some(Found::Directory) => code,
            Some(Found::Absent) => Some(batch.kind.codes().precheck),
            Some(_) => Some(UNSAFE),
        };
        if let Some(code) = code {
            return self.refuse(execution, code);
        }
        self.files = vec![Facts::default(); batch.members.len()];
        self.codes = codes;
        (self.batch, self.root) = (Some(batch), Some(root));
        self.go_on(execution)
    }

    /// Whether physical step `ordinal` of the operation's record may be made
    /// now.
    fn issued<T>(&self, execution: &Execution<'_>, ordinal: usize, call: impl FnOnce() -> T) -> Option<T> {
        let scope = IssueScope {
            generation: self.generation.to_string(),
            operation: self.id.as_ref()?.as_str().to_owned(),
            first: ordinal,
            count: 1,
            action: IssueAction::Effect,
        };
        let _issue = execution.issue(scope).ok()?;
        Some(call())
    }

    /// Does one file after another, for as long as other work can wait.
    fn go_on(mut self: Box<Self>, execution: &Execution<'_>) -> Next {
        if let Some(survey) = self.survey.take() {
            return self.survey(execution, survey);
        }
        let until = Instant::now() + SLICE;
        let (Some(batch), Some(root)) = (self.batch.clone(), self.root.take()) else { return self.fail(execution, "the job has no batch") };
        // Its directory may be another one since it was proven, or since the
        // last turn.
        let still = root.still(self.composition.projects());
        let mut buffer = if self.doing == Doing::Copy { vec![0; BUFFER_BYTES] } else { Vec::new() };
        let after = loop {
            if let Err(code) = still {
                break self.moved_away(code);
            }
            let went = match self.doing {
                Doing::Look => self.look(&batch, &root),
                Doing::LookThere => self.look_there(&batch, &root),
                Doing::Copy => self.copy(execution, &batch, &root, &mut buffer),
                Doing::Shift => self.shift(execution, &batch, &root),
                Doing::Undo => self.take_back(&batch, &root),
                Doing::Clear => self.clear(&root, until),
                Doing::Remove => self.remove(execution, &batch, &root),
            };
            match went {
                After::More if Instant::now() < until => {}
                After::More => {
                    self.root = Some(root);
                    return Next::Await(self, Wait::Yield);
                }
                after => break after,
            }
        };
        self.root = Some(root);
        match after {
            After::More => Next::Await(self, Wait::Yield),
            After::Again => self.go_on(execution),
            After::Write(pending) => self.send(execution, pending),
            After::Over => self.end(execution),
        }
    }

    /// Looks at the files and directories of an Auto Rename, for as long as other
    /// work can wait, and reviews or applies it once all are known.
    fn survey(mut self: Box<Self>, execution: &Execution<'_>, mut survey: Box<Survey>) -> Next {
        let until = Instant::now() + SLICE;
        let Some(root) = &self.root else { return self.fail(execution, "the job has no directory") };
        if let Err(code) = root.still(self.composition.projects()) {
            return self.refuse(execution, code);
        }
        loop {
            match survey.go_on(&root.directory) {
                Ok(true) if Instant::now() < until => {}
                Ok(true) => {
                    self.survey = Some(survey);
                    return Next::Await(self, Wait::Yield);
                }
                Ok(false) => break,
                Err(code) => return self.refuse(execution, code),
            }
        }
        let project = self.request.asked.project;
        if let Err(error) = read(&self.composition, &self.generation, |store| store.asset_names(project, |asset, path| survey.recorded(asset, path))) {
            return self.fail(execution, &error.to_string());
        }
        survey.end();
        let told = survey.told(&self.generation);
        if self.request.plan {
            self.told.assets.count = self.request.asked.assets.len() as u64;
            self.told.numbered = Some(told);
            self.told.outcome = "done";
            return self.end(execution);
        }
        let reviewed = self.request.asked.numbering.as_ref().and_then(|numbering| numbering.reviewed.as_deref()).unwrap_or_default();
        if !numbering::same(&told, reviewed) {
            return self.refuse(execution, STALE_PLAN);
        }
        if let Some(code) = survey.refusal() {
            return self.refuse(execution, code);
        }
        let (batch, files) = survey.batch();
        let batch = Arc::new(batch);
        if !Several::engage(execution, &self.composition, &batch) {
            return self.refuse(execution, BUSY);
        }
        // Each file is looked at once more now that its names are claimed.
        self.told.numbered = Some(told);
        self.codes = vec![None; files.len()];
        self.files = files;
        self.batch = Some(batch);
        self.go_on(execution)
    }

    /// The project's directory is not the one it was. Nothing in it is touched
    /// any more: what was done there its record tells recovery.
    fn moved_away(&mut self, code: &'static str) -> After {
        match self.doing {
            Doing::Look | Doing::LookThere => {
                self.refused(code);
                After::Over
            }
            Doing::Shift | Doing::Copy if self.at == 0 && !self.parted => {
                self.refused(code);
                self.none_done()
            }
            _ => {
                self.told.outcome = "recovery_required";
                self.told.detail = Some(detail(&format!("the project's directory is not the one it was: {code}")));
                After::Over
            }
        }
    }

    /// Nothing was done of what is recorded.
    fn none_done(&mut self) -> After {
        self.endings = (0..self.steps.len() as u32).rev().map(|ordinal| (ordinal, Ending::Undone)).collect();
        After::Write(Pending::End)
    }

    /// Begins `doing` with the first file.
    fn turn_to(&mut self, doing: Doing) -> After {
        (self.doing, self.at) = (doing, 0);
        After::Again
    }

    fn look(&mut self, batch: &Batched, root: &Root) -> After {
        let Some(member) = batch.members.get(self.at) else {
            return if batch.kind == Kind::Rename { self.turn_to(Doing::LookThere) } else { self.looked(batch) };
        };
        let precheck = batch.kind.codes().precheck;
        let renaming = batch.kind == Kind::Rename;
        if renaming && self.codes[self.at].is_some() {
            self.at += 1;
            return After::More;
        }
        let code = match storage::look(&root.directory, &member.from) {
            // It is the file that was reviewed, and as it was then.
            Found::File(file) if self.request.asked.numbering.is_some() && file != self.files[self.at] => Some(STALE_PLAN),
            Found::File(file) => {
                self.files[self.at] = file;
                None
            }
            Found::Unsafe if batch.kind != Kind::Delete => Some(FILE_UNSAFE),
            Found::Absent if renaming => Some(super::SOURCE_MISSING),
            Found::Link if renaming => Some(super::SOURCE_SYMLINK),
            Found::Directory | Found::Other if renaming => Some(super::SOURCE_NOT_REGULAR),
            Found::Unknown if renaming => Some(FILE_UNSAFE),
            _ => Some(precheck),
        };
        if renaming {
            self.codes[self.at] = code;
        }
        let code = code.filter(|_| !renaming).or_else(|| {
            if renaming || batch.kind == Kind::Delete {
                return None;
            }
            match storage::look(&root.directory, &member.to) {
                Found::Absent => None,
                Found::Unsafe => Some(DIRECTORY_UNSAFE),
                Found::Unknown => Some(precheck),
                _ => Some(batch.kind.codes().conflict),
            }
        });
        if let Some(code) = code {
            self.refused(code);
            return After::Over;
        }
        self.at += 1;
        After::More
    }

    fn look_there(&mut self, batch: &Batched, root: &Root) -> After {
        let Some(member) = batch.members.get(self.at) else { return self.compared(batch) };
        if self.codes[self.at].is_none() {
            let leaves = |file: Facts| {
                let Some(other) = batch.waits_for(self.at as u32).map(|other| &self.files[other as usize]) else { return false };
                file.numbered_as(other) || file.file == 0 && file.same_file(other)
            };
            self.codes[self.at] = match storage::look(&root.directory, &member.to) {
                Found::Unsafe => Some(DIRECTORY_UNSAFE),
                _ if member.taken => Some(CONFLICT),
                Found::Absent => None,
                Found::Unknown => Some(DIRECTORY_UNSAFE),
                // The file that has the name gives it up.
                Found::File(file) if leaves(file) => None,
                _ => Some(CONFLICT),
            };
        }
        self.at += 1;
        After::More
    }

    /// Once every file and name of a renaming was looked at.
    fn compared(&mut self, batch: &Batched) -> After {
        batch.mark_duplicates(&mut self.codes);
        // A name is not free either where the file that has it does not leave.
        // One name has one taker, so each is told by the one before it.
        let mut kept: Vec<u32> = (0..batch.members.len() as u32).filter(|member| self.codes[*member as usize].is_some()).collect();
        while let Some(member) = kept.pop() {
            let from = &batch.members[member as usize].from;
            batch.run(from, false, |other, new| {
                if new && other != member && self.codes[other as usize].is_none() {
                    self.codes[other as usize] = Some(CONFLICT);
                    kept.push(other);
                }
                false
            });
        }
        if self.request.plan {
            return self.planned(batch);
        }
        match self.codes.iter().flatten().next() {
            Some(code) => {
                self.refused(code);
                After::Over
            }
            None => self.looked(batch),
        }
    }

    /// Tells of each file of a renaming whether it can have its new name.
    fn planned(&mut self, batch: &Batched) -> After {
        let label = self.composition.root_label();
        let codes = &mut self.codes;
        if let Err(error) = read(&self.composition, &self.generation, |store: &Store| store.mark_pending(batch, label, codes)) {
            self.told.detail = Some(detail(&error.to_string()));
            return After::Over;
        }
        let mut legend: Vec<&'static str> = Vec::new();
        let places: Vec<u8> = self
            .codes
            .iter()
            .map(|code| {
                let Some(code) = code else { return 0 };
                let place = legend.iter().position(|known| known == code).unwrap_or_else(|| {
                    legend.push(code);
                    legend.len() - 1
                });
                place as u8 + 1
            })
            .collect();
        self.told.assets.count = batch.members.len() as u64;
        self.told.codes = Some((base64::engine::general_purpose::STANDARD.encode(&places), legend));
        self.told.outcome = "done";
        After::Over
    }

    /// Nothing is in the way: what is about to be done is recorded.
    fn looked(&mut self, batch: &Batched) -> After {
        let all = |leg| (0..batch.members.len() as u32).map(|member| Step { member, leg }).collect();
        self.steps = match batch.kind {
            Kind::Move => all(Leg::Whole),
            Kind::Copy => all(Leg::Back),
            Kind::Delete => all(Leg::Aside),
            Kind::Rename => ordered(batch),
        };
        After::Write(Pending::Admit)
    }

    /// Makes the private directory, if the steps need one.
    fn part(&mut self, execution: &Execution<'_>, root: &Root) -> Result<(), &'static str> {
        if self.parted || self.steps.iter().all(|step| step.leg == Leg::Whole) {
            return Ok(());
        }
        // Whatever comes of it, it is to be taken away again.
        self.parted = true;
        match self.issued(execution, 0, || storage::set_aside(&root.directory, &self.aside)) {
            Some(Ok(())) => Ok(()),
            Some(Err(why)) => {
                self.told.detail = Some(detail(&why));
                Err("the private directory could not be made")
            }
            None => Err("the session is ending"),
        }
    }

    /// Copies files to their private names.
    fn copy(&mut self, execution: &Execution<'_>, batch: &Batched, root: &Root, buffer: &mut [u8]) -> After {
        if let Err(why) = self.part(execution, root) {
            return self.give_up(why);
        }
        let Some(member) = batch.members.get(self.at) else { return After::Write(Pending::Stage) };
        if execution.stop_requested() {
            return self.give_up("the session is ending");
        }
        let to = private(&self.aside, self.at as u32);
        let mut copying = match self.copying.take() {
            Some(copying) => copying,
            None => match self.issued(execution, self.at, || Copying::begin(&root.directory, &member.from, &to, &self.files[self.at])) {
                Some(Ok(copying)) => copying,
                Some(Err(why)) => return self.give_up(&why),
                None => return self.give_up("the session is ending"),
            },
        };
        match copying.go_on(buffer) {
            Ok(false) => self.copying = Some(copying),
            Ok(true) => {
                // Closed before it is looked at: a share may set its time only
                // then.
                drop(copying);
                let Found::File(copy) = storage::look(&root.directory, &to) else { return self.give_up("a copy could not be looked at") };
                self.files[self.at] = copy;
                self.at += 1;
            }
            Err(why) => return self.give_up(&why),
        }
        After::More
    }

    /// Has the next file take its step.
    fn shift(&mut self, execution: &Execution<'_>, batch: &Batched, root: &Root) -> After {
        if let Err(why) = self.part(execution, root) {
            return self.give_up(why);
        }
        let Some(step) = self.steps.get(self.at).copied() else {
            self.flush(batch, root);
            // Nothing is left in it but of a deletion.
            if self.parted && batch.kind != Kind::Delete && storage::clear_aside(&root.directory, &self.aside, false, || Flow::Continue) != Some(Cleared::Gone) {
                return self.give_up("the private directory could not be taken away");
            }
            return After::Write(Pending::Register);
        };
        let (from, to) = batch.ends(&self.aside, step);
        let file = self.files[step.member as usize];
        let moved = self.issued(execution, self.at, || storage::relocate_within(&root.directory, &from, &to, &file, false));
        match moved {
            Some(Moved::There(now)) => {
                self.files[step.member as usize] = now;
                self.at += 1;
                if batch.kind == Kind::Rename && step.leg != Leg::Aside {
                    self.finished += 1;
                    execution.progress(self.finished, batch.members.len() as u64);
                }
                After::More
            }
            Some(Moved::Here { taken: true }) => {
                self.refused(batch.kind.codes().conflict);
                self.give_up("something took a name at the last moment")
            }
            Some(Moved::Here { taken: false }) => self.give_up("a file could not be moved"),
            Some(Moved::Gone) => self.give_up("a file was gone"),
            Some(Moved::Twice | Moved::Unclear) => self.give_up("whether a file moved could not be told"),
            None => self.give_up("the session is ending"),
        }
    }

    /// Flushes every directory a file was moved from or to. That narrows a
    /// crash window only, and storage may refuse it.
    fn flush(&self, batch: &Batched, root: &Root) {
        batch.directories(|directory| {
            if let Ok(directory) = root.directory.open_listed_directory(directory) {
                let _ = flush_directory(directory.dir());
            }
        });
        let _ = flush_directory(root.directory.dir());
    }

    /// Has everything be as it was. What the batch is told to have come to
    /// stays, unless that fails.
    fn give_up(&mut self, why: &str) -> After {
        self.told.detail.get_or_insert_with(|| detail(why));
        self.copying = None;
        let copying = self.doing == Doing::Copy;
        // Steps that were not reached need nothing.
        let reached = if copying { 0 } else { (self.at + 1).min(self.steps.len()) };
        self.endings.clear();
        self.endings.extend((reached as u32..self.steps.len() as u32).rev().map(|ordinal| (ordinal, Ending::Undone)));
        self.failed = self.at;
        self.at = reached;
        self.doing = Doing::Undo;
        After::Again
    }

    /// Takes the last step that is left back.
    fn take_back(&mut self, batch: &Batched, root: &Root) -> After {
        let Some(at) = self.at.checked_sub(1) else {
            self.flush(batch, root);
            return self.turn_to(Doing::Clear);
        };
        let step = self.steps[at];
        let (from, to) = batch.ends(&self.aside, step);
        let ending = back(&root.directory, batch.kind, (&from, &to), step.leg, Some(&self.files[step.member as usize]));
        match ending {
            Ending::Undone => {}
            // Gone before anything was done with it.
            Ending::Lost if at == self.failed => {}
            Ending::Lost | Ending::Astray => {
                self.told.outcome = "recovery_required";
                self.told.code = None;
            }
        }
        self.endings.push((at as u32, ending));
        self.at = at;
        After::More
    }

    /// Takes the private directory away, with the copies that are left in it.
    fn clear(&mut self, root: &Root, until: Instant) -> After {
        let made = self.request.asked.kind == Kind::Copy;
        if self.parted {
            let decide = || if Instant::now() < until { Flow::Continue } else { Flow::Stop };
            match storage::clear_aside(&root.directory, &self.aside, made, decide) {
                None => return After::More,
                Some(cleared) => self.left = cleared != Cleared::Gone,
            }
        }
        After::Write(Pending::End)
    }

    /// Takes the next deleted file away for good.
    fn remove(&mut self, execution: &Execution<'_>, batch: &Batched, root: &Root) -> After {
        if execution.stop_requested() {
            // The next session removes the rest.
            return self.left_over("the session is ending");
        }
        if self.at < batch.members.len() {
            let path = private(&self.aside, self.at as u32);
            self.left |= storage::discard(&root.directory, &path, &self.files[self.at]) != Discarded::Gone;
            self.at += 1;
            return After::More;
        }
        if storage::clear_aside(&root.directory, &self.aside, false, || Flow::Continue) == Some(Cleared::Gone) && !self.left {
            return After::Write(Pending::Finish);
        }
        self.left_over("a deleted file is still in its private directory")
    }

    /// The assets are deleted and something of their files is left, which
    /// recovery takes up.
    fn left_over(&mut self, why: &str) -> After {
        self.told.outcome = "recovery_required";
        self.told.detail = Some(detail(why));
        After::Over
    }

    /// Goes on from what the write owner answered.
    fn written(mut self: Box<Self>, execution: &Execution<'_>, written: Written) -> Next {
        let Some(pending) = self.pending.take() else { return self.fail(execution, "a write completed that nobody waited for") };
        let disposition = written.disposition();
        let Written { outcome, reservation, .. } = written;
        self.unit = Some(reservation);
        let decision = match outcome {
            WriteOutcome::Committed(decision) => decision,
            WriteOutcome::Failed(fault) | WriteOutcome::Unsettled(fault) => {
                let why = fault.detail.to_string();
                return self.unwritten(execution, pending, disposition, &why);
            }
            WriteOutcome::NotAttempted(refusal) => return self.unwritten(execution, pending, disposition, &format!("not attempted: {refusal:?}")),
        };
        match pending {
            Pending::Admit => match decision.take::<Decided<()>>() {
                Some(Ok(())) => {
                    if self.request.asked.kind == Kind::Rename {
                        execution.progress(0, self.files.len() as u64);
                    }
                    self.turn_to(if self.request.asked.kind == Kind::Copy { Doing::Copy } else { Doing::Shift });
                    self.go_on(execution)
                }
                Some(Err(refusal)) => self.refuse(execution, refusal.code),
                None => self.fail(execution, "nothing was decided"),
            },
            Pending::Stage => {
                self.turn_to(Doing::Shift);
                self.go_on(execution)
            }
            Pending::Register => match decision.take::<Decided<Listed>>() {
                Some(Ok(listed)) => self.registered(execution, listed),
                Some(Err(refusal)) => {
                    self.refused(refusal.code);
                    self.undo(execution, "what the batch was decided from holds no more")
                }
                None => self.undo(execution, "nothing was decided"),
            },
            Pending::End | Pending::Finish => self.end(execution),
        }
    }

    /// Has everything be as it was, and goes on with that.
    fn undo(mut self: Box<Self>, execution: &Execution<'_>, why: &str) -> Next {
        self.give_up(why);
        self.go_on(execution)
    }

    fn registered(mut self: Box<Self>, execution: &Execution<'_>, listed: Listed) -> Next {
        self.told.outcome = "done";
        self.told.code = None;
        self.told.assets = listed;
        if self.request.asked.kind != Kind::Delete {
            return self.end(execution);
        }
        // The names of the deleted files are anyone's again.
        execution.release_footprint();
        self.turn_to(Doing::Remove);
        self.go_on(execution)
    }

    /// A transaction that did not commit, or may have.
    fn unwritten(mut self: Box<Self>, execution: &Execution<'_>, pending: Pending, disposition: Disposition, why: &str) -> Next {
        let uncertain = disposition == Disposition::Uncertain;
        match pending {
            Pending::Admit if uncertain => {
                self.told.detail = Some(detail(why));
                self.none_done();
                self.send(execution, Pending::End)
            }
            Pending::Admit => self.fail(execution, why),
            Pending::Stage => {
                self.doing = Doing::Copy;
                self.undo(execution, why)
            }
            Pending::Register => {
                let standing = match (uncertain, &self.id) {
                    (false, _) => Ok(None),
                    (true, Some(id)) => read(&self.composition, &self.generation, |store| store.asset_batch_registered(id)),
                    _ => Err(PersistenceError::Conflict("the operation has no id".to_owned())),
                };
                match standing {
                    Ok(Some(listed)) => self.registered(execution, listed),
                    Ok(None) => {
                        self.told.outcome = "failed";
                        self.told.code = (self.request.asked.kind == Kind::Delete).then_some(DELETE_UNRECORDED);
                        self.undo(execution, why)
                    }
                    // Nothing is known. The files are left where they are:
                    // recovery reads what was recorded once it can be read.
                    Err(_) => self.unknown(execution, why),
                }
            }
            // Its record stays, which recovery settles.
            Pending::End | Pending::Finish => {
                self.told.detail.get_or_insert_with(|| detail(why));
                self.end(execution)
            }
        }
    }
}

/// What is to be done once the job is through with one file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum After {
    /// The same with the next.
    More,
    /// Something else, from its beginning.
    Again,
    Write(Pending),
    /// What it tells is established.
    Over,
}

/// Has the file that was to go from `from` to `to` be where it was, `leg` saying
/// which of the two is private. A copy is taken away instead, unless it never
/// got its name; one without `file` never did.
pub(super) fn back(root: &crate::filesystem::workspace::ContainedRoot, kind: Kind, (from, to): (&str, &str), leg: Leg, file: Option<&Facts>) -> Ending {
    let Some(file) = file else { return Ending::Undone };
    if kind == Kind::Copy {
        if matches!(storage::look(root, from), Found::File(_)) {
            // It has its private name yet, alone or beside the other.
            return match storage::settled(root, from, to, file) {
                Moved::Twice => match storage::discard(root, to, file) {
                    Discarded::Gone => Ending::Undone,
                    _ => Ending::Astray,
                },
                Moved::Unclear => Ending::Astray,
                _ => Ending::Undone,
            };
        }
        return match storage::discard(root, to, file) {
            Discarded::Gone => Ending::Undone,
            // Whoever changed or replaced it has it now.
            Discarded::Other => Ending::Lost,
            Discarded::Unclear => Ending::Astray,
        };
    }
    if let (Leg::Back, Some((aside, _))) = (leg, from.rsplit_once('/')) {
        // It is taken away before the batch is registered. One that is there
        // stays.
        let _ = storage::set_aside(root, aside);
    }
    let returned = match leg {
        Leg::Whole => storage::put_back(root, from, to, file),
        Leg::Aside => storage::put_back_private(root, from, to, false, file),
        Leg::Back => storage::put_back_private(root, from, to, true, file),
    };
    match returned {
        Returned::Back => Ending::Undone,
        // It may not have come so far. The step before, which had it stand
        // aside, tells whether it is lost.
        Returned::Gone if leg == Leg::Back => Ending::Undone,
        Returned::Gone => Ending::Lost,
        Returned::Astray => Ending::Astray,
    }
}

impl Continuation for Batching {
    fn kind(&self) -> &'static str {
        KIND
    }

    /// It takes no project's grant: what it needs of a project it claims itself
    /// ([`Several`]).
    fn phased(&self) -> bool {
        true
    }

    fn identity(&self) -> Identity {
        Identity {
            generation: Some(Arc::clone(&self.generation)),
            operation: self.id.as_ref().map(|id| id.as_str().into()),
            phase: match self.pending {
                Some(Pending::Admit) => "admit",
                Some(Pending::Stage) => "stage",
                Some(Pending::Register) => "register",
                Some(Pending::End) => "end",
                Some(Pending::Finish) => "finish",
                None => "between",
            },
            item: None,
        }
    }

    fn resume(mut self: Box<Self>, execution: &Execution<'_>, completion: Completion) -> Next {
        match completion {
            Completion::Reserved(mut reservation) => {
                let Ok(unit) = reservation.split(Resource::DatabaseRequests, Need::count(1)) else {
                    return self.fail(execution, "the reservation holds no database request unit");
                };
                self.held = Some(reservation);
                self.unit = Some(unit);
                self.prepare(execution)
            }
            Completion::Resumed => self.go_on(execution),
            Completion::Written(written) => self.written(execution, written),
            // Files have moved and nothing can be recorded any more. The record
            // tells recovery everything it needs.
            _ if matches!(self.pending, Some(Pending::Register | Pending::Stage)) => self.unknown(execution, "the session is ending"),
            _ if matches!(self.pending, Some(Pending::End | Pending::Finish)) => self.end(execution),
            _ => self.fail(execution, "it was stopped before it began"),
        }
    }

    fn write(&self, w: &Write<'_>) -> Result<Decision, PersistenceError> {
        let nothing = || PersistenceError::Conflict("the job has nothing to write".to_owned());
        let (id, batch) = (self.id.as_ref().ok_or_else(nothing)?, self.batch.as_deref().ok_or_else(nothing)?);
        Ok(match self.pending.ok_or_else(nothing)? {
            Pending::Admit => Decision::new(w.admit_asset_batch(id, self.composition.root_label(), batch, &self.steps, &self.files)?),
            Pending::Stage => {
                w.stage_asset_copies(id, &self.files)?;
                Decision::new(())
            }
            Pending::Register => Decision::new(w.register_asset_batch(id, batch, self.steps.len(), &self.files)?),
            Pending::End => {
                w.end_asset_steps(id, &self.endings, self.told.detail.as_deref())?;
                w.end_asset_batch(id, self.left)?;
                Decision::new(())
            }
            Pending::Finish => {
                w.end_asset_batch(id, false)?;
                Decision::new(())
            }
        })
    }
}

#[cfg(test)]
pub(crate) mod tests;
