//! Request-bound admission (NAA-WP5-C; WP5-D01 with WP5-R1 and WP5-R2,
//! NAA-ARCH-01, NAA-D09 to NAA-D11): the definitive order between the
//! actual acceptance of protected work and the security transitions that
//! revoke authority.
//!
//! **Revision.** [`Gate`] holds the authority's revision. Every transition
//! that can revoke authority (logout, password change, enablement,
//! disablement, global invalidation) takes the gate exclusively *before*
//! its authoritative transaction and advances the revision only *after*
//! the transaction committed, still holding it. A request's authority is
//! resolved ([`Authorization`]) under the revision read *before* the
//! durable authority is read, so a durable state is never paired with a
//! revision newer than itself: a resolution that raced a transition either
//! read the old state under the old revision, or the new state under the
//! new one, or the new state under the old one, and only the second can
//! pass admission.
//!
//! **Acceptance.** [`Gate::admit`] takes the gate shared and checks the
//! request's own authorization against the current revision, the fence and
//! the session's absolute expiry; the returned [`Admitting`] keeps the
//! gate shared while the caller performs the acceptance itself (an
//! engine's admission, a read's acceptance). So acceptance that finished
//! before a transition took the gate stays accepted (its execution,
//! settlement, results and release need no renewed authority), and a
//! transition that took the gate first makes every earlier resolution
//! stale. Acceptances share the gate: no request waits for another, only
//! for a transition's one short transaction; nothing is held across
//! application execution, IPC waits or another authentication transaction.
//!
//! **Failure.** A transition refused or verifiably rolled back changes
//! nothing. One whose commitment is uncertain advances the revision and
//! fences the gate: nothing is admitted, and nothing can be resolved, until
//! reconciliation establishes the outcome ([`Gate::reconciled`]), which
//! advances the revision again.
//!
//! **Single use and confinement.** An [`Authorization`] is not copied or
//! reconstructed: it is consumed by its one admission, accepted or refused,
//! and binds only the request it was resolved for: its own session or
//! visitor evidence and CSRF, the one [`Action`] it was asked for, that
//! action's target ([`Binding`]: the job, result or submission the request
//! names) and, for a keyed creation, its own [`CreationBinding`]. An
//! authorization for one action or target is refused for every other
//! (`authority_mismatch`), whatever purpose the two share, and a creation
//! binding is admitted only for the authorizing `job_proceed` page.
//!
//! **Capabilities.** The posting helper has no session and no cookie. What it
//! may do is [`Purpose::Capability`], a closed set of actions of its own,
//! each authorized by the capability its request presents and nothing else.
//! The authority derives the capability's digest and hands that to the one
//! acceptance; whether it is any session's, and what that session still
//! allows, the operation decides in its own transaction. It gives no
//! operator's authority: a capability is refused for every other action, and
//! every other authorization is refused for these ([`Action::admits`]).
//!
//! **Work without a request.** The application's own notification work
//! (`crate::notifications`) and its observations (`crate::observations`) are
//! not admitted here at all, nor is the question whether the database answers
//! (`crate::health`): none is an [`Action`], so no authorization can be
//! resolved for it and none is ever taken for it.

use std::fmt;
use std::sync::{PoisonError, RwLock, RwLockReadGuard, RwLockWriteGuard};

use sha2::{Digest as _, Sha256};

use super::security::{IssuanceOwner, PageUndoOwnerKey};
use super::throttle::Clock;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Standing {
    revision: u64,
    fenced: bool,
}

/// The authority's admission order: see the module documentation.
pub(crate) struct Gate {
    standing: RwLock<Standing>,
    clock: Clock,
}

impl fmt::Debug for Gate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Gate").field("standing", &*self.read()).finish_non_exhaustive()
    }
}

impl Gate {
    pub(super) fn new(clock: Clock) -> Gate {
        Gate { standing: RwLock::new(Standing { revision: 0, fenced: false }), clock }
    }

