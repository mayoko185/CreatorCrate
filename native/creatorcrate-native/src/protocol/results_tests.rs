//! Focused verification of compact status and complete result delivery
//! (D3-2 B), driven through the permanent protocol by a test peer over OS
//! pipes, and of the cursor's pages directly. The peer is verification
//! apparatus only: it proves nothing about connected Node consumption.
//!
//! Result-bearing jobs are admitted through the wire by the verification
//! kind [`BEARING_KIND`], whose continuation installs a registered complete
//! result, as a live generated composition's last step would.

use std::io::{self, Read, Write as _};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{Map, Value, json};

use super::cursor::{self, CONTENT_BYTES, Cursor, ENVELOPE_BYTES, Header, MIN_CONTENT_BYTES, Position, Request};
use super::encode::Backing;
use super::owners::{RETAINED_RESULTS, parse_decimal};
use super::wire::{FdInput, FdOutput};
use super::{HEADER_BYTES, Identity, Jobs, MAX_MESSAGE_BYTES, serve_observed};
use crate::durable::resumable::UnrecordedOutcome;
use crate::filesystem::workspace::FsErrorKind;
use crate::generated::cleanup::{Cleaned, Compensation, End, Rounds};
use crate::generated::registration::{Ineligible, Settlement, Shortfall};
use crate::generated::result::{Generated, structure_bytes};
use crate::generated::{CreateOutcome, OutputResult, OutputState};
use crate::jobs::writer::Unresolved;
use crate::jobs::{
    Class, CleanupAction, Completion, Continuation, Disposition, Engine, Execution, GateView, IssueRefused,
    JobState, Limits, Need, Next, OwnedView, Released, Resource, ResultId, Unrecorded, Work,
};
use crate::persistence::Failure;
use crate::persistence::generated::Authority;
use crate::persistence::records::{ItemOutcome, ItemState, OperationId, Phase, RetainedKind};
use crate::persistence::registration::RegistrationRequest;
use crate::recovery::legacy::{ReconciliationRequest, Relinquished, RequestedItem};
use crate::recovery::{Condition, Presence};

/// The verification job kind that bears an owned result.
pub(super) const BEARING_KIND: &str = "test_result_bearing";
/// The job kind of a synchronous body, which is selected with its project's grant,
/// takes no specification and bears no result: once authorized it goes on until
/// it is stopped or [`finish`] ends it.
pub(super) const HELD_KIND: &str = "test_held_body";

const IDENTITY: Identity = Identity {
    name: "creatorcrate-native-worker",
    version: "0.1.0",
    target: "test-target",
    profile: "debug",
};

const WAIT: Duration = Duration::from_secs(30);

/// What a verification job does once authorized: installs `result`, if
/// any, waits for `hold`, if any, then ends with `outcome`.
pub(super) struct Produce {
    result: Option<Generated>,
    hold: Option<Receiver<()>>,
    outcome: Result<(), String>,
}

impl Produce {
    fn new(result: Option<Generated>, outcome: Result<(), String>) -> Produce {
        Produce {
            result,
            hold: None,
            outcome,
        }
    }
}

/// The results registered for the verification jobs of each project.
static PRODUCERS: Mutex<Vec<(String, Produce)>> = Mutex::new(Vec::new());

fn register(project: &str, produce: Produce) {
    PRODUCERS
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .push((project.to_owned(), produce));
}

/// The work of a verification job of `project`: the first producer
/// registered for it, or one that installs nothing and succeeds.
pub(super) fn bearing(project: &str) -> Work {
    let mut producers = PRODUCERS.lock().unwrap_or_else(PoisonError::into_inner);
    let produce = match producers.iter().position(|(registered, _)| registered == project) {
        Some(at) => producers.remove(at).1,
        None => Produce::new(None, Ok(())),
    };
    Work::Continuation(Box::new(produce))
}

/// The held bodies that are to end, by their session and job.
static FINISHED: Mutex<Vec<(u64, u64)>> = Mutex::new(Vec::new());

/// Ends the held body of `job` in the session of `engine`.
pub(super) fn finish(engine: &Engine, job: u64) {
    FINISHED.lock().unwrap_or_else(PoisonError::into_inner).push((engine.session(), job));
}

pub(super) fn held() -> Work {
    Work::Test(Box::new(|execution| {
        let this = (execution.session(), execution.id());
        while !execution.stop_requested() && !FINISHED.lock().unwrap_or_else(PoisonError::into_inner).contains(&this) {
            thread::sleep(Duration::from_millis(1));
        }
        Ok(())
    }))
}

impl Continuation for Produce {
    fn kind(&self) -> &'static str {
        BEARING_KIND
    }

    fn identity(&self) -> crate::jobs::Identity {
        crate::jobs::Identity::default()
    }

    fn resume(mut self: Box<Self>, execution: &Execution<'_>, completion: Completion) -> Next {
        if !matches!(completion, Completion::Authorized(_) | Completion::Started) {
            return Next::Done(Err(format!("unexpected completion {completion:?}")));
        }
        if let Some(result) = self.result.take() {
            let bytes = structure_bytes(&result);
            let coverage = match execution.reserve(Class::Ordinary, &[(Resource::Structures, Need::new(0, bytes))]) {
                Ok(coverage) => coverage,
                Err(exhausted) => return Next::Done(Err(exhausted.to_string())),
            };
            if let Err(refused) = execution.install(Box::new(result), coverage) {
                return Next::Done(Err(format!("not installed: {:?}", refused.why)));
            }
        }
        if let Some(hold) = self.hold.take() {
            let _ = hold.recv_timeout(WAIT);
        }
        Next::Done(self.outcome.clone())
    }
}

// ---------------------------------------------------------------------
// Results exercising every typed variant and nested evidence.

fn operation() -> OperationId {
    OperationId::parse("0123456789abcdef0123456789abcdef").unwrap()
}

/// Texts every text field is exercised with: quotes, reverse solidi,
/// controls, non-BMP scalars, the empty text.
fn awkward(seed: usize) -> String {
    let pieces = ["\"q\"", "\\b\\", "\u{0}\u{1f}\n\t", "é中", "😀𝄞", "", "plain", "\u{7f}"];
    let mut text = String::new();
    for at in 0..=seed % 7 {
        text.push_str(pieces[(seed + at) % pieces.len()]);
    }
    text
}

fn digest(seed: u8) -> [u8; 32] {
    std::array::from_fn(|at| seed.wrapping_mul(31).wrapping_add(at as u8))
}

fn outputs(count: usize, long: bool) -> Vec<OutputResult> {
    let states = [
        OutputState::Published,
        OutputState::Replaced,
        OutputState::NotPublished,
        OutputState::Stopped,
        OutputState::Uncertain,
        OutputState::NotAttempted,
    ];
    (0..count)
        .map(|at| OutputResult {
            path: if long && at == 0 {
                format!("out/{}", "p".repeat(crate::filesystem::workspace::MAX_PATH_BYTES - 4))
            } else {
                format!("out/{at}/{}", awkward(at))
            },
            state: states[at % states.len()],
            size_bytes: if at == 1 { u64::MAX } else { at as u64 },
            sha256: (at % 2 == 0).then(|| digest(at as u8)),
            reason: match at % 3 {
                0 => None,
                1 => Some(FsErrorKind::Occupied),
                _ => Some(FsErrorKind::NotAdmitted),
            },
            detail: (at % 4 != 0).then(|| awkward(at + 3)),
        })
        .collect()
}

fn item_outcome(seed: usize) -> ItemOutcome {
    ItemOutcome {
        state: [ItemState::Planned, ItemState::Applied, ItemState::NotApplied, ItemState::Uncertain][seed % 4],
        stage_name: (seed % 2 == 0).then(|| awkward(seed)),
        stage_length: (seed % 3 != 0).then_some(seed as u64 * 1000 + u64::from(seed == 1) * (u64::MAX - 1000)),
        retained_slot: (seed % 2 == 1).then(|| format!("slot-{seed}")),
        retained_kind: [None, Some(RetainedKind::File), Some(RetainedKind::Directory)][seed % 3],
        pending: seed % 2 == 0,
        detail: (seed % 5 != 0).then(|| awkward(seed + 1)),
    }
}

fn unrecorded(seed: usize) -> Unrecorded {
    Unrecorded {
        disposition: [
            Disposition::Committed,
            Disposition::NotApplied(Some(Failure::Io)),
            Disposition::NotApplied(None),
            Disposition::Uncertain,
            Disposition::Unauthorized,
        ][seed % 5],
        unresolved: [Unresolved::Request, Unresolved::Authority, Unresolved::Retired, Unresolved::Refused][seed % 4],
        failure: (seed % 2 == 0).then_some(Failure::Contention),
        earlier: (seed % 3 == 0).then_some(Failure::Locked),
        uncertain: seed % 2 == 1,
        detail: awkward(seed + 2),
    }
}

fn shortfall() -> Shortfall {
    Shortfall {
        resource: Resource::Structures,
        needed: Need::new(usize::MAX, u64::MAX),
        held: Need::new(0, 1),
    }
}

/// Every settlement variant, every ineligibility among them.
fn settlements() -> Vec<Settlement> {
    vec![
        Settlement::NotRequired,
        Settlement::Committed {
            reply: awkward(1),
            replayed: true,
        },
        Settlement::Refused {
            reason: awkward(2),
            replayed: false,
        },
        Settlement::Unconfirmed,
        Settlement::Unresolved {
            failure: Some(Failure::Wal),
            detail: awkward(3),
        },
        Settlement::Uncertain {
            failure: None,
            shared: true,
            detail: String::new(),
        },
        Settlement::Persistent {
            failure: Some(Failure::Corruption),
            shared: false,
            detail: awkward(4),
        },
        Settlement::Unauthorized {
            authority: Authority::Generation,
            detail: awkward(5),
        },
        Settlement::Unauthorized {
            authority: Authority::Operation,
            detail: awkward(6),
        },
        Settlement::Contradicted(awkward(7)),
        Settlement::Ineligible(Ineligible::NoRound),
        Settlement::Ineligible(Ineligible::Closed),
        Settlement::Ineligible(Ineligible::Removal),
        Settlement::Ineligible(Ineligible::Missing),
        Settlement::Ineligible(Ineligible::WrongKind { label: awkward(8) }),
        Settlement::Unreserved(shortfall()),
    ]
}

/// Every end variant.
fn ends() -> Vec<End> {
    vec![
        End::Settled {
            outcome: "succeeded",
            replayed: true,
        },
        End::AlreadySettled(Some(awkward(1))),
        End::AlreadySettled(None),
        End::Unresolved,
        End::Unavailable(awkward(2)),
        End::Withheld(awkward(3)),
        End::Unreserved(shortfall()),
        End::Stopped,
        End::NotIssued {
            action: CleanupAction::Restore,
            refused: IssueRefused::Retiring,
            recording: Some(unrecorded(1)),
        },
        End::NotIssued {
            action: CleanupAction::ClearPreparation,
            refused: IssueRefused::Unrecordable,
            recording: None,
        },
        End::PlanUnrecorded(unrecorded(2)),
        End::Unrecorded {
            action: CleanupAction::RemoveDirectory,
            ordinal: Some(u32::MAX),
            outcome: Some(item_outcome(3)),
            directory: Some("absent"),
            recording: unrecorded(3),
        },
        End::Unrecorded {
            action: CleanupAction::Dispose,
            ordinal: None,
            outcome: None,
            directory: None,
            recording: unrecorded(4),
        },
        End::Acted,
    ]
}

