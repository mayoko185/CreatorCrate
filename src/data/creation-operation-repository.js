/**
 * ID-01 — persistence for the shared creation-operation ledger
 * (migrations/049_add_creation_operations.sql).
 *
 * Every primitive is a single guarded SQL statement (or a guarded statement
 * followed by a read-only classification), so it is atomic on its own and
 * participates in whatever transaction the caller already holds: it never
 * BEGINs, COMMITs or opens a savepoint. A caller that combines a ledger
 * transition with domain writes (ID-02) must run both inside one writer
 * transaction (`db.transaction(...).immediate()`), so the domain write and the
 * receipt commit or roll back together.
 *
 * Every write re-reads the database generation from app_meta inside the same
 * statement. The generation is never cached in memory, so a repository bound
 * to a replaced or obsolete connection cannot authorize a write against the
 * current timeline, and an operation issued in an earlier timeline can never
 * be admitted, committed, rejected or closed after a restore.
 *
 * Transitions are also guarded by the full operation identity (id, generation,
 * owner, type, target scope): a caller can only move an operation it already
 * proved it owns. Database triggers additionally refuse illegal transitions,
 * changes to terminal receipts, rebinding of payload identity and deletion of
 * admitted or terminal rows, whatever SQL is issued.
 */

export const CREATION_GENERATION_META_KEY = 'creation_operation_generation';

export const CREATION_OPERATION_STATES = Object.freeze(['issued', 'accepted', 'committed', 'rejected', 'closed']);
export const TERMINAL_CREATION_OPERATION_STATES = Object.freeze(['committed', 'rejected', 'closed']);

export const RESULT_REFS_VERSION = 1;
export const MAX_RESULT_REFS = 8;
export const MAX_RESULT_REFS_BYTES = 1024;
export const MAX_CLEANUP_BATCH = 500;

const HEX_128 = /^[0-9a-f]{32}$/;
const HEX_256 = /^[0-9a-f]{64}$/;
const OPERATION_TYPE = /^[a-z][a-z0-9._-]{0,63}$/;
const TARGET_SCOPE = /^[a-z0-9][a-z0-9:._/-]{0,199}$/;
const OUTCOME_CODE = /^[A-Z][A-Z0-9_]{0,63}$/;
const RESULT_KIND = /^[a-z][a-z0-9_]{0,31}$/;
const RESULT_KEY = /^[A-Za-z0-9._:-]{1,128}$/;
const RESULT_REF_FIELDS = new Set(['kind', 'id', 'key']);

export class CreationOperationValidationError extends Error {
  constructor(message) {
    super(message);
    this.name = 'CreationOperationValidationError';
  }
}

/** A persisted row or the generation record violates its stored contract. */
export class CreationOperationIntegrityError extends Error {
  constructor(message) {
    super(message);
    this.name = 'CreationOperationIntegrityError';
  }
}

function fail(message) {
  throw new CreationOperationValidationError(message);
}

export function isCreationOperationId(value) {
  return typeof value === 'string' && HEX_128.test(value);
}

export function isCreationGeneration(value) {
  return typeof value === 'string' && HEX_128.test(value);
}

export function isCreationOwnerKey(value) {
  return typeof value === 'string' && HEX_256.test(value);
}

export function isCreationOperationType(value) {
  return typeof value === 'string' && OPERATION_TYPE.test(value);
}

export function isCreationTargetScope(value) {
  return typeof value === 'string' && TARGET_SCOPE.test(value);
}

function requireTimestamp(value, name) {
  if (!Number.isSafeInteger(value) || value < 0) fail(`${name} must be a non-negative integer timestamp.`);
  return value;
}

function requireIdentity({ operationId, generation, ownerKey, operationType, targetScope } = {}) {
  if (!isCreationOperationId(operationId)) fail('operationId is invalid.');
  if (!isCreationGeneration(generation)) fail('generation is invalid.');
  if (!isCreationOwnerKey(ownerKey)) fail('ownerKey is invalid.');
  if (!isCreationOperationType(operationType)) fail('operationType is invalid.');
  if (!isCreationTargetScope(targetScope)) fail('targetScope is invalid.');
  return { operationId, generation, ownerKey, operationType, targetScope };
}

