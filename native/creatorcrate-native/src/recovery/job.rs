//! The recovery capability of the recovery qualification composition: what
//! the trusted Node.js composition may ask of native recovery over the
//! private protocol, and the recovery job that carries it out.
//!
//! **Authority.** The composition grants one projects root, one native
//! workspace area beside it and one root label ([`Composition`]). A request
//! names its project ([`Project`]) by identity, its directory beneath that
//! root (one plain path component) and whether it is archived, as the
//! application read them from its own project record; nothing a browser
//! supplies is authority. A request about an operation is refused unless the
//! record belongs to that project under the composition's root label; the
//! accepted recovery functions then decide everything else, and nothing here
//! decides eligibility on their behalf.
//!
//! **Records-only requests** run on the protocol session's own connection and
//! never open project storage ([`Session`]): the Recovery Details projection
//! (`recovery_view`), the obligations a legacy Keep or "Accept current
//! situation" would relinquish (`recovery_obligations`), and the pages of a
//! reconciliation request that a recovery job retained (`recovery_result`).
//!
//! **Recovery jobs** ([`run`]) are jobs of their project, so the engine's
//! project grant keeps every other job of the project out for their whole
//! duration. Each opens its own connection for the session's database
//! generation and closes it before it returns, so no connection is shared
//! between threads and every write stays generation-checked; no transaction
//! is held across storage or IPC. On an archived project every mutation, scan
//! and native recovery pass is refused here, at dispatch, whatever a
//! projection offered: its adopted legacy records are only observed, while
//! records-only decisions and acknowledgement stay available. The job retains
//! its [`Outcome`] and its terminal state follows it: a refusal fails the job
//! with the refusal retained, a stop that interrupted a pass cancels it with
//! what the pass did, and only what the records say is reported as settled.
//!
//! **Bounded confirmation.** The obligations of a legacy Keep or acceptance
//! are delivered in pages, each carrying the digest of the complete list as
//! derived at that moment. A confirmation names only that digest; the job
//! derives the list again and proceeds only while the digest still matches,
//! handing the accepted functions the list they themselves compare, so a
//! stale or changed list relinquishes nothing and no confirmation needs a
//! frame as large as its list. The digest binds a confirmation to the list
//! as this worker build derives it; it is not a security mechanism, because
//! only the trusted composition speaks this protocol.
//!
//! **Reconciliation.** The request of a plain reconciliation, "Accept current
//! files" or "Accept current situation" is retained held by its job, so
//! neither expiry nor eviction removes it during a long scan, and paged to
//! Node, which validates it against the records under its project lock and
//! scans. A settlement job then settles exactly that retained request with
//! the scan's coverage, one code per requested path in request order, and
//! `legacy::settle_reconciled` validates it against the records once more.
//! Node releases the hold (`job_release`) once the request is settled or
//! abandoned; an unreleased hold ends with the session or the project's next
//! request. A request with more paths than one settlement frame carries is
//! refused before anything is scanned.

use std::hash::{DefaultHasher, Hash, Hasher};
use std::io;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use cap_std::ambient_authority;
use cap_std::fs::Dir;
use serde_json::{Map, Value, json};

use crate::durable::{DurableError, Scope};
use crate::filesystem::movement::DisposalMode;
use crate::filesystem::workspace::{ContainedRoot, Flow, WorkspaceArea, relative_path};
use crate::jobs::{Engine, Execution, Retained, UnknownJob};
use crate::persistence::records::{OperationId, OperationRecord, Origin, Phase};
use crate::persistence::{PersistenceError, Store};

use super::legacy::{
    self, Access, Coverage, DisposalTarget, ProjectCoverage, ReconciliationRequest, Relinquished,
    Settlement,
};
use super::projection::{self, Cursor};
use super::{Condition, Presence, Report};

/// Recovery only reopens recorded directories and never stages new data, so
/// the workspaces it binds may write nothing.
const RECOVERY_WORKSPACE_BYTES: u64 = 0;
const NATIVE_AREA_PREFIX: &str = "native";
/// What one records-only page may hold, as for the projection.
const PAGE_BUDGET: usize = projection::DEFAULT_BUDGET;
/// Requested paths one settlement frame can carry, one coverage code each,
/// with room for its envelope and a maximal escaped project directory.
pub const MAX_SETTLEMENT_PATHS: usize = 60_000;
const MAX_DIRECTORY_BYTES: usize = 255;
/// Request ids, job ids and project ids share JavaScript's exact range.
const MAX_INTEGER: u64 = (1 << 53) - 1;
/// Conditions a disposal result lists; the rest are counted.
const MAX_CONDITIONS: usize = 16;
const MAX_MESSAGE_BYTES: usize = 256;

const NOT_OWNED: &str = "the record does not belong to the requested project root";
const ARCHIVED_MUTATION: &str = "mutations are withheld while the project is archived";
const ARCHIVED_SCAN: &str = "scans are withheld while the project is archived";
const STALE: &str = "the obligations changed since they were presented; review them again";

/// What the recovery qualification composition grants: the database and
/// the generation the session was started for, the projects root, the native
/// workspace area on the same storage and the root label of project
/// directories.
pub struct Composition {
    database: PathBuf,
    generation: String,
    projects: ContainedRoot,
    native: Dir,
    native_location: PathBuf,
    root_label: String,
}

impl Composition {
    /// Binds the two roots, which must be existing, distinct directories,
    /// neither inside the other, so the native area is never part of a
    /// project and no project is part of the native area.
    pub fn open(
        database: &Path,
        generation: &str,
        projects_root: &Path,
        native_root: &Path,
        root_label: &str,
    ) -> io::Result<Composition> {
        let invalid =
            |message: &str| io::Error::new(io::ErrorKind::InvalidInput, message.to_owned());
        if !valid_root_label(root_label) {
            return Err(invalid("the root label is not a recorded root label"));
        }
        let projects = std::fs::canonicalize(projects_root)?;
        let native = std::fs::canonicalize(native_root)?;
        if projects.starts_with(&native) || native.starts_with(&projects) {
            return Err(invalid(
                "the projects root and the native workspace area must not contain each other",
            ));
        }
        Ok(Composition {
            database: database.to_owned(),
            generation: generation.to_owned(),
            projects: ContainedRoot::open_ambient(&projects)?,
            native: Dir::open_ambient_dir(&native, ambient_authority())?,
            native_location: native,
            root_label: root_label.to_owned(),
        })
    }

    /// The scope grant of `project`: its directory, opened beneath the
    /// projects root without following a link, and the native workspace
    /// area. Opening it is the only storage access a job makes before the
    /// recovery functions act.
    fn scope(&self, project: &Project) -> Result<Scope, String> {
        let root = self
            .projects
            .open_directory_nofollow(&project.directory)
            .map_err(|e| format!("the project directory cannot be opened: {e}"))?;
        let native = self
            .native
            .try_clone()
            .map_err(|e| format!("the native workspace area cannot be opened: {e}"))?;
        Ok(Scope::grant(
            Some(project.id),
            self.root_label.clone(),
            root,
            WorkspaceArea::new(
                native,
                self.native_location.clone(),
                NATIVE_AREA_PREFIX,
                RECOVERY_WORKSPACE_BYTES,
            ),
        ))
    }

