//! Native creation-ticket issuance eligibility (NAA-TKT-D01 to D03, D06): the
//! existing `creation_operations` ledger's original issuance, exclusive
//! issuance and recovery eligibility, attempted by the session's write owner
//! in one short transaction each. No schema of its own and no second ledger:
//! the rows, columns and transitions are the outgoing orchestrator's
//! (`src/data/creation-operation-repository.js`,
//! `src/services/creation-operation-orchestrator.js`).
//!
//! **Authority.** The ledger decides an operation's identity, scope,
//! generation, eligibility, ownership, deadline and standing. The owner key
//! is the one the authentication authority derived from the request's own
//! evidence, handed in by the issuance job; nothing here derives a key, signs
//! or trusts a client claim. Every registered operation type keeps its own
//! scope grammar and its own issuance and recovery scope rule
//! ([`registered`]); an unregistered type is never issued.
//!
//! **Original issuance** ([`Write::issue_creation_operation`]). The job fixes
//! the operation id, the issue time and the admission deadline before the
//! first attempt, so every attempt, and the reconciliation of an attempt
//! whose commit is uncertain, concerns exactly one identity: a row of that
//! operation id is first looked for, and one of the same owner, type, scope,
//! issue time and deadline is the committed issuance itself, never inserted
//! again, re-dated or replaced. Otherwise the scope is authorized for
//! issuance, an exclusive issuance counts the owner's unresolved operations
//! of the type and scope in the same transaction (an accepted current one,
//! or an issued, unexpired current one, withholds it), and the issued row is
//! inserted in the database's current generation. A bounded batch of
//! expired unused rows is then removed, as the outgoing issuance does,
//! inside a savepoint whose failure changes nothing else.
//!
//! **Recovery** ([`Write::creation_recovery`]). Read-only: the row of the
//! owner's operation id, of the named type and scope, decides. A current
//! unexpired issued row and a current accepted row are eligible for a
//! verification-only ticket; an expired, terminal or earlier-generation row
//! has its status only; a missing row, another owner's or another type's or
//! scope's is not found. Nothing is inserted, extended, bound or changed.

use rusqlite::{OptionalExtension, params};

use super::PersistenceError;
use super::records::Write;

/// The outgoing admission window (`DEFAULT_ADMISSION_WINDOW_MS`).
pub const ADMISSION_WINDOW_MS: i64 = 7 * 24 * 60 * 60 * 1000;
/// Expired unused rows one issuance removes (`ISSUE_CLEANUP_BATCH`).
pub const CLEANUP_BATCH: i64 = 25;
const MAX_SAFE_INTEGER: i64 = 9_007_199_254_740_991;
const CURRENT_GENERATION: &str = "(SELECT value FROM app_meta WHERE key = 'creation_operation_generation')";

/// How a registered type is issued.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Policy {
    /// Every authorized request is issued (`issue`).
    Open,
    /// Every issuance is exclusive (`issuance: 'exclusive'`).
    Exclusive,
}

/// A registered type's scope grammar and its scope's eligibility rule.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Rule {
    /// One fixed scope, always eligible.
    Fixed(&'static str),
    /// `book:<id>`; issuance needs the Book.
    Book,
    /// `book:<id>` or `chapter:<id>`; issuance needs the parent.
    Page,
    /// `project:<id>`; issuance needs the Project.
    ProjectNote,
    /// `processing-presets:<type>` of a processing type.
    Presets,
    /// `project:<id>:asset-categories`; issuance needs the Project.
    DisabledCategory,
    /// `project-options:<catalogue>`.
    ProjectOptions,
    /// `project:<id>`; issuance needs the Project.
    SelectedAssets,
    /// `project:<id>:category:<id>`; issuance needs the Project's category.
    CategoryRelease,
    /// `releases/<id>/social-prep`; every purpose needs the Release.
    SocialPrep,
}

/// One registered creation operation type.
#[derive(Debug)]
pub struct Registered {
    operation_type: &'static str,
    policy: Policy,
    rule: Rule,
}