/// Every condition variant, with nested requests, items and paths.
fn conditions() -> Vec<Condition> {
    vec![
        Condition::Unavailable(awkward(1)),
        Condition::UnadoptedDirectory,
        Condition::RegistrationDue(RegistrationRequest {
            operation_id: operation(),
            generation: awkward(2),
            round: u32::MAX,
            permit_token: awkward(3),
        }),
        Condition::RegistrationRefused { round: 7 },
        Condition::RegistrationUnresolved {
            round: 2,
            failure: "contention",
            recoverable: true,
            uncertain: false,
            detail: awkward(4),
        },
        Condition::Uncertain {
            ordinal: 1,
            path: awkward(5),
        },
        Condition::Retained {
            ordinal: 2,
            path: String::new(),
        },
        Condition::RestorationRefused {
            ordinal: 3,
            path: awkward(6),
            error: awkward(7),
        },
        Condition::KeptStage {
            ordinal: 4,
            path: awkward(8),
        },
        Condition::CandidateDue {
            ordinal: 5,
            stage: awkward(9),
        },
        Condition::PrivateDataMissing,
        Condition::OtherGeneration(Presence::Present),
        Condition::OtherGeneration(Presence::Absent),
        Condition::OtherGeneration(Presence::Unobservable(awkward(10))),
        Condition::Residue(awkward(11)),
        Condition::Refused(awkward(12)),
        Condition::ReconciliationDue(ReconciliationRequest {
            operation_id: operation(),
            project_id: Some(i64::MIN),
            root_label: awkward(13),
            generation: awkward(14),
            items: vec![
                RequestedItem {
                    ordinal: 0,
                    state: ItemState::Applied,
                    paths: vec![awkward(15), awkward(16)],
                },
                RequestedItem {
                    ordinal: 1,
                    state: ItemState::Uncertain,
                    paths: Vec::new(),
                },
            ],
            acceptance: true,
            accepted: vec![
                Relinquished::KeptStage {
                    ordinal: 1,
                    stage: awkward(17),
                },
                Relinquished::Unauthorized {
                    ordinal: 2,
                    path: awkward(18),
                },
                Relinquished::Uncertain {
                    ordinal: 3,
                    path: awkward(19),
                },
                Relinquished::Unreconciled {
                    ordinal: 4,
                    path: awkward(20),
                },
            ],
        }),
        Condition::ReconciliationDue(ReconciliationRequest {
            operation_id: operation(),
            project_id: None,
            root_label: String::new(),
            generation: String::new(),
            items: Vec::new(),
            acceptance: false,
            accepted: Vec::new(),
        }),
        Condition::AcceptanceRequired,
        Condition::Unauthorized {
            ordinal: 9,
            path: awkward(21),
        },
        Condition::Archived,
        Condition::InProgress { job: u64::MAX },
        Condition::DatabaseFailure {
            failure: "io",
            recoverable: false,
            detail: awkward(22),
        },
        Condition::Deferred {
            detail: awkward(23),
            never: true,
        },
    ]
}

fn cleaned(settlement: Settlement, end: End, outputs: Option<Vec<OutputResult>>, conditions: Vec<Condition>) -> Generated {
    Generated::Cleaned(Cleaned {
        kind: &crate::archive::CREATE,
        operation: operation(),
        registration: settlement,
        outputs,
        end,
        issued: usize::MAX,
        replayed: 3,
        conditions,
        more: 5,
        observed: true,
        submitted: false,
        rounds: Rounds {
            delivered: 2,
            committed: 1,
        },
        compensation: Compensation::NotIssued,
        phase: None,
        structure: None,
    })
}

fn interrupted(outputs: Vec<OutputResult>, failure: Option<String>, with_unrecorded: bool) -> Generated {
    Generated::Interrupted(CreateOutcome {
        kind: &crate::archive::CREATE,
        operation_id: "fedcba9876543210fedcba9876543210".to_owned(),
        outputs,
        registered: Some(false),
        refusal: Some(awkward(30)),
        phase: Some(Phase::Attention),
        failure,
        unrecorded: with_unrecorded.then(|| UnrecordedOutcome {
            operation: "fedcba9876543210fedcba9876543210".to_owned(),
            first: 7,
            outcomes: (0..5).map(item_outcome).collect(),
            recording: unrecorded(5),
        }),
    })
}

/// Results covering every supported variant: every settlement and end once,
/// every condition, interrupted results with and without handed-back
/// evidence, absent and empty collections.
fn every_variant() -> Vec<(Generated, Result<(), String>)> {
    let mut results = Vec::new();
    let mut ends = ends().into_iter();
    for (at, settlement) in settlements().into_iter().enumerate() {
        let end = ends.next().unwrap_or(End::Acted);
        let outputs = match at % 3 {
            0 => None,
            1 => Some(Vec::new()),
            _ => Some(outputs(7, false)),
        };
        let conditions = if at == 0 { conditions() } else { Vec::new() };
        results.push((cleaned(settlement, end, outputs, conditions), Ok(())));
    }
    for end in ends {
        results.push((cleaned(Settlement::NotRequired, end, None, Vec::new()), Ok(())));
    }
    results.push((interrupted(outputs(13, true), Some(awkward(40)), true), Err("interrupted".to_owned())));
    results.push((interrupted(Vec::new(), None, false), Ok(())));
    results
}

// ---------------------------------------------------------------------
// The independent reference of what a result delivers, and the sink that
// rebuilds it from pages.

fn reference_object(variant: Option<&str>, members: Vec<(&str, Value)>) -> Value {
    let mut object = Map::new();
    if let Some(variant) = variant {
        object.insert("$variant".to_owned(), variant.into());
    }
    let order: Vec<Value> = members.iter().map(|(name, _)| Value::from(*name)).collect();
    for (name, value) in members {
        assert!(object.insert(name.to_owned(), value).is_none(), "{name} twice");
    }
    object.insert("$order".to_owned(), Value::Array(order));
    Value::Object(object)
}

fn u(value: impl Into<u64>) -> Value {
    json!({ "u": value.into().to_string() })
}

fn k(name: &str) -> Value {
    json!({ "k": name })
}

fn text(value: &str) -> Value {
    Value::from(value)
}

fn optional<T>(value: Option<T>, present: impl FnOnce(T) -> Value) -> Value {
    value.map_or(Value::Null, present)
}

fn reference_outputs(outputs: &[OutputResult]) -> Value {
    Value::Array(
        outputs
            .iter()
            .map(|output| {
                reference_object(
                    None,
                    vec![
                        ("path", text(&output.path)),
                        ("state", k(output.state.name())),
                        ("size_bytes", u(output.size_bytes)),
                        ("sha256", optional(output.sha256, |digest| json!({ "h": crate::generated::hex(&digest) }))),
                        ("reason", optional(output.reason, |reason| k(reason.name()))),
                        ("detail", optional(output.detail.as_deref(), text)),
                    ],
                )
            })
            .collect(),
    )
}

fn reference_item(outcome: &ItemOutcome) -> Value {
    reference_object(
        None,
        vec![
            ("state", k(outcome.state.as_str())),
            ("stage_name", optional(outcome.stage_name.as_deref(), text)),
            ("stage_length", optional(outcome.stage_length, u)),
            ("retained_slot", optional(outcome.retained_slot.as_deref(), text)),
            ("retained_kind", optional(outcome.retained_kind, |kind| k(kind.as_str()))),
            ("pending", outcome.pending.into()),
            ("detail", optional(outcome.detail.as_deref(), text)),
        ],
    )
}

fn reference_recording(recording: &Unrecorded) -> Value {
    let disposition = match recording.disposition {
        Disposition::NotApplied(failure) => reference_object(
            Some("not_applied"),
            vec![("failure", optional(failure, |failure| k(failure.name())))],
        ),
        other => reference_object(Some(other.name()), Vec::new()),
    };
    reference_object(
        None,
        vec![
            ("disposition", disposition),
            ("unresolved", k(recording.unresolved.name())),
            ("failure", optional(recording.failure, |failure| k(failure.name()))),
            ("earlier", optional(recording.earlier, |failure| k(failure.name()))),
            ("uncertain", recording.uncertain.into()),
            ("detail", text(&recording.detail)),
        ],
    )
}

fn reference_shortfall(shortfall: &Shortfall) -> Value {
    let need = |need: &Need| reference_object(None, vec![("count", u(need.count as u64)), ("bytes", u(need.bytes))]);
    reference_object(
        None,
        vec![
            ("resource", k(shortfall.resource.name())),
            ("needed", need(&shortfall.needed)),
            ("held", need(&shortfall.held)),
        ],
    )
}

fn reference_settlement(settlement: &Settlement) -> Value {
    let failure = |failure: &Option<Failure>| optional(*failure, |failure| k(failure.name()));
    match settlement {
        Settlement::NotRequired => reference_object(Some("not_required"), Vec::new()),
        Settlement::Committed { reply, replayed } => {
            reference_object(Some("committed"), vec![("reply", text(reply)), ("replayed", (*replayed).into())])
        }
        Settlement::Refused { reason, replayed } => {
            reference_object(Some("refused"), vec![("reason", text(reason)), ("replayed", (*replayed).into())])
        }
        Settlement::Unconfirmed => reference_object(Some("unconfirmed"), Vec::new()),
        Settlement::Unresolved { failure: class, detail } => reference_object(
            Some("unresolved"),
            vec![("failure", failure(class)), ("detail", text(detail))],
        ),
        Settlement::Uncertain {
            failure: class,
            shared,
            detail,
        } => reference_object(
            Some("uncertain"),
            vec![("failure", failure(class)), ("shared", (*shared).into()), ("detail", text(detail))],
        ),
        Settlement::Persistent {
            failure: class,
            shared,
            detail,
        } => reference_object(
            Some("persistent"),
            vec![("failure", failure(class)), ("shared", (*shared).into()), ("detail", text(detail))],
        ),
        Settlement::Unauthorized { authority, detail } => reference_object(
            Some("unauthorized"),
            vec![
                (
                    "authority",
                    k(match authority {
                        Authority::Generation => "generation",
                        Authority::Operation => "operation",
                    }),
                ),
                ("detail", text(detail)),
            ],
        ),
        Settlement::Contradicted(detail) => reference_object(Some("contradicted"), vec![("detail", text(detail))]),
        Settlement::Ineligible(why) => {
            let why = match why {
                Ineligible::NoRound => reference_object(Some("no_round"), Vec::new()),
                Ineligible::Closed => reference_object(Some("closed"), Vec::new()),
                Ineligible::Removal => reference_object(Some("removal"), Vec::new()),
                Ineligible::Missing => reference_object(Some("missing"), Vec::new()),
                Ineligible::WrongKind { label } => reference_object(Some("wrong_kind"), vec![("label", text(label))]),
            };
            reference_object(Some("ineligible"), vec![("ineligible", why)])
        }
        Settlement::Unreserved(short) => {
            reference_object(Some("unreserved"), vec![("shortfall", reference_shortfall(short))])
        }
    }
}

fn action(action: CleanupAction) -> Value {
    k(match action {
        CleanupAction::Restore => "restore",
        CleanupAction::Dispose => "dispose",
        CleanupAction::RemoveCandidate => "remove_candidate",
        CleanupAction::RemoveSlot => "remove_slot",
        CleanupAction::RemoveDirectory => "remove_directory",
        CleanupAction::ClearPreparation => "clear_preparation",
        CleanupAction::Compensate => "compensate",
    })
}

fn reference_end(end: &End) -> Value {
    let name = Some(end.name());
    match end {
        End::Settled { outcome, replayed } => {
            reference_object(name, vec![("outcome", k(outcome)), ("replayed", (*replayed).into())])
        }
        End::AlreadySettled(outcome) => reference_object(name, vec![("outcome", optional(outcome.as_deref(), text))]),
        End::Unresolved | End::Stopped | End::Acted => reference_object(name, Vec::new()),
        End::Unavailable(detail) | End::Withheld(detail) => reference_object(name, vec![("detail", text(detail))]),
        End::Unreserved(short) => reference_object(name, vec![("shortfall", reference_shortfall(short))]),
        End::NotIssued {
            action: act,
            refused,
            recording,
        } => reference_object(
            name,
            vec![
                ("action", action(*act)),
                (
                    "refused",
                    k(match refused {
                        IssueRefused::Retiring => "retiring",
                        IssueRefused::NotOwned => "not_owned",
                        IssueRefused::Unrecordable => "unrecordable",
                    }),
                ),
                ("recording", optional(recording.as_ref(), reference_recording)),
            ],
        ),
        End::PlanUnrecorded(recording) => reference_object(name, vec![("recording", reference_recording(recording))]),
        End::Unrecorded {
            action: act,
            ordinal,
            outcome,
            directory,
            recording,
        } => reference_object(
            name,
            vec![
                ("action", action(*act)),
                ("ordinal", optional(*ordinal, u)),
                ("outcome", optional(outcome.as_ref(), reference_item)),
                ("directory", optional(*directory, k)),
                ("recording", reference_recording(recording)),
            ],
        ),
    }
}