    /// A connection of the job's own, for the session's generation.
    fn store(&self) -> Result<Store, String> {
        Store::open_expecting(&self.database, &self.generation)
            .map_err(|e| format!("the native database cannot be opened: {e}"))
    }
}

/// As `native_operations.root_label` admits it.
fn valid_root_label(label: &str) -> bool {
    let mut bytes = label.bytes();
    label.len() <= 64
        && bytes.next().is_some_and(|first| first.is_ascii_lowercase())
        && bytes.all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"._-".contains(&b))
}

/// The project a request concerns, as the trusted composition read it from
/// the project record.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Project {
    pub id: i64,
    /// One plain path component beneath the projects root.
    pub directory: String,
    pub archived: bool,
}

impl Project {
    fn parse(value: Option<&Value>) -> Result<Project, String> {
        let malformed = || {
            "\"scope\" must be { \"project_id\": a positive integer, \"directory\": one plain path component, \"archived\": a boolean }"
                .to_owned()
        };
        let scope = value.and_then(Value::as_object).ok_or_else(malformed)?;
        let id = scope
            .get("project_id")
            .and_then(Value::as_u64)
            .filter(|id| (1..=MAX_INTEGER).contains(id))
            .ok_or_else(malformed)?;
        let directory = scope
            .get("directory")
            .and_then(Value::as_str)
            .ok_or_else(malformed)?;
        let archived = scope
            .get("archived")
            .and_then(Value::as_bool)
            .ok_or_else(malformed)?;
        if !plain_component(directory) {
            return Err(format!(
                "the project directory {directory:?} is not one plain path component"
            ));
        }
        Ok(Project {
            id: id as i64,
            directory: directory.to_owned(),
            archived,
        })
    }

    fn access(&self) -> Access {
        Access {
            archived: self.archived,
        }
    }

    /// The engine's project grant key: the project's identity, so no other
    /// spelling of a project can run beside its recovery.
    pub fn grant(&self) -> String {
        self.id.to_string()
    }
}

/// One component that names an entry of its parent: never empty, `.`, `..`
/// or a separator, and within a file name's length.
fn plain_component(name: &str) -> bool {
    name.len() <= MAX_DIRECTORY_BYTES
        && !name.contains(['/', '\\', '\0'])
        && relative_path(name).is_ok_and(|path| {
            let mut components = path.components();
            matches!(components.next(), Some(Component::Normal(_))) && components.next().is_none()
        })
}

/// A validated recovery job: its project and what it is to do.
pub struct Request {
    project: Project,
    action: Action,
}

enum Action {
    /// "Check again": the native pass (not while archived) and the legacy
    /// pass (observation only while archived).
    Check,
    /// A legacy Keep names the digest of the obligations it relinquishes.
    Keep {
        id: OperationId,
        obligations: Option<String>,
    },
    Acknowledge {
        id: OperationId,
    },
    /// A native disposal names its mode, a legacy one the copy it confirms.
    Dispose {
        id: OperationId,
        ordinal: u32,
        mode: Option<DisposalMode>,
        copy: Option<(String, String)>,
    },
    /// The scan request of a plain reconciliation, or of "Accept current
    /// files" when `accept_files`: the records say which it is, and this
    /// only refuses the other.
    Reconcile {
        id: OperationId,
        accept_files: bool,
    },
    AcceptSituation {
        id: OperationId,
        obligations: String,
    },
    Settle {
        request: Arc<ReconciliationRequest>,
        coverage: Vec<(String, Coverage)>,
        project: ProjectCoverage,
    },
}

/// What a recovery job established, retained with its terminal record.
pub enum Outcome {
    Checked {
        project: i64,
        reports: Vec<Report>,
        /// Whether the native pass ran; it is withheld while archived.
        native: bool,
    },
    Kept,
    Acknowledged,
    /// What the disposal attempt reported; the records say what it did.
    Disposal {
        conditions: Vec<Condition>,
    },
    Reconciliation {
        project: i64,
        request: Arc<ReconciliationRequest>,
    },
    Settled {
        settlement: Settlement,
        requested: usize,
    },
    Refused(String),
}

/// Parses the recovery fields of a `job_submit` `job` object:
/// `{ "kind": "recovery", "project": "<project id>", "scope": { "project_id",
/// "directory", "archived" }, "action", ... }`, where `action` is `check`,
/// `keep` (`operation_id`, `obligations`? digest), `acknowledge`
/// (`operation_id`), `dispose` (`operation_id`, `ordinal`, `mode`? of
/// `file` | `empty_directory` | `tree`, or `path` and `stage`),
/// `reconcile` or `accept_current_files` (`operation_id`),
/// `accept_current_situation` (`operation_id`, `obligations` digest), or
/// `settle` (`request_job`, `coverage`, `project_coverage`).
///
/// `engine` supplies the request a settlement settles: the one an earlier
/// job of the same project retained.
pub fn parse(
    job: &Map<String, Value>,
    grant: &str,
    engine: &Engine,
) -> Result<Request, (&'static str, String)> {
    let malformed = |message: String| ("malformed_message", message);
    let project = Project::parse(job.get("scope")).map_err(malformed)?;
    if grant != project.grant() {
        return Err(malformed(
            "a recovery job's \"project\" must be its scope's project id".to_owned(),
        ));
    }
    let text = |name: &str| job.get(name).and_then(Value::as_str);
    let id = || {
        text("operation_id")
            .and_then(OperationId::parse)
            .ok_or_else(|| malformed("\"operation_id\" must be an operation id".to_owned()))
    };
    let digest = |required: bool| match job.get("obligations") {
        None if !required => Ok(None),
        Some(Value::String(digest)) if is_digest(digest) => Ok(Some(digest.clone())),
        _ => Err(malformed(
            "\"obligations\" must be the digest of the presented obligations".to_owned(),
        )),
    };
    let action = match text("action") {
        Some("check") => Action::Check,
        Some("keep") => Action::Keep {
            id: id()?,
            obligations: digest(false)?,
        },
        Some("acknowledge") => Action::Acknowledge { id: id()? },
        Some("dispose") => {
            let ordinal = job
                .get("ordinal")
                .and_then(Value::as_u64)
                .and_then(|n| u32::try_from(n).ok())
                .ok_or_else(|| malformed("\"ordinal\" must be an item ordinal".to_owned()))?;
            let mode = match text("mode") {
                None if !job.contains_key("mode") => None,
                Some("file") => Some(DisposalMode::File),
                Some("empty_directory") => Some(DisposalMode::EmptyDirectory),
                Some("tree") => Some(DisposalMode::Tree),
                _ => return Err(malformed("\"mode\" is not a disposal mode".to_owned())),
            };
            let copy = match (job.get("path"), job.get("stage")) {
                (None, None) => None,
                (Some(Value::String(path)), Some(Value::String(stage))) => {
                    Some((path.clone(), stage.clone()))
                }
                _ => {
                    return Err(malformed(
                        "\"path\" and \"stage\" name the confirmed copy together".to_owned(),
                    ));
                }
            };
            Action::Dispose {
                id: id()?,
                ordinal,
                mode,
                copy,
            }
        }
        Some(intent @ ("reconcile" | "accept_current_files")) => Action::Reconcile {
            id: id()?,
            accept_files: intent == "accept_current_files",
        },
        Some("accept_current_situation") => Action::AcceptSituation {
            id: id()?,
            obligations: digest(true)?.unwrap_or_default(),
        },
        Some("settle") => settlement(job, &project, engine)?,
        _ => return Err(malformed("\"action\" is not a recovery action".to_owned())),
    };
    Ok(Request { project, action })
}

