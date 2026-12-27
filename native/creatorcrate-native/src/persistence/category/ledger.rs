//! Native ownership of the keyed creation of a disabled project category
//! (L3-D2, L3-R3): the creation-ledger transitions of the operation type
//! `projects.asset-category.disabled.create` in the existing
//! `creation_operations` ledger (migration 049) and its stable result
//! identity (`project_asset_category_creation_operations`, migration 056).
//! No schema of its own and no second receipt.
//!
//! **Trust boundary.** The web layer keeps the generic ticket cryptography
//! and authentication: it verifies the ticket for its owner, type and scope
//! and computes the keyed payload fingerprint from the canonical intent, and
//! delivers the verified claims ([`Claims`]), the fingerprint
//! ([`Fingerprint`]) and the exact submitted intent ([`Intent`]). Nothing
//! here derives a key or trusts a claim beyond what the ledger row says:
//! every transition is guarded by the row's full identity (operation id,
//! generation, owner, type and scope), its state and its bound fingerprint,
//! and by the database generation read in the same statement.
//!
//! **Two transactions**, as the outgoing orchestrator has them
//! (`src/services/creation-operation-orchestrator.js`):
//!
//! - admission ([`Write::admit_category_creation`]): the current row decides;
//!   only an `issued` row before its deadline, delivered with a
//!   deliver-capable ticket, is bound (`issued → accepted`); an accepted or
//!   terminal row is matched against the delivered fingerprint;
//! - completion ([`Write::complete_category_creation`]): the row is read
//!   again; a terminal row is its receipt; only an `accepted` row with the
//!   same fingerprint executes, inside a savepoint: the category business
//!   rules (`super::management`), the authoritative append of one disabled
//!   category, its result identity and the committed receipt, atomically.
//!   A definitive business refusal rolls the savepoint back and records the
//!   `rejected` receipt; any other error rolls the whole transaction back and
//!   leaves the row `accepted`, retryable.
//!
//! **Fingerprints.** The ledger compares the delivered fingerprint with the
//! bound one, version and digest alike, in constant time. The web layer
//! computes the delivered one under the current fingerprint version, the
//! only version there is (1); an operation bound under another version
//! would need its fingerprint delivered under that version.
//!
//! **Results** ([`Write::category_creation_result`]). A committed receipt
//! resolves only from evidence of exactly its own operation: result version
//! 1, the one version the application writes and reads
//! (`RESULT_REFS_VERSION`, `serializeResultRefs`), and its references in the
//! one serialization both writers produce for this type, the single
//! reference `{ kind: project_asset_category, id, key }` whose key is the
//! receipt's own operation id. Any other version, shape or key is malformed
//! or contradictory evidence, unavailable, never an original result. The
//! receipt resolves to its category only while the identity row pairs the
//! referenced id with that operation id, in the scope's project; a deleted
//! category, or another under a reused id or slug, is the original result
//! deleted, never a substitute. Replay requires no creation eligibility: an
//! archived project does not hide a created category.

use rusqlite::{OptionalExtension, params};

use super::super::PersistenceError;
use super::super::records::Write;
use super::management::{CategoryRow, FieldError, MAX_SAFE_INTEGER, Refused, SLUG_TAKEN_MESSAGE, ValidCategory};

/// The result reference version the application writes and reads.
pub const RESULT_VERSION: i64 = 1;

/// The keyed creation type, as the application registers it.
pub const OPERATION_TYPE: &str = "projects.asset-category.disabled.create";
/// The result reference kind: `{ kind, id: project_asset_categories.id,
/// key: operation id }`.
pub const RESULT_KIND: &str = "project_asset_category";
/// The receipt outcome codes of a definitive refusal, versioned by name.
pub const PROJECT_NOT_FOUND: &str = "PROJECT_NOT_FOUND";
pub const PROJECT_ARCHIVED: &str = "PROJECT_ARCHIVED";
pub const CATEGORY_INVALID: &str = "CATEGORY_INVALID";
pub const CATEGORY_SLUG_TAKEN: &str = "CATEGORY_SLUG_TAKEN";