fn reference_condition(condition: &Condition) -> Value {
    let located = |variant: &str, ordinal: u32, member: &str, value: &str| {
        reference_object(Some(variant), vec![("ordinal", u(ordinal)), (member, text(value))])
    };
    match condition {
        Condition::Unavailable(detail) => reference_object(Some("unavailable"), vec![("detail", text(detail))]),
        Condition::UnadoptedDirectory => reference_object(Some("unadopted_directory"), Vec::new()),
        Condition::RegistrationDue(request) => reference_object(
            Some("registration_due"),
            vec![(
                "request",
                reference_object(
                    None,
                    vec![
                        ("operation_id", text(request.operation_id.as_str())),
                        ("generation", text(&request.generation)),
                        ("round", u(request.round)),
                        ("permit_token", text(&request.permit_token)),
                    ],
                ),
            )],
        ),
        Condition::RegistrationRefused { round } => {
            reference_object(Some("registration_refused"), vec![("round", u(*round))])
        }
        Condition::RegistrationUnresolved {
            round,
            failure,
            recoverable,
            uncertain,
            detail,
        } => reference_object(
            Some("registration_unresolved"),
            vec![
                ("round", u(*round)),
                ("failure", k(failure)),
                ("recoverable", (*recoverable).into()),
                ("uncertain", (*uncertain).into()),
                ("detail", text(detail)),
            ],
        ),
        Condition::Uncertain { ordinal, path } => located("uncertain", *ordinal, "path", path),
        Condition::Retained { ordinal, path } => located("retained", *ordinal, "path", path),
        Condition::RestorationRefused { ordinal, path, error } => reference_object(
            Some("restoration_refused"),
            vec![("ordinal", u(*ordinal)), ("path", text(path)), ("error", text(error))],
        ),
        Condition::KeptStage { ordinal, path } => located("kept_stage", *ordinal, "path", path),
        Condition::CompensationDue { ordinal, path } => located("compensation_due", *ordinal, "path", path),
        Condition::CandidateDue { ordinal, stage } => located("candidate_due", *ordinal, "stage", stage),
        Condition::PrivateDataMissing => reference_object(Some("private_data_missing"), Vec::new()),
        Condition::OtherGeneration(presence) => {
            let presence = match presence {
                Presence::Present => reference_object(Some("present"), Vec::new()),
                Presence::Absent => reference_object(Some("absent"), Vec::new()),
                Presence::Unobservable(detail) => reference_object(Some("unobservable"), vec![("detail", text(detail))]),
            };
            reference_object(Some("other_generation"), vec![("presence", presence)])
        }
        Condition::Residue(detail) => reference_object(Some("residue"), vec![("detail", text(detail))]),
        Condition::Refused(detail) => reference_object(Some("refused"), vec![("detail", text(detail))]),
        Condition::ReconciliationDue(request) => {
            let items = request
                .items
                .iter()
                .map(|item| {
                    reference_object(
                        None,
                        vec![
                            ("ordinal", u(item.ordinal)),
                            ("state", k(item.state.as_str())),
                            ("paths", Value::Array(item.paths.iter().map(|path| text(path)).collect())),
                        ],
                    )
                })
                .collect();
            let accepted = request
                .accepted
                .iter()
                .map(|accepted| match accepted {
                    Relinquished::KeptStage { ordinal, stage } => located("kept_stage", *ordinal, "stage", stage),
                    Relinquished::Unauthorized { ordinal, path } => located("unauthorized", *ordinal, "path", path),
                    Relinquished::Uncertain { ordinal, path } => located("uncertain", *ordinal, "path", path),
                    Relinquished::Unreconciled { ordinal, path } => located("unreconciled", *ordinal, "path", path),
                })
                .collect();
            let request = reference_object(
                None,
                vec![
                    ("operation_id", text(request.operation_id.as_str())),
                    ("project_id", optional(request.project_id, |id| json!({ "i": id.to_string() }))),
                    ("root_label", text(&request.root_label)),
                    ("generation", text(&request.generation)),
                    ("items", Value::Array(items)),
                    ("acceptance", request.acceptance.into()),
                    ("accepted", Value::Array(accepted)),
                ],
            );
            reference_object(Some("reconciliation_due"), vec![("request", request)])
        }
        Condition::AcceptanceRequired => reference_object(Some("acceptance_required"), Vec::new()),
        Condition::Unauthorized { ordinal, path } => located("unauthorized", *ordinal, "path", path),
        Condition::Archived => reference_object(Some("archived"), Vec::new()),
        Condition::InProgress { job } => reference_object(Some("in_progress"), vec![("job", u(*job))]),
        Condition::DatabaseFailure {
            failure,
            recoverable,
            detail,
        } => reference_object(
            Some("database_failure"),
            vec![("failure", k(failure)), ("recoverable", (*recoverable).into()), ("detail", text(detail))],
        ),
        Condition::Deferred { detail, never } => {
            reference_object(Some("deferred"), vec![("detail", text(detail)), ("never", (*never).into())])
        }
    }
}

fn reference(state: &JobState, payload: Option<&Generated>) -> Value {
    let failure = match state {
        JobState::Failed(failure) => text(failure),
        _ => Value::Null,
    };
    let payload = match payload {
        None => Value::Null,
        Some(Generated::Cleaned(cleaned)) => reference_object(
            Some("cleaned"),
            vec![
                ("kind", k(cleaned.kind.label)),
                ("operation", text(cleaned.operation.as_str())),
                ("registration", reference_settlement(&cleaned.registration)),
                ("outputs", optional(cleaned.outputs.as_deref(), reference_outputs)),
                ("end", reference_end(&cleaned.end)),
                ("issued", u(cleaned.issued as u64)),
                ("replayed", u(cleaned.replayed as u64)),
                ("conditions", Value::Array(cleaned.conditions.iter().map(reference_condition).collect())),
                ("more", u(cleaned.more as u64)),
                ("observed", cleaned.observed.into()),
                ("submitted", cleaned.submitted.into()),
                (
                    "rounds",
                    reference_object(
                        None,
                        vec![
                            ("delivered", u(cleaned.rounds.delivered as u64)),
                            ("committed", u(cleaned.rounds.committed as u64)),
                        ],
                    ),
                ),
            ],
        ),
        Some(Generated::Interrupted(outcome)) => reference_object(
            Some("interrupted"),
            vec![
                ("kind", k(outcome.kind.label)),
                ("operation", text(&outcome.operation_id)),
                ("outputs", reference_outputs(&outcome.outputs)),
                ("registered", optional(outcome.registered, Value::from)),
                ("refusal", optional(outcome.refusal.as_deref(), text)),
                ("phase", optional(outcome.phase, |phase| k(phase.as_str()))),
                ("failure", optional(outcome.failure.as_deref(), text)),
                (
                    "unrecorded",
                    optional(outcome.unrecorded.as_ref(), |unrecorded| {
                        reference_object(
                            None,
                            vec![
                                ("operation", text(&unrecorded.operation)),
                                ("first", u(unrecorded.first as u64)),
                                ("outcomes", Value::Array(unrecorded.outcomes.iter().map(reference_item).collect())),
                                ("recording", reference_recording(&unrecorded.recording)),
                            ],
                        )
                    }),
                ),
            ],
        ),
    };
    reference_object(
        None,
        vec![("state", k(state.name())), ("failure", failure), ("payload", payload)],
    )
}

/// One level of a result being rebuilt.
struct Frame {
    name: String,
    node: Value,
    count: Option<usize>,
    order: Vec<Value>,
}

/// A text being rebuilt from its parts.
struct Partial {
    member: String,
    indices: Vec<u64>,
    text: String,
    total: usize,
}

/// Rebuilds a result from its segments alone, validating each against what
/// came before: member nesting, collection indices and counts, every
/// canonical decimal, and parts that continue their text exactly.
struct Rebuild {
    stack: Vec<Frame>,
    partial: Option<Partial>,
    segments: u64,
}

impl Rebuild {
    fn new() -> Rebuild {
        Rebuild {
            stack: vec![Frame {
                name: String::new(),
                node: Value::Object(Map::new()),
                count: None,
                order: Vec::new(),
            }],
            partial: None,
            segments: 0,
        }
    }

    fn indices(&self) -> Vec<u64> {
        self.stack
            .iter()
            .filter_map(|frame| frame.node.as_array().map(|elements| elements.len() as u64))
            .collect()
    }

    fn attach(&mut self, name: &str, value: Value) {
        let top = self.stack.last_mut().unwrap();
        match &mut top.node {
            Value::Array(elements) => {
                assert_eq!(name, top.name, "an element names its collection");
                assert!(elements.len() < top.count.unwrap(), "more elements than {name} counts");
                elements.push(value);
            }
            Value::Object(members) => {
                assert!(members.insert(name.to_owned(), value).is_none(), "{name} twice");
                top.order.push(name.into());
            }
            _ => unreachable!(),
        }
    }

    fn segment(&mut self, segment: &Value) {
        self.segments += 1;
        let parts = segment.as_array().expect("a segment is an array");
        let member = parts[0].as_str().expect("a member name");
        let indices: Vec<u64> = parts[1].as_array().unwrap().iter().map(|index| index.as_u64().unwrap()).collect();
        let kind = parts[2].as_str().expect("a kind");
        let decimal = |value: &Value| parse_decimal(value.as_str().expect("a decimal string")).expect("canonical");
        if kind == "t" {
            assert_eq!(parts.len(), 6);
            let (offset, total) = (decimal(&parts[3]) as usize, decimal(&parts[4]) as usize);
            let part = parts[5].as_str().unwrap();
            assert!(!part.is_empty(), "every part makes progress");
            let partial = match self.partial.take() {
                None => {
                    assert_eq!(offset, 0, "a text begins at its first byte");
                    assert_eq!(indices, self.indices());
                    Partial {
                        member: member.to_owned(),
                        indices,
                        text: String::new(),
                        total,
                    }
                }
                Some(partial) => {
                    assert_eq!((member, &indices, total), (partial.member.as_str(), &partial.indices, partial.total));
                    partial
                }
            };
            let mut partial = partial;
            assert_eq!(offset, partial.text.len(), "a part continues its text exactly");
            partial.text.push_str(part);
            assert!(partial.text.len() <= partial.total);
            if partial.text.len() == partial.total {
                let Partial { member, text, .. } = partial;
                self.attach(&member, Value::String(text));
            } else {
                self.partial = Some(partial);
            }
            return;
        }
        assert!(self.partial.is_none(), "a text is incomplete before {member}");
        // A collection's end is named by what encloses the collection.
        let mut expected = self.indices();
        if kind == "y" {
            expected.pop();
        }
        assert_eq!(indices, expected, "the indices of {member} ({kind})");
        let arity = match kind {
            "z" | "y" | "n" => 3,
            _ => 4,
        };
        assert_eq!(parts.len(), arity, "{segment}");
        match kind {
            "o" => {
                let mut members = Map::new();
                match &parts[3] {
                    Value::String(variant) => {
                        members.insert("$variant".to_owned(), variant.as_str().into());
                    }
                    Value::Null => {}
                    other => panic!("a variant is a name or null: {other}"),
                }
                self.stack.push(Frame {
                    name: member.to_owned(),
                    node: Value::Object(members),
                    count: None,
                    order: Vec::new(),
                });
            }
            "z" => {
                let frame = self.stack.pop().unwrap();
                assert_eq!(frame.name, member);
                let Value::Object(mut members) = frame.node else {
                    panic!("{member} ends an object it did not begin");
                };
                members.insert("$order".to_owned(), Value::Array(frame.order));
                self.attach(member, Value::Object(members));
            }
            "a" => {
                let count = decimal(&parts[3]) as usize;
                self.stack.push(Frame {
                    name: member.to_owned(),
                    node: Value::Array(Vec::with_capacity(count.min(1 << 16))),
                    count: Some(count),
                    order: Vec::new(),
                });
            }
            "y" => {
                let frame = self.stack.pop().unwrap();
                assert_eq!(frame.name, member);
                let elements = frame.node.as_array().expect("a collection ends").len();
                assert_eq!(Some(elements), frame.count, "{member} holds exactly its count");
                self.attach(member, frame.node);
            }
            "n" => self.attach(member, Value::Null),
            "b" => self.attach(member, Value::Bool(parts[3].as_bool().unwrap())),
            "u" => {
                decimal(&parts[3]);
                self.attach(member, json!({ "u": parts[3] }));
            }
            "i" => {
                let signed = parts[3].as_str().unwrap();
                let magnitude = signed.strip_prefix('-').unwrap_or(signed);
                assert!(parse_decimal(magnitude).is_some() && signed != "-0");
                assert_eq!(signed.parse::<i64>().unwrap().to_string(), signed, "canonical");
                self.attach(member, json!({ "i": signed }));
            }
            "k" => self.attach(member, json!({ "k": parts[3] })),
            "h" => {
                let hex = parts[3].as_str().unwrap();
                assert!(hex.len() == 64 && hex.bytes().all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase()));
                self.attach(member, json!({ "h": hex }));
            }
            "s" => self.attach(member, parts[3].clone()),
            other => panic!("unknown kind {other}"),
        }
    }

    fn finish(mut self) -> Value {
        assert!(self.partial.is_none(), "a text is incomplete at the end");
        assert_eq!(self.stack.len(), 1, "an object or collection is open at the end");
        let frame = self.stack.pop().unwrap();
        let Value::Object(mut root) = frame.node else { unreachable!() };
        root.insert("$order".to_owned(), Value::Array(frame.order));
        Value::Object(root)
    }
}