/// A settlement of the request `request_job` retained, with one coverage
/// code per requested path, in the request's order: `r` reconciled, `m`
/// missing, `e` excluded, `h` held, `i` indeterminate.
fn settlement(
    job: &Map<String, Value>,
    project: &Project,
    engine: &Engine,
) -> Result<Action, (&'static str, String)> {
    let malformed = |message: &str| ("malformed_message", message.to_owned());
    let job_id = job
        .get("request_job")
        .and_then(Value::as_u64)
        .filter(|id| *id <= MAX_INTEGER)
        .ok_or_else(|| malformed("\"request_job\" must be a job id"))?;
    let request = match retained_request(engine, job_id)? {
        (owner, request) if owner == project.id => request,
        _ => {
            return Err(malformed(
                "the reconciliation request belongs to another project",
            ));
        }
    };
    let codes = job
        .get("coverage")
        .and_then(Value::as_str)
        .ok_or_else(|| malformed("\"coverage\" must be a string of coverage codes"))?;
    let paths: Vec<&String> = request.items.iter().flat_map(|item| &item.paths).collect();
    if codes.len() != paths.len() {
        return Err(malformed(
            "\"coverage\" must hold exactly one code per requested path",
        ));
    }
    let coverage = paths
        .into_iter()
        .zip(codes.bytes())
        .map(|(path, code)| {
            let coverage = match code {
                b'r' => Coverage::Reconciled,
                b'm' => Coverage::Missing,
                b'e' => Coverage::Excluded,
                b'h' => Coverage::Held,
                b'i' => Coverage::Indeterminate,
                _ => return None,
            };
            Some((path.clone(), coverage))
        })
        .collect::<Option<Vec<_>>>()
        .ok_or_else(|| malformed("\"coverage\" holds a code that is not a coverage code"))?;
    let project = match job.get("project_coverage").and_then(Value::as_str) {
        Some("complete") => ProjectCoverage::Complete,
        Some("incomplete") => ProjectCoverage::Incomplete,
        _ => {
            return Err(malformed(
                "\"project_coverage\" must be \"complete\" or \"incomplete\"",
            ));
        }
    };
    Ok(Action::Settle {
        request,
        coverage,
        project,
    })
}

/// The reconciliation request the job `job_id` retained, with its project.
fn retained_request(
    engine: &Engine,
    job_id: u64,
) -> Result<(i64, Arc<ReconciliationRequest>), (&'static str, String)> {
    let retained = retained_of(engine, job_id)?;
    match retained
        .as_ref()
        .and_then(|r| r.0.downcast_ref::<Outcome>())
    {
        Some(Outcome::Reconciliation { project, request }) => Ok((*project, Arc::clone(request))),
        _ => Err((
            "no_recovery_result",
            format!("job {job_id} retained no reconciliation request"),
        )),
    }
}

/// Runs one recovery job and retains its outcome.
pub fn run(
    composition: &Composition,
    request: Request,
    execution: &Execution,
) -> Result<(), String> {
    let mut decide = || {
        if execution.stop_requested() {
            Flow::Stop
        } else {
            Flow::Continue
        }
    };
    let mut store = composition.store()?;
    let result = execute(composition, &mut store, request, &mut decide);
    let closed = store
        .close()
        .map_err(|e| format!("the native database connection did not close: {e}"));
    let failure = match result {
        Ok(outcome) => {
            let refused = match &outcome {
                Outcome::Refused(why) => Some(format!("refused: {why}")),
                _ => None,
            };
            // Node scans and settles a request after its job has settled, for
            // as long as the scan takes; it releases the hold once settled or
            // abandoned.
            if matches!(outcome, Outcome::Reconciliation { .. }) {
                execution.retain_held(Arc::new(outcome));
            } else {
                execution.retain(Arc::new(outcome));
            }
            refused
        }
        Err(error) => Some(error),
    };
    match (failure, closed) {
        (Some(failure), _) => Err(failure),
        (None, closed) => closed,
    }
}

/// What a decision of the accepted recovery functions establishes: its
/// outcome, a refusal the job retains, or a failure that established
/// nothing it can report.
fn decided<T>(
    result: Result<T, DurableError>,
    outcome: impl FnOnce(T) -> Outcome,
) -> Result<Outcome, String> {
    result.map_or_else(undecided, |value| Ok(outcome(value)))
}

fn undecided(error: DurableError) -> Result<Outcome, String> {
    match error {
        DurableError::Refused(why) => Ok(Outcome::Refused(why)),
        error => Err(error.to_string()),
    }
}

fn read<T>(result: Result<T, PersistenceError>) -> Result<T, String> {
    result.map_err(|e| e.to_string())
}

/// The record `id` if it belongs to `project` under the composition's root
/// label.
fn owned(
    store: &Store,
    root_label: &str,
    project: &Project,
    id: &OperationId,
) -> Result<Option<OperationRecord>, PersistenceError> {
    Ok(store
        .operation(id)?
        .filter(|record| record.project_id == Some(project.id) && record.root_label == root_label))
}

