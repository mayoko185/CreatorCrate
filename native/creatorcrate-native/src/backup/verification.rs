//! The explicit verification of one managed Backup, on demand: the complete
//! validation a Restore would make ([`check`]), run only because a client
//! asked for it, whose result the session's observations keep
//! (`super::observation`). Listing and inspecting Backups never validate one.
//!
//! It is an operation of the Backup job kind, `{ "operation": "verify",
//! "filename": <managed name> }`, authorized like every Backup job. As many
//! as [`MAX_EXPLICIT_VERIFICATIONS`](super::observation::MAX_EXPLICIT_VERIFICATIONS)
//! are accepted at once; another is refused at once, before it waits for or
//! holds anything, so asking for many verifications never delays a creation,
//! a deletion, a Restore or other work. An accepted one waits, holding no
//! worker, for one unit of the staged validations and gives it back as soon
//! as its check has ended.
//!
//! Its result is recorded only if the file is certainly the one that was
//! validated: the file is held open across the check, and its identity must
//! be the same before and after, through that descriptor and by its name.
//! Otherwise, and when the check was stopped or its connection did not close,
//! nothing is recorded.

use std::fs;
use std::io;
use std::mem::size_of;
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::Path;
use std::sync::Arc;

use serde_json::{Value, json};

use super::observation::{Claim, NotClaimed, bits_of};
use super::{KIND, MAX_DETAIL_BYTES, MAX_NAME_BYTES, Validated, Validation, allocated, bounded, check, eligibility, is_managed, now_ms, text};
use crate::jobs::{Class, Completion, Continuation, Execution, Identity, Need, Next, Reservation, Resource, Wait};
use crate::persistence::StopSignal;
use crate::recovery::job::Composition;
use crate::specification::json::{self as spec, Node};

/// The operation's name in its specification and outcome.
pub(super) const OPERATION: &str = "verify";

/// Validation messages one check reports at most.
const MAX_ERRORS: usize = 4;

/// The filename to verify, if the specification names this operation.
pub(super) fn parse(bytes: &[u8]) -> Option<Result<String, String>> {
    spec::validate(bytes, &|| false).ok()?;
    let root = Node::root(bytes);
    if !root.is_object() {
        return None;
    }
    let [operation, filename] = root.fields(["operation", "filename"]);
    let operation = operation.filter(Node::is_string).and_then(|node| node.string())?;
    (operation == OPERATION).then(|| text(filename, "filename"))
}

/// What a verification established, retained as its job's result.
#[derive(Debug, Default)]
pub struct VerifyOutcome {
    /// `verified`; `failed`, the Backup being invalid for `errors`;
    /// `unavailable`, nothing being established for `reason`; `not_found`;
    /// `refused` for `refusal`; or `stopped`.
    pub outcome: &'static str,
    /// `busy`, `already_verifying`, `not_managed`, `not_regular` or
    /// `active_database`.
    pub refusal: Option<&'static str>,
    /// `identity` (its storage does not identify it), `changed` (it changed
    /// or was invalidated meanwhile), `unreadable`, `unclosed` (the check's
    /// connection did not close) or `unsupported` (the session keeps no
    /// observations).
    pub reason: Option<&'static str>,
    pub errors: Vec<&'static str>,
    /// Internal detail of an unavailable result.
    pub failure: Option<String>,
    pub filename: Option<String>,
    /// When the check ended, for `verified` and `failed`.
    pub completed_at_ms: Option<i64>,
}

impl VerifyOutcome {
    fn definite(&self) -> bool {
        matches!(self.outcome, "verified" | "failed" | "not_found" | "refused")
    }

    fn unavailable(&mut self, reason: &'static str, detail: impl std::fmt::Display) {
        self.outcome = "unavailable";
        self.reason = Some(reason);
        self.failure = Some(bounded(detail));
    }

    fn refuse(&mut self, refusal: &'static str) {
        self.outcome = "refused";
        self.refusal = Some(refusal);
    }

