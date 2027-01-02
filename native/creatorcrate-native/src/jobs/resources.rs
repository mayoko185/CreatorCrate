//! Shared resource accounting of the job engine: bounded capacities of the
//! resource classes the engine and its domains reserve, and the owned
//! reservations that hold them.
//!
//! A [`Reservation`] is acquired atomically for every resource it names, or
//! not at all ([`Ledger::reserve`]): nothing partial is ever held, so a
//! caller that cannot have everything it needs waits holding nothing. A
//! reservation is an owned value: moving it transfers what it holds without
//! charging anything again, [`Reservation::split`] transfers part of it and
//! [`Reservation::merge`] joins two, and whatever it still holds is released
//! once, explicitly ([`Reservation::release`]) or when it is dropped, so a
//! failed, panicking or stopped holder never leaves capacity behind.
//!
//! Each resource may keep a **protected** share of its capacity for work
//! that completes what is already under way, such as recording the outcome of
//! an issued effect or settling an operation already owned
//! ([`Class::Protected`]): ordinary reservations never use that share, so
//! new work can never consume the capacity existing work needs to finish.
//! Protected reservations may use the whole capacity.
//!
//! The ledger counts what is reserved; it does not by itself establish that
//! every allocation a holder later makes fits, so a holder that must not
//! fail after an effect reserves storage it can preallocate or bounds
//! structurally. The capacities are provisional implementation values
//! ([`Capacities::provisional`]), not approved limits: they are measurement
//! inputs.

use std::fmt;
use std::sync::{Arc, Mutex, PoisonError};

/// The resource classes the ledger bounds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Resource {
    /// Started continuations: one unit per running continuation job, from
    /// its first step until it settles, whether it executes or waits.
    Continuations,
    /// Database write requests outstanding with the session's write owner,
    /// one unit each; the owner's pending storage is preallocated to this
    /// capacity.
    DatabaseRequests,
    /// Outcomes of physical effects reserved before issue: one unit per
    /// possible affected member and the bytes of what is recorded for it.
    Outcomes,
    /// Requests of the session's read service (`crate::reads`), one unit and
    /// the bytes of its largest result each, from their acceptance until
    /// their result is released or expires.
    Reads,
    /// Specifications retained by gated continuation jobs: one unit and the
    /// bytes each holds, from the job's selection on, as storage
    /// for the specification its client delivers at its gate, through its
    /// decoding into the validated representation its continuation keeps
    /// across every wait, until that representation is released.
    Specifications,
    /// Codec runs: one unit per codec process executing, held from just
    /// before it starts until it has been reaped. The one aggregate codec
    /// capacity: synchronous bodies (`crate::jobs::Execution::codec_grant`)
    /// and continuations (`crate::jobs::Wait::Reserve`) draw from it alike.
    Codecs,
    /// Bytes of the shared execution structure a generated operation keeps
    /// across its publication, registration and cleanup (D2-RES01): never
    /// specification storage, so an operation holding its validated
    /// specification never waits for more of the resource it holds. Live
    /// operations reserve the ordinary share with their settlement capacity;
    /// the protected share is kept for recovered settlement entries
    /// ([`Class::Entry`]), so ordinary work never exhausts it.
    Structures,
    /// Bytes of completed native reports (EA-15, `crate::reports`): every
    /// retained report's payload, original facts, metadata and index share,
    /// reserved with an operation's settlement capacity before its physical
    /// authorization and carried by the report until its last owner drops.
    /// Byte-based only: no count limit and no protected share, so a report
    /// never waits for capacity after an effect, and eviction of completed,
    /// acknowledged, unpinned reports is what makes room for later ones.
    Reports,
    /// Accepted authentication operations (NAA-WP3-C1-D05): one unit each
    /// and the bytes they hold in the parent from acceptance until terminal
    /// settlement: retained credential inputs at their actual capacity, the
    /// authority snapshot (sized before it is read), the computation request
    /// and response buffers and prepared results. No approved capacity: it
    /// is zero outside fixtures, so no operation is admitted.
    Authentication,
    /// Credential computation children (NAA-WP3-C1-D05): one unit per child
    /// process from before it is created until it is reaped, and the bytes
    /// of its complete computation need (KDF working set, conversion,
    /// output, request and copies) plus the authority's per-child process
    /// allowance. No approved capacity: zero outside fixtures.
    CredentialComputations,
    /// Protected authentication settlement (NAA-WP3-C1-D05): one unit and
    /// the bytes of an accepted operation's mutation facts (pre- and
    /// post-state, issued row, retained token), reserved at acceptance and
    /// carried through completion, uncertainty and reconciliation until
    /// terminal settlement, so settling accepted work never needs fresh
    /// admission. No approved capacity: zero outside fixtures.
    AuthenticationSettlement,
    /// Expensive staged Backup validations (L4-WP3-D03): one unit per
    /// creation, preparation of a Restore or explicit verification whose
    /// integrity check may run, held from just before that check until it has
    /// ended. A codec run takes one likewise, beside its codec unit
    /// (`crate::jobs::codec_unit`). Its capacity derives from
    /// the configured execution slots (`crate::jobs::staged_validations`),
    /// so validations and codec runs never take every slot; it reserves no slot,
    /// and other work may still use all of them.
    StagedValidations,
}

const RESOURCES: usize = 12;

impl Resource {
    pub const ALL: [Resource; RESOURCES] = [
        Resource::Continuations,
        Resource::DatabaseRequests,
        Resource::Outcomes,
        Resource::Reads,
        Resource::Specifications,
        Resource::Codecs,
        Resource::Structures,
        Resource::Reports,
        Resource::Authentication,
        Resource::CredentialComputations,
        Resource::AuthenticationSettlement,
        Resource::StagedValidations,
    ];

    pub(crate) fn index(self) -> usize {
        match self {
            Resource::Continuations => 0,
            Resource::DatabaseRequests => 1,
            Resource::Outcomes => 2,
            Resource::Reads => 3,
            Resource::Specifications => 4,
            Resource::Codecs => 5,
            Resource::Structures => 6,
            Resource::Reports => 7,
            Resource::Authentication => 8,
            Resource::CredentialComputations => 9,
            Resource::AuthenticationSettlement => 10,
            Resource::StagedValidations => 11,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Resource::Continuations => "continuations",
            Resource::DatabaseRequests => "database_requests",
            Resource::Outcomes => "outcomes",
            Resource::Reads => "reads",
            Resource::Specifications => "specifications",
            Resource::Codecs => "codecs",
            Resource::Structures => "structures",
            Resource::Reports => "reports",
            Resource::Authentication => "authentication",
            Resource::CredentialComputations => "credential_computations",
            Resource::AuthenticationSettlement => "authentication_settlement",
            Resource::StagedValidations => "staged_validations",
        }
    }
}

/// The approved report capacity (EA-15): 256 MiB of [`Resource::Reports`],
/// byte-based, with no count limit and no protected share.
pub const REPORT_BYTES: u64 = 268_435_456;