function requireFingerprint(fingerprintVersion, payloadFingerprint) {
  if (!Number.isSafeInteger(fingerprintVersion) || fingerprintVersion < 1 || fingerprintVersion > 255) {
    fail('fingerprintVersion is invalid.');
  }
  if (typeof payloadFingerprint !== 'string' || !HEX_256.test(payloadFingerprint)) {
    fail('payloadFingerprint is invalid.');
  }
}

function requireOutcomeCode(outcomeCode) {
  if (typeof outcomeCode !== 'string' || !OUTCOME_CODE.test(outcomeCode)) fail('outcomeCode is invalid.');
  return outcomeCode;
}

/**
 * Validate and canonically serialize version-1 result references: an array
 * of 1..MAX_RESULT_REFS `{ kind, id, key? }` objects. `kind` names a domain
 * entity type, `id` is its positive integer identity and the optional `key`
 * is a stable discriminator a domain adapter needs when its numeric ids can be
 * reused. Never arbitrary JSON: unknown fields, other shapes and oversized
 * serializations are refused.
 *
 * @returns {string} canonical JSON
 */
export function serializeResultRefs(resultVersion, resultRefs) {
  if (resultVersion !== RESULT_REFS_VERSION) fail('resultVersion is not supported.');
  if (!Array.isArray(resultRefs) || resultRefs.length < 1 || resultRefs.length > MAX_RESULT_REFS) {
    fail(`resultRefs must contain between 1 and ${MAX_RESULT_REFS} references.`);
  }
  const canonical = resultRefs.map((ref) => {
    if (!ref || typeof ref !== 'object' || Array.isArray(ref)) fail('resultRefs entries must be objects.');
    for (const field of Object.keys(ref)) {
      if (!RESULT_REF_FIELDS.has(field)) fail('resultRefs entries contain an unsupported field.');
    }
    if (typeof ref.kind !== 'string' || !RESULT_KIND.test(ref.kind)) fail('resultRefs kind is invalid.');
    if (!Number.isSafeInteger(ref.id) || ref.id < 1) fail('resultRefs id is invalid.');
    if (ref.key !== undefined && (typeof ref.key !== 'string' || !RESULT_KEY.test(ref.key))) {
      fail('resultRefs key is invalid.');
    }
    return ref.key === undefined ? { kind: ref.kind, id: ref.id } : { kind: ref.kind, id: ref.id, key: ref.key };
  });
  const serialized = JSON.stringify(canonical);
  if (Buffer.byteLength(serialized, 'utf8') > MAX_RESULT_REFS_BYTES) fail('resultRefs are too large.');
  return serialized;
}

function parsePersistedResultRefs(resultVersion, serialized) {
  if (resultVersion === null && serialized === null) return null;
  try {
    const parsed = JSON.parse(serialized);
    serializeResultRefs(resultVersion, parsed);
    return Object.freeze(parsed.map((ref) => Object.freeze(ref)));
  } catch {
    throw new CreationOperationIntegrityError('A creation receipt carries invalid result references.');
  }
}

function mapRow(row) {
  if (!row) return null;
  return Object.freeze({
    operationId: row.operation_id,
    generation: row.generation,
    ownerKey: row.owner_key,
    operationType: row.operation_type,
    targetScope: row.target_scope,
    state: row.state,
    fingerprintVersion: row.fingerprint_version,
    payloadFingerprint: row.payload_fingerprint,
    issuedAt: row.issued_at,
    admissionDeadline: row.admission_deadline,
    acceptedAt: row.accepted_at,
    resolvedAt: row.resolved_at,
    updatedAt: row.updated_at,
    resultVersion: row.result_version,
    resultRefs: parsePersistedResultRefs(row.result_version, row.result_refs),
    outcomeCode: row.outcome_code,
  });
}