/// Every operation type the application registers, with its adapter's
/// scope grammar and rule (`src/services/*-creation-operations.js`).
const REGISTERED: [Registered; 16] = [
    Registered { operation_type: "notes.book.create", policy: Policy::Open, rule: Rule::Fixed("books") },
    Registered { operation_type: "notes.chapter.create", policy: Policy::Open, rule: Rule::Book },
    Registered { operation_type: "notes.page.create", policy: Policy::Exclusive, rule: Rule::Page },
    Registered { operation_type: "notes.project-note.create", policy: Policy::Open, rule: Rule::ProjectNote },
    Registered { operation_type: "processing.preset.create", policy: Policy::Open, rule: Rule::Presets },
    Registered { operation_type: "processing.preset.import", policy: Policy::Open, rule: Rule::Presets },
    Registered { operation_type: "projects.asset-category.disabled.create", policy: Policy::Open, rule: Rule::DisabledCategory },
    Registered { operation_type: "settings.project-option.create", policy: Policy::Open, rule: Rule::ProjectOptions },
    Registered { operation_type: "releases.release.create", policy: Policy::Open, rule: Rule::Fixed("releases") },
    Registered { operation_type: "releases.selected-assets-release.create", policy: Policy::Open, rule: Rule::SelectedAssets },
    Registered { operation_type: "releases.category-release.create", policy: Policy::Open, rule: Rule::CategoryRelease },
    Registered { operation_type: "releases.signature.create", policy: Policy::Open, rule: Rule::Fixed("release-signatures") },
    Registered { operation_type: "settings.tag.create", policy: Policy::Open, rule: Rule::Fixed("tags") },
    Registered { operation_type: "settings.asset-category-default.create", policy: Policy::Open, rule: Rule::Fixed("asset-category-defaults") },
    Registered { operation_type: "releases.social-prep.activate", policy: Policy::Open, rule: Rule::SocialPrep },
    Registered { operation_type: "releases.social-prep.reissue", policy: Policy::Open, rule: Rule::SocialPrep },
];

/// The registered type `operation_type`, if it is one.
pub fn registered(operation_type: &str) -> Option<&'static Registered> {
    REGISTERED.iter().find(|registered| registered.operation_type == operation_type)
}

/// A positive safe integer written as the outgoing parsers accept it: no
/// sign, no leading zero, at most 2^53 - 1.
pub(super) fn identifier(text: &str) -> Option<i64> {
    let bytes = text.as_bytes();
    if bytes.is_empty() || bytes.len() > 16 || bytes[0] == b'0' || !bytes.iter().all(u8::is_ascii_digit) {
        return None;
    }
    text.parse::<i64>().ok().filter(|id| (1..=MAX_SAFE_INTEGER).contains(id))
}

/// What a scope names, for its rule's eligibility.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Target {
    None,
    Book(i64),
    Chapter(i64),
    Project(i64),
    Category { project: i64, category: i64 },
    Release(i64),
}

impl Registered {
    pub fn operation_type(&self) -> &'static str {
        self.operation_type
    }

    pub fn policy(&self) -> Policy {
        self.policy
    }

    /// What a canonical scope of this type names; `None` for any other
    /// text. Each outgoing `parseScope` returns its input unchanged for a
    /// canonical scope and `null` otherwise, so only canonical text passes.
    fn target(&self, scope: &str) -> Option<Target> {
        match self.rule {
            Rule::Fixed(fixed) => (scope == fixed).then_some(Target::None),
            Rule::Book => scope.strip_prefix("book:").and_then(identifier).map(Target::Book),
            Rule::Page => match scope.split_once(':') {
                Some(("book", id)) => identifier(id).map(Target::Book),
                Some(("chapter", id)) => identifier(id).map(Target::Chapter),
                _ => None,
            },
            Rule::ProjectNote | Rule::SelectedAssets => scope.strip_prefix("project:").and_then(identifier).map(Target::Project),
            Rule::Presets => scope
                .strip_prefix("processing-presets:")
                .filter(|kind| ["convert", "workflow-prompt", "watermark"].contains(kind))
                .map(|_| Target::None),
            Rule::DisabledCategory => scope
                .strip_prefix("project:")
                .and_then(|rest| rest.strip_suffix(":asset-categories"))
                .and_then(identifier)
                .map(Target::Project),
            Rule::ProjectOptions => scope
                .strip_prefix("project-options:")
                .filter(|catalogue| ["status", "project-type"].contains(catalogue))
                .map(|_| Target::None),
            Rule::CategoryRelease => {
                let (project, category) = scope.strip_prefix("project:")?.split_once(":category:")?;
                Some(Target::Category { project: identifier(project)?, category: identifier(category)? })
            }
            Rule::SocialPrep => scope
                .strip_prefix("releases/")
                .and_then(|rest| rest.strip_suffix("/social-prep"))
                .and_then(identifier)
                .map(Target::Release),
        }
    }

    /// Whether `scope` is a canonical scope of this type.
    pub fn accepts(&self, scope: &str) -> bool {
        self.target(scope).is_some()
    }
}