    // A poisoned gate keeps its standing: the writers below change it only
    // in single assignments, never across a panic point.
    fn read(&self) -> RwLockReadGuard<'_, Standing> {
        self.standing.read().unwrap_or_else(PoisonError::into_inner)
    }

    fn write(&self) -> RwLockWriteGuard<'_, Standing> {
        self.standing.write().unwrap_or_else(PoisonError::into_inner)
    }

    /// The revision a resolution starts under, read before the durable
    /// authority; `None` while fenced.
    pub(super) fn current(&self) -> Option<u64> {
        let standing = self.read();
        (!standing.fenced).then_some(standing.revision)
    }

    /// Whether an uncertain transition awaits reconciliation.
    pub(crate) fn fenced(&self) -> bool {
        self.read().fenced
    }

    /// Takes the gate exclusively for one revoking transition's
    /// authoritative transaction.
    pub(super) fn transition(&self) -> Transition<'_> {
        Transition { standing: self.write() }
    }

    /// Reconciliation established every uncertain transition's outcome:
    /// unfences, under a new revision.
    pub(super) fn reconciled(&self) {
        let mut standing = self.write();
        if standing.fenced {
            advance(&mut standing);
            // An exhausted revision stays fenced: nothing can be told apart.
            standing.fenced = standing.revision == u64::MAX;
        }
    }

    /// Admits `authorization` for the request it is presented with
    /// (`presented`, derived from that request itself) at this instant, or
    /// refuses it. The gate stays shared until the returned [`Admitting`] is
    /// dropped, which the caller does once its acceptance is complete.
    /// Consumes the authorization either way.
    ///
    /// A thread takes the gate at most once at a time: with a transition
    /// waiting, a second shared hold waits behind it, as the transition
    /// waits for the first.
    pub(crate) fn admit(&self, authorization: Authorization, presented: Binding) -> Result<Admitting<'_>, Refused> {
        let standing = self.read();
        if standing.fenced || standing.revision != authorization.revision {
            return Err(Refused::Stale);
        }
        if authorization.expires_ms.is_some_and(|expiry| expiry <= (self.clock)()) {
            return Err(Refused::Expired);
        }
        if !authorization.binding.matches(&presented)
            || (authorization.creation.is_some() && presented.action != Action::JobProceed)
            || !presented.action.admits(authorization.owner)
        {
            return Err(Refused::Mismatch);
        }
        if presented.action.purpose() == Purpose::Write && !authorization.csrf {
            return Err(Refused::Csrf);
        }
        Ok(Admitting { _order: standing, authorization })
    }
}

/// Advances the revision; one that cannot advance fences for good.
fn advance(standing: &mut Standing) {
    match standing.revision.checked_add(1) {
        Some(next) => standing.revision = next,
        None => standing.fenced = true,
    }
}

/// One revoking transition's exclusive hold of the gate. Dropped without a
/// verdict (refused, rolled back) it changes nothing.
pub(super) struct Transition<'g> {
    standing: RwLockWriteGuard<'g, Standing>,
}

impl Transition<'_> {
    /// The transition committed: every earlier resolution is stale.
    pub(super) fn applied(mut self) {
        advance(&mut self.standing);
    }

    /// The commitment is uncertain: every earlier resolution is stale and
    /// nothing is admitted until reconciliation.
    pub(super) fn uncertain(mut self) {
        advance(&mut self.standing);
        self.standing.fenced = true;
    }
}

/// What a request's protected action needs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Purpose {
    /// Status, results and application reads (`GET`, `HEAD`, `OPTIONS`):
    /// no CSRF.
    Read,
    /// New work, control and every other state change: the request's own
    /// CSRF evidence, verified.
    Write,
    /// What the holder of a capability may do: that capability. No browser
    /// ever sends one by itself, so no CSRF evidence goes with it.
    Capability,
}