// ---------------------------------------------------------------------
// Pages encoded directly from a result's cursor.

/// One encoded page: its frame payload, decoded, and the byte lengths of
/// its payload and of its segments as encoded.
struct Paged {
    page: Value,
    payload: usize,
    segments: usize,
    raw: Vec<u8>,
}

fn decode_page(backing: &Backing) -> Paged {
    let bytes = backing.bytes();
    let len = u32::from_be_bytes(bytes[..HEADER_BYTES].try_into().unwrap()) as usize;
    assert_eq!(len, bytes.len() - HEADER_BYTES);
    assert!(len <= MAX_MESSAGE_BYTES);
    let payload = &bytes[HEADER_BYTES..];
    let open = br#""segments":["#;
    let start = payload.windows(open.len()).position(|w| w == open).unwrap() + open.len();
    let close = br#"],"next":"#;
    let end = payload.windows(close.len()).rposition(|w| w == close).unwrap();
    Paged {
        page: serde_json::from_slice(payload).unwrap(),
        payload: len,
        segments: end - start,
        raw: payload.to_vec(),
    }
}

/// A complete traversal of `cursor` with `content` bytes of segments a
/// page: the rebuilt result, every page, and the children visited.
fn traverse(cursor: &mut Cursor, header: &Header, content: usize) -> (Value, Vec<Paged>, u64) {
    let _ = cursor::tests::take_visits();
    let mut rebuild = Rebuild::new();
    let mut pages = Vec::new();
    let mut request = Request::First;
    loop {
        let mut backing = Backing::default();
        let delivered = cursor::page(&mut backing, header, cursor, request, content).expect("a page");
        let paged = decode_page(&backing);
        assert!(paged.segments <= content, "{} segment bytes of {content}", paged.segments);
        assert!(paged.payload - paged.segments <= ENVELOPE_BYTES);
        assert!(paged.payload - paged.segments <= cursor::MAX_ENVELOPE_BYTES);
        assert!(backing.capacity() <= super::encode::FRAME_BYTES);
        let page = &paged.page;
        assert_eq!(page["schema"], 1);
        assert_eq!(page["sequence"], delivered.sequence.to_string());
        assert_eq!(page["result"]["session"], header.result.session.to_string());
        assert_eq!(page["result"]["job"], header.result.job.to_string());
        let segments = page["segments"].as_array().unwrap();
        assert_eq!(segments.len(), delivered.segments);
        assert!(!segments.is_empty(), "every page makes progress");
        for segment in segments {
            rebuild.segment(segment);
        }
        assert_eq!(page["complete"], delivered.complete);
        let complete = delivered.complete;
        let next = page["next"].clone();
        pages.push(paged);
        if complete {
            assert!(next.is_null());
            break;
        }
        request = Request::From(Position::parse(next.as_str().unwrap()).unwrap());
    }
    (rebuild.finish(), pages, cursor::tests::take_visits())
}

/// An engine with the production limits: 256 result slots.
fn production_engine() -> Engine {
    Engine::new(Limits::production()).unwrap()
}

fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
    let start = Instant::now();
    while !done() {
        assert!(start.elapsed() < WAIT, "timed out waiting until {what}");
        thread::sleep(Duration::from_millis(1));
    }
}

/// Admits a result-bearing job on `engine` itself, authorizes it at its
/// gate and waits until it is terminal; its result's identity.
fn settle_direct(engine: &Engine, submission: u64, produce: Produce) -> (u64, ResultId) {
    let id = engine
        .submit_result_bearing(submission, "direct", Work::Continuation(Box::new(produce)))
        .unwrap()
        .id;
    let mut token = None;
    wait_until("the gate waits", || {
        token = match engine.status(id).unwrap().gate {
            Some(GateView::Waiting { token, .. }) => Some(token),
            _ => None,
        };
        token.is_some()
    });
    engine.proceed(id, &token.unwrap(), None, 0, b"", true).unwrap();
    wait_until("the job is terminal", || {
        !matches!(engine.status(id).unwrap().state, JobState::Queued | JobState::Running)
    });
    let (result, view) = engine.result_status(id).unwrap().unwrap();
    assert_eq!(view, OwnedView::Available);
    (id, result)
}

/// C, D: every supported variant and its nested evidence, delivered at the
/// production page size and at smaller ones that split every text, is
/// rebuilt from its pages alone exactly as the authoritative native result
/// holds it: every fact, member order, count and text, absent, null and
/// empty values told apart; every page within its frame.
#[test]
fn every_result_variant_is_rebuilt_exactly_from_its_pages() {
    let engine = production_engine();
    let mut submission = 0;
    let mut cases: Vec<(Option<Generated>, Result<(), String>)> =
        every_variant().into_iter().map(|(result, outcome)| (Some(result), outcome)).collect();
    // Results that are their terminal state alone.
    cases.push((None, Ok(())));
    cases.push((None, Err(awkward(50))));
    for (result, outcome) in cases {
        submission += 1;
        let expected_failure = outcome.clone().err();
        let reference_payload = result.as_ref().map(|result| reference(&JobState::Succeeded, Some(result))["payload"].clone());
        let (id, identity) = settle_direct(&engine, submission, Produce::new(result, outcome));
        let reader = engine.read_result(id, identity).unwrap();
        let generated = reader.payload().map(|payload| payload.downcast_ref::<Generated>().unwrap());
        let expected = reference(reader.state(), generated);
        if let Some(payload) = reference_payload {
            assert_eq!(expected["payload"], payload);
        }
        assert_eq!(expected_failure.is_some(), matches!(reader.state(), JobState::Failed(_)));
        let mut cursor = Cursor::new(reader);
        let header = Header {
            id: 9_007_199_254_740_991,
            job_id: id,
            result: identity,
        };
        for content in [CONTENT_BYTES, 4_096, MIN_CONTENT_BYTES] {
            let (rebuilt, pages, _) = traverse(&mut cursor, &header, content);
            assert_eq!(rebuilt, expected, "content {content}");
            for page in &pages {
                assert!(page.payload <= MAX_MESSAGE_BYTES);
            }
            // The next traversal starts over explicitly.
            let mut backing = Backing::default();
            cursor::page(&mut backing, &header, &mut cursor, Request::Restart, content).unwrap();
            let restarted = decode_page(&backing);
            assert_eq!(restarted.page["start"], Position::BEGIN.text());
            drop(cursor);
            cursor = Cursor::new(engine.read_result(id, identity).unwrap());
        }
        drop(cursor);
        assert_eq!(engine.release_result(id, identity, Released::Acknowledged), Ok(Released::Acknowledged));
    }
    assert_eq!(engine.result_slots_taken(), 0);
    engine.join();
}

/// D, H: individually oversized fields (a long failure of controls that
/// escape to six bytes each, non-BMP scalars, quotes) continue within the
/// field across pages: every part progresses, no scalar is split, offsets
/// are exact, and the actual encoded envelope of every page is measured.
#[test]
fn oversized_fields_continue_exactly_within_the_frame() {
    let engine = production_engine();
    let controls = "\u{1}".repeat(70_000);
    let astral = "😀".repeat(40_000);
    let quotes = "\"\\".repeat(40_000);
    let mut outputs = outputs(3, true);
    outputs[1].detail = Some(astral.clone());
    outputs[2].path = quotes.clone();
    let result = interrupted(outputs, Some(controls.clone()), true);
    let (id, identity) = settle_direct(&engine, 1, Produce::new(Some(result), Err(awkward(1))));
    let reader = engine.read_result(id, identity).unwrap();
    let expected = reference(reader.state(), reader.payload().and_then(|payload| payload.downcast_ref()));
    let mut cursor = Cursor::new(reader);
    let header = Header {
        id: 1,
        job_id: id,
        result: identity,
    };
    let (rebuilt, pages, _) = traverse(&mut cursor, &header, CONTENT_BYTES);
    assert_eq!(rebuilt, expected);
    assert_eq!(rebuilt["payload"]["failure"].as_str().unwrap().len(), controls.len());
    let largest_payload = pages.iter().map(|page| page.payload).max().unwrap();
    let largest_envelope = pages.iter().map(|page| page.payload - page.segments).max().unwrap();
    let largest_segments = pages.iter().map(|page| page.segments).max().unwrap();
    assert!(largest_payload <= MAX_MESSAGE_BYTES);
    // 420 000 escaped bytes of failure alone: at least seven pages.
    assert!(pages.len() >= 7, "{} pages", pages.len());
    // A full page is nearly full: parts are long.
    assert!(largest_segments > CONTENT_BYTES - 1024, "{largest_segments}");
    println!(
        "oversized: {} pages, largest payload {largest_payload}, largest envelope {largest_envelope}, largest segments {largest_segments}",
        pages.len()
    );
    drop(cursor);
    engine.release_result(id, identity, Released::Surrendered).unwrap();
    engine.join();
}