fn execute(
    composition: &Composition,
    store: &mut Store,
    request: Request,
    decide: &mut dyn FnMut() -> Flow,
) -> Result<Outcome, String> {
    let Request { project, action } = request;
    let access = project.access();
    let label = composition.root_label.as_str();
    let refused = |why: &str| Ok(Outcome::Refused(why.to_owned()));
    let target = |store: &Store, id: &OperationId| read(owned(store, label, &project, id));
    match action {
        Action::Check => {
            let scope = composition.scope(&project)?;
            // The native pass has no archived mode: it restores, disposes of
            // and removes what its records authorize, so it does not run on an
            // archived project. The legacy pass observes one read-only.
            let mut reports = if project.archived {
                Vec::new()
            } else {
                // No business disposition authorizes disposal here: retained
                // originals stay for an explicit disposal.
                let none: super::Dispositions<'_> = &|_, _| None;
                read(super::recover(
                    store,
                    &scope,
                    RECOVERY_WORKSPACE_BYTES,
                    none,
                    decide,
                ))?
            };
            reports.extend(read(legacy::recover_legacy(store, &scope, access, decide))?);
            Ok(Outcome::Checked {
                project: project.id,
                reports,
                native: !project.archived,
            })
        }
        Action::Keep { id, obligations } => {
            let Some(record) = target(store, &id)? else {
                return refused(NOT_OWNED);
            };
            match (record.origin, obligations) {
                (Origin::Native, None) => decided(super::keep(store, &id), |()| Outcome::Kept),
                (Origin::Native, Some(_)) => {
                    refused("keeping a native operation relinquishes no listed obligations")
                }
                (Origin::Legacy, None) => refused(
                    "keeping an adopted legacy operation confirms the obligations it relinquishes",
                ),
                (Origin::Legacy, Some(digest)) => {
                    let current = match legacy::keepable(store, &id) {
                        Ok(current) => current,
                        Err(error) => return undecided(error),
                    };
                    if obligations_digest(store, &record, Decision::Keep, &current) != digest {
                        return refused(STALE);
                    }
                    decided(legacy::keep(store, &id, &current), |()| Outcome::Kept)
                }
            }
        }
        Action::Acknowledge { id } => decided(
            super::acknowledge(store, Some(project.id), label, &id),
            |()| Outcome::Acknowledged,
        ),
        Action::Dispose {
            id,
            ordinal,
            mode,
            copy,
        } => {
            if project.archived {
                return refused(ARCHIVED_MUTATION);
            }
            let Some(record) = target(store, &id)? else {
                return refused(NOT_OWNED);
            };
            let disposal = |conditions| Outcome::Disposal { conditions };
            match (record.origin, mode, copy) {
                (Origin::Native, Some(mode), None) => {
                    let scope = composition.scope(&project)?;
                    let result = super::dispose(
                        store,
                        &scope,
                        &id,
                        ordinal,
                        mode,
                        RECOVERY_WORKSPACE_BYTES,
                        decide,
                    );
                    decided(result, disposal)
                }
                (Origin::Legacy, None, Some((path, stage))) => {
                    let scope = composition.scope(&project)?;
                    let target = DisposalTarget {
                        ordinal,
                        path,
                        stage,
                    };
                    let result = legacy::dispose(store, &scope, &id, &target, access, decide);
                    decided(result, disposal)
                }
                (Origin::Native, ..) => refused("a native disposal names only its disposal mode"),
                (Origin::Legacy, ..) => {
                    refused("a legacy disposal names only the copy it confirms, its path and stage")
                }
            }
        }
        Action::Reconcile { id, accept_files } => {
            if project.archived {
                return refused(ARCHIVED_SCAN);
            }
            if target(store, &id)?.is_none() {
                return refused(NOT_OWNED);
            }
            let scope = composition.scope(&project)?;
            let request = match legacy::reconciliation_request(store, &scope, &id, access) {
                Ok(request) => request,
                Err(error) => return undecided(error),
            };
            if request.acceptance != accept_files {
                return refused(if accept_files {
                    "only a checkpoint with no validated affected path is settled by accepting the current files"
                } else {
                    "this checkpoint is settled only by accepting the current files"
                });
            }
            reconciliation(project.id, request)
        }
        Action::AcceptSituation { id, obligations } => {
            if project.archived {
                return refused(ARCHIVED_SCAN);
            }
            let Some(record) = target(store, &id)? else {
                return refused(NOT_OWNED);
            };
            let current = match legacy::acceptable(store, &id, access) {
                Ok(current) => current,
                Err(error) => return undecided(error),
            };
            if obligations_digest(store, &record, Decision::Accept, &current) != obligations {
                return refused(STALE);
            }
            let scope = composition.scope(&project)?;
            match legacy::accept_current_situation(store, &scope, &id, &current, access) {
                Ok(request) => reconciliation(project.id, request),
                Err(error) => undecided(error),
            }
        }
        Action::Settle {
            request,
            coverage,
            project: covered,
        } => {
            if project.archived {
                return refused(ARCHIVED_SCAN);
            }
            let scope = composition.scope(&project)?;
            let requested = request.items.len();
            decided(
                legacy::settle_reconciled(store, &scope, &request, &coverage, covered),
                |settlement| Outcome::Settled {
                    settlement,
                    requested,
                },
            )
        }
    }
}

/// Retains a reconciliation request for Node to scan, unless its coverage
/// could not be returned in one settlement frame.
fn reconciliation(project: i64, request: ReconciliationRequest) -> Result<Outcome, String> {
    let paths = path_count(&request);
    if paths > MAX_SETTLEMENT_PATHS {
        return Ok(Outcome::Refused(format!(
            "{}: the reconciliation names {paths} paths, more than one settlement carries ({MAX_SETTLEMENT_PATHS})",
            request.operation_id.as_str()
        )));
    }
    Ok(Outcome::Reconciliation {
        project,
        request: Arc::new(request),
    })
}

fn path_count(request: &ReconciliationRequest) -> usize {
    request.items.iter().map(|item| item.paths.len()).sum()
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Decision {
    Keep,
    Accept,
}

impl Decision {
    fn as_str(self) -> &'static str {
        match self {
            Decision::Keep => "keep",
            Decision::Accept => "accept",
        }
    }
}

fn is_digest(value: &str) -> bool {
    value.len() == 32
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// The digest of `obligations` as derived now for `decision` on `record`,
/// bound to the record's scope and generation and to the database
/// generation. Two independently prefixed SipHash passes over the canonical
/// encoding; `DefaultHasher::new` uses fixed keys, so the digest is the same
/// in every session of this worker build.
fn obligations_digest(
    store: &Store,
    record: &OperationRecord,
    decision: Decision,
    obligations: &[Relinquished],
) -> String {
    let canonical = json!([
        decision.as_str(),
        store.generation(),
        record.id.as_str(),
        record.generation,
        record.project_id,
        record.root_label,
        obligations
            .iter()
            .map(relinquished_json)
            .collect::<Vec<_>>(),
    ])
    .to_string();
    let half = |domain: &str| {
        let mut hasher = DefaultHasher::new();
        domain.hash(&mut hasher);
        canonical.hash(&mut hasher);
        hasher.finish()
    };
    format!(
        "{:016x}{:016x}",
        half("creatorcrate.recovery.obligations.0"),
        half("creatorcrate.recovery.obligations.1")
    )
}

fn relinquished_json(relinquished: &Relinquished) -> Value {
    match relinquished {
        Relinquished::KeptStage { ordinal, stage } => json!(["kept_stage", ordinal, stage]),
        Relinquished::Unauthorized { ordinal, path } => json!(["unauthorized", ordinal, path]),
        Relinquished::Uncertain { ordinal, path } => json!(["uncertain", ordinal, path]),
        Relinquished::Unreconciled { ordinal, path } => json!(["unreconciled", ordinal, path]),
    }
}

fn requested_item_json(item: &legacy::RequestedItem) -> Value {
    json!({ "ordinal": item.ordinal, "state": item.state.as_str(), "paths": item.paths })
}

/// The entries of `entries` from `offset` that fit one page, always at least
/// one while any remain, with the offset after them, if any remain.
fn paged(
    entries: impl Iterator<Item = Value>,
    offset: usize,
    total: usize,
) -> (Vec<Value>, Option<usize>) {
    let mut spent = 0;
    let mut page = Vec::new();
    for entry in entries.skip(offset) {
        let cost = serde_json::to_vec(&entry).map_or(usize::MAX, |bytes| bytes.len() + 1);
        if !page.is_empty() && spent + cost > PAGE_BUDGET {
            break;
        }
        spent += cost;
        page.push(entry);
    }
    let end = offset + page.len();
    (page, (end < total).then_some(end))
}

fn bounded(message: &str) -> String {
    if message.len() <= MAX_MESSAGE_BYTES {
        return message.to_owned();
    }
    let mut end = MAX_MESSAGE_BYTES - 3;
    while !message.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}...", &message[..end])
}