/// Read requests the session's read service holds at once. A provisional
/// implementation value (RS-01).
pub const READS: usize = 8;
/// The most bytes of a complete version-3 `read` reply besides its
/// serialized `result`: `{"type":"read","id":<id>,"read_id":<id>,
/// "state":"completed","result":}` with both identifiers at their
/// 16-digit maximum is 94 bytes; the rest is a margin. Verified against the
/// actual encoding in `protocol`'s tests.
pub const READ_ENVELOPE_BYTES: u64 = 128;
/// The bytes one serialized result may hold: what a protocol frame leaves
/// once the reply's envelope is around it (WP3A-R1 F3), so every result the
/// service accepts can be delivered.
pub const READ_RESULT_BYTES: u64 = 64 * 1024 - READ_ENVELOPE_BYTES;
/// Of [`READS`], the reads that may at once hold a complete result larger
/// than one reply (`crate::reads::snapshot`): half, so reads answered in one
/// reply, Backup reads among them, always keep the other half.
pub const PAGED_READS: usize = 4;
/// The most bytes one paged read's retained result holds.
pub const SNAPSHOT_BYTES: u64 = 32 * 1024 * 1024;
/// The room beyond [`SNAPSHOT_BYTES`] in the same allocation, for the record
/// being written.
pub const SNAPSHOT_WORKSPACE_BYTES: u64 = 64 * 1024;
/// What one paged read reserves before it is accepted: its complete storage
/// with the allocation's own overhead.
pub const PAGED_READ_BYTES: u64 =
    SNAPSHOT_BYTES + SNAPSHOT_WORKSPACE_BYTES + crate::specification::ALLOCATION_OVERHEAD;
/// The read service's fixed table of retained paged results, with the
/// reservation that holds it for the service's lifetime
/// (`crate::reads` checks its layout).
pub const SNAPSHOT_TABLE_BYTES: u64 = 432;
/// The managed Backup authority's fixed observations of its Backups' validity,
/// which Backup reads answer from: their one allocation with its overhead and
/// what holds it (`crate::backup` checks the layout).
pub const BACKUP_CACHE_BYTES: u64 = 174_376;
/// The bytes of [`Resource::Reads`].
pub const READS_BYTES: u64 = PAGED_READS as u64 * PAGED_READ_BYTES
    + (READS - PAGED_READS) as u64 * READ_RESULT_BYTES
    + SNAPSHOT_TABLE_BYTES
    + BACKUP_CACHE_BYTES;
const _: () = assert!(PAGED_READ_BYTES == 33_620_000);
const _: () = assert!(READS_BYTES == 134_916_440);
/// The ordinary share of [`Resource::Specifications`], in maximal
/// specification sizes: the complete specification claims of gated
/// continuations (`crate::jobs::Continuation::specification_claim`),
/// which hold their incoming, decoding and validated storage. A provisional
/// implementation value (RS-01). An Archive's claim for a maximal
/// specification (`crate::specification::archive_claim`) is about six of
/// them, so one such claim fits beside those of all gates that can be open
/// (`crate::jobs::GATE_SPECIFICATION_BYTES`).
pub const RETAINED_SPECIFICATIONS: u64 = 8;
/// The protected share of [`Resource::Specifications`], in maximal
/// specification sizes. A provisional implementation value (RS-01). It covers
/// the buffers of specifications larger than their jobs were selected with,
/// while their clients deliver them, so that receiving one keeps nothing from
/// other work; decoding is part of the job's claim in the ordinary share and
/// never waits for protected headroom.
pub const DECODING_SPECIFICATIONS: u64 = 64;

/// An amount of one resource: a number of units and the bytes they hold.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Need {
    pub count: usize,
    pub bytes: u64,
}

impl Need {
    pub const fn count(count: usize) -> Need {
        Need { count, bytes: 0 }
    }

    pub const fn new(count: usize, bytes: u64) -> Need {
        Need { count, bytes }
    }

    pub(crate) fn is_zero(self) -> bool {
        self.count == 0 && self.bytes == 0
    }

    fn fits(self, within: Need) -> bool {
        self.count <= within.count && self.bytes <= within.bytes
    }

    pub(crate) fn plus(self, other: Need) -> Need {
        Need {
            count: self.count.saturating_add(other.count),
            bytes: self.bytes.saturating_add(other.bytes),
        }
    }

    fn minus(self, other: Need) -> Need {
        Need {
            count: self.count.saturating_sub(other.count),
            bytes: self.bytes.saturating_sub(other.bytes),
        }
    }
}

/// The capacity of one resource and the share of it kept for
/// [`Class::Protected`] reservations.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Capacity {
    pub total: Need,
    pub protected: Need,
}

impl Capacity {
    pub const fn counted(total: usize, protected: usize) -> Capacity {
        Capacity {
            total: Need::count(total),
            protected: Need::count(protected),
        }
    }
}

/// The capacity of every resource class.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Capacities([Capacity; RESOURCES]);

impl Capacities {
    /// The capacities given; a resource not named has none.
    pub fn new(capacities: impl IntoIterator<Item = (Resource, Capacity)>) -> Capacities {
        let mut all = [Capacity::counted(0, 0); RESOURCES];
        for (resource, capacity) in capacities {
            all[resource.index()] = Capacity {
                total: capacity.total,
                // A protected share larger than the capacity protects the
                // whole capacity, nothing more.
                protected: Need {
                    count: capacity.protected.count.min(capacity.total.count),
                    bytes: capacity.protected.bytes.min(capacity.total.bytes),
                },
            };
        }
        Capacities(all)
    }

