/**
 * ID-02 — transactional orchestration of idempotent creation operations.
 *
 * Builds on the ID-01 ledger (creation-operation-repository.js) and identity
 * service (creation-operation-service.js); it adds no ledger, ticket or
 * fingerprint mechanism of its own. Transport (HTTP) presentation lives in
 * routes/creation-operations.js; this module returns typed dispositions only.
 *
 * A keyed creation delivery is two durable steps on the graph's one SQLite
 * connection, each its own writer (`BEGIN IMMEDIATE`) transaction:
 *
 *   A. admission  — under the writer lock: current generation, ticket
 *      identity/owner/type/scope, current row; the first-admission deadline
 *      only while still `issued`; refuse a different fingerprint; bind the
 *      fingerprint (issued → accepted). COMMIT. The accepted payload identity
 *      now survives anything that happens to step B.
 *   B. completion — under the writer lock again: re-read the row, generation,
 *      owner/type/scope and the bound fingerprint; a resolved row returns its
 *      receipt; only an `accepted` row executes. The domain graph and the
 *      committed receipt are written in this one transaction. A controlled
 *      refusal (CreationRefusal) is confined to a savepoint, rolled back, and
 *      recorded as a definitive `rejected` receipt; any other error rolls the
 *      whole transaction back and leaves the row `accepted` (retryable).
 *
 * The writer lock is the serialization mechanism: two deliveries may both pass
 * A, but only the one that re-checks under B's lock while the row is still
 * `accepted` can execute; the next sees the receipt. Close takes the same lock,
 * so it is ordered before or after a whole execution, never inside one.
 *
 * Adapters execute synchronously inside the transaction. better-sqlite3 commits
 * when the callback returns, so deferred work must never reach the database.
 * ID-F1: adapters never receive the raw connection. `create` gets a write
 * handle leased only for Transaction B and every other hook a read-only
 * handle leased for that one call (creation-execution-scope.js); each lease
 * is revoked synchronously as the hook returns or throws, so a continuation
 * the adapter scheduled — a returned Promise or thenable, a microtask, a
 * timer — finds the handle, its statements and its nested transaction
 * functions dead. A thenable result additionally aborts (and rolls back)
 * the execution, and its eventual settlement is logged, not executed.
 *
 * ID-F1: an admission is an opaque, orchestrator-owned handle. The admitted
 * claims, fingerprint bytes, a detached snapshot of the canonical intent and
 * the authorization context snapshot (ID-F3: deep-copied, deep-frozen, auth
 * narrowed to enabled/authenticated/username and bound to the owner key) are
 * held privately (WeakMap) at the instant of canonicalization;
 * `complete` accepts only handles this orchestrator minted, and each
 * execution receives a fresh frozen copy of the snapshot, so no caller or
 * adapter can substitute content after its fingerprint was bound.
 *
 * L3-D2: a type whose adapter declares `completion: 'native'` is admitted
 * and completed by the native worker in its own two transactions, never by
 * steps A and B here. For it this orchestrator keeps the trust boundary
 * only: `verifyNativeDelivery` verifies the ticket and captures the
 * canonical intent and its fingerprint without opening any transaction, and
 * `completeNatively` hands them to the native delivery and presents the
 * worker's decision as the usual typed disposition. Issuance, status,
 * recovery, Close and listing are unchanged for it: each is one transaction
 * of its own whose guarded transitions the native transactions recheck.
 */
import {
  CreationOperationIntegrityError,
  isCreationOperationType,
  isCreationTargetScope,
  MAX_RESULT_REFS,
} from '../data/creation-operation-repository.js';
import {
  creationOwnerSubject,
  encodeFingerprintFields,
  CreationOperationInputError,
  MAX_CREATION_TICKET_LENGTH,
} from './creation-operation-service.js';
import { openCreationDatabaseScope, withCreationDatabaseScope } from './creation-execution-scope.js';

export { CreationExecutionScopeError } from './creation-execution-scope.js';

/** Outcome code recorded when the owner fences an operation (Close). */
export const CLOSED_BY_OWNER = 'CLOSED_BY_OWNER';
/** Default and maximum size of one recovery listing page. */
export const DEFAULT_RECOVERY_LIMIT = 20;
export const MAX_RECOVERY_LIMIT = 50;
/**
 * ID-F2 — recovery listing traversal order. Every page is ordered by rank,
 * then newest first, then operation id (unique tie-breaker):
 *   0 admitted, unresolved (`accepted`, current generation)
 *   1 unused and still deliverable (`issued`, current generation, unexpired)
 *   2 everything else (receipts, expired unused, earlier timelines)
 * so neither unused tickets nor history can crowd an admitted operation out,
 * and history never crowds out an unused one.
 */
export const RECOVERY_RANKS = Object.freeze({ ACCEPTED: 0, UNUSED: 1, HISTORY: 2 });
const CURSOR_PREFIX = 'c1.';
const MAX_CURSOR_LENGTH = 160;
/** Expired unused tickets removed opportunistically per issuance. */
export const ISSUE_CLEANUP_BATCH = 25;
/** Adapter execution models. Only 'database' may be closed generically. */
export const CREATION_EXECUTION_MODELS = Object.freeze(['database', 'external']);
export const CREATION_KEY_ENFORCEMENT = Object.freeze(['optional', 'required']);

const OUTCOME_CODE = /^[A-Z][A-Z0-9_]{0,63}$/;
const FIELD_NAME = /^[A-Za-z][A-Za-z0-9_.[\]-]{0,63}$/;
const MAX_REFUSAL_FIELDS = 32;
const MAX_REFUSAL_MESSAGE = 300;
/**
 * Outcome code of the operator's separately confirmed no-effect closure after
 * a declared irrecoverable pepper loss (NAA-WP7-C-D08), written only by the
 * native offline replacement before replacement authority is operational.
 * Reserved so no adapter can produce it.
 */
export const CLOSED_AFTER_PEPPER_LOSS = 'CLOSED_AFTER_PEPPER_LOSS';
const RESERVED_OUTCOME_CODES = new Set([CLOSED_BY_OWNER, CLOSED_AFTER_PEPPER_LOSS]);

/**
 * A controlled, definitive domain refusal thrown by an adapter's `create`.
 * `code` must be one of the adapter's declared `refusalCodes`; it is the only
 * part persisted (as the receipt's outcome code). `fields` is bounded field
 * feedback returned in the first response only and never persisted.
 */
export class CreationRefusal extends Error {
  constructor(code, { fields = null, message = 'The submission was refused.' } = {}) {
    super(message);
    this.name = 'CreationRefusal';
    this.code = code;
    this.fields = fields;
  }
}

/**
 * Thrown by an adapter's `canonicalize` when a request is malformed beyond
 * what its intent can express. Nothing is admitted; the ticket stays usable.
 */
export class CreationInputError extends Error {
  constructor(message = 'The submission is malformed.', { fields = null } = {}) {
    super(message);
    this.name = 'CreationInputError';
    this.fields = fields;
  }
}

/** An adapter broke the orchestration contract (programming error). */
export class CreationAdapterContractError extends Error {
  constructor(message) {
    super(message);
    this.name = 'CreationAdapterContractError';
  }
}

/**
 * `complete` was given something that is not an admission this orchestrator
 * minted (forged, copied, or from another orchestrator or database).
 */
export class CreationAdmissionError extends Error {
  constructor(message = 'Unknown creation admission.') {
    super(message);
    this.name = 'CreationAdmissionError';
  }
}

const MAX_INTENT_DEPTH = 32;
const MAX_INTENT_NODES = 10000;

/**
 * Detached deep copy of a canonical intent. Intents are plain data: null,
 * booleans, finite numbers, bigints, strings, arrays, plain objects and
 * binary values (Buffer / Uint8Array, copied byte for byte). Anything else
 * (functions, class instances, getters' live state, cycles) is an adapter
 * contract error, because it could not be detached from the caller's input.
 * `freeze` deep-freezes the copy's arrays and objects (binary copies are
 * fresh but cannot be frozen).
 */
function detachIntent(value, { freeze }) {
  let nodes = 0;
  const seen = new Set();
  function copy(item, depth) {
    nodes += 1;
    if (nodes > MAX_INTENT_NODES || depth > MAX_INTENT_DEPTH) {
      throw new CreationAdapterContractError('canonicalize() intent is too large or deep.');
    }
    if (item === null || typeof item === 'string' || typeof item === 'boolean' || typeof item === 'bigint') return item;
    if (typeof item === 'number') {
      if (!Number.isFinite(item)) throw new CreationAdapterContractError('canonicalize() intent numbers must be finite.');
      return item;
    }
    if (typeof item !== 'object') throw new CreationAdapterContractError('canonicalize() intent must be plain data.');
    if (seen.has(item)) throw new CreationAdapterContractError('canonicalize() intent must not be cyclic.');
    if (Buffer.isBuffer(item)) return Buffer.from(item);
    if (item instanceof Uint8Array) return new Uint8Array(item);
    seen.add(item);
    let out;
    if (Array.isArray(item)) {
      out = [];
      for (let i = 0; i < item.length; i += 1) {
        if (!Object.prototype.hasOwnProperty.call(item, i)) throw new CreationAdapterContractError('canonicalize() intent arrays must be dense.');
        out.push(copy(item[i], depth + 1));
      }
    } else {
      const proto = Object.getPrototypeOf(item);
      if (proto !== Object.prototype && proto !== null) {
        throw new CreationAdapterContractError('canonicalize() intent objects must be plain objects.');
      }
      out = {};
      for (const key of Reflect.ownKeys(item)) {
        if (typeof key !== 'string') throw new CreationAdapterContractError('canonicalize() intent keys must be strings.');
        const descriptor = Object.getOwnPropertyDescriptor(item, key);
        if (!('value' in descriptor)) throw new CreationAdapterContractError('canonicalize() intent must not use accessors.');
        if (!descriptor.enumerable) continue;
        // defineProperty, so a "__proto__" key stays data, never a prototype.
        Object.defineProperty(out, key, {
          value: copy(descriptor.value, depth + 1), enumerable: true, writable: true, configurable: true,
        });
      }
    }
    seen.delete(item);
    return freeze ? Object.freeze(out) : out;
  }
  return copy(value, 0);
}