/// I: a page is repeated exactly from its start, a restart begins at the
/// beginning, a stale or foreign start is refused with the cursor unchanged,
/// and a complete traversal visits each child a bounded number of times:
/// forward pages never rescan what earlier pages delivered.
#[test]
fn pages_repeat_exactly_restart_explicitly_and_traverse_linearly() {
    let engine = production_engine();
    let result = interrupted(outputs(60_000, false), Some(awkward(3)), true);
    let (id, identity) = settle_direct(&engine, 1, Produce::new(Some(result), Ok(())));
    let header = Header {
        id: 3,
        job_id: id,
        result: identity,
    };
    let mut cursor = Cursor::new(engine.read_result(id, identity).unwrap());

    let page = |cursor: &mut Cursor, request| {
        let mut backing = Backing::default();
        let delivered = cursor::page(&mut backing, &header, cursor, request, CONTENT_BYTES);
        delivered.map(|delivered| (delivered, decode_page(&backing)))
    };
    let (first, one) = page(&mut cursor, Request::First).unwrap();
    assert_eq!(first.sequence, 0);
    assert_eq!(page(&mut cursor, Request::First).map(|_| ()), Err(cursor::PageRefused::CursorRequired));
    let next = Position::parse(one.page["next"].as_str().unwrap()).unwrap();
    let (second, two) = page(&mut cursor, Request::From(next)).unwrap();
    assert_eq!(second.sequence, 1);
    // The last page again: identical bytes, the cursor unchanged.
    let (again, repeated) = page(&mut cursor, Request::From(next)).unwrap();
    assert_eq!(again, second);
    assert_eq!(repeated.raw, two.raw);
    // An earlier page is no longer repeatable; a foreign start is refused.
    assert_eq!(
        page(&mut cursor, Request::From(Position::BEGIN)).map(|_| ()),
        Err(cursor::PageRefused::CursorMismatch)
    );
    let after = Position::parse(two.page["next"].as_str().unwrap()).unwrap();
    let (third, _) = page(&mut cursor, Request::From(after)).unwrap();
    assert_eq!(third.sequence, 2);
    // A restart: the first page's segments again, under a new sequence.
    let (restart, restarted) = page(&mut cursor, Request::Restart).unwrap();
    assert_eq!(restart.sequence, 3);
    assert_eq!(restarted.page["segments"], one.page["segments"]);
    assert_eq!(restarted.page["next"], one.page["next"]);
    drop(cursor);

    // Linear traversal: the children visited over every page against a
    // single unbounded page's (here, the same result rebuilt at two page
    // sizes; a page resumes at its start and visits each child once, plus
    // the levels it descends through).
    let mut cursor = Cursor::new(engine.read_result(id, identity).unwrap());
    let (_, large, large_visits) = traverse(&mut cursor, &header, CONTENT_BYTES);
    drop(cursor);
    let mut cursor = Cursor::new(engine.read_result(id, identity).unwrap());
    let (_, small, small_visits) = traverse(&mut cursor, &header, MIN_CONTENT_BYTES);
    drop(cursor);
    // The segments of the result, a text's continuing parts counted once:
    // the same whatever the page size.
    let logical = |pages: &[Paged]| -> usize {
        pages
            .iter()
            .flat_map(|page| page.page["segments"].as_array().unwrap().iter())
            .filter(|segment| segment[2] != "t" || segment[3] == "0")
            .count()
    };
    let segments = logical(&large);
    assert_eq!(logical(&small), segments, "the same segments, whatever the page size");
    // Each segment is one visit, each object or collection one more (its
    // place in what encloses it), and each page at most one level of
    // descent per level of depth, plus the segment it stopped before.
    let depth = cursor::DEPTH as u64;
    let bound = |pages: usize| 2 * segments as u64 + (depth + 1) * pages as u64;
    assert!(large_visits <= bound(large.len()), "{large_visits} visits");
    assert!(small_visits <= bound(small.len()), "{small_visits} visits");
    assert!(small_visits - large_visits <= (depth + 1) * small.len() as u64, "{small_visits} against {large_visits}");
    println!(
        "60 000 outputs: {segments} segments; {} pages visit {large_visits}, {} pages visit {small_visits}",
        large.len(),
        small.len()
    );
    engine.release_result(id, identity, Released::Acknowledged).unwrap();
    engine.join();
}

/// M: a page is encoded straight into its exchange's frame storage: the
/// first page allocates at most that storage, a later page into the same
/// storage nothing at all; nothing of the result is copied.
#[test]
fn a_page_is_encoded_into_its_frame_storage_alone() {
    let engine = production_engine();
    let result = interrupted(outputs(5_000, true), Some("\u{1}".repeat(50_000)), true);
    let (id, identity) = settle_direct(&engine, 1, Produce::new(Some(result), Ok(())));
    let header = Header {
        id: 1,
        job_id: id,
        result: identity,
    };
    let mut cursor = Cursor::new(engine.read_result(id, identity).unwrap());
    let mut backing = Backing::default();
    let (first, peak, held) = crate::allocations::measure(|| {
        cursor::page(&mut backing, &header, &mut cursor, Request::First, CONTENT_BYTES)
    });
    assert!(first.is_ok());
    assert!(peak as usize <= super::encode::FRAME_BYTES, "{peak}");
    assert_eq!(held as usize, backing.capacity());
    let next = Position::parse(decode_page(&backing).page["next"].as_str().unwrap()).unwrap();
    let (second, again, _) = crate::allocations::measure(|| {
        cursor::page(&mut backing, &header, &mut cursor, Request::From(next), CONTENT_BYTES)
    });
    assert!(second.is_ok());
    assert_eq!(again, 0, "a later page allocates nothing");
    println!("page encoding: first page {peak} bytes (its frame storage), later page {again}");
    drop(cursor);
    engine.release_result(id, identity, Released::Acknowledged).unwrap();
    engine.join();
}

// ---------------------------------------------------------------------
// The protocol, driven by a test peer over OS pipes.

fn frame(value: &Value) -> Vec<u8> {
    let payload = serde_json::to_vec(value).unwrap();
    let mut frame = (payload.len() as u32).to_be_bytes().to_vec();
    frame.extend_from_slice(&payload);
    frame
}

struct Peer {
    requests: io::PipeWriter,
    replies: io::PipeReader,
    next: u64,
}

impl Peer {
    fn send(&mut self, value: &Value) {
        self.requests.write_all(&frame(value)).unwrap();
    }

    /// The next frame and its payload length.
    fn receive_sized(&mut self) -> (Value, usize) {
        let mut header = [0u8; HEADER_BYTES];
        self.replies.read_exact(&mut header).unwrap();
        let len = u32::from_be_bytes(header) as usize;
        assert!(len <= MAX_MESSAGE_BYTES);
        let mut payload = vec![0u8; len];
        self.replies.read_exact(&mut payload).unwrap();
        (serde_json::from_slice(&payload).unwrap(), len)
    }

    fn receive(&mut self) -> Value {
        self.receive_sized().0
    }

    /// One exchange at a time: `request` with the next id, and its reply.
    fn call(&mut self, mut request: Value) -> Value {
        self.next += 1;
        request["id"] = self.next.into();
        self.send(&request);
        let reply = self.receive();
        assert_eq!(reply["id"], self.next, "{reply}");
        reply
    }

    fn submit(&mut self, project: &str) -> (u64, String) {
        let submission = self.next + 1;
        let reply = self.call(json!({
            "type": "job_submit", "submission": submission,
            "job": { "kind": BEARING_KIND, "project": project },
        }));
        assert_eq!(reply["type"], "job", "{reply}");
        (reply["job_id"].as_u64().unwrap(), reply["owner"].as_str().unwrap().to_owned())
    }

    fn status(&mut self, job: u64) -> Value {
        self.call(json!({ "type": "job_status", "job_id": job }))
    }

    /// Authorizes job `job`'s gate once it waits, and waits until the job
    /// is terminal.
    fn run(&mut self, job: u64, owner: &str) -> Value {
        let mut token = None;
        wait_until("the gate waits", || {
            let status = self.status(job);
            token = status["gate"]["token"].as_str().filter(|_| status["gate"]["state"] == "waiting").map(str::to_owned);
            token.is_some()
        });
        let proceeded = self.call(json!({
            "type": "job_proceed", "job_id": job, "owner": owner, "token": token.unwrap(),
            "offset": 0, "data": "", "proceed": true,
        }));
        assert_eq!(proceeded["type"], "job", "{proceeded}");
        let mut status = Value::Null;
        wait_until("the job is terminal", || {
            status = self.status(job);
            !matches!(status["state"].as_str(), Some("queued" | "running"))
        });
        status
    }

    /// Passes job `job`'s delivery ownership to its result's owner.
    fn release(&mut self, job: u64, owner: &str) -> Value {
        self.call(json!({ "type": "job_release", "job_id": job, "owner": owner }))
    }

    fn read(&mut self, job: u64, result: &Value, owner: &str, start: Option<&str>) -> (Value, usize) {
        self.next += 1;
        let mut request = json!({ "type": "result_read", "id": self.next, "job_id": job, "result": result, "owner": owner });
        if let Some(start) = start {
            request["start"] = start.into();
        }
        self.send(&request);
        let (reply, len) = self.receive_sized();
        assert_eq!(reply["id"], self.next, "{reply}");
        (reply, len)
    }

    /// Every page of a result, rebuilt.
    fn read_all(&mut self, job: u64, result: &Value, owner: &str) -> (Value, usize) {
        let mut rebuild = Rebuild::new();
        let mut start: Option<String> = None;
        let mut pages = 0;
        loop {
            let (page, len) = self.read(job, result, owner, start.as_deref());
            assert_eq!(page["type"], "result_page", "{page}");
            assert!(len <= MAX_MESSAGE_BYTES);
            pages += 1;
            for segment in page["segments"].as_array().unwrap() {
                rebuild.segment(segment);
            }
            if page["complete"] == true {
                return (rebuild.finish(), pages);
            }
            start = Some(page["next"].as_str().unwrap().to_owned());
        }
    }

    fn release_result(&mut self, job: u64, result: &Value, owner: &str, how: &str) -> Value {
        self.call(json!({ "type": "result_release", "job_id": job, "result": result, "owner": owner, "how": how }))
    }
}

type Ended = (u8, super::Occupancy, String);

/// A production-shaped job side: every job gated.
fn gated(engine: &Engine) -> Jobs<'_> {
    Jobs {
        engine,
        staging: None,
        codec: None,
        recovery: None,
        gated: true,
        retires: false,
    }
}

fn session<'e>(jobs: &'e Jobs<'e>, drive: impl FnOnce(Peer) + Send) -> Ended {
    let (session_input, requests) = io::pipe().unwrap();
    let (replies, session_output) = io::pipe().unwrap();
    thread::scope(|scope| {
        let session = scope.spawn(move || {
            let mut input = FdInput(session_input);
            let mut output = FdOutput::over(session_output).unwrap();
            let mut diagnostics = Vec::new();
            let (code, occupancy) = serve_observed(&mut input, &mut output, &mut diagnostics, &IDENTITY, Some(jobs));
            (code, occupancy, String::from_utf8(diagnostics).unwrap())
        });
        let mut peer = Peer {
            requests,
            replies,
            next: 0,
        };
        peer.send(&json!({ "type": "hello", "protocol": 3, "capabilities": ["jobs", "correlated"] }));
        let hello = peer.receive();
        assert_eq!(hello["capabilities"], json!(["jobs", "correlated"]));
        drive(peer);
        session.join().unwrap()
    })
}

fn identity_of(status: &Value) -> Value {
    json!({ "session": status["result"]["session"], "job": status["result"]["job"] })
}