const CURRENT_GENERATION: &str = "(SELECT value FROM app_meta WHERE key = 'creation_operation_generation')";
const IDENTITY: &str = "operation_id = ?1 AND generation = ?2 AND owner_key = ?3 AND operation_type = ?4 AND target_scope = ?5";

fn lower_hex(text: &str, digits: usize) -> bool {
    text.len() == digits && text.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// The creation scope of project `project`: `project:<id>:asset-categories`.
pub fn scope(project: i64) -> String {
    format!("project:{project}:asset-categories")
}

/// The project a creation scope names, exactly as the application parses
/// it (`^project:([1-9][0-9]*):asset-categories$`, a safe integer).
pub fn parse_scope(scope: &str) -> Option<i64> {
    let digits = scope.strip_prefix("project:")?.strip_suffix(":asset-categories")?;
    let canonical = digits.as_bytes().first().is_some_and(|b| (b'1'..=b'9').contains(b)) && digits.bytes().all(|b| b.is_ascii_digit());
    if !canonical {
        return None;
    }
    digits.parse::<i64>().ok().filter(|id| *id <= MAX_SAFE_INTEGER)
}

/// What a verified ticket permits: a deliver-capable ticket may bind a
/// payload; a verification-only (recovery) ticket may only be compared with
/// a payload already bound.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Capability {
    Deliver,
    Verify,
}

/// The claims of a ticket the web layer verified for its owner, this
/// operation type and the scope.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Claims {
    operation_id: String,
    generation: String,
    owner_key: String,
    target_scope: String,
    project: i64,
    admission_deadline: i64,
    capability: Capability,
}

impl Claims {
    /// Validates the claims' forms: the operation id and generation 32 and
    /// the owner key 64 lowercase hex digits, the operation type this one,
    /// the scope a project's category scope and the deadline a positive
    /// safe integer.
    pub fn new(
        operation_id: &str,
        generation: &str,
        owner_key: &str,
        operation_type: &str,
        target_scope: &str,
        admission_deadline: i64,
        capability: Capability,
    ) -> Result<Claims, &'static str> {
        if !lower_hex(operation_id, 32) {
            return Err("the operation id is not 32 lowercase hex digits");
        }
        if !lower_hex(generation, 32) {
            return Err("the generation is not 32 lowercase hex digits");
        }
        if !lower_hex(owner_key, 64) {
            return Err("the owner key is not 64 lowercase hex digits");
        }
        if operation_type != OPERATION_TYPE {
            return Err("the operation type is not the disabled category creation");
        }
        let Some(project) = parse_scope(target_scope) else {
            return Err("the scope is not a project's category scope");
        };
        if !(1..=MAX_SAFE_INTEGER).contains(&admission_deadline) {
            return Err("the admission deadline is not a positive safe integer");
        }
        Ok(Claims {
            operation_id: operation_id.to_owned(),
            generation: generation.to_owned(),
            owner_key: owner_key.to_owned(),
            target_scope: target_scope.to_owned(),
            project,
            admission_deadline,
            capability,
        })
    }

    pub fn operation_id(&self) -> &str {
        &self.operation_id
    }

    pub fn project(&self) -> i64 {
        self.project
    }

    /// The capacity of each of the claims' four separately allocated texts,
    /// for their structure accounting.
    pub fn capacities(&self) -> [usize; 4] {
        [
            self.operation_id.capacity(),
            self.generation.capacity(),
            self.owner_key.capacity(),
            self.target_scope.capacity(),
        ]
    }
}

/// A keyed payload fingerprint: its version (1–255) and 64 lowercase hex
/// digits.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Fingerprint {
    version: i64,
    digest: String,
}