/// The one protected action an authorization is resolved for: a closed set,
/// each named as its request type and each with the purpose it needs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Action {
    JobSubmit,
    JobCancel,
    /// The `job_proceed` page that authorizes execution.
    JobProceed,
    JobQuery,
    JobStatus,
    ResultRead,
    ReportRead,
    /// A user-directed report expiry: a state change.
    ReportRelease,
    RecoveryView,
    RecoveryObligations,
    RecoveryResult,
    /// Original creation-ticket issuance of a state-changing request
    /// (`POST /creation-operations`): its own CSRF evidence (NAA-TKT-D02).
    CreationIssue,
    /// Original issuance preparing a native create form, ordinary or
    /// exclusive: a state change like every original issuance, so its own
    /// CSRF evidence. A form's `GET` page issues nothing; it prepares through
    /// a CSRF-protected request, and a `GET` resume is [`Action::CreationResume`].
    CreationPrepare,
    /// Recovery ticket issuance of a state-changing request
    /// (`POST /creation-operations/recover`): its own CSRF evidence
    /// (NAA-TKT-D03).
    CreationRecover,
    /// A native create form resuming an earlier operation while it renders
    /// (a `GET` page with `resumeOperation`): as the outgoing page, no CSRF,
    /// and only an accepted operation's verification ticket.
    CreationResume,
    /// The standing of one of the owner's operations the Core completes
    /// (`crate::creations`): a read, so no CSRF.
    CreationStatus,
    /// A page of the owner's operations of one such type and scope: a read.
    CreationList,
    /// The closing of one of them: a state change.
    CreationClose,
    /// A page of the managed Backup listing (Settings `GET` pages): an
    /// application read, as the outgoing `GET`, so no CSRF.
    BackupList,
    /// One managed Backup, for the same pages: a read.
    BackupInspect,
    /// The catalogue reads (`crate::catalogue`), each bound to the read and
    /// the project or release it names: application reads, so no CSRF.
    CatalogueProjects,
    CatalogueAssets,
    CatalogueLibrary,
    CatalogueRelease,
    CataloguePicker,
    CatalogueTags,
    CatalogueOptions,
    CatalogueSettings,
    CatalogueProcessing,
    CatalogueBooks,
    CatalogueNotes,
    /// Everything of the Books an export takes. The page that asks for one is
    /// a form's; Web checks that form's CSRF evidence before it reads.
    CatalogueBookExport,
    CatalogueReleases,
    /// What the holder of a Social Preparation capability reads, and changes,
    /// of the one session it is for (`crate::helper`).
    HelperRead,
    HelperChange,
}

const ACTIONS: [(Action, &str); 35] = [
    (Action::JobSubmit, "job_submit"),
    (Action::JobCancel, "job_cancel"),
    (Action::JobProceed, "job_proceed"),
    (Action::JobQuery, "job_query"),
    (Action::JobStatus, "job_status"),
    (Action::ResultRead, "result_read"),
    (Action::ReportRead, "report_read"),
    (Action::ReportRelease, "report_release"),
    (Action::RecoveryView, "recovery_view"),
    (Action::RecoveryObligations, "recovery_obligations"),
    (Action::RecoveryResult, "recovery_result"),
    (Action::CreationIssue, "creation_issue"),
    (Action::CreationPrepare, "creation_prepare"),
    (Action::CreationRecover, "creation_recover"),
    (Action::CreationResume, "creation_resume"),
    (Action::CreationStatus, "creation_status"),
    (Action::CreationList, "creation_list"),
    (Action::CreationClose, "creation_close"),
    (Action::BackupList, "backup_list"),
    (Action::BackupInspect, "backup_inspect"),
    (Action::CatalogueProjects, "catalogue_projects"),
    (Action::CatalogueAssets, "catalogue_assets"),
    (Action::CatalogueLibrary, "catalogue_library"),
    (Action::CatalogueRelease, "catalogue_release"),
    (Action::CataloguePicker, "catalogue_picker"),
    (Action::CatalogueTags, "catalogue_tags"),
    (Action::CatalogueOptions, "catalogue_options"),
    (Action::CatalogueSettings, "catalogue_settings"),
    (Action::CatalogueProcessing, "catalogue_processing"),
    (Action::CatalogueBooks, "catalogue_books"),
    (Action::CatalogueNotes, "catalogue_notes"),
    (Action::CatalogueBookExport, "catalogue_book_export"),
    (Action::CatalogueReleases, "catalogue_releases"),
    (Action::HelperRead, "helper_read"),
    (Action::HelperChange, "helper_change"),
];

impl Action {
    /// The action of the request type `name`, if it is one.
    pub(crate) fn parse(name: &str) -> Option<Action> {
        ACTIONS.iter().find(|(_, known)| *known == name).map(|(action, _)| *action)
    }