/// A, J: compact status follows a result-bearing job through pending,
/// available and its release by acknowledgement or authorized surrender,
/// apart from a job that bears none; its identity is exact; a status query
/// never reads the result's payload, and a page is delivered only to the
/// result's owner.
#[test]
fn compact_status_follows_every_result_disposition() {
    let engine = production_engine();
    let jobs = gated(&engine);
    register("status-a", Produce::new(Some(interrupted(outputs(60_000, false), None, false)), Ok(())));
    register("status-b", Produce::new(Some(interrupted(outputs(2, false), None, false)), Ok(())));
    let (code, ..) = session(&jobs, |mut peer| {
        let (a, a_owner) = peer.submit("status-a");
        let pending = peer.status(a);
        assert_eq!(pending["type"], "job_status");
        assert_eq!(pending["result"]["state"], "pending");
        assert_eq!(pending["result"]["session"], engine.session().to_string());
        assert_eq!(pending["result"]["job"], a.to_string());
        assert_eq!(pending["progress"], json!({ "completed": "0", "total": "0" }));
        let terminal = peer.run(a, &a_owner);
        assert_eq!(terminal["state"], "succeeded");
        assert_eq!(terminal["result"]["state"], "available");
        // A status of a result with 60 000 outputs reads nothing of them.
        let ((), peak, _) = crate::allocations::measure(|| {
            let (job, owned) = engine.observe(a).unwrap();
            drop(super::status_reply(1, &job, owned));
        });
        assert!(peak < 4096, "a status held {peak} bytes");
        let result = identity_of(&terminal);
        // Without its retained-result owner, nothing is delivered.
        let refused = peer.call(json!({ "type": "result_read", "job_id": a, "result": result }));
        assert_eq!(refused["code"], "owner_required");
        let refused = peer.call(json!({ "type": "result_read", "job_id": a, "result": result, "owner": a_owner }));
        assert_eq!(refused["code"], "owner_mismatch", "the active owner owns the job, not the result");
        let released = peer.release(a, &a_owner);
        let owner = released["owner"].as_str().unwrap().to_owned();
        assert_ne!(owner, a_owner);
        let (rebuilt, pages) = peer.read_all(a, &result, &owner);
        assert_eq!(rebuilt["payload"]["outputs"].as_array().unwrap().len(), 60_000);
        assert!(pages > 1);
        let acknowledged = peer.release_result(a, &result, &owner, "acknowledged");
        assert_eq!(acknowledged["type"], "result_released", "{acknowledged}");
        assert_eq!((&acknowledged["how"], &acknowledged["repeated"]), (&json!("acknowledged"), &json!(false)));
        let after = peer.status(a);
        assert_eq!((&after["result"]["state"], &after["result"]["how"]), (&json!("released"), &json!("acknowledged")));
        // Repeated with the ended owner: the recorded disposition, even
        // when it names the other way of release.
        let repeated = peer.release_result(a, &result, &owner, "surrendered");
        assert_eq!((&repeated["how"], &repeated["repeated"]), (&json!("acknowledged"), &json!(true)));
        let read = peer.read(a, &result, &owner, None).0;
        assert_eq!(read["code"], "result_released");

        let (b, b_owner) = peer.submit("status-b");
        let terminal = peer.run(b, &b_owner);
        let result_b = identity_of(&terminal);
        let owner_b = peer.release(b, &b_owner)["owner"].as_str().unwrap().to_owned();
        let surrendered = peer.release_result(b, &result_b, &owner_b, "surrendered");
        assert_eq!(surrendered["how"], "surrendered");
        let after = peer.status(b);
        assert_eq!(after["result"]["how"], "surrendered");

        // A job that bears no result.
        let submission = peer.next + 1;
        let plain = peer.call(json!({
            "type": "job_submit", "submission": submission, "job": { "kind": HELD_KIND, "project": "p" },
        }));
        let status = peer.status(plain["job_id"].as_u64().unwrap());
        assert_eq!(status["result"], Value::Null);
        // Identities never issued.
        assert_eq!(peer.status(9_999)["code"], "unknown_job");
    });
    assert_eq!(code, 0);
    engine.shutdown();
    engine.join();
}