const COLUMNS = `operation_id, generation, owner_key, operation_type, target_scope, state,
  fingerprint_version, payload_fingerprint, issued_at, admission_deadline, accepted_at,
  resolved_at, updated_at, result_version, result_refs, outcome_code`;

const CURRENT_GENERATION_SQL = `(SELECT value FROM app_meta WHERE key = '${CREATION_GENERATION_META_KEY}')`;

const IDENTITY_GUARD = `operation_id = @operationId AND generation = @generation
  AND owner_key = @ownerKey AND operation_type = @operationType AND target_scope = @targetScope`;

const OWNER_SCOPE = 'owner_key = @ownerKey AND operation_type = @operationType AND target_scope = @targetScope';

// ID-F2 — recovery traversal rank (orchestrator RECOVERY_RANKS): admitted
// unresolved, then unused deliverable, then everything else. Evaluated
// against the generation read in the same statement and the caller's clock.
const RECOVERY_RANK_SQL = `CASE
    WHEN state = 'accepted' AND generation = ${CURRENT_GENERATION_SQL} THEN 0
    WHEN state = 'issued' AND generation = ${CURRENT_GENERATION_SQL} AND admission_deadline > @now THEN 1
    ELSE 2 END`;

/** Rows per page a repository traversal may return (the orchestrator caps lower). */
export const MAX_RECOVERY_PAGE = 100;

/**
 * Read the database generation. Throws CreationOperationIntegrityError when
 * the record is absent or malformed (a migrated database always has one).
 */
export function readCreationGeneration(db) {
  const value = db.prepare('SELECT value FROM app_meta WHERE key = ?').pluck().get(CREATION_GENERATION_META_KEY);
  if (!isCreationGeneration(value)) {
    throw new CreationOperationIntegrityError('The database creation generation is missing or invalid.');
  }
  return value;
}

/**
 * Managed-restore boundary (backup-service prepareStagedRestore): give the
 * staged replacement database a fresh, never-before-used generation before it
 * is published. Run on the staged connection after its migrations, so a
 * pre-ledger backup is migrated first and then rotated like any other.
 * Receipts in the snapshot are kept and become historical evidence of the
 * generation they were issued in; none of them can authorize a write again.
 *
 * @param {import('better-sqlite3').Database} db - staged connection
 * @param {{ randomBytes: (size: number) => Buffer }} deps
 * @returns {{ previous: string, generation: string }}
 */
export function rotateCreationGenerationForRestore(db, { randomBytes }) {
  const previous = readCreationGeneration(db);
  let generation;
  do {
    generation = randomBytes(16).toString('hex');
  } while (generation === previous);
  if (!isCreationGeneration(generation)) {
    throw new CreationOperationIntegrityError('The generated creation generation is invalid.');
  }
  const changes = db.prepare('UPDATE app_meta SET value = ? WHERE key = ? AND value = ?')
    .run(generation, CREATION_GENERATION_META_KEY, previous).changes;
  if (changes !== 1) {
    throw new CreationOperationIntegrityError('The creation generation could not be rotated.');
  }
  return { previous, generation };
}

/**
 * @param {import('better-sqlite3').Database} db
 */