    pub(crate) fn name(self) -> &'static str {
        ACTIONS.iter().find(|(action, _)| *action == self).map_or("", |(_, name)| name)
    }

    /// Every action is named, so that a new one has no purpose until it is
    /// given one.
    pub(crate) fn purpose(self) -> Purpose {
        match self {
            Action::JobSubmit
            | Action::JobCancel
            | Action::JobProceed
            | Action::ReportRelease
            | Action::CreationIssue
            | Action::CreationPrepare
            | Action::CreationRecover
            | Action::CreationClose => Purpose::Write,
            Action::HelperRead | Action::HelperChange => Purpose::Capability,
            Action::JobQuery
            | Action::JobStatus
            | Action::ResultRead
            | Action::ReportRead
            | Action::RecoveryView
            | Action::RecoveryObligations
            | Action::RecoveryResult
            | Action::CreationResume
            | Action::CreationStatus
            | Action::CreationList
            | Action::BackupList
            | Action::BackupInspect
            | Action::CatalogueProjects
            | Action::CatalogueAssets
            | Action::CatalogueLibrary
            | Action::CatalogueRelease
            | Action::CataloguePicker
            | Action::CatalogueTags
            | Action::CatalogueOptions
            | Action::CatalogueSettings
            | Action::CatalogueProcessing
            | Action::CatalogueBooks
            | Action::CatalogueNotes
            | Action::CatalogueBookExport
            | Action::CatalogueReleases => Purpose::Read,
        }
    }

    /// What it names of a creation ledger operation, if it acts for a creation
    /// owner: its authorization then carries the owner the authority derived
    /// for it.
    pub(crate) fn owned_creation(self) -> Option<OwnedCreation> {
        let named = |submitted, issuance, operation| Some(OwnedCreation { submitted, issuance, operation });
        match self {
            Action::CreationIssue | Action::CreationPrepare => named(true, true, false),
            Action::CreationRecover | Action::CreationResume | Action::CreationClose => named(true, false, true),
            Action::CreationStatus => named(false, false, true),
            Action::CreationList => named(false, false, false),
            _ => None,
        }
    }

    /// Whether it may be about the requester's own deleted Pages, so that its
    /// authorization carries their owner: a read of the Pages, and the page
    /// that authorizes a specification.
    pub(crate) fn concerns_deleted_pages(self) -> bool {
        matches!(self, Action::JobProceed | Action::CatalogueNotes)
    }

    /// Whether an authorization with `owner` is one for this action. A
    /// requester that can own no deletion has none of that kind.
    fn admits(self, owner: Option<Owner>) -> bool {
        match owner {
            Some(Owner::Creation(_)) => self.owned_creation().is_some(),
            Some(Owner::DeletedPages(_)) => self.concerns_deleted_pages(),
            Some(Owner::Capability(_)) => self.purpose() == Purpose::Capability,
            None => self.owned_creation().is_none() && self.purpose() != Purpose::Capability,
        }
    }
}

/// Whom a request acts for, as the authority derived it from the request's
/// own evidence; never taken from the request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Owner {
    /// Of keyed creations (NAA-TKT-D02, D03).
    Creation(IssuanceOwner),
    /// Of the Pages it deleted.
    DeletedPages(PageUndoOwnerKey),
    /// Of whatever the capability with this digest is for.
    Capability(CapabilityDigest),
}

/// The SHA-256 of a Social Preparation capability, as the application stores
/// it: a launch intent, or the bearer token one was redeemed for.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct CapabilityDigest([u8; 32]);

impl fmt::Debug for CapabilityDigest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("CapabilityDigest(..)")
    }
}

impl CapabilityDigest {
    /// Of a presented `capability`: 32 bytes in unpadded base64url. Nothing
    /// else is one.
    pub(crate) fn of(capability: &str) -> Option<CapabilityDigest> {
        let form = capability.len() == 43 && capability.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'));
        form.then(|| CapabilityDigest(Sha256::digest(capability.as_bytes()).into()))
    }

    /// Whether `stored`, a digest in lowercase hexadecimal, is this one;
    /// compared in constant time.
    pub(crate) fn is(&self, stored: &str) -> bool {
        let own = self.hex();
        own.len() == stored.len() && own.bytes().zip(stored.bytes()).fold(0u8, |acc, (a, b)| acc | (a ^ b)) == 0
    }

    pub(crate) fn hex(&self) -> String {
        self.0.iter().map(|byte| format!("{byte:02x}")).collect()
    }
}

/// What a request about its owner's creations names beside a type and scope.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct OwnedCreation {
    /// A submission number: it is accepted as a job.
    pub(crate) submitted: bool,
    /// Whether its issuance is ordinary or exclusive.
    pub(crate) issuance: bool,
    /// One operation.
    pub(crate) operation: bool,
}

/// What a protected request addresses, as both its authorization request
/// and the request itself name it: the binding compares the two.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Target<'a> {
    /// The action addresses nothing in particular (the recovery views).
    None,
    /// One job.
    Job(u64),
    /// New work: its submission number and the job it describes.
    Submission { submission: u64, kind: Option<&'a str>, project: Option<&'a str> },
    /// One retained result (and its report) of one job.
    Result { job: u64, session: u64 },
    /// One catalogue read: its name and the project or release it is about,
    /// as `crate::catalogue` writes them. What it filters by is no
    /// authority and is not bound.
    Catalogue { read: &'a str, subject: Option<&'a str> },
    /// One request for a creation owner ([`OwnedCreation`]): its submission
    /// number if it is accepted as a job, the registered type and target
    /// scope it names, whether it asks exclusive issuance and the operation
    /// it names, if any.
    Creation { submission: Option<u64>, operation_type: &'a str, scope: &'a str, exclusive: bool, operation: Option<&'a str> },
}