    /// Provisional implementation values for an engine admitting at most
    /// `waiting_jobs` queued jobs whose operations record at most
    /// `operation_items` items each (the most affected paths a job may
    /// declare times the most items one path records), each member outcome
    /// reserved as `member_bytes`, with `codec_slots` codec runs at once and
    /// specifications of at most `specification_bytes`. Not approved limits:
    /// measurement inputs (RS-01).
    /// - Continuations: twice the waiting jobs, so as many started
    ///   continuations as could ever have been queued, and as many again; a
    ///   quarter of them protected, for obligations already accepted that
    ///   enter as jobs of their own (`Execution::enter_protected`), so new
    ///   admission never takes the units existing settlement needs. The
    ///   ordinary share still holds more than every job that can be queued.
    ///   The protected share is reserved for settlement, not a limit on it:
    ///   a protected reservation also takes free ordinary units. Entries of
    ///   recovered obligations are bounded by it ([`Class::Entry`]): they
    ///   reserve only what the protected share has free, so they never take
    ///   what ordinary work may use.
    /// - Database requests: one per started continuation (a continuation has
    ///   at most one request outstanding), a quarter of them protected, as
    ///   many as the protected continuations.
    /// - Outcomes: two maximal operations' members, one maximal operation of
    ///   them protected, so the ordinary share holds the whole settlement of
    ///   one maximal operation.
    /// - Reads: [`READS`] requests with one maximal result each, and the two
    ///   fixed tables they are answered from ([`SNAPSHOT_TABLE_BYTES`],
    ///   [`BACKUP_CACHE_BYTES`]), which their owners hold for the session.
    /// - Specifications: one per started continuation;
    ///   [`RETAINED_SPECIFICATIONS`] maximal specifications in the ordinary
    ///   share, which gated jobs' complete claims draw from, and
    ///   [`DECODING_SPECIFICATIONS`] maximal specifications protected, for the
    ///   buffers of large ones still being delivered.
    /// - Codecs: the configured codec slots, none protected.
    /// - Structures: none here; the engine sizes it from the generated
    ///   chain's representation (`crate::jobs::capacities`).
    /// - Reports: [`REPORT_BYTES`], approved (EA-15), not provisional; no
    ///   count and no protected share.
    /// - Staged validations: none here; the engine derives them from its
    ///   execution slots (`crate::jobs::capacities`).
    /// - Authentication, credential computations and authentication
    ///   settlement: none. No numerical allocation is approved
    ///   (NAA-WP3-C1-R04), so nothing is admitted to them outside fixtures.
    pub fn provisional(
        waiting_jobs: usize,
        operation_items: usize,
        member_bytes: u64,
        codec_slots: usize,
        specification_bytes: usize,
    ) -> Capacities {
        let continuations = waiting_jobs.max(1).saturating_mul(2);
        let members = operation_items.max(1);
        let specification = specification_bytes as u64;
        let decoding = specification.saturating_mul(DECODING_SPECIFICATIONS);
        Capacities::new([
            (Resource::Continuations, Capacity::counted(continuations, continuations / 4)),
            (
                Resource::DatabaseRequests,
                Capacity::counted(continuations, continuations / 4),
            ),
            (
                Resource::Outcomes,
                Capacity {
                    total: Need::new(
                        members.saturating_mul(2),
                        (members as u64).saturating_mul(2 * member_bytes),
                    ),
                    protected: Need::new(members, (members as u64).saturating_mul(member_bytes)),
                },
            ),
            (
                Resource::Reads,
                Capacity {
                    total: Need::new(READS, READS_BYTES),
                    protected: Need::default(),
                },
            ),
            (
                Resource::Specifications,
                Capacity {
                    total: Need::new(
                        continuations,
                        specification
                            .saturating_mul(RETAINED_SPECIFICATIONS)
                            .saturating_add(decoding),
                    ),
                    protected: Need::new(0, decoding),
                },
            ),
            (Resource::Codecs, Capacity::counted(codec_slots, 0)),
            (
                Resource::Reports,
                Capacity {
                    total: Need::new(0, REPORT_BYTES),
                    protected: Need::default(),
                },
            ),
        ])
    }

    pub fn get(&self, resource: Resource) -> Capacity {
        self.0[resource.index()]
    }

    /// These capacities with `resource`'s replaced by `capacity`.
    pub fn with(self, resource: Resource, capacity: Capacity) -> Capacities {
        let mut all = self.0;
        all[resource.index()] = Capacities::new([(resource, capacity)]).0[resource.index()];
        Capacities(all)
    }
}

/// Who a reservation serves.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Class {
    /// New or not yet issued work: never uses a protected share.
    Ordinary,
    /// Completion of work already under way: may use the whole capacity.
    Protected,
    /// The entry of a recovered obligation as a protected job of its own
    /// (REC-01): served only from what the protected share of each resource
    /// it names has free, counting every protected reservation, so it never
    /// takes capacity ordinary work may use. What it reserves is protected
    /// capacity ([`Reservation::class`] is [`Class::Protected`]) for the
    /// work it enters.
    Entry,
}

/// Why a reservation was not made. Nothing was reserved.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Exhausted {
    /// The first resource that could not be reserved.
    pub resource: Resource,
    /// Whether the need exceeds what the class could ever be given, so that
    /// waiting would never satisfy it.
    pub never: bool,
}

impl fmt::Display for Exhausted {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.never {
            write!(f, "the need exceeds the {} capacity", self.resource.name())
        } else {
            write!(f, "the {} capacity is in use", self.resource.name())
        }
    }
}

/// What part of one resource is reserved, by class.
#[derive(Clone, Copy, Debug, Default)]
struct Account {
    ordinary: Need,
    protected: Need,
}

/// The bounded capacities and what is reserved of them.
pub struct Ledger {
    capacities: Capacities,
    accounts: Mutex<[Account; RESOURCES]>,
    /// Called, with no ledger lock held, after a release, so a holder of
    /// waiting work can look at it again.
    released: Box<dyn Fn() + Send + Sync>,
}

impl fmt::Debug for Ledger {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Ledger").field("capacities", &self.capacities).finish()
    }
}

impl Ledger {
    pub fn new(capacities: Capacities, released: impl Fn() + Send + Sync + 'static) -> Ledger {
        Ledger {
            capacities,
            accounts: Mutex::new([Account::default(); RESOURCES]),
            released: Box::new(released),
        }
    }

    // A panic while the lock is held cannot leave an account half-changed:
    // every change is computed before it is stored.
    fn accounts(&self) -> std::sync::MutexGuard<'_, [Account; RESOURCES]> {
        self.accounts.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn capacities(&self) -> Capacities {
        self.capacities
    }

    /// What is reserved of `resource` now, every class together.
    pub fn in_use(&self, resource: Resource) -> Need {
        let account = self.accounts()[resource.index()];
        account.ordinary.plus(account.protected)
    }

    /// Reserves every need of `needs` for `class` at once, or nothing. A
    /// resource named twice is reserved for the sum of its needs.
    pub fn reserve(
        self: &Arc<Ledger>,
        class: Class,
        needs: &[(Resource, Need)],
    ) -> Result<Reservation, Exhausted> {
        self.reserve_leaving(class, needs).map(|(reservation, _)| reservation)
    }

    /// Reserves as [`Ledger::reserve`] does and returns, with the
    /// reservation, what `class` could still reserve of each resource once it
    /// is made, read under the same lock as the debit: a decision about what
    /// the reservation took is made against exactly the state it left.
    pub(crate) fn reserve_leaving(
        self: &Arc<Ledger>,
        class: Class,
        needs: &[(Resource, Need)],
    ) -> Result<(Reservation, [Need; RESOURCES]), Exhausted> {
        let wanted = wanted(needs);
        let mut accounts = self.accounts();
        self.fits(&accounts, class, &wanted)?;
        let held = match class {
            Class::Ordinary => Class::Ordinary,
            Class::Protected | Class::Entry => Class::Protected,
        };
        for resource in Resource::ALL {
            let account = &mut accounts[resource.index()];
            let want = wanted[resource.index()];
            match held {
                Class::Ordinary => account.ordinary = account.ordinary.plus(want),
                Class::Protected | Class::Entry => account.protected = account.protected.plus(want),
            }
        }
        let left = self.left(&accounts, class);
        drop(accounts);
        Ok((
            Reservation {
                ledger: Some(Arc::clone(self)),
                class: held,
                held: wanted,
            },
            left,
        ))
    }