fn condition_json(condition: &Condition) -> Value {
    match condition {
        Condition::Unavailable(error) => json!(["unavailable", bounded(error)]),
        Condition::UnadoptedDirectory => json!("unadopted_directory"),
        Condition::RegistrationDue(request) => json!(["registration_due", request.round]),
        Condition::RegistrationRefused { round } => json!(["registration_refused", round]),
        Condition::Uncertain { ordinal, .. } => json!(["uncertain", ordinal]),
        Condition::Retained { ordinal, .. } => json!(["retained", ordinal]),
        Condition::RestorationRefused { ordinal, error, .. } => {
            json!(["restoration_refused", ordinal, bounded(error)])
        }
        Condition::KeptStage { ordinal, .. } => json!(["kept_stage", ordinal]),
        Condition::CandidateDue { ordinal, .. } => json!(["candidate_due", ordinal]),
        Condition::PrivateDataMissing => json!("private_data_missing"),
        Condition::OtherGeneration(presence) => json!([
            "other_generation",
            match presence {
                Presence::Present => "present",
                Presence::Absent => "absent",
                Presence::Unobservable(_) => "unobservable",
            }
        ]),
        Condition::Residue(message) => json!(["residue", bounded(message)]),
        Condition::Refused(message) => json!(["refused", bounded(message)]),
        Condition::ReconciliationDue(_) => json!("reconciliation_due"),
        Condition::AcceptanceRequired => json!("acceptance_required"),
        Condition::Unauthorized { ordinal, .. } => json!(["unauthorized", ordinal]),
        Condition::Archived => json!("archived"),
    }
}

/// The bounded summary a job reply carries for a retained recovery outcome.
/// Everything unbounded stays with the job: the reports enrich
/// `recovery_view`, and a reconciliation request is paged by
/// `recovery_result`.
pub fn summary(retained: &Retained) -> Option<Value> {
    let outcome = retained.0.downcast_ref::<Outcome>()?;
    Some(match outcome {
        Outcome::Checked {
            reports, native, ..
        } => json!({
            "status": "checked",
            "native_pass": if *native { "ran" } else { "withheld_archived" },
            "operations": reports.len(),
            "settled": reports.iter().filter(|report| report.phase == Phase::Settled).count(),
            "observed": reports.iter().filter(|report| report.observed).count(),
        }),
        Outcome::Kept => json!({ "status": "kept" }),
        Outcome::Acknowledged => json!({ "status": "acknowledged" }),
        Outcome::Disposal { conditions } => json!({
            "status": "disposal",
            "conditions": conditions.iter().take(MAX_CONDITIONS).map(condition_json).collect::<Vec<_>>(),
            "conditions_omitted": conditions.len().saturating_sub(MAX_CONDITIONS),
        }),
        Outcome::Reconciliation { request, .. } => json!({
            "status": "reconciliation",
            "operation_id": request.operation_id.as_str(),
            "acceptance": request.acceptance,
            "items": request.items.len(),
            "accepted": request.accepted.len(),
            "paths": path_count(request),
        }),
        Outcome::Settled {
            settlement,
            requested,
        } => json!({
            "status": "settled",
            "released": settlement.released.len(),
            "requested": requested,
            "outcome": settlement.outcome,
        }),
        Outcome::Refused(why) => json!({ "status": "refused", "reason": bounded(why) }),
    })
}

pub const REQUESTS: [&str; 3] = ["recovery_view", "recovery_obligations", "recovery_result"];

/// The records-only side of a recovery session, on the protocol thread: the
/// session's own connection, the composition and the engine whose retained
/// outcomes it reads.
pub struct Session<'a> {
    pub store: &'a Store,
    pub composition: &'a Composition,
    pub engine: &'a Engine,
}