    pub(super) fn summary(&self) -> Value {
        json!({ KIND: {
            "operation": OPERATION,
            "outcome": self.outcome,
            "refusal": self.refusal,
            "reason": self.reason,
            "errors": self.errors,
            "failure": self.failure,
            "filename": self.filename,
            "completed_at": self.completed_at_ms.and_then(crate::authentication::service::iso_timestamp),
        } })
    }
}

/// What a verification waits for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Waiting {
    Structure,
    Eligibility,
}

/// An accepted verification between its waits.
pub(super) struct Verifying {
    composition: Arc<Composition>,
    /// Ends the verification's claim however the job ends.
    claim: Claim,
    outcome: VerifyOutcome,
    waiting: Waiting,
    /// The specification claim, held until the structure capacity is.
    decoded: Option<Reservation>,
    held: Option<Reservation>,
}

/// Ends a job with `outcome`.
fn end(execution: &Execution<'_>, outcome: VerifyOutcome) -> Next {
    let settled = execution.settle_processing(
        "database Backup verify",
        outcome.definite(),
        outcome.failure.as_deref(),
        || Some(format!("the database Backup verify ended {}", outcome.outcome)),
    );
    execution.retain(Arc::new(outcome));
    Next::Done(settled)
}

impl Verifying {
    /// Accepts the verification of `filename`, or ends the job refused at
    /// once.
    pub(super) fn begin(composition: &Arc<Composition>, execution: &Execution<'_>, filename: String, decoded: Option<Reservation>) -> Next {
        let mut outcome = VerifyOutcome::default();
        let Some(managed) = composition.backups() else {
            return Next::Done(Err("this composition grants no managed Backup authority".to_owned()));
        };
        if !is_managed(&filename) || filename.len() > MAX_NAME_BYTES {
            outcome.refuse("not_managed");
            return end(execution, outcome);
        }
        outcome.filename = Some(filename.clone());
        let claim = match managed.claim_verification(filename) {
            Ok(claim) => claim,
            Err(refused) => {
                match refused {
                    NotClaimed::Same => outcome.refuse("already_verifying"),
                    NotClaimed::Another => outcome.refuse("busy"),
                    NotClaimed::Unattached => outcome.unavailable("unsupported", "this session keeps no Backup observations"),
                }
                return end(execution, outcome);
            }
        };
        let structure = Verifying::structure_bytes(managed.directory());
        let verifying = Verifying { composition: Arc::clone(composition), claim, outcome, waiting: Waiting::Structure, decoded, held: None };
        Next::Await(Box::new(verifying), Wait::Reserve { class: Class::Ordinary, needs: vec![(Resource::Structures, Need::new(0, structure))] })
    }

    /// What the job holds at its largest: its continuation, its outcome with
    /// its messages and failure text, both names and the path it opens.
    fn structure_bytes(directory: &Path) -> u64 {
        allocated(size_of::<Verifying>())
            + allocated(size_of::<VerifyOutcome>() + 2 * size_of::<usize>())
            + allocated(MAX_ERRORS * size_of::<&str>())
            + allocated(MAX_DETAIL_BYTES)
            + 2 * allocated(MAX_NAME_BYTES)
            + allocated(directory.as_os_str().len() + 1 + MAX_NAME_BYTES + 1)
    }

    fn finish(self: Box<Self>, execution: &Execution<'_>) -> Next {
        let Verifying { claim, outcome, held, decoded, .. } = *self;
        // Before the job is reported ended, so whoever sees that can have
        // the next verification accepted.
        drop(claim);
        drop((decoded, held));
        end(execution, outcome)
    }

    fn stopped(mut self: Box<Self>, execution: &Execution<'_>) -> Next {
        self.outcome.outcome = "stopped";
        self.finish(execution)
    }

    /// Validates the Backup under `unit`, its staged validation eligibility.
    fn validate(mut self: Box<Self>, execution: &Execution<'_>, unit: Reservation) -> Next {
        validate(&self.claim, &mut self.outcome, &execution.stop_signal(), unit);
        self.finish(execution)
    }
}