/**
 * A request's authorization context could not be captured: it carried
 * something other than the supported plain-data shape (programming error of
 * the integrating route; nothing was issued, admitted or executed).
 */
export class CreationContextError extends Error {
  constructor(message = 'Unsupported creation authorization context.') {
    super(message);
    this.name = 'CreationContextError';
  }
}

const MAX_CONTEXT_DEPTH = 8;
const MAX_CONTEXT_NODES = 256;
const MAX_CONTEXT_USERNAME = 256;
// The only authentication values an adapter or the orchestrator ever reads.
// Everything else on the request's auth object (the session's CSRF secret,
// any future field) is deliberately not captured.
const AUTH_BOOLEAN_FIELDS = Object.freeze(['enabled', 'authenticated']);

function isPlainObject(value) {
  if (value === null || typeof value !== 'object' || Array.isArray(value)) return false;
  const proto = Object.getPrototypeOf(value);
  return proto === Object.prototype || proto === null;
}

function ownDataValue(object, key) {
  const descriptor = Object.getOwnPropertyDescriptor(object, key);
  if (!descriptor) return undefined;
  if (!('value' in descriptor)) throw new CreationContextError('Creation context must not use accessors.');
  return descriptor.value;
}

/** Narrow, owned copy of the request's authentication state. */
function snapshotAuth(auth) {
  if (auth === undefined || auth === null) return null;
  if (!isPlainObject(auth)) throw new CreationContextError('Creation context auth must be a plain object.');
  const out = {};
  for (const field of AUTH_BOOLEAN_FIELDS) {
    const value = ownDataValue(auth, field);
    if (value === undefined) continue;
    if (typeof value !== 'boolean') throw new CreationContextError(`Creation context auth.${field} must be a boolean.`);
    out[field] = value;
  }
  const username = ownDataValue(auth, 'username');
  if (username !== undefined) {
    if (typeof username !== 'string' || username.length > MAX_CONTEXT_USERNAME) {
      throw new CreationContextError('Creation context auth.username must be a bounded string.');
    }
    out.username = username;
  }
  return Object.freeze(out);
}

/**
 * ID-F3 — the privately owned, immutable authorization context of one
 * orchestration call. `auth` is narrowed to { enabled, authenticated,
 * username }; every other top-level value is detached, deep-frozen plain data
 * (null, booleans, finite numbers, strings, dense arrays, plain objects).
 * Functions, class instances (requests, sessions, database handles), binary
 * buffers, dates, collections, symbols, accessors and cycles are refused, so a
 * snapshot can never carry a mutable capability or alias caller-owned data.
 * The caller's objects are only read, never frozen.
 */
function snapshotContext(context) {
  if (context === undefined || context === null) return Object.freeze({});
  if (!isPlainObject(context)) throw new CreationContextError('Creation context must be a plain object.');
  let nodes = 0;
  const seen = new Set();
  function copy(item, depth) {
    nodes += 1;
    if (nodes > MAX_CONTEXT_NODES || depth > MAX_CONTEXT_DEPTH) throw new CreationContextError('Creation context is too large or deep.');
    if (item === null || typeof item === 'string' || typeof item === 'boolean') return item;
    if (typeof item === 'number') {
      if (!Number.isFinite(item)) throw new CreationContextError('Creation context numbers must be finite.');
      return item;
    }
    if (typeof item !== 'object') throw new CreationContextError('Creation context must be plain data.');
    if (seen.has(item)) throw new CreationContextError('Creation context must not be cyclic.');
    if (!Array.isArray(item) && !isPlainObject(item)) throw new CreationContextError('Creation context objects must be plain objects.');
    seen.add(item);
    let out;
    if (Array.isArray(item)) {
      out = [];
      for (const key of Reflect.ownKeys(item)) {
        if (key !== 'length' && (typeof key !== 'string' || !/^(0|[1-9][0-9]*)$/.test(key))) {
          throw new CreationContextError('Creation context arrays must not carry extra properties.');
        }
      }
      for (let i = 0; i < item.length; i += 1) {
        if (!Object.prototype.hasOwnProperty.call(item, i)) throw new CreationContextError('Creation context arrays must be dense.');
        out.push(copy(ownDataValue(item, i), depth + 1));
      }
    } else {
      out = {};
      for (const key of Reflect.ownKeys(item)) {
        if (typeof key !== 'string') throw new CreationContextError('Creation context keys must be strings.');
        const value = ownDataValue(item, key);
        if (!Object.getOwnPropertyDescriptor(item, key).enumerable || value === undefined) continue;
        const copied = depth === 0 && key === 'auth' ? snapshotAuth(value) : copy(value, depth + 1);
        if (copied === null && depth === 0 && key === 'auth') continue;
        Object.defineProperty(out, key, { value: copied, enumerable: true, writable: false, configurable: false });
      }
    }
    seen.delete(item);
    return Object.freeze(out);
  }
  return copy(context, 0);
}

function isAsyncFunction(fn) {
  return typeof fn === 'function' && fn.constructor?.name === 'AsyncFunction';
}

function isThenable(value) {
  return value !== null && (typeof value === 'object' || typeof value === 'function') && typeof value.then === 'function';
}

function isBusyError(error) {
  const code = typeof error?.code === 'string' ? error.code : '';
  return code.startsWith('SQLITE_BUSY') || code.startsWith('SQLITE_LOCKED');
}

function requireSync(adapter, name, { optional = false } = {}) {
  const fn = adapter[name];
  if (fn === undefined && optional) return;
  if (typeof fn !== 'function') throw new CreationAdapterContractError(`Adapter ${adapter.operationType} requires ${name}().`);
  if (isAsyncFunction(fn)) {
    throw new CreationAdapterContractError(`Adapter ${adapter.operationType} ${name}() must be synchronous.`);
  }
}

/**
 * Validate and freeze one domain adapter. See ARCHITECTURE.md, "Creation
 * orchestration (ID-02)", for the full contract.
 */
const CREATION_ISSUANCE_POLICIES = Object.freeze(['open', 'exclusive']);

export function defineCreationAdapter(adapter) {
  if (!adapter || typeof adapter !== 'object') throw new CreationAdapterContractError('Adapter must be an object.');
  if (!isCreationOperationType(adapter.operationType)) {
    throw new CreationAdapterContractError('Adapter operationType is invalid.');
  }
  const execution = adapter.execution ?? 'database';
  if (!CREATION_EXECUTION_MODELS.includes(execution)) throw new CreationAdapterContractError('Adapter execution model is invalid.');
  const keyEnforcement = adapter.keyEnforcement ?? 'optional';
  if (!CREATION_KEY_ENFORCEMENT.includes(keyEnforcement)) throw new CreationAdapterContractError('Adapter keyEnforcement is invalid.');
  // WP04A-F3: `issuance: 'exclusive'` makes every ordinary issuance of this
  // type (shared POST /creation-operations and native preparation alike) the
  // scoped check-and-issue of `issueExclusive`. Default 'open' keeps a type's
  // existing unrestricted issuance.
  const issuance = adapter.issuance ?? 'open';
  if (!CREATION_ISSUANCE_POLICIES.includes(issuance)) throw new CreationAdapterContractError('Adapter issuance policy is invalid.');
  const refusalCodes = new Set(adapter.refusalCodes ?? []);
  for (const code of refusalCodes) {
    if (typeof code !== 'string' || !OUTCOME_CODE.test(code) || RESERVED_OUTCOME_CODES.has(code)) {
      throw new CreationAdapterContractError('Adapter refusal code is invalid or reserved.');
    }
  }
  // `completion: 'native'`: the type's admission and completion belong to
  // the native worker (L3-D2). Such an adapter has no `create`; this
  // orchestrator only verifies its deliveries (`verifyNativeDelivery`) and
  // presents what the worker decided (`completeNatively`), and never admits
  // or completes one itself.
  const completion = adapter.completion ?? 'node';
  if (completion !== 'node' && completion !== 'native') {
    throw new CreationAdapterContractError('Adapter completion is invalid.');
  }
  if (completion === 'native' && (adapter.create !== undefined || execution !== 'database')) {
    throw new CreationAdapterContractError('A natively completed adapter has no create() and the database execution model.');
  }
  const required = completion === 'native'
    ? ['parseScope', 'authorizeScope', 'canonicalize', 'resolveResult', 'presentNativeResult']
    : ['parseScope', 'authorizeScope', 'canonicalize', 'create', 'resolveResult'];
  for (const name of required) requireSync(adapter, name);
  // ID-03 presentation hooks for the native recovery page (all optional):
  // describeScope({ db, scope, context }) → short label of the target, and
  // nativeFormLocation({ scope, operationId }) → a same-origin path of the
  // domain's native create form that can resume that operation (operation id
  // only; never the ticket).
  for (const name of ['afterFirstCommit', 'describeRefusal', 'resultLocation', 'closeEligibility',
    'describeScope', 'nativeFormLocation']) {
    requireSync(adapter, name, { optional: true });
  }
  if (adapter.label !== undefined && (typeof adapter.label !== 'string' || adapter.label.length === 0 || adapter.label.length > 80)) {
    throw new CreationAdapterContractError('Adapter label is invalid.');
  }
  if (execution !== 'database' && typeof adapter.closeEligibility !== 'function') {
    // Reserved for filesystem / durable-job packages: they must prove that an
    // accepted operation is safely unexecuted before it can be fenced.
    adapter = { ...adapter, closeEligibility: () => 'recovery-required' };
  }
  return Object.freeze({ ...adapter, execution, keyEnforcement, issuance, refusalCodes, completion });
}