impl Session<'_> {
    /// Answers one records-only request; `Err` holds the error code and
    /// message.
    pub fn respond(
        &self,
        kind: &str,
        object: &Map<String, Value>,
        id: u64,
    ) -> Result<Value, (&'static str, String)> {
        match kind {
            "recovery_view" => self.view(object, id),
            "recovery_obligations" => self.obligations(object, id),
            "recovery_result" => self.result(object, id),
            other => Err((
                "unsupported_message",
                format!("unsupported message type \"{other}\""),
            )),
        }
    }

    /// `{ "scope", "after"?: cursor, "reports"?: job id }`: one projection
    /// page, enriched by the reports of the `check` job `reports` of the same
    /// project, if given.
    fn view(&self, object: &Map<String, Value>, id: u64) -> Result<Value, (&'static str, String)> {
        let malformed = |message: &str| ("malformed_message", message.to_owned());
        let project = Project::parse(object.get("scope")).map_err(|m| malformed(&m))?;
        let after = match object.get("after") {
            None | Some(Value::Null) => None,
            Some(cursor) => {
                Some(Cursor::parse(cursor).ok_or_else(|| malformed("\"after\" is not a cursor"))?)
            }
        };
        let retained;
        let reports: &[Report] = match object.get("reports") {
            None | Some(Value::Null) => &[],
            Some(job) => {
                let job_id = job
                    .as_u64()
                    .filter(|id| *id <= MAX_INTEGER)
                    .ok_or_else(|| malformed("\"reports\" must be a job id"))?;
                retained = self.retained(job_id)?;
                match retained.0.downcast_ref::<Outcome>() {
                    Some(Outcome::Checked {
                        project: of,
                        reports,
                        ..
                    }) if *of == project.id => reports,
                    _ => {
                        return Err((
                            "no_recovery_result",
                            format!("job {job_id} retained no reports of this project"),
                        ));
                    }
                }
            }
        };
        let page = projection::project(
            self.store,
            Some(project.id),
            &self.composition.root_label,
            project.access(),
            reports,
            after.as_ref(),
            PAGE_BUDGET,
        )
        .map_err(|e| ("recovery_failed", e.to_string()))?;
        Ok(json!({ "type": "recovery_view", "id": id, "page": page.to_json() }))
    }

    /// `{ "scope", "operation_id", "decision": "keep" | "accept", "offset"? }`:
    /// a page of what keeping, or accepting the current situation of, the
    /// adopted operation would relinquish now, with the digest of the
    /// complete list a confirmation names.
    fn obligations(
        &self,
        object: &Map<String, Value>,
        id: u64,
    ) -> Result<Value, (&'static str, String)> {
        let malformed = |message: &str| ("malformed_message", message.to_owned());
        let project = Project::parse(object.get("scope")).map_err(|m| malformed(&m))?;
        let operation = object
            .get("operation_id")
            .and_then(Value::as_str)
            .and_then(OperationId::parse)
            .ok_or_else(|| malformed("\"operation_id\" must be an operation id"))?;
        let decision = match object.get("decision").and_then(Value::as_str) {
            Some("keep") => Decision::Keep,
            Some("accept") => Decision::Accept,
            _ => return Err(malformed("\"decision\" must be \"keep\" or \"accept\"")),
        };
        let offset = offset(object)?;
        let failed = |e: PersistenceError| ("recovery_failed", e.to_string());
        let record = owned(
            self.store,
            &self.composition.root_label,
            &project,
            &operation,
        )
        .map_err(failed)?
        .ok_or_else(|| ("recovery_refused", NOT_OWNED.to_owned()))?;
        let derived = match decision {
            Decision::Keep => legacy::keepable(self.store, &operation),
            Decision::Accept => legacy::acceptable(self.store, &operation, project.access()),
        };
        let obligations = match derived {
            Ok(obligations) => obligations,
            Err(DurableError::Refused(why)) => return Err(("recovery_refused", why)),
            Err(error) => return Err(("recovery_failed", error.to_string())),
        };
        let total = obligations.len();
        if offset > total {
            return Err(malformed("\"offset\" is beyond the obligations"));
        }
        let digest = obligations_digest(self.store, &record, decision, &obligations);
        let (page, next) = paged(obligations.iter().map(relinquished_json), offset, total);
        Ok(json!({
            "type": "recovery_obligations",
            "id": id,
            "operation_id": operation.as_str(),
            "decision": decision.as_str(),
            "digest": digest,
            "total": total,
            "offset": offset,
            "obligations": page,
            "next": next,
        }))
    }

    /// `{ "job_id", "offset"? }`: a page of the reconciliation request the
    /// job retained, its items followed by its accepted obligations.
    fn result(
        &self,
        object: &Map<String, Value>,
        id: u64,
    ) -> Result<Value, (&'static str, String)> {
        let job_id = object
            .get("job_id")
            .and_then(Value::as_u64)
            .filter(|id| *id <= MAX_INTEGER)
            .ok_or_else(|| {
                (
                    "malformed_message",
                    "\"job_id\" must be a job id".to_owned(),
                )
            })?;
        let offset = offset(object)?;
        let retained = self.retained(job_id)?;
        let Some(Outcome::Reconciliation { project, request }) =
            retained.0.downcast_ref::<Outcome>()
        else {
            return Err((
                "no_recovery_result",
                format!("job {job_id} retained no reconciliation request"),
            ));
        };
        let (items, accepted) = (request.items.len(), request.accepted.len());
        let total = items + accepted;
        if offset > total {
            return Err((
                "malformed_message",
                "\"offset\" is beyond the request".to_owned(),
            ));
        }
        let entries = request
            .items
            .iter()
            .map(requested_item_json)
            .chain(request.accepted.iter().map(relinquished_json));
        let (page, next) = paged(entries, offset, total);
        let split = items.saturating_sub(offset).min(page.len());
        let (page_items, page_accepted) = page.split_at(split);
        Ok(json!({
            "type": "recovery_result",
            "id": id,
            "job_id": job_id,
            "project_id": project,
            "request": {
                "operation_id": request.operation_id.as_str(),
                "project_id": request.project_id,
                "root_label": request.root_label,
                "generation": request.generation,
                "acceptance": request.acceptance,
                "items": items,
                "accepted": accepted,
                "paths": path_count(request),
            },
            "offset": offset,
            "items": page_items,
            "accepted": page_accepted,
            "next": next,
        }))
    }

    fn retained(&self, job_id: u64) -> Result<Retained, (&'static str, String)> {
        retained_of(self.engine, job_id)?.ok_or_else(|| {
            (
                "no_recovery_result",
                format!("job {job_id} retained no recovery outcome"),
            )
        })
    }
}

fn offset(object: &Map<String, Value>) -> Result<usize, (&'static str, String)> {
    match object.get("offset") {
        None => Ok(0),
        Some(value) => value
            .as_u64()
            .and_then(|offset| usize::try_from(offset).ok())
            .ok_or_else(|| {
                (
                    "malformed_message",
                    "\"offset\" must be a non-negative integer".to_owned(),
                )
            }),
    }
}

/// What the terminal job `job_id` retained, if it is a recovery job.
fn retained_of(engine: &Engine, job_id: u64) -> Result<Option<Retained>, (&'static str, String)> {
    let job = engine.status(job_id).map_err(|UnknownJob { expired }| {
        let reason = if expired {
            "is no longer retained"
        } else {
            "was not issued by this worker session"
        };
        ("unknown_job", format!("job {job_id} {reason}"))
    })?;
    Ok(job
        .result
        .filter(|retained| job.kind == "recovery" && retained.0.is::<Outcome>()))
}

#[cfg(test)]
mod tests {
    use std::io;
    use std::time::Duration;

    use super::*;
    use crate::filesystem::workspace::tests::Scratch;
    use crate::jobs::{JobState, Limits, Snapshot, Work};
    use crate::persistence::records::{Effect, NewItem, NewOperation};
    use crate::persistence::tests::{GENERATION, database};
    use crate::protocol::{self, Identity, Jobs, MAX_MESSAGE_BYTES as FRAME_LIMIT};

    const SCHEMA: &str = include_str!("../../schema/effects.sql");
    const IDENTITY: Identity = Identity {
        name: "creatorcrate-native-worker",
        version: "0.1.0",
        target: "test-target",
        profile: "debug",
    };

    struct Fixture {
        _scratch: Scratch,
        db: PathBuf,
        composition: Arc<Composition>,
        engine: Engine,
        submission: u64,
    }

    impl Fixture {
        /// Projects 7 and 8 with their directories, and an engine with
        /// `threads` execution threads.
        fn new(threads: usize) -> Fixture {
            let scratch = Scratch::new();
            let db = database(&scratch, "app.db", Some(SCHEMA));
            let projects = scratch.subdir("projects");
            for directory in ["7-p", "8-q"] {
                std::fs::create_dir(projects.join(directory)).unwrap();
            }
            let native = scratch.subdir("native");
            let composition =
                Composition::open(&db, GENERATION, &projects, &native, "projects").unwrap();
            let engine = Engine::new(Limits {
                execution_threads: threads,
                ..Limits::QUALIFICATION
            })
            .unwrap();
            Fixture {
                _scratch: scratch,
                db,
                composition: Arc::new(composition),
                engine,
                submission: 0,
            }
        }

        fn store(&self) -> Store {
            Store::open_expecting(&self.db, GENERATION).unwrap()
        }