impl Fingerprint {
    pub fn new(version: i64, digest: &str) -> Result<Fingerprint, &'static str> {
        if !(1..=255).contains(&version) {
            return Err("the fingerprint version is not 1 to 255");
        }
        if !lower_hex(digest, 64) {
            return Err("the fingerprint is not 64 lowercase hex digits");
        }
        Ok(Fingerprint {
            version,
            digest: digest.to_owned(),
        })
    }

    /// The capacity of its digest's allocation, for its structure accounting.
    pub fn capacity(&self) -> usize {
        self.digest.capacity()
    }

    pub fn version(&self) -> i64 {
        self.version
    }

    pub fn digest(&self) -> &str {
        &self.digest
    }

    /// Whether this is the bound fingerprint, compared in constant time.
    pub fn matches(&self, version: Option<i64>, digest: Option<&str>) -> bool {
        let (Some(version), Some(digest)) = (version, digest) else {
            return false;
        };
        if digest.len() != self.digest.len() {
            return false;
        }
        let differ = self.digest.bytes().zip(digest.bytes()).fold(0u8, |acc, (a, b)| acc | (a ^ b));
        (differ == 0) & (version == self.version)
    }
}

/// The exact submitted display name and directory slug: the payload
/// identity's own values, never trimmed or folded here. The category
/// business rules validate and normalize what is inserted.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Intent {
    pub display_name: String,
    pub directory_slug: String,
}

/// A ledger row as the transitions read it. Its texts are bounded by the
/// ledger's own schema (migration 049: a type of at most 64 and a scope of
/// at most 200 characters, a state of the five, a 64-digit fingerprint,
/// references of at most 1 024 bytes, an outcome code of at most 64).
struct Row {
    operation_type: String,
    target_scope: String,
    state: String,
    fingerprint_version: Option<i64>,
    payload_fingerprint: Option<String>,
    admission_deadline: i64,
    result_version: Option<i64>,
    result_refs: Option<String>,
    outcome_code: Option<String>,
}

/// What the ledger texts of one row, and a receipt read from it, hold at
/// most, each in its own allocation: the schema's bounds above.
pub const ROW_TEXT_BYTES: [usize; 6] = [64, 200, 8, 64, 1024, 64];

/// What a stable result reference resolves to now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CreationResult {
    /// The original category, still paired with the operation.
    Available(CategoryRow),
    /// The original category no longer exists; nothing substitutes for it.
    Deleted,
    /// The receipt's references could not be resolved.
    Unavailable,
}

/// A receipt as a replay reports it: its state (`committed`, `rejected` or
/// `closed`, or, historical, any state), its outcome code and, once
/// committed, its resolved result.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Receipt {
    pub state: String,
    pub outcome_code: Option<String>,
    pub result: Option<CreationResult>,
}

/// What the admission transaction decided.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CreationAdmission {
    /// The payload is bound: by this transaction, or already, with the same
    /// fingerprint. Completion follows.
    Admitted { newly_bound: bool },
    /// The row is another type's or scope's.
    NotFound,
    /// The ticket is of an earlier database generation: evidence only, its
    /// receipt if this database holds one.
    Timeline(Option<Receipt>),
    Expired,
    /// A current, unexpired ticket without a row: never a fresh operation.
    Missing,
    PayloadMismatch,
    /// A verification-only ticket for a row with nothing bound yet.
    Unverified,
    /// A resolved operation with the same fingerprint: its receipt.
    Terminal(Receipt),
}

impl CreationAdmission {
    pub fn name(&self) -> &'static str {
        match self {
            CreationAdmission::Admitted { .. } => "admitted",
            CreationAdmission::NotFound => "not-found",
            CreationAdmission::Timeline(Some(_)) => "historical",
            CreationAdmission::Timeline(None) => "replaced-timeline",
            CreationAdmission::Expired => "expired",
            CreationAdmission::Missing => "missing",
            CreationAdmission::PayloadMismatch => "payload-mismatch",
            CreationAdmission::Unverified => "unverified",
            CreationAdmission::Terminal(_) => "terminal",
        }
    }
}