    /// Reserves as [`Ledger::reserve`] does, only if `class` could still
    /// reserve every need of `keep` beside the reservation once it is made,
    /// count and bytes each: decided and debited under one lock, so work that
    /// must leave capacity to other work of its class never takes it even
    /// momentarily. Refused as in use when `keep` would not stay free, and as
    /// never satisfiable when the class limit could not hold both at once.
    #[cfg_attr(not(test), expect(dead_code, reason = "dormant until an authorized composition starts authentication"))]
    pub(crate) fn reserve_keeping(
        self: &Arc<Ledger>,
        class: Class,
        needs: &[(Resource, Need)],
        keep: &[(Resource, Need)],
    ) -> Result<Reservation, Exhausted> {
        self.reserve_beside(class, needs, keep, &[])
    }

    /// Reserves as [`Ledger::reserve_keeping`] does, judging whether waiting
    /// could ever satisfy it against the complete simultaneous demand rather
    /// than the increment alone: `beside` is what its holder already holds of
    /// `class` and keeps for as long as this reservation lives (its standing
    /// ownership, the operation's own earlier reservation). Refused as never
    /// satisfiable when `beside`, the reservation and `keep` together exceed
    /// the class limit, so an increment that fits on its own is never
    /// reported as temporary contention when it can never fit beside what it
    /// must coexist with; refused as in use only when what makes it fail is
    /// occupancy that can be released. `beside` must already be reserved:
    /// it only classifies, it is not charged again.
    pub(crate) fn reserve_beside(
        self: &Arc<Ledger>,
        class: Class,
        needs: &[(Resource, Need)],
        keep: &[(Resource, Need)],
        beside: &[(Resource, Need)],
    ) -> Result<Reservation, Exhausted> {
        let wanted = wanted(needs);
        let kept = self::wanted(keep);
        let coexisting = self::wanted(beside);
        let mut accounts = self.accounts();
        for resource in Resource::ALL {
            let index = resource.index();
            if wanted[index].is_zero() && kept[index].is_zero() {
                continue;
            }
            let (limit, _) = limit(class, self.capacities.get(resource), accounts[index]);
            // Need::plus saturates, so a demand too large to count is never
            // satisfiable as well.
            if !coexisting[index].plus(wanted[index]).plus(kept[index]).fits(limit) {
                return Err(Exhausted { resource, never: true });
            }
        }
        self.fits(&accounts, class, &wanted)?;
        let held = match class {
            Class::Ordinary => Class::Ordinary,
            Class::Protected | Class::Entry => Class::Protected,
        };
        let mut trial = *accounts;
        for resource in Resource::ALL {
            let account = &mut trial[resource.index()];
            let want = wanted[resource.index()];
            match held {
                Class::Ordinary => account.ordinary = account.ordinary.plus(want),
                Class::Protected | Class::Entry => account.protected = account.protected.plus(want),
            }
        }
        let left = self.left(&trial, class);
        if let Some(resource) = Resource::ALL.into_iter().find(|r| !kept[r.index()].fits(left[r.index()])) {
            return Err(Exhausted { resource, never: false });
        }
        *accounts = trial;
        drop(accounts);
        Ok(Reservation { ledger: Some(Arc::clone(self)), class: held, held: wanted })
    }

    /// Whether every need of `needs` could ever be reserved for `class`
    /// beside `beside`, which its holder already holds of `class` and keeps
    /// while it waits: refused as never satisfiable exactly where
    /// [`Ledger::reserve_beside`] (with nothing to keep) would refuse so,
    /// reserving and locking nothing. A holder that waits for an increment
    /// judges it this way first, because a wait is judged by its increment
    /// alone and would otherwise last for capacity only its own holding
    /// keeps from it. `beside` only classifies; it is not charged.
    #[cfg_attr(not(any(test, target_os = "linux")), expect(dead_code, reason = "only the Linux Restore waits beside its holding"))]
    pub(crate) fn satisfiable_beside(
        &self,
        class: Class,
        needs: &[(Resource, Need)],
        beside: &[(Resource, Need)],
    ) -> Result<(), Exhausted> {
        let wanted = wanted(needs);
        let coexisting = self::wanted(beside);
        for resource in Resource::ALL {
            let index = resource.index();
            if wanted[index].is_zero() {
                continue;
            }
            // A class limit never depends on what is reserved.
            let (limit, _) = limit(class, self.capacities.get(resource), Account::default());
            // Need::plus saturates, so a sum too large to count never fits.
            if !coexisting[index].plus(wanted[index]).fits(limit) {
                return Err(Exhausted { resource, never: true });
            }
        }
        Ok(())
    }

    /// Whether every need of `needs` could be reserved for `class` now,
    /// reserving nothing: as [`Ledger::reserve`] would answer at this
    /// moment.
    pub fn check(&self, class: Class, needs: &[(Resource, Need)]) -> Result<(), Exhausted> {
        let accounts = self.accounts();
        self.fits(&accounts, class, &wanted(needs))
    }

    fn fits(
        &self,
        accounts: &[Account; RESOURCES],
        class: Class,
        wanted: &[Need; RESOURCES],
    ) -> Result<(), Exhausted> {
        for resource in Resource::ALL {
            let want = wanted[resource.index()];
            if want.is_zero() {
                continue;
            }
            let capacity = self.capacities.get(resource);
            let account = accounts[resource.index()];
            let used = account.ordinary.plus(account.protected);
            let (limit, already) = limit(class, capacity, account);
            if !want.fits(limit) {
                return Err(Exhausted {
                    resource,
                    never: true,
                });
            }
            if !already.plus(want).fits(limit) || !used.plus(want).fits(capacity.total) {
                return Err(Exhausted {
                    resource,
                    never: false,
                });
            }
        }
        Ok(())
    }

    /// What `class` could still reserve of each resource beside what
    /// `accounts` hold: within its class limit and what is free, each count
    /// and byte quantity on its own.
    fn left(&self, accounts: &[Account; RESOURCES], class: Class) -> [Need; RESOURCES] {
        let mut left = [Need::default(); RESOURCES];
        for resource in Resource::ALL {
            let capacity = self.capacities.get(resource);
            let account = accounts[resource.index()];
            let used = account.ordinary.plus(account.protected);
            let (limit, already) = limit(class, capacity, account);
            let within = limit.minus(already);
            let free = capacity.total.minus(used);
            left[resource.index()] = Need::new(within.count.min(free.count), within.bytes.min(free.bytes));
        }
        left
    }