        /// An interrupted native operation of `project`: `executing`, its
        /// items planned, nothing of it on storage.
        fn seed(&self, n: u8, project: i64, items: u32, path: &str) -> OperationId {
            let id = OperationId::parse(&format!("{n:032x}")).unwrap();
            let mut store = self.store();
            store
                .write(|w| {
                    w.insert_operation(&NewOperation {
                        id: id.clone(),
                        label: "Watermark".to_owned(),
                        project_id: Some(project),
                        root_label: "projects".to_owned(),
                        private_dir: crate::durable::private_dir(&id),
                        registration_context: None,
                    })?;
                    w.advance(&id, Phase::Preparing, Phase::Executing)?;
                    for ordinal in 0..items {
                        w.insert_item(
                            &id,
                            &NewItem {
                                ordinal,
                                effect: Effect::Publish,
                                path: format!("{path}{ordinal}"),
                                source_path: None,
                                registration_context: None,
                            },
                        )?;
                    }
                    Ok(())
                })
                .unwrap();
            store.close().unwrap();
            id
        }

        fn phase(&self, id: &OperationId) -> (Phase, Option<String>) {
            let record = self.store().operation(id).unwrap().unwrap();
            (record.phase, record.outcome)
        }

        /// Parses and admits a recovery job, then waits for it to settle.
        fn job(&mut self, fields: Value) -> Result<Snapshot, (&'static str, String)> {
            let Value::Object(job) = fields else {
                panic!("not an object");
            };
            let grant = job["project"].as_str().unwrap().to_owned();
            let request = parse(&job, &grant, &self.engine)?;
            self.submission += 1;
            let work = Work::Recovery {
                composition: Arc::clone(&self.composition),
                request,
            };
            let admitted = self.engine.submit(self.submission, &grant, work).unwrap();
            assert!(self.engine.wait_settled(Duration::from_secs(30)).settled());
            Ok(self.engine.status(admitted.id).unwrap())
        }

        fn view(&self, fields: Value) -> Result<Value, (&'static str, String)> {
            let store = self.store();
            let session = Session {
                store: &store,
                composition: &self.composition,
                engine: &self.engine,
            };
            let Value::Object(object) = fields else {
                panic!("not an object");
            };
            let reply = session.respond("recovery_view", &object, 1);
            store.close().unwrap();
            reply
        }
    }

    fn scope(project: i64, directory: &str, archived: bool) -> Value {
        json!({ "project_id": project, "directory": directory, "archived": archived })
    }

    fn recovery(project: i64, archived: bool, action: Value) -> Value {
        let directory = if project == 7 { "7-p" } else { "8-q" };
        let mut job = json!({
            "kind": "recovery",
            "project": project.to_string(),
            "scope": scope(project, directory, archived),
        });
        for (key, value) in action.as_object().unwrap() {
            job[key] = value.clone();
        }
        job
    }

    fn summary_of(job: &Snapshot) -> Value {
        summary(job.result.as_ref().expect("a retained outcome")).unwrap()
    }

    fn frame(value: &Value) -> Vec<u8> {
        let payload = serde_json::to_vec(value).unwrap();
        let mut frame = (payload.len() as u32).to_be_bytes().to_vec();
        frame.extend(payload);
        frame
    }

    fn decode(mut out: &[u8]) -> Vec<Value> {
        let mut messages = Vec::new();
        while !out.is_empty() {
            let len = u32::from_be_bytes(out[..4].try_into().unwrap()) as usize;
            assert!(len <= FRAME_LIMIT);
            messages.push(serde_json::from_slice(&out[4..4 + len]).unwrap());
            out = &out[4 + len..];
        }
        messages
    }

    /// One protocol session over `frames`, with or without the recovery
    /// composition.
    fn session(fx: &Fixture, with_recovery: bool, frames: &[Value]) -> Vec<Value> {
        let roots = crate::staging::tests::Roots::new();
        let store = fx.store();
        let jobs = Jobs {
            engine: &fx.engine,
            staging: &roots.staging,
            codec: None,
            recovery: with_recovery.then(|| protocol::Recovery {
                store: &store,
                composition: &fx.composition,
            }),
        };
        let input: Vec<u8> = frames.iter().flat_map(frame).collect();
        let mut out = Vec::new();
        let code = protocol::serve(
            &mut &input[..],
            &mut out,
            &mut io::sink(),
            &IDENTITY,
            Some(&jobs),
        );
        assert_eq!(code, 0);
        drop(jobs);
        store.close().unwrap();
        decode(&out)
    }

    #[test]
    fn recovery_is_offered_only_by_its_composition_and_only_with_jobs() {
        let fx = Fixture::new(0);
        fx.seed(1, 7, 2, "out/a");
        let hello = |capabilities: Value| json!({ "type": "hello", "protocol": 1, "capabilities": capabilities });
        // A records-only view never opens the project directory.
        let view = |id: u64, directory: &str| json!({ "type": "recovery_view", "id": id, "scope": scope(7, directory, false) });
        let submit = json!({
            "type": "job_submit", "id": 3, "submission": 1,
            "job": recovery(7, false, json!({ "action": "check" })),
        });

        let requests = [
            hello(json!(["jobs", "recovery"])),
            view(2, "7-p"),
            submit.clone(),
        ];
        let without = session(&fx, false, &requests);
        assert_eq!(without[0]["capabilities"], json!(["jobs"]));
        assert_eq!(without[1]["code"], "unsupported_message");
        assert_eq!(without[2]["code"], "unsupported_job");

        let alone = session(
            &fx,
            true,
            &[hello(json!(["recovery"])), view(2, "7-p"), submit],
        );
        assert_eq!(alone[0]["capabilities"], json!([]));
        assert_eq!(alone[1]["code"], "unsupported_message");
        assert_eq!(alone[2]["code"], "unsupported_message");

        let requests = [
            hello(json!(["recovery", "jobs"])),
            view(2, "no-such-directory"),
            view(4, ".."),
        ];
        let granted = session(&fx, true, &requests);
        assert_eq!(granted[0]["capabilities"], json!(["jobs", "recovery"]));
        let page = &granted[1]["page"];
        assert_eq!(granted[1]["type"], "recovery_view");
        assert_eq!(granted[1]["id"], 2);
        assert_eq!(page["entries"].as_array().unwrap().len(), 1);
        let entry = &page["entries"][0];
        assert_eq!(entry["storage"], json!({ "state": "not_observed" }));
        assert_eq!(entry["items"].as_array().unwrap().len(), 2);
        assert_eq!(granted[2]["code"], "malformed_message");
        assert_eq!(granted[2]["id"], 4);
    }