/// The action and target one authorization is for: fixed-size, compared in
/// constant time. Derived by the authority from what the authorization
/// request names, and by the acceptance from the actual request; neither is
/// a claim the other trusts.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct Binding {
    action: Action,
    target: [u8; 32],
}

impl fmt::Debug for Binding {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Binding").field("action", &self.action).finish_non_exhaustive()
    }
}

const BINDING_DOMAIN: &[u8] = b"creatorcrate.naa-wp5-c-c1.request-binding.1";

impl Binding {
    pub(crate) fn of(action: Action, target: &Target<'_>) -> Binding {
        let mut hash = Sha256::new();
        let mut field = |bytes: &[u8]| {
            hash.update((bytes.len() as u64).to_be_bytes());
            hash.update(bytes);
        };
        field(BINDING_DOMAIN);
        field(action.name().as_bytes());
        let text = |field: &mut dyn FnMut(&[u8]), text: Option<&str>| match text {
            None => field(b"-"),
            Some(text) => {
                field(b"+");
                field(text.as_bytes());
            }
        };
        match *target {
            Target::None => field(b"none"),
            Target::Job(job) => {
                field(b"job");
                field(&job.to_be_bytes());
            }
            Target::Submission { submission, kind, project } => {
                field(b"submission");
                field(&submission.to_be_bytes());
                text(&mut field, kind);
                text(&mut field, project);
            }
            Target::Result { job, session } => {
                field(b"result");
                field(&job.to_be_bytes());
                field(&session.to_be_bytes());
            }
            Target::Catalogue { read, subject } => {
                field(b"catalogue");
                field(read.as_bytes());
                text(&mut field, subject);
            }
            Target::Creation { submission, operation_type, scope, exclusive, operation } => {
                field(b"creation");
                match submission {
                    Some(submission) => field(&submission.to_be_bytes()),
                    None => field(b"-"),
                }
                field(operation_type.as_bytes());
                field(scope.as_bytes());
                field(if exclusive { b"exclusive".as_slice() } else { b"ordinary".as_slice() });
                text(&mut field, operation);
            }
        }
        Binding { action, target: hash.finalize().into() }
    }

    pub(crate) fn action(&self) -> Action {
        self.action
    }

    fn matches(&self, presented: &Binding) -> bool {
        let same = self.target.iter().zip(presented.target.iter()).fold(0u8, |acc, (a, b)| acc | (a ^ b)) == 0;
        same && self.action == presented.action
    }
}

/// Whose authority a request carries, as the authority established it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Principal {
    /// Authentication enabled: the operator, through a valid session.
    Operator,
    /// Authentication disabled: a browser visitor.
    Visitor,
    /// Whoever presents a capability, whether authentication is enabled or
    /// not.
    Helper,
}

impl Principal {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Principal::Operator => "operator",
            Principal::Visitor => "visitor",
            Principal::Helper => "helper",
        }
    }
}

/// Why admission was refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Refused {
    /// A transition (or an uncertain one) came between the resolution and
    /// the acceptance.
    Stale,
    /// The session's absolute expiry has passed.
    Expired,
    /// A state change without the request's verified CSRF evidence.
    Csrf,
    /// Resolved for another action or target than the request it is
    /// presented with, or a creation binding outside keyed-creation
    /// acceptance.
    Mismatch,
}

impl Refused {
    pub(crate) fn code(self) -> &'static str {
        match self {
            Refused::Stale => "authority_stale",
            Refused::Expired => "session_expired",
            Refused::Csrf => "csrf_invalid",
            Refused::Mismatch => "authority_mismatch",
        }
    }
}

/// One request's resolved authority: its revision, its principal, the
/// session's absolute expiry, whether its CSRF evidence was verified, the
/// action and target it is for and, for a keyed creation, what binds its
/// specification. Fixed-size; neither copied nor constructed outside the
/// authority.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Authorization {
    revision: u64,
    principal: Principal,
    expires_ms: Option<i64>,
    csrf: bool,
    binding: Binding,
    creation: Option<CreationBinding>,
    /// For an action that has one ([`Action::admits`]).
    owner: Option<Owner>,
}