/// What a scope's authorization is for (`authorizeScope` purposes).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Purpose {
    Issue,
    Recover,
}

/// One original issuance, its identity fixed before its first attempt.
#[derive(Debug)]
pub struct Issuance {
    pub(crate) registered: &'static Registered,
    pub(crate) operation_id: String,
    pub(crate) owner_key: String,
    pub(crate) target_scope: String,
    pub(crate) issued_at: i64,
    pub(crate) admission_deadline: i64,
    /// Whether this issuance is exclusive: its type's policy, or asked.
    pub(crate) exclusive: bool,
}

impl Issuance {
    /// The bytes its texts hold.
    pub fn held_bytes(&self) -> u64 {
        (self.operation_id.capacity() + self.owner_key.capacity() + self.target_scope.capacity()) as u64
    }
}

/// An issued row as committed: the immutable identity its tickets derive
/// from. Only the ledger transactions here make one.
#[derive(Debug)]
pub struct Committed {
    generation: String,
    operation_id: String,
    operation_type: &'static str,
    target_scope: String,
    admission_deadline: i64,
    issued_at: i64,
    /// Found committed by an attempt after one whose commit was uncertain.
    reconciled: bool,
}

impl Committed {
    pub fn generation(&self) -> &str {
        &self.generation
    }
    pub fn operation_id(&self) -> &str {
        &self.operation_id
    }
    pub fn operation_type(&self) -> &'static str {
        self.operation_type
    }
    pub fn target_scope(&self) -> &str {
        &self.target_scope
    }
    pub fn admission_deadline(&self) -> i64 {
        self.admission_deadline
    }
    pub fn issued_at(&self) -> i64 {
        self.issued_at
    }
    pub fn reconciled(&self) -> bool {
        self.reconciled
    }
}

/// What an original issuance transaction decided.
#[derive(Debug)]
pub enum Issued {
    Committed(Committed),
    /// Exclusive issuance withheld: the owner's unresolved operations of
    /// the type and scope. Nothing was written.
    Unresolved { accepted: i64, unused: i64 },
    /// The scope is not eligible for issuance now. Nothing was written.
    ScopeNotFound,
}

/// One recovery request: the owner's operation id, type and scope.
#[derive(Debug)]
pub struct Recovery {
    pub(crate) registered: &'static Registered,
    pub(crate) operation_id: String,
    pub(crate) owner_key: String,
    pub(crate) target_scope: String,
}

impl Recovery {
    pub fn held_bytes(&self) -> u64 {
        (self.operation_id.capacity() + self.owner_key.capacity() + self.target_scope.capacity()) as u64
    }
}

/// A row's public standing (`describeOperation`): no owner key or
/// fingerprint.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Standing {
    /// `issued`, `accepted`, `expired`, `committed`, `rejected`, `closed` or
    /// `historical`.
    pub disposition: &'static str,
    pub state: String,
    pub current_timeline: bool,
    pub issued_at: i64,
    pub admission_deadline: i64,
    pub accepted_at: Option<i64>,
    pub resolved_at: Option<i64>,
    pub outcome_code: Option<String>,
}

/// The immutable identity of a row eligible for a verification-only ticket.
/// Only the recovery transaction makes one.
#[derive(Debug)]
pub struct Recoverable {
    generation: String,
    operation_id: String,
    operation_type: &'static str,
    target_scope: String,
    admission_deadline: i64,
    /// A payload fingerprint is bound (an accepted row).
    bound: bool,
}

impl Recoverable {
    pub fn generation(&self) -> &str {
        &self.generation
    }
    pub fn operation_id(&self) -> &str {
        &self.operation_id
    }
    pub fn operation_type(&self) -> &'static str {
        self.operation_type
    }
    pub fn target_scope(&self) -> &str {
        &self.target_scope
    }
    pub fn admission_deadline(&self) -> i64 {
        self.admission_deadline
    }
    pub fn bound(&self) -> bool {
        self.bound
    }
}

/// What a recovery transaction found.
#[derive(Debug)]
pub enum Recovered {
    ScopeNotFound,
    /// Missing, or another owner's, type's or scope's: concealed alike.
    NotFound,
    /// Its status only.
    Status(Standing),
    /// Its status and the identity a verification-only ticket derives from.
    Eligible(Standing, Recoverable),
}

/// The bytes a recovery decision can hold beside its fixed size: the
/// state, outcome code and identity texts read from one row, each bounded by
/// the ledger's own forms (`ROW_TEXT_BYTES`).
pub const RECOVERED_TEXT_BYTES: u64 = 16 + 64 + 32 + 32 + 200;