function sanitizeRefusalFields(fields) {
  if (!fields || typeof fields !== 'object' || Array.isArray(fields)) return null;
  const out = {};
  let count = 0;
  for (const [name, message] of Object.entries(fields)) {
    if (count >= MAX_REFUSAL_FIELDS) break;
    if (!FIELD_NAME.test(name) || typeof message !== 'string') continue;
    out[name] = message.slice(0, MAX_REFUSAL_MESSAGE);
    count += 1;
  }
  return count > 0 ? out : null;
}

/**
 * Read the (unauthenticated) operation type and scope a ticket claims, only so
 * status/close can pick the adapter and then fully verify the ticket against
 * those values with verifyTicket (MAC, installation, owner). Returns null for
 * anything that is not shaped like a ticket.
 */
export function peekTicketTarget(ticket) {
  if (typeof ticket !== 'string' || ticket.length === 0 || ticket.length > MAX_CREATION_TICKET_LENGTH) return null;
  const parts = ticket.split('.');
  if (parts.length !== 3 || !/^[A-Za-z0-9_-]+$/.test(parts[1])) return null;
  try {
    const claims = JSON.parse(Buffer.from(parts[1], 'base64url').toString('utf8'));
    if (!Array.isArray(claims) || !isCreationOperationType(claims[4]) || !isCreationTargetScope(claims[5])) return null;
    return { operationType: claims[4], targetScope: claims[5] };
  } catch {
    return null;
  }
}

/**
 * ID-F2 — recovery listing continuation cursor: the position of the last row
 * of a page (rank, issued_at, operation id). Non-secret pagination metadata
 * only — never a ticket, owner key, fingerprint or payload — and it grants
 * nothing: every page is re-read under the request's own owner, type and
 * scope, so a cursor naming another owner's row only positions the caller's
 * own traversal.
 */
export function encodeRecoveryCursor({ rank, issuedAt, operationId }) {
  return `${CURSOR_PREFIX}${Buffer.from(JSON.stringify([rank, issuedAt, operationId]), 'utf8').toString('base64url')}`;
}

/** @returns {{ rank, issuedAt, operationId } | null} null when malformed */
export function decodeRecoveryCursor(cursor) {
  if (typeof cursor !== 'string' || cursor.length > MAX_CURSOR_LENGTH || !cursor.startsWith(CURSOR_PREFIX)) return null;
  const body = cursor.slice(CURSOR_PREFIX.length);
  if (!/^[A-Za-z0-9_-]+$/.test(body)) return null;
  try {
    const bytes = Buffer.from(body, 'base64url');
    if (bytes.toString('base64url') !== body) return null;
    const parsed = JSON.parse(bytes.toString('utf8'));
    if (!Array.isArray(parsed) || parsed.length !== 3) return null;
    const [rank, issuedAt, operationId] = parsed;
    if (![0, 1, 2].includes(rank) || !Number.isSafeInteger(issuedAt) || issuedAt < 0
      || typeof operationId !== 'string' || !/^[0-9a-f]{32}$/.test(operationId)) return null;
    return { rank, issuedAt, operationId };
  } catch {
    return null;
  }
}

/** Public, bounded projection of a ledger row (no owner key or fingerprint). */
function describeOperation(operation, currentGeneration) {
  if (!operation) return null;
  return {
    operationId: operation.operationId,
    operationType: operation.operationType,
    scope: operation.targetScope,
    state: operation.state,
    currentTimeline: operation.generation === currentGeneration,
    issuedAt: operation.issuedAt,
    admissionDeadline: operation.admissionDeadline,
    acceptedAt: operation.acceptedAt,
    resolvedAt: operation.resolvedAt,
    outcomeCode: operation.outcomeCode,
  };
}

/**
 * @param {object} deps
 * @param {import('better-sqlite3').Database} deps.db - the graph's connection
 *   (the same one the repository and every adapter write through)
 * @param {ReturnType<import('../data/creation-operation-repository.js').createCreationOperationRepository>} deps.repository
 * @param {ReturnType<import('./creation-operation-service.js').createCreationOperationService>} deps.service
 * @param {object[]} [deps.adapters] - registered domain adapters (none in
 *   production until a domain integration package registers one)
 * @param {object} [deps.applicationLogger]
 */
export function createCreationOperationOrchestrator({ db, repository, service, adapters = [], applicationLogger = null } = {}) {
  if (!db || !repository || !service) throw new CreationAdapterContractError('Orchestrator requires db, repository and service.');
  const registry = new Map();
  for (const raw of adapters) {
    const adapter = Object.isFrozen(raw) && raw.refusalCodes instanceof Set ? raw : defineCreationAdapter(raw);
    if (registry.has(adapter.operationType)) throw new CreationAdapterContractError('Duplicate adapter operationType.');
    registry.set(adapter.operationType, adapter);
  }
  return buildOrchestrator({ db, repository, service, registry, applicationLogger });
}