    #[test]
    fn a_check_reports_what_it_observed_and_its_reports_enrich_the_view() {
        let mut fx = Fixture::new(1);
        let id = fx.seed(1, 7, 2, "out/a");

        // Archived: the native pass is withheld, so the interrupted record is
        // not even classified.
        let archived = fx
            .job(recovery(7, true, json!({ "action": "check" })))
            .unwrap();
        assert_eq!(archived.state, JobState::Succeeded);
        assert_eq!(summary_of(&archived)["native_pass"], "withheld_archived");
        assert_eq!(fx.phase(&id), (Phase::Executing, None));

        let checked = fx
            .job(recovery(7, false, json!({ "action": "check" })))
            .unwrap();
        assert_eq!(checked.state, JobState::Succeeded);
        assert_eq!(
            summary_of(&checked),
            json!({
                "status": "checked", "native_pass": "ran",
                "operations": 1, "settled": 0, "observed": 1,
            })
        );
        assert_eq!(fx.phase(&id), (Phase::Attention, None));

        let scope7 = scope(7, "7-p", false);
        let plain = fx.view(json!({ "scope": scope7 })).unwrap();
        let enriched = fx
            .view(json!({ "scope": scope7, "reports": checked.id }))
            .unwrap();
        let entry = |page: &Value| page["page"]["entries"][0].clone();
        assert_eq!(entry(&plain)["storage"], json!({ "state": "not_observed" }));
        // The pass's observation survives the transport.
        assert_eq!(entry(&enriched)["storage"], json!({ "state": "answered" }));
        assert_eq!(entry(&enriched)["standing"], "active");
        assert_eq!(entry(&enriched)["actions"], json!(["check_again", "keep"]));
        assert_eq!(
            entry(&enriched)["items"][0]["conditions"],
            json!(["uncertain"])
        );
        assert_eq!(entry(&enriched)["items"][0]["pending"], true);

        // Reports enrich only the project they were made for.
        let foreign = fx.view(json!({ "scope": scope(8, "8-q", false), "reports": checked.id }));
        assert_eq!(foreign.unwrap_err().0, "no_recovery_result");
        let unknown = fx.view(json!({ "scope": scope7, "reports": 999 }));
        assert_eq!(unknown.unwrap_err().0, "unknown_job");
    }

    #[test]
    fn dispatch_binds_the_trusted_scope_and_withholds_archived_mutations() {
        let mut fx = Fixture::new(1);
        let id = fx.seed(1, 7, 1, "out/a");
        fx.job(recovery(7, false, json!({ "action": "check" })))
            .unwrap();
        let op = id.as_str();

        // A directory that is not one plain component, or a grant other than
        // the scope's project, is refused before admission.
        for directory in ["", ".", "..", "../8-q", "7-p/x", "/7-p", "7-p\\x", "a\0b"] {
            let mut job = recovery(7, false, json!({ "action": "check" }));
            job["scope"]["directory"] = json!(directory);
            assert_eq!(
                fx.job(job).unwrap_err().0,
                "malformed_message",
                "{directory:?}"
            );
        }
        let mut job = recovery(7, false, json!({ "action": "check" }));
        job["project"] = json!("8");
        assert_eq!(fx.job(job).unwrap_err().0, "malformed_message");

        let refused = |job: &Snapshot, why: &str| {
            assert!(
                matches!(&job.state, JobState::Failed(message) if message.starts_with("refused:")),
                "{job:?}"
            );
            let summary = summary_of(job);
            assert_eq!(summary["status"], "refused");
            assert!(
                summary["reason"].as_str().unwrap().contains(why),
                "{summary}"
            );
        };
        // Another project's scope never reaches this project's record.
        let keep = json!({ "action": "keep", "operation_id": op });
        refused(
            &fx.job(recovery(8, false, keep.clone())).unwrap(),
            NOT_OWNED,
        );
        // An archived project is refused mutations and scans at dispatch.
        let dispose =
            json!({ "action": "dispose", "operation_id": op, "ordinal": 0, "mode": "file" });
        refused(
            &fx.job(recovery(7, true, dispose)).unwrap(),
            ARCHIVED_MUTATION,
        );
        let reconcile = json!({ "action": "reconcile", "operation_id": op });
        refused(
            &fx.job(recovery(7, true, reconcile.clone())).unwrap(),
            ARCHIVED_SCAN,
        );
        // The accepted functions decide the rest.
        let legacy_only = "not an adopted legacy operation";
        refused(&fx.job(recovery(7, false, reconcile)).unwrap(), legacy_only);
        let digest = json!({ "action": "keep", "operation_id": op, "obligations": "0".repeat(32) });
        let listed = "relinquishes no listed obligations";
        refused(&fx.job(recovery(7, false, digest)).unwrap(), listed);
        assert_eq!(fx.phase(&id), (Phase::Attention, None));

        // Records-only decisions stay available on an archived project.
        let kept = fx.job(recovery(7, true, keep)).unwrap();
        assert_eq!(kept.state, JobState::Succeeded);
        assert_eq!(summary_of(&kept), json!({ "status": "kept" }));
        assert_eq!(fx.phase(&id), (Phase::Settled, Some("kept".to_owned())));
        let acknowledge = json!({ "action": "acknowledge", "operation_id": op });
        let acknowledged = fx.job(recovery(7, true, acknowledge.clone())).unwrap();
        assert_eq!(
            summary_of(&acknowledged),
            json!({ "status": "acknowledged" })
        );
        let seen = "not an unacknowledged resolved notice";
        refused(&fx.job(recovery(7, true, acknowledge)).unwrap(), seen);

        // A settlement names a request a job retained, never another result.
        let settle = json!({
            "action": "settle", "request_job": kept.id, "coverage": "",
            "project_coverage": "complete",
        });
        let settle = fx.job(recovery(7, false, settle));
        assert_eq!(settle.unwrap_err().0, "no_recovery_result");
    }

    #[test]
    fn a_settlement_of_the_most_paths_still_fits_one_frame() {
        let mut job = recovery(
            7,
            false,
            json!({
                "action": "settle", "request_job": MAX_INTEGER,
                "coverage": "i".repeat(MAX_SETTLEMENT_PATHS), "project_coverage": "incomplete",
            }),
        );
        job["project"] = json!(MAX_INTEGER.to_string());
        job["scope"] = scope(
            MAX_INTEGER as i64,
            &"\u{1}".repeat(MAX_DIRECTORY_BYTES),
            false,
        );
        let request = json!({
            "type": "job_submit", "id": MAX_INTEGER, "submission": MAX_INTEGER, "job": job,
        });
        assert!(serde_json::to_vec(&request).unwrap().len() <= FRAME_LIMIT);
    }

    #[test]
    fn views_stay_within_one_message_and_resume_until_complete() {
        let fx = Fixture::new(0);
        let long = format!("{}/", "\u{1}".repeat(1000));
        for n in 1..=6 {
            fx.seed(n, 7, 40, &long);
        }
        let mut after = Value::Null;
        let mut seen = Vec::new();
        let mut pages = 0;
        loop {
            let reply = fx
                .view(json!({ "scope": scope(7, "7-p", false), "after": after }))
                .unwrap();
            assert!(serde_json::to_vec(&reply).unwrap().len() <= FRAME_LIMIT);
            pages += 1;
            for entry in reply["page"]["entries"].as_array().unwrap() {
                let operation = entry["operation_id"].as_str().unwrap().to_owned();
                for item in entry["items"].as_array().unwrap() {
                    seen.push((operation.clone(), item["ordinal"].as_u64().unwrap()));
                }
            }
            after = reply["page"]["next"].clone();
            if after.is_null() {
                break;
            }
        }
        assert!(pages > 1, "{pages}");
        let mut expected: Vec<(String, u64)> = (1..=6u8)
            .flat_map(|n| (0..40).map(move |ordinal| (format!("{n:032x}"), ordinal)))
            .collect();
        expected.sort();
        seen.sort();
        assert_eq!(seen, expected);
    }
}