/// The complete validation of the claimed Backup, recorded if and only if the
/// file it read is certainly the one its name still is.
fn validate(claim: &Claim, outcome: &mut VerifyOutcome, stop: &StopSignal, unit: Reservation) {
    let (managed, name) = (claim.managed(), claim.filename());
    match managed.ready(false) {
        Ok(true) => {}
        Ok(false) => {
            outcome.outcome = "not_found";
            return;
        }
        Err(e) => return outcome.unavailable("unreadable", format_args!("the Backup directory cannot be used: {e}")),
    }
    let path = managed.directory().join(name);
    let named = match fs::symlink_metadata(&path) {
        Ok(metadata) => metadata,
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            outcome.outcome = "not_found";
            return;
        }
        Err(e) => return outcome.unavailable("unreadable", format_args!("the Backup cannot be examined: {e}")),
    };
    if named.file_type().is_symlink() || !named.is_file() {
        return outcome.refuse("not_regular");
    }
    // Decided before the file is opened: closing any descriptor of the live
    // database would release the locks this process's SQLite holds on it.
    if managed.is_live(&named) {
        return outcome.refuse("active_database");
    }
    let Some(identity) = managed.identity_of(name, &named) else {
        return outcome.unavailable("identity", "the Backup's storage does not identify it");
    };
    let pinned = match fs::OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_NOCTTY).open(&path) {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            outcome.outcome = "not_found";
            return;
        }
        Err(e) => return outcome.unavailable("unreadable", format_args!("the Backup cannot be opened: {e}")),
    };
    // Held open until the end, so no other file can take its inode number.
    let held = || pinned.metadata().ok().and_then(|metadata| managed.identity_of(name, &metadata));
    if held() != Some(identity) || !claim.begin(identity) {
        return outcome.unavailable("changed", "the Backup changed before its validation");
    }
    let Validated { validation, closed } = check(&path, stop);
    drop(unit);
    let completed_at_ms = now_ms();
    let after = fs::symlink_metadata(&path);
    let gone = after.as_ref().is_err_and(|e| e.kind() == io::ErrorKind::NotFound);
    let unchanged = held() == Some(identity) && after.ok().and_then(|metadata| managed.identity_of(name, &metadata)) == Some(identity);
    match validation {
        Validation::Interrupted => outcome.outcome = "stopped",
        Validation::Checked(_) if !closed => outcome.unavailable("unclosed", "the validation's connection did not close"),
        Validation::Checked(_) if gone => outcome.outcome = "not_found",
        Validation::Checked(validity) => {
            if !unchanged || !claim.complete(identity, completed_at_ms, bits_of(&validity.errors)) {
                return outcome.unavailable("changed", "the Backup changed during its validation");
            }
            outcome.outcome = if validity.valid() { "verified" } else { "failed" };
            outcome.errors = validity.errors;
            outcome.completed_at_ms = Some(completed_at_ms);
        }
    }
}

impl Continuation for Verifying {
    fn kind(&self) -> &'static str {
        KIND
    }

    fn phased(&self) -> bool {
        true
    }

    fn identity(&self) -> Identity {
        Identity {
            generation: Some(self.composition.generation().into()),
            operation: None,
            phase: match self.waiting {
                Waiting::Structure => "waiting",
                Waiting::Eligibility => "verifying",
            },
            item: None,
        }
    }

    fn resume(mut self: Box<Self>, execution: &Execution<'_>, completion: Completion) -> Next {
        match completion {
            Completion::Stopped | Completion::Retired => self.stopped(execution),
            Completion::Reserved(_) if execution.stop_requested() => self.stopped(execution),
            Completion::Reserved(structure) if self.waiting == Waiting::Structure => {
                drop(self.decoded.take());
                self.held = Some(structure);
                self.waiting = Waiting::Eligibility;
                #[cfg(test)]
                self.claim.managed().hold.verifications_waited.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                Next::Await(self, eligibility())
            }
            Completion::Reserved(unit) => self.validate(execution, unit),
            Completion::Unreservable(exhausted) => {
                self.outcome.unavailable("unsupported", format_args!("the verification can never be scheduled: {exhausted}"));
                self.finish(execution)
            }
            other => Next::Done(Err(format!("a Backup verification waits for no {other:?}"))),
        }
    }
}