// One orchestrator over `service`. `forRequest` binds the same
// adapters, database and ledger to the service of one web request in the
// connected composition (createNativeRequestCreationService), whose owner,
// ticket verifications and fingerprints the native owner established first.
function buildOrchestrator({ db, repository, service, registry, applicationLogger }) {
  function log(level, event, context) {
    try {
      applicationLogger?.[level]?.({
        kind: 'diagnostic', subsystem: 'creation-operations', event, message: 'A creation operation could not complete.',
        // Bounded, non-sensitive context only: never tickets, fingerprints,
        // owner keys or submitted content.
        context,
      });
    } catch { /* Logging must not change the operation outcome. */ }
  }

  function available() {
    return service.isConfigured();
  }

  // Every adapter hook other than `create` gets read-only access leased for
  // the duration of that one call (ID-F1).
  function readScoped(label, fn) {
    return withCreationDatabaseScope(db, { access: 'read', label }, fn);
  }

  function authorize(adapter, scope, context, purpose) {
    return readScoped(`${adapter.operationType} authorizeScope()`,
      (scoped) => adapter.authorizeScope({ db: scoped, scope, context, purpose }));
  }

  /**
   * ID-F3 — capture the call's authorization context (snapshotContext) and
   * bind it to the owner the call acts for: when the context states an
   * authentication-enabled operator, that operator must derive exactly
   * `ownerKey`, so the identity that owns the operation, verifies its ticket
   * and authorizes it is the identity every adapter hook sees. A contradicting
   * context is concealed as not-found (null here). A disabled-mode context
   * carries no visitor identity (the visitor secret never reaches adapters),
   * so only the ticket's owner check applies to it.
   */
  function ownedContext(ownerKey, context) {
    const snapshot = snapshotContext(context);
    if (snapshot.auth?.enabled !== true) return snapshot;
    const subject = creationOwnerSubject({ auth: snapshot.auth });
    if (!subject || !available()) return null;
    try {
      return service.deriveOwnerKey(subject) === ownerKey ? snapshot : null;
    } catch (error) {
      if (error instanceof CreationOperationInputError) return null;
      throw error;
    }
  }

  // Admissions minted by this orchestrator (ID-F1/F3). The handle carries no
  // data; the record is reachable only through this map.
  const admissions = new WeakMap();
  // Verified native deliveries (L3-D2), likewise opaque.
  const nativeDeliveries = new WeakMap();

  function identityOf(claims) {
    return {
      operationId: claims.operationId, generation: claims.generation, ownerKey: claims.ownerKey,
      operationType: claims.operationType, targetScope: claims.targetScope,
    };
  }

  function base(claims, extra = {}) {
    return { operationId: claims.operationId, operationType: claims.operationType, scope: claims.targetScope, ...extra };
  }

  function fingerprintMatches(operation, adapterType, canonicalBytes) {
    if (operation.payloadFingerprint === null) return false;
    return service.fingerprintMatches(operation, adapterType, canonicalBytes);
  }

  // A hook returned a Promise/thenable: its result is refused and its scope
  // already revoked, so any database access it defers fails. Its eventual
  // settlement is recorded as a diagnostic (it is not an outcome) rather than
  // left as an unowned rejection that could terminate the process.
  function observeRefusedThenable(adapter, hook, thenable) {
    const record = (settlement, error) => log('warn', 'creation.adapter.deferred_settled', {
      operationType: adapter.operationType, hook, settlement, errorName: error?.name ?? null, errorCode: error?.code ?? null,
    });
    try {
      Promise.resolve(thenable).then(() => record('fulfilled'), (error) => record('rejected', error));
    } catch (error) {
      record('rejected', error);
    }
  }

  // Authorized result lookup. Replay never requires creation eligibility: an
  // archived parent does not hide an already-created result its owner may see.
  function resolveResult(adapter, operation, context) {
    if (!operation || operation.state !== 'committed') return null;
    try {
      const resolved = readScoped(`${adapter.operationType} resolveResult()`, (scoped) => adapter.resolveResult({
        db: scoped, resultVersion: operation.resultVersion, resultRefs: operation.resultRefs,
        scope: operation.targetScope, context,
      }));
      if (isThenable(resolved)) {
        observeRefusedThenable(adapter, 'resolveResult', resolved);
        throw new CreationAdapterContractError('resolveResult must be synchronous.');
      }
      if (resolved?.state === 'available') {
        const location = adapter.resultLocation ? adapter.resultLocation(resolved.result) : null;
        return { state: 'available', result: resolved.result ?? null, location: typeof location === 'string' ? location : null };
      }
      if (resolved?.state === 'deleted') return { state: 'deleted' };
      return { state: 'unavailable' };
    } catch (error) {
      log('warn', 'creation.result.resolve_failed', { operationType: adapter.operationType, errorName: error?.name });
      return { state: 'unavailable' };
    }
  }

  function terminalDisposition(adapter, claims, operation, context, { replayed }) {
    if (operation.state === 'committed') {
      return base(claims, { disposition: 'committed', replayed, result: resolveResult(adapter, operation, context) });
    }
    if (operation.state === 'rejected') {
      const described = adapter.describeRefusal?.(operation.outcomeCode);
      return base(claims, {
        disposition: 'rejected', replayed, outcomeCode: operation.outcomeCode,
        message: typeof described?.message === 'string' ? described.message.slice(0, MAX_REFUSAL_MESSAGE) : null,
        // Field-level messages exist only in the first response.
        fields: null, fieldsRetained: false,
      });
    }
    return base(claims, { disposition: 'closed', replayed, outcomeCode: operation.outcomeCode });
  }

  // An earlier-generation ticket: evidence only, never a write.
  function timelineDisposition(adapter, claims, operation, context) {
    if (!operation) return base(claims, { disposition: 'replaced-timeline', executable: false, outcomeKnown: false });
    return base(claims, {
      disposition: 'historical', executable: false, state: operation.state, outcomeCode: operation.outcomeCode,
      result: resolveResult(adapter, operation, context),
    });
  }

  function verify(ticket, ownerKey, operationType, targetScope) {
    const verified = service.verifyTicket(ticket, { ownerKey, operationType, targetScope, purpose: 'recover' });
    if (verified.ok) return verified;
    switch (verified.code) {
      case 'TICKET_INVALID':
      case 'TICKET_FOREIGN_INSTALLATION':
        return { ok: false, disposition: { disposition: 'not-found' } };
      case 'TICKET_TYPE_MISMATCH':
      case 'TICKET_SCOPE_MISMATCH':
        return { ok: false, disposition: { disposition: 'ticket-mismatch', code: verified.code } };
      default:
        return { ok: false, disposition: { disposition: 'ticket-invalid', code: verified.code } };
    }
  }

  // Busy/locked or unexpected failure: report only what durable state proves.
  function inspectAfterFailure(adapter, claims, context, error) {
    const busy = isBusyError(error);
    let operation;
    try {
      operation = repository.findOwnedOperation(identityOf(claims));
      if (operation && repository.getCurrentGeneration() !== claims.generation) operation = null;
    } catch {
      return base(claims, { disposition: 'outcome-unknown', retryable: true });
    }
    if (operation?.state === 'committed' || operation?.state === 'rejected' || operation?.state === 'closed') {
      // Resolved by this or a concurrent delivery; first-commit-only work is
      // never run from here because this delivery cannot prove it committed.
      return { ...terminalDisposition(adapter, claims, operation, context, { replayed: true }), recovered: true };
    }
    if (busy) {
      return base(claims, { disposition: 'contention', retryable: true, state: operation?.state ?? null, retryAfterSeconds: 1 });
    }
    if (operation?.state === 'accepted') {
      // The transaction rolled back (better-sqlite3 rethrows after ROLLBACK)
      // and the row is still accepted: nothing committed; the original
      // payload may be retried.
      return base(claims, { disposition: 'execution-failed', retryable: true, committed: false });
    }
    return base(claims, { disposition: 'outcome-unknown', retryable: true });
  }

  // ── Transaction A: admission ─────────────────────────────────────────
  function admissionStep(adapter, claims, fingerprint, canonicalBytes) {
    const at = service.now();
    const currentGeneration = repository.getCurrentGeneration();
    let operation = repository.findOwnedOperation(identityOf(claims));
    if (operation && (operation.operationType !== claims.operationType || operation.targetScope !== claims.targetScope)) {
      return { kind: 'not-found' };
    }
    if (claims.generation !== currentGeneration) return { kind: 'timeline', operation };
    if (!operation) {
      // Never recreated: a missing row is either a cleaned-up expired ticket
      // or an anomaly, and neither can become a fresh operation.
      return { kind: at >= claims.admissionDeadline ? 'expired' : 'missing' };
    }
    if (operation.state === 'issued') {
      // First admission only: the seven-day deadline applies here.
      if (at >= operation.admissionDeadline) return { kind: 'expired' };
      // ID-F2: a verification-only (recovery) ticket can only be checked
      // against a fingerprint that is already bound. Nothing is bound here,
      // so nothing can be verified: refuse without binding, under the writer
      // lock, so a recovered client's re-entered or newer draft can never
      // claim an operation whose original request may still arrive.
      if (claims.capability !== 'deliver') return { kind: 'unverified' };
      const bound = repository.bindPayload({ ...identityOf(claims), ...fingerprint, now: at });
      if (bound.status === 'accepted' && bound.bound === true) return { kind: 'admitted', operation: bound.operation, newlyBound: true };
      if (bound.status === 'expired') return { kind: 'expired' };
      throw new CreationOperationIntegrityError('Admission could not bind an eligible operation.');
    }
    const matches = fingerprintMatches(operation, adapter.operationType, canonicalBytes);
    if (operation.state === 'accepted') {
      return matches ? { kind: 'admitted', operation, newlyBound: false } : { kind: 'payload-mismatch' };
    }
    if (operation.state === 'closed' && operation.payloadFingerprint === null) return { kind: 'terminal', operation };
    return matches ? { kind: 'terminal', operation } : { kind: 'payload-mismatch' };
  }

  // ── Transaction B: domain completion ────────────────────────────────
  function completionStep(adapter, claims, canonicalBytes, intentSnapshot, context) {
    const at = service.now();
    if (repository.getCurrentGeneration() !== claims.generation) {
      return { kind: 'timeline', operation: repository.findOwnedOperation(identityOf(claims)) };
    }
    const operation = repository.findOwnedOperation(identityOf(claims));
    if (!operation || operation.operationType !== claims.operationType || operation.targetScope !== claims.targetScope) {
      return { kind: 'missing' };
    }
    if (!fingerprintMatches(operation, adapter.operationType, canonicalBytes)) return { kind: 'payload-mismatch' };
    if (operation.state !== 'accepted') return { kind: 'terminal', operation };

    const bound = {
      ...identityOf(claims),
      fingerprintVersion: operation.fingerprintVersion,
      payloadFingerprint: operation.payloadFingerprint,
    };
    let created;
    // A fresh, deeply frozen copy of the admitted intent for this execution
    // only; the authoritative snapshot never leaves the admission record.
    const intent = detachIntent(intentSnapshot, { freeze: true });
    try {
      // Nested better-sqlite3 transaction = SAVEPOINT: a controlled refusal
      // undoes exactly the adapter's partial writes and nothing else.
      created = db.transaction(() => {
        // Write access is leased inside the savepoint and revoked in the
        // `finally` below — synchronously, before the savepoint is released
        // or rolled back and before any continuation create() scheduled can
        // run — on success, refusal, contract violation or any other throw.
        const lease = openCreationDatabaseScope(db, { access: 'write', label: `${adapter.operationType} create()` });
        let out;
        try {
          out = adapter.create({
            db: lease.handle, intent, scope: claims.targetScope, context, operationId: claims.operationId,
          });
        } finally {
          lease.revoke();
        }
        if (isThenable(out)) {
          observeRefusedThenable(adapter, 'create', out);
          throw new CreationAdapterContractError('create() must complete synchronously inside the transaction.');
        }
        if (!db.inTransaction) throw new CreationAdapterContractError('create() ended the orchestration transaction.');
        return out;
      })();
    } catch (error) {
      if (error instanceof CreationRefusal && adapter.refusalCodes.has(error.code)) {
        const rejected = repository.recordRejected({ ...bound, outcomeCode: error.code, now: at });
        if (!rejected.transitioned) throw new CreationOperationIntegrityError('Refusal could not be recorded.');
        return { kind: 'rejected-new', operation: rejected.operation, fields: sanitizeRefusalFields(error.fields), message: error.message };
      }
      // Unclassified: the whole transaction rolls back; accepted survives.
      throw error;
    }
    const refs = created?.resultRefs;
    if (!Array.isArray(refs) || refs.length < 1 || refs.length > MAX_RESULT_REFS) {
      throw new CreationAdapterContractError('create() must return 1..8 resultRefs.');
    }
    const committed = repository.recordCommitted({ ...bound, resultVersion: 1, resultRefs: refs, now: at });
    if (!committed.transitioned) throw new CreationOperationIntegrityError('Commit receipt could not be recorded.');
    return { kind: 'committed-new', operation: committed.operation };
  }

  function mapStep(adapter, claims, step, context) {
    switch (step.kind) {
      case 'not-found': return { disposition: 'not-found' };
      case 'timeline': return timelineDisposition(adapter, claims, step.operation, context);
      case 'expired': return base(claims, { disposition: 'expired', executable: false });
      case 'missing': return base(claims, { disposition: 'missing', executable: false });
      case 'payload-mismatch': return base(claims, { disposition: 'payload-mismatch' });
      case 'unverified': return base(claims, { disposition: 'unverified', executable: false, bound: false });
      case 'terminal': return terminalDisposition(adapter, claims, step.operation, context, { replayed: true });
      default: throw new CreationOperationIntegrityError(`Unknown step ${step.kind}.`);
    }
  }

  // Read-only authoritative status of verified claims (one read snapshot).
  function statusOfClaims(adapter, claims, context) {
    const { status, operation } = db.transaction(() => service.assess(claims))();
    switch (status) {
      case 'issued': return base(claims, { disposition: 'issued', executable: true, admissionDeadline: operation.admissionDeadline });
      case 'accepted':
        // No committed receipt *as of this read*: not proof that an earlier
        // delivery cannot commit, nor that one is running.
        return base(claims, { disposition: 'accepted', executable: true, outcomeKnown: false, retryable: true });
      case 'committed':
      case 'rejected':
      case 'closed':
        return terminalDisposition(adapter, claims, operation, context, { replayed: true });
      case 'historical':
      case 'replaced-timeline':
        return timelineDisposition(adapter, claims, operation, context);
      case 'expired': return base(claims, { disposition: 'expired', executable: false });
      default: return base(claims, { disposition: 'missing', executable: false });
    }
  }

  // The claims a verification-only recovery ticket of `row` carries: what
  // verifying such a ticket for its own owner always yields.
  function rowClaims(row) {
    return Object.freeze({
      version: 1, installationId: null, generation: row.generation, operationId: row.operationId,
      operationType: row.operationType, targetScope: row.targetScope, admissionDeadline: row.admissionDeadline,
      ownerKey: row.ownerKey, capability: 'verify',
    });
  }

  // The owned row `operationId` names for a recovery read or Close, after
  // the scope's authorization; or a final disposition.
  function ownedRow({ ownerKey, operationType, scope: rawScope, operationId, context: rawContext }) {
    const context = ownedContext(ownerKey, rawContext);
    if (!context) return { disposition: 'not-found' };
    const adapter = registry.get(operationType);
    if (!adapter) return { disposition: 'unsupported-type' };
    const scope = adapter.parseScope(rawScope);
    if (!isCreationTargetScope(scope)) return { disposition: 'invalid-scope' };
    if (typeof operationId !== 'string' || !/^[0-9a-f]{32}$/.test(operationId)) return { disposition: 'input-invalid' };
    if (authorize(adapter, scope, context, 'recover') !== true) return { disposition: 'scope-not-found' };
    const row = db.transaction(() => repository.findOwnedOperationById({ operationId, ownerKey }))();
    if (!row || row.operationType !== operationType || row.targetScope !== scope) return { disposition: 'not-found' };
    return { adapter, scope, row, context };
  }

  const orchestrator = {
    isAvailable: available,

    /** This orchestrator over another request's service. */
    forRequest(requestService) {
      return buildOrchestrator({ db, repository, service: requestService, registry, applicationLogger });
    },

    /**
     * The checks an original issuance makes before anything is
     * issued (the caller's owner, the registered type, its canonical scope
     * and the scope's authorization), with the issuance policy it needs:
     * `{ ok: true, adapter, scope, exclusive }` or a final disposition. The
     * native issuance then decides eligibility and writes the row.
     */
    issuancePreflight({ ownerKey, operationType, scope: rawScope, context: rawContext = {}, exclusive = false }) {
      const context = ownedContext(ownerKey, rawContext);
      if (!context) return { disposition: 'not-found' };
      const adapter = registry.get(operationType);
      if (!adapter) return { disposition: 'unsupported-type' };
      const scope = adapter.parseScope(rawScope);
      if (!isCreationTargetScope(scope)) return { disposition: 'invalid-scope' };
      if (authorize(adapter, scope, context, 'issue') !== true) return { disposition: 'scope-not-found' };
      return { ok: true, adapter, scope, exclusive: exclusive || adapter.issuance === 'exclusive' };
    },

    /**
     * The issued disposition of a native original issuance outcome,
     * after the expired-ticket cleanup `issue` performs.
     */
    issuedDisposition({ adapter, operationType, scope, issued }) {
      try {
        repository.deleteExpiredUnadmitted({ now: service.now(), limit: ISSUE_CLEANUP_BATCH });
      } catch (error) {
        log('warn', 'creation.cleanup.failed', { errorName: error?.name });
      }
      return {
        disposition: 'issued', operationId: issued.operationId, operationType, scope,
        ticket: issued.ticket, issuedAt: issued.issuedAt, admissionDeadline: issued.admissionDeadline,
        keyEnforcement: adapter.keyEnforcement,
      };
    },

    /**
     * The canonical fingerprint bytes `admit` (or
     * `verifyNativeDelivery`) will compute for this delivery, or null when
     * its canonicalization fails (the delivery then reports that itself).
     * Read-only; the caller has them fingerprinted natively first.
     */
    canonicalPayloadBytes({ ownerKey, operationType, scope, input, context = {} }) {
      const admittedContext = ownedContext(ownerKey, context);
      const adapter = registry.get(operationType);
      if (!admittedContext || !adapter) return null;
      try {
        const canonical = adapter.canonicalize(input, { scope, context: admittedContext });
        if (isThenable(canonical)) {
          observeRefusedThenable(adapter, 'canonicalize', canonical);
          return null;
        }
        if (!canonical || typeof canonical !== 'object') return null;
        return Buffer.from(encodeFingerprintFields(canonical.fingerprintFields));
      } catch {
        return null;
      }
    },

    /**
     * `recover`'s read without a reconstructed ticket: the owned
     * row's authoritative status, and whether it is deliverable. The
     * verification-only ticket comes from a native `creation_recover` (or
     * `creation_resume`) issuance.
     */
    recoveryStatus(request) {
      const found = ownedRow(request);
      if (!found.row) return found;
      const disposition = statusOfClaims(found.adapter, rowClaims(found.row), found.context);
      const deliverable = disposition.disposition === 'issued' || disposition.disposition === 'accepted';
      return { disposition, deliverable, scope: found.scope };
    },

    getAdapter(operationType) {
      return registry.get(operationType) ?? null;
    },

    hasAdapters() {
      return registry.size > 0;
    },

    /**
     * Pseudonymous owner key of a request (ID-01 creationOwnerSubject), or
     * null when the request has no owner. Never taken from client input.
     */
    resolveOwnerKey({ auth, visitorSecret }) {
      if (!available()) return null;
      const subject = creationOwnerSubject({ auth, visitorSecret });
      if (!subject) return null;
      try {
        return service.deriveOwnerKey(subject);
      } catch (error) {
        if (error instanceof CreationOperationInputError) return null;
        throw error;
      }
    },

    /**
     * Issue a ticket for a registered type and an authorized canonical scope.
     * Never creates a domain entity. Also removes a bounded batch of expired
     * unused tickets (never admitted or terminal rows).
     */
    issue({ ownerKey, operationType, scope: rawScope, context: rawContext = {} }) {
      const context = ownedContext(ownerKey, rawContext);
      if (!context) return { disposition: 'not-found' };
      const adapter = registry.get(operationType);
      if (!adapter) return { disposition: 'unsupported-type' };
      // WP04A-F3: a type whose adapter declares exclusive issuance is never
      // issued unrestricted, whichever entry point asks (enhanced or native).
      // Cached client discovery is no clearance: only this transaction is.
      if (adapter.issuance === 'exclusive') {
        return orchestrator.issueExclusive({ ownerKey, operationType, scope: rawScope, context: rawContext });
      }
      const scope = adapter.parseScope(rawScope);
      if (!isCreationTargetScope(scope)) return { disposition: 'invalid-scope' };
      if (authorize(adapter, scope, context, 'issue') !== true) return { disposition: 'scope-not-found' };
      const issued = service.issue({ ownerKey, operationType, targetScope: scope });
      try {
        repository.deleteExpiredUnadmitted({ now: service.now(), limit: ISSUE_CLEANUP_BATCH });
      } catch (error) {
        log('warn', 'creation.cleanup.failed', { errorName: error?.name });
      }
      return {
        disposition: 'issued', operationId: issued.operationId, operationType, scope,
        ticket: issued.ticket, issuedAt: issued.issuedAt, admissionDeadline: issued.admissionDeadline,
        keyEnforcement: adapter.keyEnforcement,
      };
    },

    /**
     * WP04A-F1 — issue only when nothing earlier could still create here.
     * For one owner, registered type and authorized scope, an operation that
     * is admitted and unresolved (`accepted`, current timeline — beyond its
     * unused-ticket deadline too), or issued, unexpired and current (its
     * original request may still be travelling: an unused row is no proof
     * that its form was never sent), withholds issuance:
     * `{ disposition: 'unresolved', counts }`, nothing written. Only when
     * neither exists is a ticket issued, as `issue` does.
     *
     * The check and the insert are one writer (`BEGIN IMMEDIATE`)
     * transaction, so two competing preparations cannot both read the same
     * empty state and both be issued; the second sees the first's row. A
     * busy writer lock is `contention` and any other failure `outcome-unknown`:
     * a failed or incomplete look never clears issuance. WP04A-F3: `issue`
     * delegates here for every adapter with `issuance: 'exclusive'`
     * (notes.page.create), so native and enhanced issuance share this one
     * boundary; other types keep unrestricted `issue`.
     */
    issueExclusive({ ownerKey, operationType, scope: rawScope, context: rawContext = {} }) {
      const context = ownedContext(ownerKey, rawContext);
      if (!context) return { disposition: 'not-found' };
      const adapter = registry.get(operationType);
      if (!adapter) return { disposition: 'unsupported-type' };
      const scope = adapter.parseScope(rawScope);
      if (!isCreationTargetScope(scope)) return { disposition: 'invalid-scope' };
      if (authorize(adapter, scope, context, 'issue') !== true) return { disposition: 'scope-not-found' };
      let step;
      try {
        step = db.transaction(() => {
          const counts = repository.countOwnerScopeAttention({ ownerKey, operationType, targetScope: scope, now: service.now() });
          if (counts.accepted > 0 || counts.unused > 0) return { fenced: true, counts };
          return { fenced: false, issued: service.issue({ ownerKey, operationType, targetScope: scope }) };
        }).immediate();
      } catch (error) {
        if (isBusyError(error)) return { disposition: 'contention', retryable: true, retryAfterSeconds: 1 };
        log('error', 'creation.issue.exclusive_failed', { operationType, errorName: error?.name });
        return { disposition: 'outcome-unknown', retryable: true };
      }
      if (step.fenced) return { disposition: 'unresolved', operationType, scope, counts: { ...step.counts } };
      try {
        repository.deleteExpiredUnadmitted({ now: service.now(), limit: ISSUE_CLEANUP_BATCH });
      } catch (error) {
        log('warn', 'creation.cleanup.failed', { errorName: error?.name });
      }
      const { issued } = step;
      return {
        disposition: 'issued', operationId: issued.operationId, operationType, scope,
        ticket: issued.ticket, issuedAt: issued.issuedAt, admissionDeadline: issued.admissionDeadline,
        keyEnforcement: adapter.keyEnforcement,
      };
    },

    /**
     * WP04A-F3 — the operation id a ticket names, only once the ticket fully
     * verifies for this owner, type and scope (either capability, any
     * generation); otherwise null. Lets a native form render a non-secret
     * operation association beside a ticket it carries; never authorizes.
     */
    ticketOperationId({ ticket, ownerKey, operationType, scope }) {
      if (!available() || typeof ticket !== 'string') return null;
      try {
        const verified = service.verifyTicket(ticket, { ownerKey, operationType, targetScope: scope, purpose: 'recover' });
        return verified.ok ? verified.claims.operationId : null;
      } catch {
        return null;
      }
    },

    /**
     * Step A only (exposed for tests and specialized integrations). Returns
     * `{ disposition: 'admitted', admission }` or a final disposition.
     */
    admit({ ticket, ownerKey, operationType, scope, input, context = {} }) {
      // ID-F3: the admission's authorization context is captured now, as a
      // detached, deep-frozen snapshot bound to `ownerKey`. It is the only
      // context canonicalize, create, resolveResult and afterFirstCommit of
      // this admission ever see: later changes to (or replacement of) the
      // caller's objects, and attempts by one hook to change it for a later
      // hook, cannot reach it. It is never persisted.
      const admittedContext = ownedContext(ownerKey, context);
      if (!admittedContext) return { disposition: 'not-found' };
      const adapter = registry.get(operationType);
      if (!adapter) return { disposition: 'unsupported-type' };
      if (adapter.completion === 'native') {
        throw new CreationAdapterContractError(`${operationType} is admitted and completed natively.`);
      }
      const verified = verify(ticket, ownerKey, operationType, scope);
      if (!verified.ok) return verified.disposition;
      const { claims } = verified;
      let canonical;
      try {
        canonical = adapter.canonicalize(input, { scope, context: admittedContext });
        if (isThenable(canonical)) {
          observeRefusedThenable(adapter, 'canonicalize', canonical);
          throw new CreationAdapterContractError('canonicalize() must be synchronous.');
        }
      } catch (error) {
        if (error instanceof CreationInputError) {
          return base(claims, { disposition: 'input-invalid', message: error.message, fields: sanitizeRefusalFields(error.fields) });
        }
        throw error;
      }
      if (!canonical || typeof canonical !== 'object') throw new CreationAdapterContractError('canonicalize() must return an object.');
      // ID-F3: the fingerprint bytes and the intent snapshot are taken from
      // the same canonicalization result in the same synchronous step, before
      // any caller code can run again. The snapshot is detached from the
      // caller's input and from anything the adapter retained; the bytes are
      // an owned copy. Both are the only ones ever executed and compared.
      const intentSnapshot = detachIntent(canonical.intent, { freeze: true });
      const canonicalBytes = Buffer.from(encodeFingerprintFields(canonical.fingerprintFields));
      const fingerprint = service.computeFingerprint(adapter.operationType, canonicalBytes);
      let step;
      try {
        step = db.transaction(() => admissionStep(adapter, claims, fingerprint, canonicalBytes)).immediate();
      } catch (error) {
        if (isBusyError(error)) {
          return base(claims, { disposition: 'contention', retryable: true, state: null, retryAfterSeconds: 1 });
        }
        log('error', 'creation.admission.failed', { operationType, errorName: error?.name });
        return base(claims, { disposition: 'outcome-unknown', retryable: true });
      }
      if (step.kind !== 'admitted') return mapStep(adapter, claims, step, admittedContext);
      // Opaque handle: it carries only public, non-authoritative labels.
      // Everything `complete` uses lives in the private record, which only
      // this orchestrator (bound to this connection) can reach.
      const admission = Object.freeze(Object.create(null, {
        operationId: { value: claims.operationId, enumerable: true },
        operationType: { value: claims.operationType, enumerable: true },
        scope: { value: claims.targetScope, enumerable: true },
      }));
      admissions.set(admission, Object.freeze({
        adapter,
        claims: Object.freeze({ ...claims }),
        canonicalBytes,
        intentSnapshot,
        context: admittedContext,
      }));
      return { disposition: 'admitted', newlyBound: step.newlyBound, admission };
    },

    /**
     * Step B only: execute an admission under the writer lock. Accepts only
     * an admission handle minted by this orchestrator's `admit`; the handle
     * may be completed again after a retryable failure (the ledger, not the
     * handle, decides whether anything executes).
     */
    complete(admission) {
      const record = (admission !== null && typeof admission === 'object') ? admissions.get(admission) : undefined;
      if (!record) throw new CreationAdmissionError();
      const { adapter, claims, canonicalBytes, intentSnapshot, context } = record;
      let step;
      try {
        step = db.transaction(() => completionStep(adapter, claims, canonicalBytes, intentSnapshot, context)).immediate();
      } catch (error) {
        if (!isBusyError(error)) {
          log('error', 'creation.execution.failed', { operationType: claims.operationType, errorName: error?.name });
        }
        return inspectAfterFailure(adapter, claims, context, error);
      }
      if (step.kind === 'committed-new') {
        // Rendered only after COMMIT; first-commit-only work runs once.
        const result = resolveResult(adapter, step.operation, context);
        if (adapter.afterFirstCommit) {
          try {
            // After COMMIT: read-only access for this call only (ID-F1).
            readScoped(`${claims.operationType} afterFirstCommit()`, (scoped) => adapter.afterFirstCommit({
              db: scoped, operation: describeOperation(step.operation, claims.generation), result, context,
            }));
          } catch (error) {
            log('warn', 'creation.after_commit.failed', { operationType: claims.operationType, errorName: error?.name });
          }
        }
        return base(claims, { disposition: 'committed', replayed: false, result });
      }
      if (step.kind === 'rejected-new') {
        const described = adapter.describeRefusal?.(step.operation.outcomeCode);
        return base(claims, {
          disposition: 'rejected', replayed: false, outcomeCode: step.operation.outcomeCode,
          message: typeof described?.message === 'string' ? described.message.slice(0, MAX_REFUSAL_MESSAGE) : null,
          fields: step.fields, fieldsRetained: false,
        });
      }
      return mapStep(adapter, claims, step, context);
    },

    /** A whole keyed delivery: admission (A), then completion (B). */
    deliver(request) {
      const admitted = orchestrator.admit(request);
      if (admitted.disposition !== 'admitted') return admitted;
      return orchestrator.complete(admitted.admission);
    },

    /**
     * L3-D2 — the web layer's part of a keyed delivery whose admission and
     * completion the native worker owns (an adapter with `completion:
     * 'native'`). It runs exactly what `admit` runs before its transaction
     * and nothing after: the request's own authorization context bound to
     * `ownerKey`, the ticket verified for that owner, type and scope, the
     * adapter's canonicalization, and from that one result, in the same
     * synchronous step, a detached frozen intent snapshot and the keyed
     * fingerprint. No ledger row is read or written here, and no transaction
     * is opened. Returns `{ disposition: 'verified', delivery }`, an opaque
     * handle only `completeNatively` of this orchestrator accepts, or a final
     * disposition (nothing was admitted).
     */
    verifyNativeDelivery({ ticket, ownerKey, operationType, scope, input, context = {} }) {
      const admittedContext = ownedContext(ownerKey, context);
      if (!admittedContext) return { disposition: 'not-found' };
      const adapter = registry.get(operationType);
      if (!adapter) return { disposition: 'unsupported-type' };
      if (adapter.completion !== 'native') {
        throw new CreationAdapterContractError(`${operationType} is admitted and completed by this orchestrator.`);
      }
      const verified = verify(ticket, ownerKey, operationType, scope);
      if (!verified.ok) return verified.disposition;
      const { claims } = verified;
      let canonical;
      try {
        canonical = adapter.canonicalize(input, { scope, context: admittedContext });
        if (isThenable(canonical)) {
          observeRefusedThenable(adapter, 'canonicalize', canonical);
          throw new CreationAdapterContractError('canonicalize() must be synchronous.');
        }
      } catch (error) {
        if (error instanceof CreationInputError) {
          return base(claims, { disposition: 'input-invalid', message: error.message, fields: sanitizeRefusalFields(error.fields) });
        }
        throw error;
      }
      if (!canonical || typeof canonical !== 'object') throw new CreationAdapterContractError('canonicalize() must return an object.');
      const intentSnapshot = detachIntent(canonical.intent, { freeze: true });
      const fingerprint = service.computeFingerprint(
        adapter.operationType, Buffer.from(encodeFingerprintFields(canonical.fingerprintFields)),
      );
      const delivery = Object.freeze(Object.create(null, {
        operationId: { value: claims.operationId, enumerable: true },
        operationType: { value: claims.operationType, enumerable: true },
        scope: { value: claims.targetScope, enumerable: true },
      }));
      nativeDeliveries.set(delivery, Object.freeze({
        adapter,
        claims: Object.freeze({ ...claims }),
        fingerprint: Object.freeze({ version: fingerprint.fingerprintVersion, digest: fingerprint.payloadFingerprint }),
        intentSnapshot,
        context: admittedContext,
      }));
      return { disposition: 'verified', delivery };
    },

    /**
     * Delivers a verified native delivery and presents the worker's
     * decision as the same typed disposition `deliver` returns. `deliver`
     * receives `{ claims, fingerprint, intent }` (the verified claims, the
     * fingerprint and a fresh frozen copy of the intent snapshot) and
     * resolves with the worker's ledger outcome:
     * `{ disposition, replayed, state, outcomeCode, fields, result }`, where
     * `disposition` is a ledger disposition (`committed`, `rejected`,
     * `closed`, `historical`, `replaced-timeline`, `expired`, `missing`,
     * `payload-mismatch`, `unverified`, `not-found`), a failure known not to
     * have committed (`admission-failed`, `execution-failed`, `not-run`), a
     * job never admitted (`busy`, `unavailable`) or `outcome-unknown`, and
     * `result` is `{ state, id, record }` as the worker resolved the original
     * result. Nothing here reads the ledger or infers a commit: a committed
     * result's presentation is the adapter's `presentNativeResult`, told
     * whether the worker established the delivered intent's fingerprint
     * agreement (`exact`: a current-generation delivery it committed or
     * matched), so only then may the intent supply presentation.
     */
    async completeNatively(delivery, deliver) {
      const record = (delivery !== null && typeof delivery === 'object') ? nativeDeliveries.get(delivery) : undefined;
      if (!record) throw new CreationAdmissionError();
      const { adapter, claims, fingerprint, intentSnapshot, context } = record;
      let outcome;
      try {
        outcome = await deliver(Object.freeze({
          claims, fingerprint, intent: detachIntent(intentSnapshot, { freeze: true }),
        }));
      } catch (error) {
        log('error', 'creation.native.delivery_failed', { operationType: claims.operationType, errorName: error?.name });
        return base(claims, { disposition: 'outcome-unknown', retryable: true });
      }
      const present = (result, exact) => {
        if (!result) return { state: 'unavailable' };
        try {
          const presented = readScoped(`${adapter.operationType} presentNativeResult()`, (scoped) => adapter.presentNativeResult({
            db: scoped, scope: claims.targetScope, operationId: claims.operationId, result, exact,
            intent: detachIntent(intentSnapshot, { freeze: true }), context,
          }));
          if (presented?.state === 'available') {
            const location = adapter.resultLocation ? adapter.resultLocation(presented.result) : null;
            return { state: 'available', result: presented.result ?? null, location: typeof location === 'string' ? location : null };
          }
          return presented?.state === 'deleted' ? { state: 'deleted' } : { state: 'unavailable' };
        } catch (error) {
          log('warn', 'creation.result.resolve_failed', { operationType: adapter.operationType, errorName: error?.name });
          return { state: 'unavailable' };
        }
      };
      const described = (code) => {
        const text = adapter.describeRefusal?.(code)?.message;
        return typeof text === 'string' ? text.slice(0, MAX_REFUSAL_MESSAGE) : null;
      };
      const replayed = outcome?.replayed !== false;
      switch (outcome?.disposition) {
        case 'committed':
          return base(claims, { disposition: 'committed', replayed, result: present(outcome.result, true) });
        case 'rejected':
          return base(claims, {
            disposition: 'rejected', replayed, outcomeCode: outcome.outcomeCode ?? null,
            message: described(outcome.outcomeCode),
            // Field-level messages exist only in the first response.
            fields: replayed ? null : sanitizeRefusalFields(outcome.fields), fieldsRetained: false,
          });
        case 'closed': return base(claims, { disposition: 'closed', replayed: true, outcomeCode: outcome.outcomeCode ?? null });
        case 'historical':
          return base(claims, {
            disposition: 'historical', executable: false, state: outcome.state ?? null, outcomeCode: outcome.outcomeCode ?? null,
            result: outcome.state === 'committed' ? present(outcome.result, false) : null,
          });
        case 'replaced-timeline': return base(claims, { disposition: 'replaced-timeline', executable: false, outcomeKnown: false });
        case 'expired': return base(claims, { disposition: 'expired', executable: false });
        case 'missing': return base(claims, { disposition: 'missing', executable: false });
        case 'payload-mismatch': return base(claims, { disposition: 'payload-mismatch' });
        case 'unverified': return base(claims, { disposition: 'unverified', executable: false, bound: false });
        case 'not-found': return { disposition: 'not-found' };
        case 'admission-failed':
        case 'execution-failed':
        case 'not-run':
          // Known not to have committed: an accepted operation stays accepted.
          return base(claims, { disposition: 'execution-failed', retryable: true, committed: false });
        case 'busy': return base(claims, { disposition: 'contention', retryable: true, state: null, retryAfterSeconds: 1 });
        case 'unavailable': return { disposition: 'unavailable' };
        default: return base(claims, { disposition: 'outcome-unknown', retryable: true });
      }
    },

    /**
     * Authoritative, read-only status (one consistent read snapshot). Never
     * admits, binds, executes or changes state.
     */
    status({ ticket, ownerKey, context: rawContext = {} }) {
      // A later request is authorized as itself: its own context, never an
      // earlier admission's snapshot.
      const context = ownedContext(ownerKey, rawContext);
      if (!context) return { disposition: 'not-found' };
      const target = peekTicketTarget(ticket);
      if (!target) return { disposition: 'ticket-invalid', code: 'TICKET_MALFORMED' };
      const adapter = registry.get(target.operationType);
      if (!adapter) return { disposition: 'not-found' };
      const verified = verify(ticket, ownerKey, target.operationType, target.targetScope);
      if (!verified.ok) return verified.disposition;
      return statusOfClaims(adapter, verified.claims, context);
    },

    /**
     * ID-03 — server-backed recovery of an existing operation's identity, for
     * a client that kept no ticket (storage disabled or cleared, native
     * navigation, reload or restart, the same operator signing in again).
     *
     * The caller names an operation id it learned from the owner-scoped
     * listing or its own minimal browser metadata. The row must belong to the
     * request's owner (any other owner's id is concealed as not-found) and to
     * the named registered type and authorized scope. The answer is the same
     * read-only authoritative status `status` gives, and — only while the
     * operation can still legitimately be checked, completed or closed in
     * this timeline (an unexpired unused ticket, or an admitted unresolved
     * one) — a `recoveryTicket`. Expired unused, terminal and
     * earlier-generation operations never receive a ticket: their status is
     * evidence only. Nothing is issued, extended or changed.
     *
     * ID-F2: the recovery ticket is verification-only (`ccr1`), never the
     * deliver-capable original. A recovering client no longer holds the
     * original submission, so it must not be able to bind content to an
     * operation the original request may still reach first. With it the
     * client can read status, Close, and — only once a fingerprint is bound —
     * send re-entered content that the server verifies (match: the original
     * is completed or replayed; otherwise payload-mismatch, nothing changes).
     */
    recover({ ownerKey, operationType, scope: rawScope, operationId, context: rawContext = {} }) {
      const context = ownedContext(ownerKey, rawContext);
      if (!context) return { disposition: 'not-found' };
      const adapter = registry.get(operationType);
      if (!adapter) return { disposition: 'unsupported-type' };
      const scope = adapter.parseScope(rawScope);
      if (!isCreationTargetScope(scope)) return { disposition: 'invalid-scope' };
      if (typeof operationId !== 'string' || !/^[0-9a-f]{32}$/.test(operationId)) return { disposition: 'input-invalid' };
      if (authorize(adapter, scope, context, 'recover') !== true) return { disposition: 'scope-not-found' };
      const row = db.transaction(() => repository.findOwnedOperationById({ operationId, ownerKey }))();
      if (!row || row.operationType !== operationType || row.targetScope !== scope) return { disposition: 'not-found' };
      const ticket = service.recoveryTicket(row);
      const verified = verify(ticket, ownerKey, operationType, scope);
      if (!verified.ok) return { disposition: 'not-found' };
      const disposition = statusOfClaims(adapter, verified.claims, context);
      const deliverable = disposition.disposition === 'issued' || disposition.disposition === 'accepted';
      // `bound` states what this read proves about the payload identity: an
      // accepted row has one (immutable); an issued row has none *yet*.
      return deliverable
        ? { ...disposition, bound: disposition.disposition === 'accepted', recoveryTicket: ticket }
        : disposition;
    },

    /**
     * ID-03 — native recovery Close by operation id (no ticket in the page or
     * URL): ownership is proven from the session exactly as in `recover`,
     * then the ordinary atomic Close runs with the reconstructed ticket, so
     * every Close rule (committed wins, terminal unchanged, external
     * execution models need recovery) applies unchanged.
     */
    closeById({ ownerKey, operationType, scope: rawScope, operationId, context: rawContext = {} }) {
      const found = ownedRow({ ownerKey, operationType, scope: rawScope, operationId, context: rawContext });
      if (!found.row) return found;
      // Close needs no payload: the owned row's own claims, which its
      // verification-only ticket would carry, suffice (no ticket is made).
      return closeClaims(found.adapter, rowClaims(found.row), found.context);
    },

    /** Presentation helpers of a registered adapter (native recovery page). */
    describeTarget({ operationType, scope, context: rawContext = {} }) {
      const context = snapshotContext(rawContext);
      const adapter = registry.get(operationType);
      if (!adapter) return null;
      let scopeLabel = null;
      try {
        const described = adapter.describeScope
          ? readScoped(`${operationType} describeScope()`, (scoped) => adapter.describeScope({ db: scoped, scope, context }))
          : undefined;
        if (typeof described === 'string' && described.length > 0) scopeLabel = described.slice(0, 120);
      } catch (error) {
        log('warn', 'creation.scope.describe_failed', { operationType, errorName: error?.name });
      }
      return { label: adapter.label ?? operationType, scopeLabel, execution: adapter.execution };
    },

    nativeFormLocation({ operationType, scope, operationId }) {
      const adapter = registry.get(operationType);
      if (!adapter?.nativeFormLocation) return null;
      try {
        const location = adapter.nativeFormLocation({ scope, operationId });
        return typeof location === 'string' && /^\/(?![/\\])/.test(location) ? location : null;
      } catch {
        return null;
      }
    },

    /**
     * Atomic Close (fencing) under the writer lock. Committed wins over Close;
     * terminal states are returned unchanged; an unexecuted operation is
     * closed; an operation whose execution cannot be proven unexecuted
     * returns 'recovery-required' (reserved for external execution models).
     */
    close({ ticket, ownerKey, context: rawContext = {} }) {
      const context = ownedContext(ownerKey, rawContext);
      if (!context) return { disposition: 'not-found' };
      const target = peekTicketTarget(ticket);
      if (!target) return { disposition: 'ticket-invalid', code: 'TICKET_MALFORMED' };
      const adapter = registry.get(target.operationType);
      if (!adapter) return { disposition: 'not-found' };
      const verified = verify(ticket, ownerKey, target.operationType, target.targetScope);
      if (!verified.ok) return verified.disposition;
      return closeClaims(adapter, verified.claims, context);
    },

    /**
     * Owner-scoped recovery listing for one registered type and authorized
     * scope; see `listOperations` below.
     */
    list(request) {
      return listOperations(request);
    },
  };

  // The atomic Close of verified `claims`.
  function closeClaims(adapter, claims, context) {
    let step;
    try {
      step = db.transaction(() => {
        const at = service.now();
        const currentGeneration = repository.getCurrentGeneration();
        const operation = repository.findOwnedOperation(identityOf(claims));
        if (operation && (operation.operationType !== claims.operationType || operation.targetScope !== claims.targetScope)) {
          return { kind: 'not-found' };
        }
        if (claims.generation !== currentGeneration) return { kind: 'timeline', operation };
        if (!operation) return { kind: at >= claims.admissionDeadline ? 'expired' : 'missing' };
        if (operation.state === 'committed' || operation.state === 'rejected' || operation.state === 'closed') {
          return { kind: 'terminal', operation };
        }
        if (operation.state === 'issued' && at >= operation.admissionDeadline) return { kind: 'expired' };
        if (operation.state === 'accepted' && adapter.execution !== 'database') {
          const eligibility = readScoped(`${adapter.operationType} closeEligibility()`,
            (scoped) => adapter.closeEligibility({ db: scoped, operation: describeOperation(operation, currentGeneration) }));
          if (eligibility !== 'closable') {
            return { kind: eligibility === 'processing' ? 'processing' : 'recovery-required' };
          }
        }
        const closed = repository.close({
          ...identityOf(claims), expectedState: operation.state, outcomeCode: CLOSED_BY_OWNER, now: at,
        });
        if (!closed.transitioned) throw new CreationOperationIntegrityError('Close could not fence an eligible operation.');
        return { kind: 'closed-new', operation: closed.operation };
      }).immediate();
    } catch (error) {
      if (isBusyError(error)) return base(claims, { disposition: 'contention', retryable: true, retryAfterSeconds: 1 });
      log('error', 'creation.close.failed', { operationType: claims.operationType, errorName: error?.name });
      return base(claims, { disposition: 'outcome-unknown', retryable: true });
    }
    if (step.kind === 'closed-new') return base(claims, { disposition: 'closed', replayed: false, outcomeCode: CLOSED_BY_OWNER });
    if (step.kind === 'processing' || step.kind === 'recovery-required') {
      return base(claims, { disposition: step.kind, retryable: step.kind === 'processing', retryAfterSeconds: 2 });
    }
    return mapStep(adapter, claims, step, context);
  }

  /**
   * Owner-scoped recovery listing for one registered type and authorized
   * scope: one bounded page, no tickets, fingerprints or payloads. Unused
   * tickets ('issued'/'expired') are distinguished from admitted
   * submissions ('accepted') and terminal receipts.
   *
   * ID-F2 — bounded traversal. Pages follow RECOVERY_RANKS order (admitted
   * unresolved, then unused deliverable, then history), newest first within
   * a rank, operation id as the unique tie-breaker; `nextCursor` (null on
   * the last page) continues after the last row returned. Each page is one
   * read snapshot. Across pages: with no changes every row is returned
   * exactly once; a row whose rank changes between reads (resolved, expired)
   * may be seen again in its new rank or, if it moved to a rank already
   * passed, not again; an operation issued after the traversal began sorts
   * before the cursor and appears on the next first page. `counts` are the
   * scope's current totals of admitted unresolved and unused deliverable
   * operations, so a client can say how many need attention without reading
   * every page.
   */
  function listOperations({ ownerKey, operationType, scope: rawScope, limit = DEFAULT_RECOVERY_LIMIT, cursor = null, context: rawContext = {} }) {
    const context = ownedContext(ownerKey, rawContext);
    if (!context) return { disposition: 'not-found' };
    const adapter = registry.get(operationType);
    if (!adapter) return { disposition: 'unsupported-type' };
    const scope = adapter.parseScope(rawScope);
    if (!isCreationTargetScope(scope)) return { disposition: 'invalid-scope' };
    if (!Number.isSafeInteger(limit) || limit < 1 || limit > MAX_RECOVERY_LIMIT) return { disposition: 'invalid-limit' };
    let after = null;
    if (cursor !== null && cursor !== undefined) {
      after = decodeRecoveryCursor(cursor);
      if (!after) return { disposition: 'invalid-cursor' };
    }
    if (authorize(adapter, scope, context, 'recover') !== true) return { disposition: 'scope-not-found' };
    const { at, currentGeneration, page, counts } = db.transaction(() => {
      const now = service.now();
      return {
        at: now,
        currentGeneration: repository.getCurrentGeneration(),
        page: repository.pageOwnerScopeOperations({ ownerKey, operationType, targetScope: scope, now, limit, after }),
        counts: repository.countOwnerScopeAttention({ ownerKey, operationType, targetScope: scope, now }),
      };
    })();
    const operations = page.rows.map(({ rank, operation: row }) => {
      const summary = describeOperation(row, currentGeneration);
      let category;
      if (!summary.currentTimeline) category = 'historical';
      else if (row.state === 'issued') category = at >= row.admissionDeadline ? 'expired-unused' : 'unused';
      else if (row.state === 'accepted') category = 'submitted-unresolved';
      else category = row.state;
      // Whether the generic atomic Close can fence it (ID-03 native view).
      const closable = summary.currentTimeline
        && (category === 'unused' || (category === 'submitted-unresolved' && adapter.execution === 'database'));
      return { ...summary, category, rank, closable, result: resolveResult(adapter, row, context) };
    });
    const last = page.rows.at(-1);
    return {
      disposition: 'listed', operationType, scope, operations,
      nextCursor: page.more && last
        ? encodeRecoveryCursor({ rank: last.rank, issuedAt: last.operation.issuedAt, operationId: last.operation.operationId })
        : null,
      counts,
      // ID-03 field, now the scope total (not only this page).
      unresolvedCount: counts.accepted,
    };
  }
  return Object.freeze(orchestrator);
}