export function createCreationOperationRepository(db) {
  // Statements are prepared on first use, so building an application graph
  // around a connection costs nothing until creation operations are used.
  let statements = null;
  function stmts() {
    statements ??= {
      generation: db.prepare(`SELECT ${CURRENT_GENERATION_SQL} AS generation`).pluck(),
      insert: db.prepare(`
        INSERT INTO creation_operations
          (operation_id, generation, owner_key, operation_type, target_scope, state,
           issued_at, admission_deadline, updated_at)
        SELECT @operationId, @generation, @ownerKey, @operationType, @targetScope, 'issued',
          @issuedAt, @admissionDeadline, @issuedAt
        WHERE ${CURRENT_GENERATION_SQL} = @generation
        RETURNING ${COLUMNS}`),
      findOwned: db.prepare(`SELECT ${COLUMNS} FROM creation_operations
        WHERE operation_id = ? AND generation = ? AND owner_key = ?`),
      findForIdentity: db.prepare(`SELECT ${COLUMNS} FROM creation_operations WHERE ${IDENTITY_GUARD}`),
      listForOwnerScope: db.prepare(`SELECT ${COLUMNS} FROM creation_operations
        WHERE owner_key = @ownerKey AND operation_type = @operationType AND target_scope = @targetScope
        ORDER BY issued_at DESC, operation_id ASC LIMIT @limit`),
      findOwnedById: db.prepare(`SELECT ${COLUMNS} FROM creation_operations
        WHERE operation_id = ? AND owner_key = ?`),
      // ID-03: admitted-but-unresolved operations of one owner scope, listed
      // apart from the recency window so that many recent unused tickets or
      // receipts can never push them out of recovery. Served by the
      // owner-scope index (owner, type, scope, issued_at) in reverse order.
      listUnresolvedForOwnerScope: db.prepare(`SELECT ${COLUMNS} FROM creation_operations
        WHERE owner_key = @ownerKey AND operation_type = @operationType AND target_scope = @targetScope
          AND state = 'accepted' AND generation = ${CURRENT_GENERATION_SQL}
        ORDER BY issued_at DESC, operation_id ASC LIMIT @limit`),
      bind: db.prepare(`UPDATE creation_operations
        SET state = 'accepted', fingerprint_version = @fingerprintVersion,
            payload_fingerprint = @payloadFingerprint, accepted_at = @now, updated_at = @now
        WHERE ${IDENTITY_GUARD} AND state = 'issued' AND admission_deadline > @now
          AND issued_at <= @now AND generation = ${CURRENT_GENERATION_SQL}
        RETURNING ${COLUMNS}`),
      commit: db.prepare(`UPDATE creation_operations
        SET state = 'committed', resolved_at = @now, updated_at = @now,
            result_version = @resultVersion, result_refs = @resultRefs
        WHERE ${IDENTITY_GUARD} AND state = 'accepted'
          AND fingerprint_version = @fingerprintVersion AND payload_fingerprint = @payloadFingerprint
          AND accepted_at <= @now AND generation = ${CURRENT_GENERATION_SQL}
        RETURNING ${COLUMNS}`),
      reject: db.prepare(`UPDATE creation_operations
        SET state = 'rejected', resolved_at = @now, updated_at = @now, outcome_code = @outcomeCode
        WHERE ${IDENTITY_GUARD} AND state = 'accepted'
          AND fingerprint_version = @fingerprintVersion AND payload_fingerprint = @payloadFingerprint
          AND accepted_at <= @now AND generation = ${CURRENT_GENERATION_SQL}
        RETURNING ${COLUMNS}`),
      close: db.prepare(`UPDATE creation_operations
        SET state = 'closed', resolved_at = @now, updated_at = @now, outcome_code = @outcomeCode
        WHERE ${IDENTITY_GUARD} AND state = @expectedState
          AND issued_at <= @now AND (accepted_at IS NULL OR accepted_at <= @now)
          AND generation = ${CURRENT_GENERATION_SQL}
        RETURNING ${COLUMNS}`),
      // ID-F2: one rank of the keyset traversal. Newest first, operation id
      // ascending as the unique tie-breaker; `@hasAfter = 1` continues
      // strictly after (@afterIssuedAt, @afterId) within this rank.
      pageRank: db.prepare(`SELECT ${COLUMNS} FROM creation_operations
        WHERE ${OWNER_SCOPE} AND (${RECOVERY_RANK_SQL}) = @rank
          AND (@hasAfter = 0 OR issued_at < @afterIssuedAt
            OR (issued_at = @afterIssuedAt AND operation_id > @afterId))
        ORDER BY issued_at DESC, operation_id ASC LIMIT @limit`),
      countAttention: db.prepare(`SELECT
          COALESCE(SUM(CASE WHEN (${RECOVERY_RANK_SQL}) = 0 THEN 1 ELSE 0 END), 0) AS accepted,
          COALESCE(SUM(CASE WHEN (${RECOVERY_RANK_SQL}) = 1 THEN 1 ELSE 0 END), 0) AS unused
        FROM creation_operations WHERE ${OWNER_SCOPE} AND state IN ('accepted', 'issued')`),
      cleanup: db.prepare(`DELETE FROM creation_operations
        WHERE state = 'issued' AND admission_deadline <= @now
          AND operation_id IN (
            SELECT operation_id FROM creation_operations
            WHERE state = 'issued' AND admission_deadline <= @now
            ORDER BY admission_deadline ASC, operation_id ASC LIMIT @limit)`),
    };
    return statements;
  }

  // After a guarded transition matched nothing: report why, from the row the
  // caller is entitled to see (same identity), without changing anything.
  function classifyRefusal(identity, extra = () => null) {
    const row = mapRow(stmts().findForIdentity.get(identity));
    if (!row) return { status: 'missing', operation: null };
    if (stmts().generation.get() !== row.generation) return { status: 'generation-fenced', operation: row };
    return extra(row) ?? { status: row.state, operation: row };
  }

  function requireNow(now) {
    return requireTimestamp(now, 'now');
  }

  return {
    /** Current database generation, read from app_meta (never cached). */
    getCurrentGeneration() {
      const value = stmts().generation.get();
      if (!isCreationGeneration(value)) {
        throw new CreationOperationIntegrityError('The database creation generation is missing or invalid.');
      }
      return value;
    },

    /**
     * Insert a new issued operation in the current generation.
     * @returns {{ status: 'issued', operation } | { status: 'generation-fenced', operation: null }}
     * Throws on invalid input or an operation id collision (a 128-bit random
     * id collision is a programming error, never a recoverable state).
     */
    insertIssued({ issuedAt, admissionDeadline, ...identity }) {
      const params = {
        ...requireIdentity(identity),
        issuedAt: requireTimestamp(issuedAt, 'issuedAt'),
        admissionDeadline: requireTimestamp(admissionDeadline, 'admissionDeadline'),
      };
      if (params.admissionDeadline <= params.issuedAt) fail('admissionDeadline must follow issuedAt.');
      const row = stmts().insert.get(params);
      return row
        ? { status: 'issued', operation: mapRow(row) }
        : { status: 'generation-fenced', operation: null };
    },

    /**
     * The operation with this id and generation, only when it belongs to
     * `ownerKey`; otherwise null (another owner's operation is
     * indistinguishable from an absent one).
     */
    findOwnedOperation({ operationId, generation, ownerKey }) {
      if (!isCreationOperationId(operationId) || !isCreationGeneration(generation) || !isCreationOwnerKey(ownerKey)) {
        fail('Operation lookup identity is invalid.');
      }
      return mapRow(stmts().findOwned.get(operationId, generation, ownerKey));
    },

    /**
     * ID-03: the operation with this id in any generation, only when it
     * belongs to `ownerKey` (operation_id is the primary key, so at most one
     * row). Another owner's operation is indistinguishable from an absent one.
     */
    findOwnedOperationById({ operationId, ownerKey }) {
      if (!isCreationOperationId(operationId) || !isCreationOwnerKey(ownerKey)) {
        fail('Operation lookup identity is invalid.');
      }
      return mapRow(stmts().findOwnedById.get(operationId, ownerKey));
    },

    /** ID-03: current-generation accepted operations of one owner scope, newest first. */
    listOwnerScopeUnresolved({ ownerKey, operationType, targetScope, limit = 20 }) {
      if (!isCreationOwnerKey(ownerKey) || !isCreationOperationType(operationType) || !isCreationTargetScope(targetScope)) {
        fail('Owner scope is invalid.');
      }
      if (!Number.isSafeInteger(limit) || limit < 1 || limit > 100) fail('limit must be between 1 and 100.');
      return stmts().listUnresolvedForOwnerScope.all({ ownerKey, operationType, targetScope, limit }).map(mapRow);
    },

    /**
     * ID-F2 — one bounded page of an owner scope's recovery traversal, in
     * rank order (see RECOVERY_RANK_SQL), newest first within a rank and
     * operation id ascending as the unique tie-breaker. `after` is the
     * position of the previous page's last row ({ rank, issuedAt,
     * operationId }) or null for the first page. Returns at most `limit`
     * rows, each with its rank, and `more` when at least one row follows.
     * Read-only; run it inside the caller's read transaction for a
     * consistent page.
     */
    pageOwnerScopeOperations({ ownerKey, operationType, targetScope, now, limit = 20, after = null }) {
      if (!isCreationOwnerKey(ownerKey) || !isCreationOperationType(operationType) || !isCreationTargetScope(targetScope)) {
        fail('Owner scope is invalid.');
      }
      requireTimestamp(now, 'now');
      if (!Number.isSafeInteger(limit) || limit < 1 || limit > MAX_RECOVERY_PAGE) {
        fail(`limit must be between 1 and ${MAX_RECOVERY_PAGE}.`);
      }
      if (after !== null && (![0, 1, 2].includes(after?.rank) || !Number.isSafeInteger(after.issuedAt) || after.issuedAt < 0
        || !isCreationOperationId(after.operationId))) {
        fail('Traversal position is invalid.');
      }
      const rows = [];
      // Read one row beyond the page so `more` is exact.
      for (let rank = after?.rank ?? 0; rank <= 2 && rows.length <= limit; rank += 1) {
        const continuing = after !== null && rank === after.rank;
        const found = stmts().pageRank.all({
          ownerKey, operationType, targetScope, now, rank,
          hasAfter: continuing ? 1 : 0,
          afterIssuedAt: continuing ? after.issuedAt : 0,
          afterId: continuing ? after.operationId : '',
          limit: limit + 1 - rows.length,
        });
        found.forEach((row) => rows.push({ rank, operation: mapRow(row) }));
      }
      return { rows: rows.slice(0, limit), more: rows.length > limit };
    },

    /**
     * ID-F2 — current totals of an owner scope's admitted unresolved
     * (`accepted`, rank 0) and unused deliverable (`issued`, rank 1)
     * operations. Read-only.
     */
    countOwnerScopeAttention({ ownerKey, operationType, targetScope, now }) {
      if (!isCreationOwnerKey(ownerKey) || !isCreationOperationType(operationType) || !isCreationTargetScope(targetScope)) {
        fail('Owner scope is invalid.');
      }
      requireTimestamp(now, 'now');
      const { accepted, unused } = stmts().countAttention.get({ ownerKey, operationType, targetScope, now });
      return { accepted, unused };
    },

    /** Most recent operations of one owner for one type and target scope. */
    listOwnerScopeOperations({ ownerKey, operationType, targetScope, limit = 20 }) {
      if (!isCreationOwnerKey(ownerKey) || !isCreationOperationType(operationType) || !isCreationTargetScope(targetScope)) {
        fail('Owner scope is invalid.');
      }
      if (!Number.isSafeInteger(limit) || limit < 1 || limit > 100) fail('limit must be between 1 and 100.');
      return stmts().listForOwnerScope.all({ ownerKey, operationType, targetScope, limit }).map(mapRow);
    },

    /**
     * issued → accepted: bind the payload identity, before the admission
     * deadline, in the current generation. Exactly one caller can bind an
     * operation (`status: 'accepted', bound: true`). Anything else reports the
     * current state without changing it:
     *   accepted + fingerprintMatches true/false, committed, rejected, closed,
     *   expired (still issued, deadline passed), generation-fenced, missing.
     */
    bindPayload({ fingerprintVersion, payloadFingerprint, now, ...identity }) {
      const params = { ...requireIdentity(identity), now: requireNow(now) };
      requireFingerprint(fingerprintVersion, payloadFingerprint);
      const row = stmts().bind.get({ ...params, fingerprintVersion, payloadFingerprint });
      if (row) return { status: 'accepted', bound: true, operation: mapRow(row) };
      return classifyRefusal(params, (current) => {
        if (current.state === 'issued') {
          return { status: current.admissionDeadline <= params.now ? 'expired' : 'issued', bound: false, operation: current };
        }
        if (current.payloadFingerprint === null) return null;
        return {
          status: current.state,
          bound: false,
          fingerprintMatches: current.fingerprintVersion === fingerprintVersion
            && current.payloadFingerprint === payloadFingerprint,
          operation: current,
        };
      });
    },

    /**
     * accepted → committed with durable, versioned result references, for the
     * same bound payload identity. Must run in the writer transaction that
     * committed the domain creation, so the receipt and the entity are atomic.
     */
    recordCommitted({ fingerprintVersion, payloadFingerprint, resultVersion, resultRefs, now, ...identity }) {
      const params = { ...requireIdentity(identity), now: requireNow(now) };
      requireFingerprint(fingerprintVersion, payloadFingerprint);
      const serialized = serializeResultRefs(resultVersion, resultRefs);
      const row = stmts().commit.get({
        ...params, fingerprintVersion, payloadFingerprint, resultVersion, resultRefs: serialized,
      });
      if (row) return { status: 'committed', transitioned: true, operation: mapRow(row) };
      return { transitioned: false, ...classifyRefusal(params) };
    },

    /**
     * accepted → rejected: an authoritative domain refusal proven not to have
     * committed. Callers must never record this for an unclassified failure
     * (generic 500, dropped connection, malformed response).
     */
    recordRejected({ fingerprintVersion, payloadFingerprint, outcomeCode, now, ...identity }) {
      const params = { ...requireIdentity(identity), now: requireNow(now) };
      requireFingerprint(fingerprintVersion, payloadFingerprint);
      const row = stmts().reject.get({
        ...params, fingerprintVersion, payloadFingerprint, outcomeCode: requireOutcomeCode(outcomeCode),
      });
      if (row) return { status: 'rejected', transitioned: true, operation: mapRow(row) };
      return { transitioned: false, ...classifyRefusal(params) };
    },

    /**
     * issued|accepted → closed: durably fence the operation so no later
     * delivery can start it. `expectedState` names the state the caller
     * observed; closing an accepted operation is only correct when the caller
     * has proven no execution of it is in flight or can still commit.
     */
    close({ expectedState, outcomeCode, now, ...identity }) {
      if (expectedState !== 'issued' && expectedState !== 'accepted') fail('expectedState must be issued or accepted.');
      const params = { ...requireIdentity(identity), now: requireNow(now) };
      const row = stmts().close.get({ ...params, expectedState, outcomeCode: requireOutcomeCode(outcomeCode) });
      if (row) return { status: 'closed', transitioned: true, operation: mapRow(row) };
      return { transitioned: false, ...classifyRefusal(params) };
    },

    /**
     * Delete at most `limit` unused tickets whose admission deadline has
     * passed. One statement: a row admitted concurrently is no longer
     * 'issued' and survives; admitted and terminal rows are never selected
     * (and a trigger refuses their deletion regardless). Rows of any
     * generation qualify; an earlier-generation issued row is never
     * executable anyway. Returns the number removed.
     */
    deleteExpiredUnadmitted({ now, limit = 100 }) {
      requireNow(now);
      if (!Number.isSafeInteger(limit) || limit < 1 || limit > MAX_CLEANUP_BATCH) {
        fail(`limit must be between 1 and ${MAX_CLEANUP_BATCH}.`);
      }
      return stmts().cleanup.run({ now, limit }).changes;
    },
  };
}