    fn give_back(&self, class: Class, held: &[Need; RESOURCES]) {
        if held.iter().all(|need| need.is_zero()) {
            return;
        }
        {
            let mut accounts = self.accounts();
            for resource in Resource::ALL {
                let account = &mut accounts[resource.index()];
                let need = held[resource.index()];
                match class {
                    Class::Ordinary => account.ordinary = account.ordinary.minus(need),
                    Class::Protected | Class::Entry => account.protected = account.protected.minus(need),
                }
            }
        }
        (self.released)();
    }
}

/// The limit of `class` on one resource and what of it `account` already
/// counts against that limit; a reservation must also fit what is free.
fn limit(class: Class, capacity: Capacity, account: Account) -> (Need, Need) {
    match class {
        Class::Protected => (capacity.total, account.ordinary.plus(account.protected)),
        // Ordinary work may use only what is not protected, and never more
        // than is free.
        Class::Ordinary => (capacity.total.minus(capacity.protected), account.ordinary),
        // An entry only what the protected share has free beside every
        // protected reservation, and never more than is free.
        Class::Entry => (capacity.protected, account.protected),
    }
}

/// The total of each resource `needs` names; a resource named twice counts
/// for the sum of its needs.
pub(crate) fn wanted(needs: &[(Resource, Need)]) -> [Need; RESOURCES] {
    let mut wanted = [Need::default(); RESOURCES];
    for (resource, need) in needs {
        wanted[resource.index()] = wanted[resource.index()].plus(*need);
    }
    wanted
}

/// Capacity reserved in one [`Ledger`] for one [`Class`], held until it is
/// released or dropped.
pub struct Reservation {
    /// `None` only for an empty reservation, which holds nothing.
    ledger: Option<Arc<Ledger>>,
    class: Class,
    held: [Need; RESOURCES],
}

impl fmt::Debug for Reservation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Reservation")
            .field("class", &self.class)
            .field("held", &self.held)
            .finish()
    }
}

/// Why part of a reservation could not be split off. Nothing changed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Insufficient {
    pub resource: Resource,
}

impl Reservation {
    /// Whether this reservation holds capacity of `ledger`; an empty one
    /// holds none of any.
    pub fn is_of(&self, ledger: &Arc<Ledger>) -> bool {
        self.ledger
            .as_ref()
            .is_some_and(|mine| Arc::ptr_eq(mine, ledger))
    }

    /// What this reservation holds of `resource`.
    pub fn holds(&self, resource: Resource) -> Need {
        self.held[resource.index()]
    }

    /// Transfers `need` of `resource` to a new reservation of the same
    /// ledger and class, charging nothing again.
    pub fn split(&mut self, resource: Resource, need: Need) -> Result<Reservation, Insufficient> {
        let held = self.held[resource.index()];
        if !need.fits(held) {
            return Err(Insufficient { resource });
        }
        self.held[resource.index()] = held.minus(need);
        let mut part = [Need::default(); RESOURCES];
        part[resource.index()] = need;
        Ok(Reservation {
            ledger: self.ledger.clone(),
            class: self.class,
            held: part,
        })
    }
}

impl Reservation {
    /// A reservation that holds nothing.
    pub fn empty(class: Class) -> Reservation {
        Reservation {
            ledger: None,
            class,
            held: [Need::default(); RESOURCES],
        }
    }

    pub fn class(&self) -> Class {
        self.class
    }

    /// Takes over everything `other` holds, charging nothing again. Refused,
    /// returning `other` unchanged, if it belongs to another ledger or class.
    pub fn merge(&mut self, mut other: Reservation) -> Result<(), Reservation> {
        if other.held.iter().all(|need| need.is_zero()) {
            return Ok(());
        }
        let same_ledger = match (&self.ledger, &other.ledger) {
            (Some(mine), Some(theirs)) => Arc::ptr_eq(mine, theirs),
            (None, Some(_)) => true,
            _ => false,
        };
        if !same_ledger || self.class != other.class {
            return Err(other);
        }
        if self.ledger.is_none() {
            self.ledger = other.ledger.clone();
        }
        for resource in Resource::ALL {
            let index = resource.index();
            self.held[index] = self.held[index].plus(std::mem::take(&mut other.held[index]));
        }
        Ok(())
    }

    /// Releases everything held now; equivalent to dropping it.
    #[cfg_attr(not(test), expect(dead_code, reason = "activated callers release a reservation by dropping it"))]
    pub fn release(self) {}
}