impl Authorization {
    pub(super) fn new(
        revision: u64,
        principal: Principal,
        expires_ms: Option<i64>,
        csrf: bool,
        binding: Binding,
        creation: Option<CreationBinding>,
        owner: Option<Owner>,
    ) -> Authorization {
        Authorization { revision, principal, expires_ms, csrf, binding, creation, owner }
    }

    pub(crate) fn action(&self) -> Action {
        self.binding.action
    }

    pub(crate) fn principal(&self) -> Principal {
        self.principal
    }

    pub(crate) fn csrf(&self) -> bool {
        self.csrf
    }

    pub(crate) fn binds_creation(&self) -> bool {
        self.creation.is_some()
    }
}

/// An admitted request: the gate stays shared, so no revoking transition
/// commits, until this is dropped once the acceptance is complete.
#[derive(Debug)]
pub(crate) struct Admitting<'g> {
    _order: RwLockReadGuard<'g, Standing>,
    authorization: Authorization,
}

impl Admitting<'_> {
    pub(crate) fn principal(&self) -> Principal {
        self.authorization.principal
    }

    /// The keyed creation binding, taken by the one acceptance that uses it.
    pub(crate) fn take_creation(&mut self) -> Option<CreationBinding> {
        self.authorization.creation.take()
    }

    /// The owner, taken by the one acceptance it is for.
    pub(crate) fn take_owner(&mut self) -> Option<Owner> {
        self.authorization.owner.take()
    }
}

/// What a keyed creation's specification must carry exactly: the digest of
/// its claims (the ticket the authority verified for the owner it derived),
/// its fingerprint (derived by the authority from the intent) and its
/// intent ([`creation_digest`]).
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct CreationBinding([u8; 32]);

impl fmt::Debug for CreationBinding {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("CreationBinding(..)")
    }
}

impl CreationBinding {
    pub(crate) fn of(parts: &CreationParts<'_>) -> CreationBinding {
        CreationBinding(creation_digest(parts))
    }

    /// Whether `parts` are exactly what this binds, in constant time.
    pub(crate) fn binds(&self, parts: &CreationParts<'_>) -> bool {
        let candidate = creation_digest(parts);
        self.0.iter().zip(candidate.iter()).fold(0u8, |acc, (a, b)| acc | (a ^ b)) == 0
    }
}

/// The values a keyed creation's specification carries. Its intent is, for a
/// disabled category, the display name and the directory slug; for every other
/// type, its canonical encoding (`crate::changes::Intent::canonical`) in the
/// place of the display name, and no directory slug.
#[derive(Clone, Copy, Debug)]
pub(crate) struct CreationParts<'a> {
    pub(crate) owner_key: &'a str,
    pub(crate) operation_id: &'a str,
    pub(crate) generation: &'a str,
    pub(crate) operation_type: &'a str,
    pub(crate) target_scope: &'a str,
    pub(crate) admission_deadline: i64,
    /// `deliver` or `verify`.
    pub(crate) capability: &'a str,
    pub(crate) fingerprint_version: i64,
    pub(crate) fingerprint: &'a str,
    pub(crate) display_name: &'a str,
    pub(crate) directory_slug: &'a str,
}

const CREATION_DOMAIN: &[u8] = b"creatorcrate.naa-wp5-c.creation-binding.1";

/// SHA-256 over the domain and every part, each length-prefixed (64-bit
/// big-endian), so no two different part lists share an encoding.
fn creation_digest(parts: &CreationParts<'_>) -> [u8; 32] {
    let mut hash = Sha256::new();
    let mut field = |bytes: &[u8]| {
        hash.update((bytes.len() as u64).to_be_bytes());
        hash.update(bytes);
    };
    field(CREATION_DOMAIN);
    field(parts.owner_key.as_bytes());
    field(parts.operation_id.as_bytes());
    field(parts.generation.as_bytes());
    field(parts.operation_type.as_bytes());
    field(parts.target_scope.as_bytes());
    field(&parts.admission_deadline.to_be_bytes());
    field(parts.capability.as_bytes());
    field(&parts.fingerprint_version.to_be_bytes());
    field(parts.fingerprint.as_bytes());
    field(parts.display_name.as_bytes());
    field(parts.directory_slug.as_bytes());
    hash.finalize().into()
}

#[cfg(test)]
mod tests;