/// What the completion transaction decided.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CreationCompletion {
    /// This transaction created the category and committed its receipt.
    Committed(CategoryRow),
    /// This transaction recorded a definitive refusal; `fields` exist in
    /// this first response only and are never persisted.
    Rejected { code: &'static str, fields: Vec<FieldError> },
    Timeline(Option<Receipt>),
    Missing,
    PayloadMismatch,
    /// Already resolved: its receipt.
    Terminal(Receipt),
}

impl Write<'_> {
    fn creation_row(&self, claims: &Claims) -> Result<Option<Row>, PersistenceError> {
        Ok(self
            .conn
            .query_row(
                "SELECT operation_type, target_scope, state, fingerprint_version, payload_fingerprint,
                        admission_deadline, result_version, result_refs, outcome_code
                 FROM creation_operations WHERE operation_id = ?1 AND generation = ?2 AND owner_key = ?3",
                params![claims.operation_id, claims.generation, claims.owner_key],
                |row| {
                    Ok(Row {
                        operation_type: row.get(0)?,
                        target_scope: row.get(1)?,
                        state: row.get(2)?,
                        fingerprint_version: row.get(3)?,
                        payload_fingerprint: row.get(4)?,
                        admission_deadline: row.get(5)?,
                        result_version: row.get(6)?,
                        result_refs: row.get(7)?,
                        outcome_code: row.get(8)?,
                    })
                },
            )
            .optional()?)
    }

    fn creation_receipt(&self, claims: &Claims, row: Row) -> Result<Receipt, PersistenceError> {
        let result = match (row.state.as_str(), row.result_version, row.result_refs.as_deref()) {
            ("committed", Some(RESULT_VERSION), Some(refs)) => {
                Some(self.category_creation_result(claims.project, claims.operation_id(), refs)?)
            }
            ("committed", _, _) => Some(CreationResult::Unavailable),
            _ => None,
        };
        Ok(Receipt {
            state: row.state,
            outcome_code: row.outcome_code,
            result,
        })
    }

    fn timeline(&self, claims: &Claims) -> Result<Option<Receipt>, PersistenceError> {
        match self.creation_row(claims)? {
            Some(row) if row.operation_type == OPERATION_TYPE && row.target_scope == claims.target_scope => {
                Ok(Some(self.creation_receipt(claims, row)?))
            }
            _ => Ok(None),
        }
    }

    /// The admission transaction (see the module documentation).
    pub fn admit_category_creation(
        &self,
        claims: &Claims,
        fingerprint: &Fingerprint,
    ) -> Result<CreationAdmission, PersistenceError> {
        let at = super::super::now_ms();
        let row = self.creation_row(claims)?;
        if row
            .as_ref()
            .is_some_and(|row| row.operation_type != OPERATION_TYPE || row.target_scope != claims.target_scope)
        {
            return Ok(CreationAdmission::NotFound);
        }
        if claims.generation != self.generation {
            return Ok(CreationAdmission::Timeline(match row {
                Some(row) => Some(self.creation_receipt(claims, row)?),
                None => None,
            }));
        }
        let Some(row) = row else {
            return Ok(if at >= claims.admission_deadline {
                CreationAdmission::Expired
            } else {
                CreationAdmission::Missing
            });
        };
        if row.state == "issued" {
            if at >= row.admission_deadline {
                return Ok(CreationAdmission::Expired);
            }
            if claims.capability != Capability::Deliver {
                return Ok(CreationAdmission::Unverified);
            }
            let bound = self
                .conn
                .query_row(
                    &format!(
                        "UPDATE creation_operations
                         SET state = 'accepted', fingerprint_version = ?6, payload_fingerprint = ?7,
                             accepted_at = ?8, updated_at = ?8
                         WHERE {IDENTITY} AND state = 'issued' AND admission_deadline > ?8
                           AND issued_at <= ?8 AND generation = {CURRENT_GENERATION}
                         RETURNING 1"
                    ),
                    params![
                        claims.operation_id,
                        claims.generation,
                        claims.owner_key,
                        OPERATION_TYPE,
                        claims.target_scope,
                        fingerprint.version,
                        fingerprint.digest,
                        at
                    ],
                    |_| Ok(()),
                )
                .optional()?;
            return match bound {
                Some(()) => Ok(CreationAdmission::Admitted { newly_bound: true }),
                None => Err(PersistenceError::Conflict(format!(
                    "creation operation {} could not be bound although it is issued and unexpired",
                    claims.operation_id
                ))),
            };
        }
        let matches = fingerprint.matches(row.fingerprint_version, row.payload_fingerprint.as_deref());
        if row.state == "accepted" {
            return Ok(if matches {
                CreationAdmission::Admitted { newly_bound: false }
            } else {
                CreationAdmission::PayloadMismatch
            });
        }
        if (row.state == "closed" && row.payload_fingerprint.is_none()) || matches {
            return Ok(CreationAdmission::Terminal(self.creation_receipt(claims, row)?));
        }
        Ok(CreationAdmission::PayloadMismatch)
    }

    /// The completion transaction (see the module documentation).
    pub fn complete_category_creation(
        &self,
        claims: &Claims,
        fingerprint: &Fingerprint,
        intent: &Intent,
    ) -> Result<CreationCompletion, PersistenceError> {
        let at = super::super::now_ms();
        if claims.generation != self.generation {
            return Ok(CreationCompletion::Timeline(self.timeline(claims)?));
        }
        let Some(row) = self
            .creation_row(claims)?
            .filter(|row| row.operation_type == OPERATION_TYPE && row.target_scope == claims.target_scope)
        else {
            return Ok(CreationCompletion::Missing);
        };
        if !fingerprint.matches(row.fingerprint_version, row.payload_fingerprint.as_deref()) {
            return Ok(CreationCompletion::PayloadMismatch);
        }
        if row.state != "accepted" {
            return Ok(CreationCompletion::Terminal(self.creation_receipt(claims, row)?));
        }

        self.conn.execute_batch("SAVEPOINT category_creation")?;
        let created = match ValidCategory::new(&intent.display_name, &intent.directory_slug) {
            Err(fields) => Err((CATEGORY_INVALID, fields)),
            Ok(category) => match self.append_disabled_category(claims.project, &category)? {
                Ok(row) => Ok(row),
                Err(Refused::ProjectNotFound) => Err((PROJECT_NOT_FOUND, Vec::new())),
                Err(Refused::ProjectArchived) => Err((PROJECT_ARCHIVED, Vec::new())),
                Err(Refused::SlugTaken) => Err((
                    CATEGORY_SLUG_TAKEN,
                    vec![FieldError {
                        field: "directorySlug",
                        message: SLUG_TAKEN_MESSAGE,
                    }],
                )),
                Err(Refused::Invalid(fields)) => Err((CATEGORY_INVALID, fields)),
                Err(Refused::CategoryNotFound) => {
                    return Err(PersistenceError::Conflict("an append found no category to refuse".to_owned()));
                }
            },
        };
        let category = match created {
            Ok(category) => category,
            Err((code, fields)) => {
                self.conn
                    .execute_batch("ROLLBACK TO category_creation; RELEASE category_creation")?;
                let rejected = self.resolve_creation(claims, fingerprint, at, "rejected", None, Some(code))?;
                if !rejected {
                    return Err(PersistenceError::Conflict(format!(
                        "the refusal of creation operation {} could not be recorded",
                        claims.operation_id
                    )));
                }
                return Ok(CreationCompletion::Rejected { code, fields });
            }
        };
        self.conn.execute(
            "INSERT INTO project_asset_category_creation_operations (category_id, operation_id) VALUES (?1, ?2)",
            params![category.id, claims.operation_id],
        )?;
        self.conn.execute_batch("RELEASE category_creation")?;
        // The application's canonical serialization (`serializeResultRefs`):
        // members in this order, no whitespace.
        let refs = format!(
            r#"[{{"kind":"{RESULT_KIND}","id":{},"key":"{}"}}]"#,
            category.id, claims.operation_id
        );
        if !self.resolve_creation(claims, fingerprint, at, "committed", Some(&refs), None)? {
            return Err(PersistenceError::Conflict(format!(
                "the receipt of creation operation {} could not be committed",
                claims.operation_id
            )));
        }
        Ok(CreationCompletion::Committed(category))
    }

    /// `accepted → committed` with `refs`, or `accepted → rejected` with
    /// `code`, for the same bound fingerprint, in the current generation:
    /// whether the guarded transition matched.
    fn resolve_creation(
        &self,
        claims: &Claims,
        fingerprint: &Fingerprint,
        at: i64,
        state: &str,
        refs: Option<&str>,
        code: Option<&str>,
    ) -> Result<bool, PersistenceError> {
        let changed = self.conn.execute(
            &format!(
                "UPDATE creation_operations
                 SET state = ?6, resolved_at = ?9, updated_at = ?9,
                     result_version = CASE WHEN ?10 IS NULL THEN NULL ELSE 1 END, result_refs = ?10, outcome_code = ?11
                 WHERE {IDENTITY} AND state = 'accepted'
                   AND fingerprint_version = ?7 AND payload_fingerprint = ?8
                   AND accepted_at <= ?9 AND generation = {CURRENT_GENERATION}"
            ),
            params![
                claims.operation_id,
                claims.generation,
                claims.owner_key,
                OPERATION_TYPE,
                claims.target_scope,
                state,
                fingerprint.version,
                fingerprint.digest,
                at,
                refs,
                code
            ],
        )?;
        Ok(changed == 1)
    }

    /// What the committed version-1 result references `refs` of creation
    /// operation `operation_id` in project `project` resolve to now (see
    /// "Results" in the module documentation): read in place, with no copy.
    pub fn category_creation_result(
        &self,
        project: i64,
        operation_id: &str,
        refs: &str,
    ) -> Result<CreationResult, PersistenceError> {
        let Some(id) = referenced_category(refs, operation_id) else {
            return Ok(CreationResult::Unavailable);
        };
        let found = self
            .conn
            .query_row(
                "SELECT c.id, c.project_id, c.display_name, c.display_order, c.enabled
                 FROM project_asset_categories c
                 JOIN project_asset_category_creation_operations o ON o.category_id = c.id
                 WHERE c.id = ?1 AND c.project_id = ?2 AND o.operation_id = ?3",
                params![id, project, operation_id],
                |row| {
                    Ok(CategoryRow {
                        id: row.get(0)?,
                        project_id: row.get(1)?,
                        display_name: row.get(2)?,
                        display_order: row.get(3)?,
                        enabled: row.get(4)?,
                    })
                },
            )
            .optional()?;
        Ok(found.map_or(CreationResult::Deleted, CreationResult::Available))
    }
}

/// The category id of `refs`, exactly the canonical single reference
/// `[{"kind":"project_asset_category","id":<id>,"key":"<operation_id>"}]`
/// with a positive safe integer id: what `serializeResultRefs` writes for
/// the application's adapter and the native completion writes alike.
/// `None` for any other text, another key above all.
fn referenced_category(refs: &str, operation_id: &str) -> Option<i64> {
    let rest = refs.strip_prefix(r#"[{"kind":""#)?.strip_prefix(RESULT_KIND)?.strip_prefix(r#"","id":"#)?;
    let digits = rest.find(|c: char| !c.is_ascii_digit()).map_or(rest, |end| &rest[..end]);
    let rest = rest[digits.len()..].strip_prefix(r#","key":""#)?.strip_prefix(operation_id)?;
    if rest != r#""}]"# || digits.starts_with('0') {
        return None;
    }
    digits.parse::<i64>().ok().filter(|id| (1..=MAX_SAFE_INTEGER).contains(id))
}