impl Drop for Reservation {
    fn drop(&mut self) {
        if let Some(ledger) = self.ledger.take() {
            let held = std::mem::take(&mut self.held);
            ledger.give_back(self.class, &held);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn ledger(capacities: Capacities) -> (Arc<Ledger>, Arc<AtomicUsize>) {
        let releases = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&releases);
        let ledger = Ledger::new(capacities, move || {
            counted.fetch_add(1, Ordering::SeqCst);
        });
        (Arc::new(ledger), releases)
    }

    fn capacities(outcomes: Capacity) -> Capacities {
        Capacities::new([
            (Resource::Continuations, Capacity::counted(4, 1)),
            (Resource::DatabaseRequests, Capacity::counted(4, 2)),
            (Resource::Outcomes, outcomes),
            (Resource::Reads, Capacity::counted(0, 0)),
            (Resource::Specifications, Capacity::counted(0, 0)),
            (Resource::Codecs, Capacity::counted(0, 0)),
        ])
    }

    fn outcomes(count: usize, bytes: u64, protected: Need) -> Capacity {
        Capacity {
            total: Need::new(count, bytes),
            protected,
        }
    }

    #[test]
    fn counts_and_bytes_are_both_bounded() {
        let (ledger, _) = ledger(capacities(outcomes(10, 1000, Need::default())));
        let a = ledger
            .reserve(Class::Ordinary, &[(Resource::Outcomes, Need::new(4, 600))])
            .unwrap();
        // The count fits, the bytes do not.
        assert_eq!(
            ledger
                .reserve(Class::Ordinary, &[(Resource::Outcomes, Need::new(1, 401))])
                .unwrap_err(),
            Exhausted {
                resource: Resource::Outcomes,
                never: false
            }
        );
        // The bytes fit, the count does not.
        assert_eq!(
            ledger
                .reserve(Class::Ordinary, &[(Resource::Outcomes, Need::new(7, 1))])
                .unwrap_err()
                .resource,
            Resource::Outcomes
        );
        let b = ledger
            .reserve(Class::Ordinary, &[(Resource::Outcomes, Need::new(6, 400))])
            .unwrap();
        assert_eq!(ledger.in_use(Resource::Outcomes), Need::new(10, 1000));
        drop((a, b));
        assert_eq!(ledger.in_use(Resource::Outcomes), Need::default());
        // A need no capacity could ever hold says so.
        assert!(
            ledger
                .reserve(Class::Protected, &[(Resource::Outcomes, Need::new(11, 0))])
                .unwrap_err()
                .never
        );
    }

    #[test]
    fn a_reservation_keeping_capacity_free_leaves_it_to_other_work() {
        let (ledger, _) = ledger(capacities(outcomes(10, 1000, Need::default())));
        let keep = [(Resource::Outcomes, Need::new(2, 200))];
        let held = ledger
            .reserve_keeping(Class::Ordinary, &[(Resource::Outcomes, Need::new(7, 100))], &keep)
            .unwrap();
        // A count that would leave fewer than two free, or bytes that would
        // leave fewer than 200, is refused as in use; nothing is taken.
        for need in [Need::new(2, 1), Need::new(1, 701)] {
            assert_eq!(
                ledger.reserve_keeping(Class::Ordinary, &[(Resource::Outcomes, need)], &keep).unwrap_err(),
                Exhausted { resource: Resource::Outcomes, never: false }
            );
        }
        assert_eq!(ledger.in_use(Resource::Outcomes), Need::new(7, 100));
        // Work that keeps nothing still takes what was kept.
        let other = ledger.reserve(Class::Ordinary, &[(Resource::Outcomes, Need::new(3, 900))]).unwrap();
        // A need that could never fit beside what is kept is refused as such.
        drop((held, other));
        assert_eq!(
            ledger.reserve_keeping(Class::Ordinary, &[(Resource::Outcomes, Need::new(9, 1))], &keep).unwrap_err(),
            Exhausted { resource: Resource::Outcomes, never: true }
        );
        assert_eq!(ledger.in_use(Resource::Outcomes), Need::default());
    }

    /// R3-F03: a refusal is classified against the complete simultaneous
    /// demand, the holder's coexisting reservations included, not the
    /// increment alone; only releasable occupancy is reported as in use.
    #[test]
    fn refusals_are_classified_beside_what_the_holder_keeps() {
        let (ledger, _) = ledger(capacities(outcomes(10, 1000, Need::default())));
        let keep = [(Resource::Outcomes, Need::new(1, 100))];
        // The holder's standing and its operation's earlier reservation.
        let standing = ledger.reserve(Class::Ordinary, &[(Resource::Outcomes, Need::new(1, 400))]).unwrap();
        let own = ledger.reserve(Class::Ordinary, &[(Resource::Outcomes, Need::new(1, 300))]).unwrap();
        let beside = [(Resource::Outcomes, standing.holds(Resource::Outcomes)), (Resource::Outcomes, own.holds(Resource::Outcomes))];
        // Growth of 250 fits the capacity on its own, but never beside 700
        // held and 100 kept: a resource limit, nothing taken.
        let growth = [(Resource::Outcomes, Need::new(0, 250))];
        assert_eq!(ledger.reserve_keeping(Class::Ordinary, &growth, &keep).unwrap_err(), Exhausted { resource: Resource::Outcomes, never: false });
        assert_eq!(
            ledger.reserve_beside(Class::Ordinary, &growth, &keep, &beside).unwrap_err(),
            Exhausted { resource: Resource::Outcomes, never: true }
        );
        assert_eq!(ledger.in_use(Resource::Outcomes), Need::new(2, 700));
        // Growth that fits beside them is refused only while unrelated,
        // releasable occupancy holds the rest, and admitted once it is gone.
        let growth = [(Resource::Outcomes, Need::new(0, 150))];
        let unrelated = ledger.reserve(Class::Ordinary, &[(Resource::Outcomes, Need::new(1, 100))]).unwrap();
        assert_eq!(
            ledger.reserve_beside(Class::Ordinary, &growth, &keep, &beside).unwrap_err(),
            Exhausted { resource: Resource::Outcomes, never: false }
        );
        drop(unrelated);
        let grown = ledger.reserve_beside(Class::Ordinary, &growth, &keep, &beside).unwrap();
        assert_eq!(ledger.in_use(Resource::Outcomes), Need::new(2, 850));
        // Counts alike: units the holder keeps count beside a new unit.
        let units = [(Resource::Outcomes, Need::new(9, 0))];
        assert!(!ledger.check(Class::Ordinary, &units).unwrap_err().never, "nine units alone would fit");
        assert!(ledger.reserve_beside(Class::Ordinary, &units, &[], &beside).unwrap_err().never);
        // A demand too large to count is never satisfiable.
        let huge = [(Resource::Outcomes, Need::new(0, u64::MAX))];
        assert!(ledger.reserve_beside(Class::Ordinary, &[(Resource::Outcomes, Need::new(0, 1))], &[], &huge).unwrap_err().never);
        // The judgement alone, reserving nothing, agrees with each never
        // above and admits what only occupancy refuses.
        let in_use = ledger.in_use(Resource::Outcomes);
        let never = Err(Exhausted { resource: Resource::Outcomes, never: true });
        assert_eq!(ledger.satisfiable_beside(Class::Ordinary, &[(Resource::Outcomes, Need::new(0, 300))], &beside), Ok(()));
        assert_eq!(ledger.satisfiable_beside(Class::Ordinary, &[(Resource::Outcomes, Need::new(0, 301))], &beside), never);
        assert_eq!(ledger.satisfiable_beside(Class::Ordinary, &[(Resource::Outcomes, Need::new(0, 301))], &[]), Ok(()), "it fits on its own");
        assert_eq!(ledger.satisfiable_beside(Class::Ordinary, &units, &beside), never);
        assert_eq!(ledger.satisfiable_beside(Class::Ordinary, &[(Resource::Outcomes, Need::new(0, 1))], &huge), never);
        assert_eq!(ledger.satisfiable_beside(Class::Ordinary, &[(Resource::Continuations, Need::count(1))], &huge), Ok(()), "only what is wanted");
        assert_eq!(ledger.in_use(Resource::Outcomes), in_use);
        drop((standing, own, grown));
        assert_eq!(ledger.in_use(Resource::Outcomes), Need::default());
    }

    #[test]
    fn a_reservation_of_several_resources_is_all_or_nothing() {
        let (ledger, _) = ledger(capacities(outcomes(10, 1000, Need::default())));
        let continuation = ledger
            .reserve(Class::Ordinary, &[(Resource::Continuations, Need::count(3))])
            .unwrap();
        // The database request and outcomes are available, the continuation
        // is not: nothing at all is reserved.
        let refused = ledger
            .reserve(
                Class::Ordinary,
                &[
                    (Resource::DatabaseRequests, Need::count(1)),
                    (Resource::Outcomes, Need::new(5, 500)),
                    (Resource::Continuations, Need::count(1)),
                ],
            )
            .unwrap_err();
        assert_eq!(refused.resource, Resource::Continuations);
        assert!(!refused.never);
        assert_eq!(ledger.in_use(Resource::DatabaseRequests), Need::default());
        assert_eq!(ledger.in_use(Resource::Outcomes), Need::default());
        drop(continuation);
        let all = ledger
            .reserve(
                Class::Ordinary,
                &[
                    (Resource::DatabaseRequests, Need::count(1)),
                    (Resource::Outcomes, Need::new(5, 500)),
                    (Resource::Continuations, Need::count(1)),
                ],
            )
            .unwrap();
        assert_eq!(all.holds(Resource::Outcomes), Need::new(5, 500));
        assert_eq!(ledger.in_use(Resource::Continuations), Need::count(1));
    }

    #[test]
    fn ordinary_work_never_uses_the_protected_share() {
        let (ledger, _) = ledger(capacities(outcomes(
            10,
            1000,
            Need::new(4, 400),
        )));
        let ordinary = ledger
            .reserve(Class::Ordinary, &[(Resource::Outcomes, Need::new(6, 600))])
            .unwrap();
        // Ordinary admission is at its limit while capacity remains.
        assert_eq!(
            ledger
                .reserve(Class::Ordinary, &[(Resource::Outcomes, Need::new(1, 0))])
                .unwrap_err(),
            Exhausted {
                resource: Resource::Outcomes,
                never: false
            }
        );
        // An ordinary need larger than the unprotected share could never be
        // reserved.
        assert!(
            ledger
                .reserve(Class::Ordinary, &[(Resource::Outcomes, Need::new(7, 0))])
                .unwrap_err()
                .never
        );
        // Completion of work under way still has its share.
        let protected = ledger
            .reserve(Class::Protected, &[(Resource::Outcomes, Need::new(4, 400))])
            .unwrap();
        assert!(
            ledger
                .reserve(Class::Protected, &[(Resource::Outcomes, Need::new(1, 0))])
                .is_err()
        );
        // Protected work may also use what ordinary work left free, and then
        // ordinary work cannot take it back while it is held.
        drop(ordinary);
        let more = ledger
            .reserve(Class::Protected, &[(Resource::Outcomes, Need::new(5, 500))])
            .unwrap();
        assert_eq!(
            ledger
                .reserve(Class::Ordinary, &[(Resource::Outcomes, Need::new(2, 0))])
                .unwrap_err()
                .resource,
            Resource::Outcomes
        );
        let one = ledger
            .reserve(Class::Ordinary, &[(Resource::Outcomes, Need::new(1, 100))])
            .unwrap();
        assert_eq!(ledger.in_use(Resource::Outcomes), Need::new(10, 1000));
        drop((protected, more, one));
        assert_eq!(ledger.in_use(Resource::Outcomes), Need::default());
    }

    /// REC-01: an entry is served only from what the protected share has
    /// free beside every protected reservation, never from capacity ordinary
    /// work may use, and what it reserves is protected capacity; settlement
    /// of work under way still has the whole capacity.
    #[test]
    fn an_entry_takes_only_the_free_protected_share() {
        let (ledger, _) = ledger(capacities(outcomes(10, 1000, Need::new(4, 400))));
        // Larger than the protected share: never.
        assert!(
            ledger
                .reserve(Class::Entry, &[(Resource::Outcomes, Need::new(5, 0))])
                .unwrap_err()
                .never
        );
        let entry = ledger.reserve(Class::Entry, &[(Resource::Outcomes, Need::new(3, 300))]).unwrap();
        assert_eq!(entry.class(), Class::Protected);
        // Settlement uses protected capacity too, which entries count.
        let settlement = ledger.reserve(Class::Protected, &[(Resource::Outcomes, Need::new(1, 100))]).unwrap();
        assert_eq!(
            ledger
                .reserve(Class::Entry, &[(Resource::Outcomes, Need::new(1, 0))])
                .unwrap_err(),
            Exhausted {
                resource: Resource::Outcomes,
                never: false
            }
        );
        // The whole ordinary share is still ordinary work's.
        let ordinary = ledger.reserve(Class::Ordinary, &[(Resource::Outcomes, Need::new(6, 600))]).unwrap();
        drop(settlement);
        // Free protected share again, while ordinary work holds its own.
        let second = ledger.reserve(Class::Entry, &[(Resource::Outcomes, Need::new(1, 100))]).unwrap();
        // Settlement beyond the protected share still takes free capacity.
        drop(ordinary);
        let beyond = ledger.reserve(Class::Protected, &[(Resource::Outcomes, Need::new(5, 500))]).unwrap();
        assert_eq!(ledger.in_use(Resource::Outcomes), Need::new(9, 900));
        // An entry never takes it: the protected share is in use.
        assert!(ledger.reserve(Class::Entry, &[(Resource::Outcomes, Need::new(1, 0))]).is_err());
        drop((entry, second, beyond));
        assert_eq!(ledger.in_use(Resource::Outcomes), Need::default());
    }

    #[test]
    fn transfer_never_charges_twice_and_release_happens_once() {
        let (ledger, releases) = ledger(capacities(outcomes(10, 1000, Need::default())));
        let mut whole = ledger
            .reserve(
                Class::Ordinary,
                &[
                    (Resource::DatabaseRequests, Need::count(2)),
                    (Resource::Outcomes, Need::new(6, 600)),
                ],
            )
            .unwrap();
        let request = whole
            .split(Resource::DatabaseRequests, Need::count(1))
            .unwrap();
        assert_eq!(request.holds(Resource::DatabaseRequests), Need::count(1));
        assert_eq!(whole.holds(Resource::DatabaseRequests), Need::count(1));
        assert_eq!(ledger.in_use(Resource::DatabaseRequests), Need::count(2));
        assert_eq!(
            whole.split(Resource::Outcomes, Need::new(7, 0)).unwrap_err(),
            Insufficient {
                resource: Resource::Outcomes
            }
        );
        // Moving a reservation to another owner moves what it holds.
        let moved = request;
        whole.merge(moved).unwrap();
        assert_eq!(whole.holds(Resource::DatabaseRequests), Need::count(2));
        assert_eq!(ledger.in_use(Resource::DatabaseRequests), Need::count(2));
        assert_eq!(releases.load(Ordering::SeqCst), 0);
        // Another class or ledger is never merged.
        let protected = ledger
            .reserve(Class::Protected, &[(Resource::Continuations, Need::count(1))])
            .unwrap();
        let protected = whole.merge(protected).unwrap_err();
        let (other, _) = ledger_pair();
        let foreign = other
            .reserve(Class::Ordinary, &[(Resource::Continuations, Need::count(1))])
            .unwrap();
        let foreign = whole.merge(foreign).unwrap_err();
        drop((protected, foreign));
        whole.release();
        assert_eq!(ledger.in_use(Resource::DatabaseRequests), Need::default());
        assert_eq!(ledger.in_use(Resource::Outcomes), Need::default());
        assert_eq!(ledger.in_use(Resource::Continuations), Need::default());
        // The split reservation, the merged whole and the protected one: each
        // released once, and an empty one notifies nobody.
        assert_eq!(releases.load(Ordering::SeqCst), 2);
        drop(Reservation::empty(Class::Ordinary));
        assert_eq!(releases.load(Ordering::SeqCst), 2);
    }

    fn ledger_pair() -> (Arc<Ledger>, Arc<AtomicUsize>) {
        ledger(capacities(outcomes(10, 1000, Need::default())))
    }

    #[test]
    fn a_holder_that_panics_releases_what_it_held() {
        let (ledger, _) = ledger_pair();
        let held = ledger
            .reserve(Class::Ordinary, &[(Resource::Outcomes, Need::new(10, 1000))])
            .unwrap();
        let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
            let _held = held;
            panic!("the holder failed");
        }));
        assert!(panicked.is_err());
        assert_eq!(ledger.in_use(Resource::Outcomes), Need::default());
    }

    #[test]
    fn provisional_capacities_keep_their_invariants() {
        let member_bytes = 1700;
        let specification_bytes = 32 << 20;
        // 60,000 declared paths, each recording at most two items.
        let items = 120_000;
        let capacities = Capacities::provisional(100, items, member_bytes, 3, specification_bytes);
        let requests = capacities.get(Resource::DatabaseRequests);
        let continuations = capacities.get(Resource::Continuations);
        // One request per started continuation, part of them protected.
        assert_eq!(requests.total, continuations.total);
        assert!(requests.protected.count > 0 && requests.protected.count < requests.total.count);
        // Protected entries have started-continuation units of their own,
        // each with its request unit, and the ordinary share still holds
        // every job the waiting queue admits.
        assert_eq!(continuations.protected, requests.protected);
        assert!(continuations.total.count - continuations.protected.count >= 100);
        // A maximal operation's members fit in the ordinary share, and one
        // more maximal operation's in the protected share.
        let outcomes = capacities.get(Resource::Outcomes);
        let maximal = Need::new(items, items as u64 * member_bytes);
        assert!(maximal.fits(outcomes.total.minus(outcomes.protected)));
        assert!(maximal.fits(outcomes.protected));
        // REC-01: the entry of one maximal recovered obligation (its
        // started-continuation unit, its request unit and one outcome of
        // every member) fits each protected share it is served from.
        let entry = [
            (Resource::Continuations, Need::count(1)),
            (Resource::DatabaseRequests, Need::count(1)),
            (Resource::Outcomes, maximal),
        ];
        let (ledger, _) = ledger(capacities);
        assert!(ledger.check(Class::Entry, &entry).is_ok());
        // Every read the service accepts holds one maximal result: the paged
        // ones their complete storage, beside the table of their results and
        // the Backup observations.
        let reads = capacities.get(Resource::Reads);
        assert_eq!(reads.total, Need::new(READS, READS_BYTES));
        assert_eq!(reads.protected, Need::default());
        // Every started continuation may retain a specification; the
        // ordinary share holds the incoming storage of several maximal
        // specifications at once, and the protected share the decoding of
        // one maximal specification at many times its size.
        let specifications = capacities.get(Resource::Specifications);
        let maximal = specification_bytes as u64;
        assert_eq!(specifications.total.count, continuations.total.count);
        assert_eq!(specifications.protected.count, 0);
        assert_eq!(
            specifications.total.bytes - specifications.protected.bytes,
            RETAINED_SPECIFICATIONS * maximal
        );
        assert_eq!(specifications.protected.bytes, DECODING_SPECIFICATIONS * maximal);
        assert!(Need::new(1, maximal).fits(specifications.total.minus(specifications.protected)));
        // The codec slots are the one codec capacity, none of it protected.
        assert_eq!(capacities.get(Resource::Codecs), Capacity::counted(3, 0));
        // EA-15: report bytes alone, no count, no protected share.
        let reports = capacities.get(Resource::Reports);
        assert_eq!(reports.total, Need::new(0, REPORT_BYTES));
        assert_eq!(reports.protected, Need::default());
    }

    /// EA-15: a report need is bytes only, with no count. It is never satisfied
    /// from a protected share, because there is none. It is disjoint from every
    /// other resource, so holding report bytes takes nothing another need
    /// asks for.
    #[test]
    fn report_bytes_are_one_byte_quantity_beside_the_others() {
        let (ledger, _) = ledger(Capacities::new([
            (Resource::Outcomes, Capacity::counted(4, 0)),
            (
                Resource::Reports,
                Capacity {
                    total: Need::new(0, 1000),
                    protected: Need::default(),
                },
            ),
        ]));
        let a = ledger
            .reserve(
                Class::Ordinary,
                &[(Resource::Outcomes, Need::count(1)), (Resource::Reports, Need::new(0, 600))],
            )
            .unwrap();
        assert_eq!(
            ledger.reserve(Class::Ordinary, &[(Resource::Reports, Need::new(0, 401))]).unwrap_err(),
            Exhausted { resource: Resource::Reports, never: false }
        );
        assert!(ledger.reserve(Class::Ordinary, &[(Resource::Reports, Need::new(0, 1001))]).unwrap_err().never);
        // Other resources are unaffected by the report bytes held.
        let b = ledger.reserve(Class::Ordinary, &[(Resource::Outcomes, Need::count(3))]).unwrap();
        drop((a, b));
        assert_eq!(ledger.in_use(Resource::Reports), Need::default());
    }

    /// The ledger's representation with its twelve dimensions (L4-WP3-D05
    /// and D06: 16 bytes more per reservation and 32 more per account and
    /// capacity), and the production capacities it holds, which the count-only
    /// `StagedValidations` dimension leaves exactly as approved.
    #[test]
    fn the_ledger_has_twelve_dimensions_and_the_production_capacities_are_unchanged() {
        use std::mem::size_of;
        let layout = (RESOURCES, size_of::<Need>(), size_of::<Reservation>(), size_of::<Capacities>(), size_of::<[Account; RESOURCES]>());
        eprintln!("D06 ledger: dimensions {} need {} reservation {} capacities {} accounts {}", layout.0, layout.1, layout.2, layout.3, layout.4);
        assert_eq!(layout, (12, 16, 208, 384, 384));
        let production = crate::jobs::capacities(&crate::jobs::Limits::production());
        let approved = [
            (Resource::Outcomes, 391_200_000),
            (Resource::Reads, 134_916_440),
            (Resource::Specifications, 2_415_919_104),
            (Resource::Structures, 449_476_868),
            (Resource::Reports, 268_435_456),
        ];
        for resource in Resource::ALL {
            let capacity = production.get(resource);
            eprintln!("D06 production {}: {:?}", resource.name(), capacity);
            let bytes = approved.iter().find(|(r, _)| *r == resource).map_or(0, |(_, bytes)| *bytes);
            assert_eq!(capacity.total.bytes, bytes, "{resource:?}");
        }
        let total: u64 = Resource::ALL.iter().map(|&r| production.get(r).total.bytes).sum();
        let protected: u64 = Resource::ALL.iter().map(|&r| production.get(r).protected.bytes).sum();
        assert_eq!((total, protected), (3_659_947_868, 2_409_896_320));
        assert_eq!(production.get(Resource::StagedValidations).total.count, crate::jobs::staged_validations(4));
    }
}