struct Row {
    generation: String,
    owner_key: String,
    operation_type: String,
    target_scope: String,
    state: String,
    issued_at: i64,
    admission_deadline: i64,
    accepted_at: Option<i64>,
    resolved_at: Option<i64>,
    outcome_code: Option<String>,
}

impl Write<'_> {
    /// The adapter's `authorizeScope` for `purpose`: a parent that must
    /// exist now is read in this transaction.
    fn creation_scope_authorized(&self, registered: &Registered, scope: &str, purpose: Purpose) -> Result<bool, PersistenceError> {
        let Some(target) = registered.target(scope) else { return Ok(false) };
        if purpose == Purpose::Recover && registered.rule != Rule::SocialPrep {
            return Ok(true);
        }
        let exists = |sql: &str, id: i64| -> Result<bool, PersistenceError> {
            Ok(self.conn.query_row(sql, params![id], |_| Ok(())).optional()?.is_some())
        };
        match target {
            Target::None => Ok(true),
            Target::Book(id) => exists("SELECT 1 FROM books WHERE id = ?1", id),
            Target::Chapter(id) => exists("SELECT 1 FROM chapters WHERE id = ?1", id),
            Target::Project(id) => exists("SELECT 1 FROM projects WHERE id = ?1", id),
            Target::Release(id) => exists("SELECT 1 FROM releases WHERE id = ?1", id),
            Target::Category { project, category } => Ok(self
                .conn
                .query_row(
                    "SELECT 1 FROM project_asset_categories WHERE id = ?1 AND project_id = ?2",
                    params![category, project],
                    |_| Ok(()),
                )
                .optional()?
                .is_some()),
        }
    }

    fn creation_row_by_id(&self, operation_id: &str) -> Result<Option<Row>, PersistenceError> {
        Ok(self
            .conn
            .query_row(
                "SELECT generation, owner_key, operation_type, target_scope, state, issued_at, admission_deadline,
                        accepted_at, resolved_at, outcome_code
                 FROM creation_operations WHERE operation_id = ?1",
                params![operation_id],
                |row| {
                    Ok(Row {
                        generation: row.get(0)?,
                        owner_key: row.get(1)?,
                        operation_type: row.get(2)?,
                        target_scope: row.get(3)?,
                        state: row.get(4)?,
                        issued_at: row.get(5)?,
                        admission_deadline: row.get(6)?,
                        accepted_at: row.get(7)?,
                        resolved_at: row.get(8)?,
                        outcome_code: row.get(9)?,
                    })
                },
            )
            .optional()?)
    }

    /// The original issuance transaction (see the module documentation).
    pub fn issue_creation_operation(&self, issuance: &Issuance) -> Result<Issued, PersistenceError> {
        let registered = issuance.registered;
        if let Some(row) = self.creation_row_by_id(&issuance.operation_id)? {
            // Its own committed effect, recognized by exact identity.
            let own = row.owner_key == issuance.owner_key
                && row.operation_type == registered.operation_type
                && row.target_scope == issuance.target_scope
                && row.issued_at == issuance.issued_at
                && row.admission_deadline == issuance.admission_deadline;
            if !own {
                return Err(PersistenceError::Conflict(format!(
                    "creation operation {} exists with another identity",
                    issuance.operation_id
                )));
            }
            return Ok(Issued::Committed(Committed {
                generation: row.generation,
                operation_id: issuance.operation_id.clone(),
                operation_type: registered.operation_type,
                target_scope: issuance.target_scope.clone(),
                admission_deadline: issuance.admission_deadline,
                issued_at: issuance.issued_at,
                reconciled: true,
            }));
        }
        if !self.creation_scope_authorized(registered, &issuance.target_scope, Purpose::Issue)? {
            return Ok(Issued::ScopeNotFound);
        }
        if issuance.exclusive {
            let at = super::now_ms();
            let (accepted, unused) = self.conn.query_row(
                &format!(
                    "SELECT
                       COALESCE(SUM(CASE WHEN state = 'accepted' AND generation = {CURRENT_GENERATION} THEN 1 ELSE 0 END), 0),
                       COALESCE(SUM(CASE WHEN state = 'issued' AND generation = {CURRENT_GENERATION}
                                          AND admission_deadline > ?4 THEN 1 ELSE 0 END), 0)
                     FROM creation_operations
                     WHERE owner_key = ?1 AND operation_type = ?2 AND target_scope = ?3 AND state IN ('accepted', 'issued')"
                ),
                params![issuance.owner_key, registered.operation_type, issuance.target_scope, at],
                |row| Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?)),
            )?;
            if accepted > 0 || unused > 0 {
                return Ok(Issued::Unresolved { accepted, unused });
            }
        }
        let inserted = self
            .conn
            .query_row(
                &format!(
                    "INSERT INTO creation_operations
                       (operation_id, generation, owner_key, operation_type, target_scope, state,
                        issued_at, admission_deadline, updated_at)
                     SELECT ?1, ?2, ?3, ?4, ?5, 'issued', ?6, ?7, ?6
                     WHERE {CURRENT_GENERATION} = ?2
                     RETURNING 1"
                ),
                params![
                    issuance.operation_id,
                    self.generation,
                    issuance.owner_key,
                    registered.operation_type,
                    issuance.target_scope,
                    issuance.issued_at,
                    issuance.admission_deadline
                ],
                |_| Ok(()),
            )
            .optional()?;
        if inserted.is_none() {
            return Err(PersistenceError::Conflict(
                "the database creation generation is not the write owner's".to_owned(),
            ));
        }
        self.cleanup_expired_unadmitted(super::now_ms());
        Ok(Issued::Committed(Committed {
            generation: self.generation.to_owned(),
            operation_id: issuance.operation_id.clone(),
            operation_type: registered.operation_type,
            target_scope: issuance.target_scope.clone(),
            admission_deadline: issuance.admission_deadline,
            issued_at: issuance.issued_at,
            reconciled: false,
        }))
    }

    /// `deleteExpiredUnadmitted` with the issuance batch, best effort: its
    /// failure rolls back only its own savepoint, as the outgoing issuance
    /// only logs it.
    fn cleanup_expired_unadmitted(&self, at: i64) {
        if self.conn.execute_batch("SAVEPOINT creation_issue_cleanup").is_err() {
            return;
        }
        let removed = self.conn.execute(
            "DELETE FROM creation_operations
             WHERE state = 'issued' AND admission_deadline <= ?1
               AND operation_id IN (
                 SELECT operation_id FROM creation_operations
                 WHERE state = 'issued' AND admission_deadline <= ?1
                 ORDER BY admission_deadline ASC, operation_id ASC LIMIT ?2)",
            params![at, CLEANUP_BATCH],
        );
        let end = if removed.is_ok() {
            "RELEASE creation_issue_cleanup"
        } else {
            "ROLLBACK TO creation_issue_cleanup; RELEASE creation_issue_cleanup"
        };
        let _ = self.conn.execute_batch(end);
    }

    /// The recovery transaction (see the module documentation). Read-only.
    pub fn creation_recovery(&self, recovery: &Recovery) -> Result<Recovered, PersistenceError> {
        let registered = recovery.registered;
        if !self.creation_scope_authorized(registered, &recovery.target_scope, Purpose::Recover)? {
            return Ok(Recovered::ScopeNotFound);
        }
        let Some(row) = self.creation_row_by_id(&recovery.operation_id)? else { return Ok(Recovered::NotFound) };
        if row.owner_key != recovery.owner_key
            || row.operation_type != registered.operation_type
            || row.target_scope != recovery.target_scope
        {
            return Ok(Recovered::NotFound);
        }
        let at = super::now_ms();
        let current_timeline = row.generation == self.generation;
        let disposition = if !current_timeline {
            "historical"
        } else {
            match row.state.as_str() {
                "issued" if at >= row.admission_deadline => "expired",
                "issued" => "issued",
                "accepted" => "accepted",
                "committed" => "committed",
                "rejected" => "rejected",
                "closed" => "closed",
                other => {
                    return Err(PersistenceError::Conflict(format!(
                        "creation operation {} has the unknown state {other:?}",
                        recovery.operation_id
                    )));
                }
            }
        };
        let standing = Standing {
            disposition,
            state: row.state,
            current_timeline,
            issued_at: row.issued_at,
            admission_deadline: row.admission_deadline,
            accepted_at: row.accepted_at,
            resolved_at: row.resolved_at,
            outcome_code: row.outcome_code,
        };
        if !matches!(disposition, "issued" | "accepted") {
            return Ok(Recovered::Status(standing));
        }
        let recoverable = Recoverable {
            generation: row.generation,
            operation_id: recovery.operation_id.clone(),
            operation_type: registered.operation_type,
            target_scope: recovery.target_scope.clone(),
            admission_deadline: row.admission_deadline,
            bound: disposition == "accepted",
        };
        Ok(Recovered::Eligible(standing, recoverable))
    }
}

#[cfg(test)]
mod tests;