/// RESUME3-C1 B3: a report page's frame carries its items exactly as the
/// page encoded them, never parsed back, after the envelope and the page's
/// other members, so `report` and its `items` come last; it decodes as the
/// same reply a tree would have been.
#[test]
fn a_report_page_frame_writes_its_items_as_encoded_and_last() {
    use crate::reports::{Cursor as ReportCursor, Page, ReportSummary, Section};
    let summary = ReportSummary {
        operation: "archive_create",
        project: 7,
        state: "succeeded",
        outputs: 1,
        counts: [1, 0, 0, 0, 0, 0],
        sources: 1,
        members: 1,
        diagnostics: 0,
        registered: Some(true),
        registration: Some((1, Some(1))),
        identities: "recorded",
        identity_count: 1,
        conditions: 0,
        bytes: 99,
    };
    let items = br#"[{"ordinal":0,"path":"a\"b\u0001.png","items":"not a member"}]"#.to_vec();
    let page = Page {
        section: Section::Sources,
        items: items.clone(),
        total: 3,
        next: Some(ReportCursor { position: 1, offset: 0 }),
    };
    let result = ResultId { session: 5, job: 9 };
    let mut backing = Backing::default();
    super::report_page_frame(&mut backing, 4, 9, result, &summary, &page).unwrap();
    let payload = &backing.bytes()[HEADER_BYTES..];
    let text = std::str::from_utf8(payload).unwrap();
    assert!(text.starts_with(r#"{"type":"report_page","id":4,"job_id":9,"result":{"#), "{text}");
    let report_at = text.find(r#","report":{"section":"sources","total":3,"next":{"#).unwrap();
    let items_at = text.find(r#","items":["#).unwrap();
    assert!(report_at < items_at);
    assert_eq!(&payload[items_at + 9..payload.len() - 2], items.as_slice(), "the items, byte for byte");
    assert!(text.ends_with("]}}"));
    let decoded: Value = serde_json::from_slice(payload).unwrap();
    assert_eq!(decoded["result"], json!({ "session": "5", "job": "9" }));
    assert_eq!(decoded["report"]["summary"], summary.json());
    assert_eq!(decoded["report"]["next"], json!({ "position": 1, "offset": 0 }));
    assert_eq!(decoded["report"]["items"][0]["path"], "a\"b\u{1}.png");
}

/// RESUME3-C1 M3: a report cursor is both its parts as non-negative
/// integers, or absent; anything else is a malformed message, refused before
/// any report is looked up, never read as the section's start.
#[test]
fn malformed_report_cursors_are_refused_before_service() {
    let engine = production_engine();
    let jobs = gated(&engine);
    register("cursor-a", Produce::new(Some(interrupted(outputs(1, false), None, false)), Ok(())));
    let (code, ..) = session(&jobs, |mut peer| {
        let (a, a_owner) = peer.submit("cursor-a");
        let terminal = peer.run(a, &a_owner);
        let result = identity_of(&terminal);
        for cursor in [
            json!({ "position": -1, "offset": 0 }),
            json!({ "position": "1", "offset": 0 }),
            json!({ "position": 1.5, "offset": 0 }),
            json!({ "position": 1 }),
            json!({ "offset": 0 }),
            json!({}),
            json!([1, 0]),
            json!(null),
        ] {
            let refused = peer.call(json!({
                "type": "report_read", "job_id": a, "result": result, "section": "sources", "cursor": cursor,
            }));
            assert_eq!(refused["code"], "malformed_message", "{cursor}: {refused}");
        }
        let valid = peer.call(json!({
            "type": "report_read", "job_id": a, "result": result, "section": "sources",
            "cursor": { "position": 0, "offset": 0 },
        }));
        assert_eq!(valid["code"], "report_unknown", "a valid cursor reaches the store: {valid}");
        // Every section, identities included, reaches the store; any other
        // name is refused with the message naming all five.
        for section in ["sources", "artifacts", "members", "identities", "diagnostics"] {
            let read = peer.call(json!({ "type": "report_read", "job_id": a, "result": result, "section": section }));
            assert_eq!(read["code"], "report_unknown", "{section}: {read}");
        }
        let refused = peer.call(json!({ "type": "report_read", "job_id": a, "result": result, "section": "identity" }));
        assert_eq!(refused["code"], "malformed_message", "{refused}");
        assert_eq!(
            refused["message"],
            "\"section\" must be \"sources\", \"artifacts\", \"members\", \"identities\" or \"diagnostics\""
        );
    });
    assert_eq!(code, 0);
    engine.shutdown();
    engine.join();
}

/// A: one coherent observation: while a job completes and its result is
/// released, no observation reports a terminal job with a pending result
/// or a running one with an available result.
#[test]
fn status_observations_are_coherent_during_completion_and_release() {
    let engine = production_engine();
    for round in 0..20u64 {
        let (hold_tx, hold) = mpsc::channel();
        let mut produce = Produce::new(Some(interrupted(outputs(1, false), None, false)), Ok(()));
        produce.hold = Some(hold);
        let id = engine
            .submit_result_bearing(round + 1, "coherent", Work::Continuation(Box::new(produce)))
            .unwrap()
            .id;
        let token = loop {
            if let Some(GateView::Waiting { token, .. }) = engine.status(id).unwrap().gate {
                break token;
            }
            thread::sleep(Duration::from_millis(1));
        };
        engine.proceed(id, &token, None, 0, b"", true).unwrap();
        thread::scope(|scope| {
            let observer = scope.spawn(|| {
                let mut seen = Vec::new();
                loop {
                    let Ok((job, owned)) = engine.observe(id) else { break };
                    let terminal = !matches!(job.state, JobState::Queued | JobState::Running);
                    let (_, view) = owned.unwrap();
                    match view {
                        OwnedView::Pending => assert!(!terminal, "a terminal job with a pending result"),
                        OwnedView::Available | OwnedView::Released(_) => {
                            assert!(terminal, "an unsealed result visible")
                        }
                    }
                    seen.push(view);
                    if matches!(view, OwnedView::Released(_)) {
                        break;
                    }
                }
                seen
            });
            thread::sleep(Duration::from_micros(round * 50));
            hold_tx.send(()).unwrap();
            wait_until("terminal", || {
                !matches!(engine.status(id).unwrap().state, JobState::Queued | JobState::Running)
            });
            let (result, _) = engine.result_status(id).unwrap().unwrap();
            engine.release_result(id, result, Released::Acknowledged).unwrap();
            let seen = observer.join().unwrap();
            assert!(seen.contains(&OwnedView::Released(Released::Acknowledged)));
        });
    }
    engine.join();
}

/// B: identities are exact at full width and validated before any
/// protected service: malformed and noncanonical spellings, another
/// session, another job, another result's owner.
#[test]
fn result_identities_are_exact_and_validated_before_service() {
    let engine = production_engine();
    let jobs = gated(&engine);
    let (code, ..) = session(&jobs, |mut peer| {
        let mut owned = Vec::new();
        for project in ["ident-a", "ident-b"] {
            let (job, active) = peer.submit(project);
            let status = peer.run(job, &active);
            let result = identity_of(&status);
            let owner = peer.release(job, &active)["owner"].as_str().unwrap().to_owned();
            owned.push((job, result, owner));
        }
        let (a, result, owner) = owned[0].clone();
        let (_, result_b, owner_b) = owned[1].clone();
        let session = engine.session();
        assert_eq!(result["session"], session.to_string(), "the full-width session identity");
        for malformed in [
            json!({ "session": format!("0{session}"), "job": a.to_string() }),
            json!({ "session": format!("+{session}"), "job": a.to_string() }),
            json!({ "session": format!(" {session}"), "job": a.to_string() }),
            json!({ "session": format!("{session}.0"), "job": a.to_string() }),
            json!({ "session": "18446744073709551616", "job": a.to_string() }),
            json!({ "session": session, "job": a.to_string() }),
            json!({ "session": session.to_string(), "job": format!("0{a}") }),
            json!({ "session": session.to_string() }),
            json!(format!("{session}:{a}")),
            Value::Null,
        ] {
            let read = peer.read(a, &malformed, &owner, None).0;
            assert_eq!(read["code"], "malformed_message", "{malformed}");
            let release = peer.release_result(a, &malformed, &owner, "acknowledged");
            assert_eq!(release["code"], "malformed_message", "{malformed}");
        }
        let other_session = json!({ "session": session.wrapping_add(1).to_string(), "job": a.to_string() });
        assert_eq!(peer.read(a, &other_session, &owner, None).0["code"], "result_wrong_session");
        let other_job = json!({ "session": session.to_string(), "job": (a + 1).to_string() });
        assert_eq!(peer.read(a, &other_job, &owner, None).0["code"], "result_mismatch");
        // Another result's owner owns nothing of this one.
        assert_eq!(peer.read(a, &result, &owner_b, None).0["code"], "owner_mismatch");
        assert_eq!(peer.read(a, &result, "123", None).0["code"], "owner_unknown");
        assert_eq!(peer.read(a, &result, "0123", None).0["code"], "malformed_message");
        // Full-width canonical identities accepted: the maximum is a valid
        // spelling that names no result here.
        let maximum = json!({ "session": "18446744073709551615", "job": a.to_string() });
        assert_eq!(peer.read(a, &maximum, &owner, None).0["code"], "result_wrong_session");
        // A refused request changed nothing: both results are delivered.
        let (rebuilt, _) = peer.read_all(a, &result, &owner);
        assert_eq!(rebuilt["state"], json!({ "k": "succeeded" }));
        peer.read_all(owned[1].0, &result_b, &owner_b);
        assert_eq!(peer.release_result(a, &result, &owner, "acknowledged")["repeated"], false);
        assert_eq!(peer.release_result(owned[1].0, &result_b, &owner_b, "surrendered")["repeated"], false);
    });
    assert_eq!(code, 0);
    engine.join();
}

/// A report is published once its result was read through: the traversal's
/// cursor, which keeps the result's one reader between pages, gives it up
/// when it is complete. One under way keeps both its reader and its place,
/// and the publication is refused meanwhile. (The job here reserved no
/// report, so a publication that is served answers that there is none.)
#[test]
fn a_complete_traversal_gives_its_reader_to_the_publication_and_one_under_way_does_not() {
    let engine = Engine::new(Limits::production()).unwrap();
    let jobs = gated(&engine);
    register("traversed", Produce::new(Some(interrupted(outputs(1600, true), None, false)), Ok(())));
    let (code, ..) = session(&jobs, |mut peer| {
        let (job, active) = peer.submit("traversed");
        let status = peer.run(job, &active);
        let result = identity_of(&status);
        let owner = peer.release(job, &active)["owner"].as_str().unwrap().to_owned();
        let publish = |peer: &mut Peer| {
            peer.call(json!({ "type": "result_publish_report", "job_id": job, "result": result, "owner": owner }))["code"].clone()
        };
        let (mut page, _) = peer.read(job, &result, &owner, None);
        let mut pages = 1;
        while page["complete"] == false {
            // The worker may still be putting the cursor back.
            assert_eq!(publish(&mut peer), "result_reading");
            let next = page["next"].as_str().unwrap().to_owned();
            (page, _) = peer.read(job, &result, &owner, Some(&next));
            assert_eq!(page["type"], "result_page", "the traversal goes on where it was: {page}");
            pages += 1;
        }
        assert!(pages > 2, "{pages} pages");
        let mut answer = Value::Null;
        wait_until("the complete traversal's cursor was put back", || {
            answer = publish(&mut peer);
            answer != "result_reading"
        });
        assert_eq!(answer, "report_absent");
        assert_eq!(peer.release_result(job, &result, &owner, "acknowledged")["type"], "result_released");
    });
    assert_eq!(code, 0);
    assert_eq!(engine.result_slots_taken(), 0);
}

/// B2 (D3-2-B-R1): a result request whose owner has ended, or names
/// nothing live, is classified by the identity it presents as
/// `Engine::owned_result` classifies it, before and after its job's record
/// is pruned: another session, another job, then the recorded disposition
/// or `result_unknown`; a result still held is served to its owner alone.
/// No such request releases, rewrites or reads anything.
#[test]
fn ended_owners_are_classified_by_the_exact_result_identity() {
    // One terminal record retained beyond those whose results are held, so
    // a second release prunes the first.
    let engine = Engine::new(Limits {
        retained_terminal: 1,
        ..Limits::production()
    })
    .unwrap();
    let jobs = gated(&engine);
    let (code, ..) = session(&jobs, |mut peer| {
        let session = engine.session();
        let mut owned = Vec::new();
        for project in ["ended-a", "ended-b", "ended-c"] {
            let (job, active) = peer.submit(project);
            let status = peer.run(job, &active);
            let result = identity_of(&status);
            let owner = peer.release(job, &active)["owner"].as_str().unwrap().to_owned();
            owned.push((job, result, owner));
        }
        let (a, result_a, owner_a) = owned[0].clone();
        let (b, result_b, owner_b) = owned[1].clone();
        let (c, result_c, owner_c) = owned[2].clone();
        let wrong_session = |job: u64| json!({ "session": session.wrapping_add(1).to_string(), "job": job.to_string() });
        let maximum = |job: u64| json!({ "session": "18446744073709551615", "job": job.to_string() });
        let other_job = |job: u64| json!({ "session": session.to_string(), "job": (job + 1_000).to_string() });
        let refusals = |peer: &mut Peer, job: u64, result: &Value, owner: &str| {
            let read = peer.read(job, result, owner, None).0;
            let acknowledged = peer.release_result(job, result, owner, "acknowledged");
            let surrendered = peer.release_result(job, result, owner, "surrendered");
            [read, acknowledged, surrendered].map(|reply| reply["code"].as_str().unwrap_or("").to_owned())
        };
        let all = |code: &str| [code; 3].map(str::to_owned);

        // A: a's owner ends with its acknowledgement; its record remains.
        let acknowledged = peer.release_result(a, &result_a, &owner_a, "acknowledged");
        assert_eq!((&acknowledged["how"], &acknowledged["repeated"]), (&json!("acknowledged"), &json!(false)));
        assert_eq!(peer.read(a, &result_a, &owner_a, None).0["code"], "result_released");
        for how in ["surrendered", "acknowledged"] {
            let repeated = peer.release_result(a, &result_a, &owner_a, how);
            assert_eq!(repeated["type"], "result_released", "{repeated}");
            assert_eq!((&repeated["how"], &repeated["repeated"]), (&json!("acknowledged"), &json!(true)));
            assert_eq!(repeated["result"], result_a);
        }
        // B, C: the ended owner with another session's or another job's
        // identity, the record retained.
        assert_eq!(refusals(&mut peer, a, &wrong_session(a), &owner_a), all("result_wrong_session"));
        assert_eq!(refusals(&mut peer, a, &maximum(a), &owner_a), all("result_wrong_session"));
        assert_eq!(refusals(&mut peer, a, &other_job(a), &owner_a), all("result_mismatch"));
        assert_eq!(refusals(&mut peer, a, &result_b, &owner_a), all("result_mismatch"));
        // Malformed identities stay malformed.
        let malformed = json!({ "session": format!("0{session}"), "job": a.to_string() });
        assert_eq!(refusals(&mut peer, a, &malformed, &owner_a), all("malformed_message"));
        let status = peer.status(a);
        assert_eq!((&status["result"]["state"], &status["result"]["how"]), (&json!("released"), &json!("acknowledged")));

        // H: b's owner surrenders it; a repeat either way reports the
        // recorded surrender. This prunes a's record.
        let surrendered = peer.release_result(b, &result_b, &owner_b, "surrendered");
        assert_eq!((&surrendered["how"], &surrendered["repeated"]), (&json!("surrendered"), &json!(false)));
        for how in ["acknowledged", "surrendered"] {
            let repeated = peer.release_result(b, &result_b, &owner_b, how);
            assert_eq!((&repeated["how"], &repeated["repeated"]), (&json!("surrendered"), &json!(true)));
        }
        assert_eq!(peer.read(b, &result_b, &owner_b, None).0["code"], "result_released");
        assert_eq!(peer.status(b)["result"]["how"], "surrendered");
        assert_eq!(peer.status(a)["code"], "job_expired", "a's record is pruned");

        // D, E, F: after the prune, another session's and another job's
        // identities keep their refusals; only the exact identity is
        // `result_unknown`.
        assert_eq!(refusals(&mut peer, a, &wrong_session(a), &owner_a), all("result_wrong_session"));
        assert_eq!(refusals(&mut peer, a, &other_job(a), &owner_a), all("result_mismatch"));
        assert_eq!(refusals(&mut peer, a, &result_c, &owner_a), all("result_mismatch"));
        assert_eq!(refusals(&mut peer, a, &result_a, &owner_a), all("result_unknown"));
        assert_eq!(refusals(&mut peer, a, &result_a, "123"), all("result_unknown"));

        // G: a live result, presented with an owner that names nothing live
        // (never issued, or one that has ended): its owner's refusal, after
        // the identity's own checks; nothing is read, released or rewritten.
        for stranger in ["123", owner_a.as_str(), owner_b.as_str()] {
            assert_eq!(refusals(&mut peer, c, &result_c, stranger), all("owner_unknown"));
            assert_eq!(refusals(&mut peer, c, &wrong_session(c), stranger), all("result_wrong_session"));
            assert_eq!(refusals(&mut peer, c, &other_job(c), stranger), all("result_mismatch"));
        }
        let status = peer.status(c);
        assert_eq!(status["result"]["state"], "available", "{status}");
        // Its owner still reads it whole and releases it once.
        let (rebuilt, _) = peer.read_all(c, &result_c, &owner_c);
        assert_eq!(rebuilt["state"], json!({ "k": "succeeded" }));
        assert_eq!(peer.release_result(c, &result_c, &owner_c, "acknowledged")["repeated"], false);
    });
    assert_eq!(code, 0);
    engine.join();
}

/// E (A-C1-R1-B1): at the full 256 production result slots, every
/// accepted result passes from its active owner to a retained-result owner,
/// is retrieved and released, with no capacity refusal of accepted work;
/// only new work meets the full slots. A retained descriptor whose result
/// is no longer live, and only it, is reclaimed for a later transfer.
#[test]
fn full_result_occupancy_passes_retrieves_and_releases_every_result() {
    let engine = production_engine();
    let jobs = gated(&engine);
    let slots = Limits::production().result_slots;
    assert_eq!(slots, RETAINED_RESULTS);
    let (code, ..) = session(&jobs, |mut peer| {
        let mut held = Vec::new();
        for wave in 0..slots / 64 {
            let mut active = Vec::new();
            for at in 0..64 {
                let project = format!("full-{wave}-{at}");
                register(&project, Produce::new(Some(interrupted(outputs(2, false), None, false)), Ok(())));
                active.push(peer.submit(&project));
            }
            for (job, owner) in active {
                let status = peer.run(job, &owner);
                held.push((job, identity_of(&status), owner));
            }
        }
        assert_eq!(engine.result_slots_taken(), slots);
        // While every active owner is held, new work meets them.
        let submission = peer.next + 1;
        let refused = peer.call(json!({
            "type": "job_submit", "submission": submission, "job": { "kind": BEARING_KIND, "project": "full-new" },
        }));
        assert_eq!(refused["code"], "delivery_capacity");
        let mut retained = Vec::new();
        for (job, result, active) in held {
            let released = peer.release(job, &active);
            assert_eq!(released["type"], "job", "{released}");
            retained.push((job, result, released["owner"].as_str().unwrap().to_owned()));
        }
        // Every result passed on: all 256 retained-result owners held, and
        // new work meets the full result slots; nothing accepted does.
        let submission = peer.next + 1;
        let refused = peer.call(json!({
            "type": "job_submit", "submission": submission, "job": { "kind": BEARING_KIND, "project": "full-new" },
        }));
        assert_eq!(refused["code"], "capacity_reached");
        // Every result's one page, then its release, half each way.
        for (at, (job, result, owner)) in retained.iter().enumerate() {
            let (page, _) = peer.read(*job, result, owner, None);
            assert_eq!(page["complete"], true, "{page}");
            let how = if at % 2 == 0 { "acknowledged" } else { "surrendered" };
            assert_eq!(peer.release_result(*job, result, owner, how)["how"], how);
        }
        assert_eq!(engine.result_slots_taken(), 0);

        // Stale-only reclamation at full occupancy: 256 results held again,
        // one of them released behind its owner's back.
        let mut retained = Vec::new();
        for wave in 0..slots / 64 {
            let mut active = Vec::new();
            for at in 0..64 {
                let project = format!("again-{wave}-{at}");
                register(&project, Produce::new(Some(interrupted(outputs(1, false), None, false)), Ok(())));
                active.push(peer.submit(&project));
            }
            for (job, owner) in active {
                let status = peer.run(job, &owner);
                let owner = peer.release(job, &owner)["owner"].as_str().unwrap().to_owned();
                retained.push((job, identity_of(&status), owner));
            }
        }
        let (stale_job, stale_result, stale_owner) = retained.remove(0);
        let identity = ResultId {
            session: engine.session(),
            job: stale_job,
        };
        engine.release_result(stale_job, identity, Released::Surrendered).unwrap();
        register("again-last", Produce::new(Some(interrupted(outputs(1, false), None, false)), Ok(())));
        let (job, active) = peer.submit("again-last");
        let status = peer.run(job, &active);
        let passed = peer.release(job, &active);
        let owner = passed["owner"].as_str().expect("passed after reclaiming the stale owner").to_owned();
        let result = identity_of(&status);
        // The stale owner was reclaimed; every live one still serves.
        assert_eq!(peer.read(stale_job, &stale_result, &stale_owner, None).0["code"], "result_released");
        for (job, result, owner) in &retained {
            assert_eq!(peer.read(*job, result, owner, None).0["type"], "result_page");
            peer.release_result(*job, result, owner, "acknowledged");
        }
        peer.read_all(job, &result, &owner);
        peer.release_result(job, &result, &owner, "acknowledged");
        assert_eq!(engine.result_slots_taken(), 0);
    });
    assert_eq!(code, 0);
    engine.shutdown();
    engine.join();
}

/// E (A-C1-R1-B1): a job that turns terminal while its owner releases it
/// never has its hold ended without its result passed on: the release of
/// a running job keeps the active owner, and its result passes on the
/// next release; under racing completion, every release either passes the
/// result or leaves the job running with its owner.
#[test]
fn a_job_turning_terminal_during_its_release_keeps_its_result_owned() {
    let engine = production_engine();
    let jobs = gated(&engine);
    let (code, ..) = session(&jobs, |mut peer| {
        for round in 0..24u64 {
            let project = format!("race-{round}");
            let (hold_tx, hold) = mpsc::channel::<()>();
            let mut produce = Produce::new(Some(interrupted(outputs(1, false), None, false)), Ok(()));
            produce.hold = Some(hold);
            register(&project, produce);
            let (job, active) = peer.submit(&project);
            let mut token = None;
            wait_until("the gate waits", || {
                let status = peer.status(job);
                token = status["gate"]["token"].as_str().filter(|_| status["gate"]["state"] == "waiting").map(str::to_owned);
                token.is_some()
            });
            peer.call(json!({
                "type": "job_proceed", "job_id": job, "owner": active, "token": token.unwrap(),
                "offset": 0, "data": "", "proceed": true,
            }));
            let releaser: Sender<()> = hold_tx;
            let racing = thread::spawn(move || {
                thread::sleep(Duration::from_micros(round * 40));
                releaser.send(()).unwrap();
            });
            let released = peer.release(job, &active);
            racing.join().unwrap();
            let owner = match released["owner"].as_str() {
                Some(owner) => owner.to_owned(),
                None => {
                    // Still running when released: the active owner stays
                    // and the next release passes the result.
                    assert!(matches!(released["state"].as_str(), Some("queued" | "running")), "{released}");
                    wait_until("terminal", || peer.status(job)["state"] == "succeeded");
                    let again = peer.release(job, &active);
                    again["owner"].as_str().expect("passed on the next release").to_owned()
                }
            };
            let result = identity_of(&peer.status(job));
            assert_eq!(peer.status(job)["result"]["state"], "available");
            peer.read_all(job, &result, &owner);
            assert_eq!(peer.release_result(job, &result, &owner, "acknowledged")["how"], "acknowledged");
        }
    });
    assert_eq!(code, 0);
    engine.join();
}

/// E (A-C1-R1-B1): an engine that could hold more results than a session
/// has retained-result owners is refused before any request is read.
#[test]
fn an_engine_with_more_result_slots_than_owners_is_refused_before_any_request() {
    let engine = Engine::new(Limits {
        result_slots: RETAINED_RESULTS + 1,
        ..Limits::production()
    })
    .unwrap();
    let jobs = gated(&engine);
    let mut input = frame(&json!({ "type": "hello", "protocol": 3, "capabilities": ["jobs", "correlated"] }));
    input.extend(frame(&json!({
        "type": "job_submit", "id": 1, "submission": 1, "job": { "kind": BEARING_KIND, "project": "never" },
    })));
    let mut out = Vec::new();
    let mut diagnostics = Vec::new();
    let (code, _) = serve_observed(&mut &input[..], &mut out, &mut diagnostics, &IDENTITY, Some(&jobs));
    assert_eq!(code, 1);
    assert!(out.is_empty(), "nothing answered, the handshake included");
    assert_eq!(engine.summary().queued, 0, "nothing admitted");
    assert!(String::from_utf8(diagnostics).unwrap().contains("retained-result owners"));
    engine.join();
}

/// F: while the writer is stalled behind two held result pages, a result's
/// release (protected control) is answered ahead of them, ordinary
/// exchanges are still answered, and native execution proceeds: a job
/// admitted and authorized meanwhile settles with its result.
#[test]
fn held_result_pages_obstruct_neither_release_nor_execution() {
    let engine = production_engine();
    let jobs = gated(&engine);
    let large = || interrupted(outputs(3, false), Some("x".repeat(62_000)), false);
    let (code, ..) = session(&jobs, |mut peer| {
        let mut owned = Vec::new();
        for project in ["hold-a", "hold-b", "hold-e", "hold-c"] {
            register(project, Produce::new(Some(large()), Ok(())));
            let (job, active) = peer.submit(project);
            let status = peer.run(job, &active);
            let owner = peer.release(job, &active)["owner"].as_str().unwrap().to_owned();
            owned.push((job, identity_of(&status), owner));
        }
        register("hold-d", Produce::new(Some(large()), Ok(())));
        let (d, d_active) = peer.submit("hold-d");
        let mut token = None;
        wait_until("the gate waits", || {
            let status = peer.status(d);
            token = status["gate"]["token"].as_str().filter(|_| status["gate"]["state"] == "waiting").map(str::to_owned);
            token.is_some()
        });
        // Three full first pages: the first fills the pipe, the writer
        // stalls inside the second, and the third is held ready.
        let mut page_ids = Vec::new();
        for (job, result, owner) in &owned[..3] {
            peer.next += 1;
            page_ids.push(peer.next);
            peer.send(&json!({ "type": "result_read", "id": peer.next, "job_id": job, "result": result, "owner": owner }));
        }
        thread::sleep(Duration::from_millis(300));
        let (c, result_c, owner_c) = owned[3].clone();
        peer.next += 1;
        let release_id = peer.next;
        peer.send(&json!({
            "type": "result_release", "id": release_id, "job_id": c, "result": result_c, "owner": owner_c,
            "how": "surrendered",
        }));
        peer.next += 1;
        let ping_id = peer.next;
        peer.send(&json!({ "type": "ping", "id": ping_id }));
        peer.next += 1;
        peer.send(&json!({
            "type": "job_proceed", "id": peer.next, "job_id": d, "owner": d_active, "token": token.unwrap(),
            "offset": 0, "data": "", "proceed": true,
        }));
        // The release is settled and execution proceeds while output is
        // stalled behind held pages.
        wait_until("the release is settled under backpressure", || {
            engine.result_status(c).map(|status| status.map(|(_, view)| view))
                == Ok(Some(OwnedView::Released(Released::Surrendered)))
        });
        wait_until("the job settles under backpressure", || {
            matches!(engine.status(d).map(|job| job.state), Ok(JobState::Succeeded))
        });
        let mut order = Vec::new();
        for _ in 0..6 {
            let (reply, len) = peer.receive_sized();
            assert!(len <= MAX_MESSAGE_BYTES);
            order.push(reply["id"].as_u64().unwrap());
        }
        let at = |id: u64| order.iter().position(|seen| *seen == id).unwrap();
        // The page being written completes first; the release overtakes the
        // third page, held ready, and the ping is still answered.
        assert_eq!(&order[..2], &page_ids[..2], "{order:?}");
        assert!(at(release_id) < at(page_ids[2]), "{order:?}");
        assert!(order.contains(&ping_id));
        for (job, result, owner) in &owned[..3] {
            peer.release_result(*job, result, owner, "acknowledged");
        }
        let status = peer.status(d);
        let result_d = identity_of(&status);
        let owner_d = peer.release(d, &d_active)["owner"].as_str().unwrap().to_owned();
        peer.release_result(d, &result_d, &owner_d, "acknowledged");
    });
    assert_eq!(code, 0);
    assert_eq!(engine.result_slots_taken(), 0);
    engine.join();
}

// ---------------------------------------------------------------------
// Connected verification apparatus: a child copy of this test binary serving
// the worker's protocol over its own stdin and stdout to an external Node.js
// client, as the production composition does: every job gated, the approved
// production limits (with their result slots), connected retirement, and
// the qualification staging roots the client names. Only this child's
// verification jobs bear results.

/// Selects the connected child and names the file its expectations are
/// written to; unset, [`connected_results`] does nothing.
const CONNECTED: &str = "CREATORCRATE_CONNECTED_RESULTS";
/// Written after the test harness's own lines, so the client knows where
/// the protocol's frames begin.
const CONNECTED_SENTINEL: &[u8] = b"\n=== creatorcrate protocol frames follow ===\n";

/// The verification results the connected child registers, by project:
/// every supported variant, a long ordered collection with every condition,
/// individually oversized texts, and results that are their state alone.
fn connected_results_set() -> Vec<(String, Option<Generated>, Result<(), String>)> {
    let mut set: Vec<(String, Option<Generated>, Result<(), String>)> = every_variant()
        .into_iter()
        .enumerate()
        .map(|(at, (result, outcome))| (format!("variant-{at}"), Some(result), outcome))
        .collect();
    for at in 0..12 {
        set.push((
            format!("large-{at}"),
            Some(cleaned(Settlement::NotRequired, End::Acted, Some(outputs(3_000, false)), conditions())),
            Ok(()),
        ));
    }
    let long = format!("{}{}\u{0}\"\\{}", awkward(6), "😀".repeat(40_000), "é".repeat(50_000));
    set.push((
        "long".to_owned(),
        Some(cleaned(
            Settlement::Committed { reply: long.clone(), replayed: true },
            End::Unavailable(format!("{}{}", "\u{1}".repeat(30_000), long)),
            Some(outputs(13, true)),
            Vec::new(),
        )),
        Ok(()),
    ));
    set.push(("state-only".to_owned(), None, Ok(())));
    set.push(("state-failed".to_owned(), None, Err(awkward(50))));
    set
}

/// The connected child: registers [`connected_results_set`], writes each
/// result's expected reference (its state and the SHA-256 of the compact
/// sorted JSON of [`reference`], the shape [`Rebuild`] rebuilds) to the file
/// [`CONNECTED`] names, then serves one session over this process's own
/// stdin, stdout and stderr, retires it as the worker does and exits with
/// its status. The staging roots follow `--qualify-jobs` among this
/// process's arguments, where the client appends them.
#[test]
fn connected_results() {
    use sha2::{Digest, Sha256};
    let Ok(expectations) = std::env::var(CONNECTED) else {
        return;
    };
    let args: Vec<String> = std::env::args().collect();
    let at = args.iter().position(|arg| arg == "--qualify-jobs").expect("--qualify-jobs <input> <workspace>");
    let staging = std::sync::Arc::new(
        crate::staging::Staging::open(
            std::path::Path::new(&args[at + 1]),
            std::path::Path::new(&args[at + 2]),
            crate::staging::Limits::QUALIFICATION,
        )
        .unwrap(),
    );
    let mut expected = Vec::new();
    for (project, result, outcome) in connected_results_set() {
        let state = match &outcome {
            Ok(()) => JobState::Succeeded,
            Err(message) => JobState::Failed(message.clone()),
        };
        let hex = |text: &str| -> String { Sha256::digest(text.as_bytes()).iter().map(|byte| format!("{byte:02x}")).collect() };
        let whole = reference(&state, result.as_ref());
        let text = serde_json::to_string(&whole).unwrap();
        let payload = serde_json::to_string(&whole["payload"]).unwrap();
        expected.push(json!({
            "project": project, "state": state.name(), "failure": whole["failure"],
            "digest": hex(&text), "bytes": text.len(), "payload": hex(&payload),
        }));
        register(&project, Produce::new(result, outcome));
    }
    std::fs::write(expectations, serde_json::to_vec(&expected).unwrap()).unwrap();
    let engine = production_engine();
    let jobs = Jobs {
        engine: &engine,
        staging: Some(&staging),
        codec: None,
        recovery: None,
        gated: true,
        retires: true,
    };
    let mut stdout = io::stdout();
    stdout.write_all(CONNECTED_SENTINEL).unwrap();
    stdout.flush().unwrap();
    let mut input = FdInput(io::stdin());
    let mut output = FdOutput::over(io::stdout()).unwrap();
    let mut diagnostics = io::stderr();
    let (code, _) = serve_observed(&mut input, &mut output, &mut diagnostics, &IDENTITY, Some(&jobs));
    drop(output);
    drop(jobs);
    let code = crate::retire_session(&engine, None, code, &mut diagnostics);
    std::process::exit(i32::from(code));
}
