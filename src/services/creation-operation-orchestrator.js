/**
 * The web layer's part of idempotent creation operations.
 *
 * CreatorCrate Core owns them: it issues their tickets, admits and completes
 * every delivery in transactions of its own, and alone reads and closes what
 * its ledger holds (services/native-creation-operations.js). This module keeps
 * the trust boundary in front of it, for the domain adapters registered here:
 * which types there are and which scopes they accept, the canonical intent of
 * a submission with the fingerprint fields of it, and how a type presents its
 * results and refusals. It has no database. Transport (HTTP) presentation lives
 * in routes/creation-operations.js; this module returns typed dispositions only.
 *
 * ID-F1: a verified delivery is an opaque, orchestrator-owned handle. The
 * verified claims, the fingerprint, a detached snapshot of the canonical intent
 * and the authorization context snapshot (ID-F3: deep-copied, deep-frozen, auth
 * narrowed to enabled/authenticated/username and bound to the owner key) are
 * held privately (WeakMap) at the instant of canonicalization;
 * `completeNatively` accepts only handles this orchestrator minted, and
 * delivers a fresh frozen copy of the snapshot, so no caller or adapter can
 * substitute content after its fingerprint was taken.
 */
import { isCreationOperationType, isCreationTargetScope } from '../data/creation-operation-repository.js';
import {
  creationOwnerSubject,
  encodeFingerprintFields,
  CreationOperationInputError,
  MAX_CREATION_TICKET_LENGTH,
} from './creation-operation-service.js';

/** Outcome code recorded when the owner fences an operation (Close). */
export const CLOSED_BY_OWNER = 'CLOSED_BY_OWNER';
/** Default and maximum size of one recovery listing page. */
export const DEFAULT_RECOVERY_LIMIT = 20;
export const MAX_RECOVERY_LIMIT = 50;
const CURSOR_PREFIX = 'c1.';
const MAX_CURSOR_LENGTH = 160;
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
 * `completeNatively` was given something that is not a delivery this
 * orchestrator verified (forged, copied, or from another orchestrator).
 */
export class CreationAdmissionError extends Error {
  constructor(message = 'Unknown creation delivery.') {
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
  const keyEnforcement = adapter.keyEnforcement ?? 'optional';
  if (!CREATION_KEY_ENFORCEMENT.includes(keyEnforcement)) throw new CreationAdapterContractError('Adapter keyEnforcement is invalid.');
  // WP04A-F3: `issuance: 'exclusive'` makes every ordinary issuance of this
  // type (shared POST /creation-operations and native preparation alike) the
  // native job's scoped check-and-issue: withheld while an earlier operation of
  // the same owner, type and scope may still create. Default 'open' keeps a
  // type's unrestricted issuance.
  const issuance = adapter.issuance ?? 'open';
  if (!CREATION_ISSUANCE_POLICIES.includes(issuance)) throw new CreationAdapterContractError('Adapter issuance policy is invalid.');
  const refusalCodes = new Set(adapter.refusalCodes ?? []);
  for (const code of refusalCodes) {
    if (typeof code !== 'string' || !OUTCOME_CODE.test(code) || RESERVED_OUTCOME_CODES.has(code)) {
      throw new CreationAdapterContractError('Adapter refusal code is invalid or reserved.');
    }
  }
  // `readNativeResults` (optional) reads what Core's receipts leave out of the
  // results of several operations: `async (operationIds) => Map(operation id →
  // presented result)`, without those whose result no longer exists.
  if (adapter.readNativeResults !== undefined && typeof adapter.readNativeResults !== 'function') {
    throw new CreationAdapterContractError('Adapter native result reader is invalid.');
  }
  for (const name of ['parseScope', 'authorizeScope', 'canonicalize', 'presentNativeResult']) requireSync(adapter, name);
  // ID-03 presentation hooks for the native recovery page (all optional):
  // describeScope({ scope, context }) → short label of the target, or a
  // promise of it, and nativeFormLocation({ scope, operationId }) → a
  // same-origin path of the domain's native create form that can resume that
  // operation (operation id only; never the ticket).
  for (const name of ['describeRefusal', 'resultLocation', 'nativeFormLocation']) requireSync(adapter, name, { optional: true });
  if (adapter.label !== undefined && (typeof adapter.label !== 'string' || adapter.label.length === 0 || adapter.label.length > 80)) {
    throw new CreationAdapterContractError('Adapter label is invalid.');
  }
  return Object.freeze({ ...adapter, keyEnforcement, issuance, refusalCodes });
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
 * of a page (rank, issued_at, operation id). Pages are ordered by rank (0
 * admitted and unresolved, 1 unused and still deliverable, 2 everything else),
 * then newest first, then operation id. Non-secret pagination metadata only —
 * never a ticket, owner key, fingerprint or payload — and it grants nothing:
 * every page is read under the request's own owner, type and scope, so a
 * cursor naming another owner's row only positions the caller's own traversal.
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

/**
 * @param {object} deps
 * @param {ReturnType<import('./creation-operation-service.js').createNativeRequestCreationService>} [deps.service] -
 *   the service of the web request it is for; an application graph's own has
 *   none, and only describes its types and is bound to requests (`forRequest`)
 * @param {object[]} [deps.adapters] - the registered domain adapters
 * @param {object} [deps.applicationLogger]
 */
export function createCreationOperationOrchestrator({ service = null, adapters = [], applicationLogger = null } = {}) {
  const registry = new Map();
  for (const raw of adapters) {
    const adapter = Object.isFrozen(raw) && raw.refusalCodes instanceof Set ? raw : defineCreationAdapter(raw);
    if (registry.has(adapter.operationType)) throw new CreationAdapterContractError('Duplicate adapter operationType.');
    registry.set(adapter.operationType, adapter);
  }
  return buildOrchestrator({ service, registry, applicationLogger });
}

// One orchestrator over `service`. `forRequest` binds the same adapters to
// the service of one web request (createNativeRequestCreationService), whose
// owner, ticket verifications and fingerprints the native owner established first.
function buildOrchestrator({ service, registry, applicationLogger }) {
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

  const authorize = (adapter, scope, context, purpose) => adapter.authorizeScope({ scope, context, purpose });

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
    if (!subject) return null;
    try {
      return service.deriveOwnerKey(subject) === ownerKey ? snapshot : null;
    } catch (error) {
      if (error instanceof CreationOperationInputError) return null;
      throw error;
    }
  }

  // Verified deliveries. The handle carries no data; the record is reachable
  // only through this map.
  const nativeDeliveries = new WeakMap();

  function base(claims, extra = {}) {
    return { operationId: claims.operationId, operationType: claims.operationType, scope: claims.targetScope, ...extra };
  }

  // A hook returned a Promise/thenable: its result is refused. Its eventual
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

  function verify(ticket, ownerKey, operationType, targetScope) {
    const verified = service.verifyTicket(ticket, { ownerKey, operationType, targetScope });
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

  // The registered type and authorized scope a recovery request names, or a
  // final disposition.
  function recoveryTarget({ ownerKey, operationType, scope: rawScope, context: rawContext = {} }) {
    const context = ownedContext(ownerKey, rawContext);
    if (!context) return { disposition: 'not-found' };
    const adapter = registry.get(operationType);
    if (!adapter) return { disposition: 'unsupported-type' };
    const scope = adapter.parseScope(rawScope);
    if (!isCreationTargetScope(scope)) return { disposition: 'invalid-scope' };
    if (authorize(adapter, scope, context, 'recover') !== true) return { disposition: 'scope-not-found' };
    return { adapter, scope, context };
  }

  // The verified claims of a ticket a status read or Close carries, with its
  // registered type, or a final disposition.
  function ticketClaims({ ticket, ownerKey, context: rawContext = {} }) {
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
    return { adapter, claims: verified.claims, context };
  }

  const orchestrator = {
    /** This orchestrator over another request's service. */
    forRequest(requestService) {
      return buildOrchestrator({ service: requestService, registry, applicationLogger });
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

    /** The issued disposition of a native original issuance outcome. */
    issuedDisposition({ adapter, operationType, scope, issued }) {
      return {
        disposition: 'issued', operationId: issued.operationId, operationType, scope,
        ticket: issued.ticket, issuedAt: issued.issuedAt, admissionDeadline: issued.admissionDeadline,
        keyEnforcement: adapter.keyEnforcement,
      };
    },

    /**
     * The canonical fingerprint bytes `verifyNativeDelivery` will compute for
     * this delivery, or null when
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

    getAdapter(operationType) {
      return registry.get(operationType) ?? null;
    },

    /**
     * WP04A-F3 — the operation id a ticket names, only once the ticket fully
     * verifies for this owner, type and scope (either capability, any
     * generation); otherwise null. Lets a native form render a non-secret
     * operation association beside a ticket it carries; never authorizes.
     */
    ticketOperationId({ ticket, ownerKey, operationType, scope }) {
      if (typeof ticket !== 'string') return null;
      try {
        const verified = service.verifyTicket(ticket, { ownerKey, operationType, targetScope: scope });
        return verified.ok ? verified.claims.operationId : null;
      } catch {
        return null;
      }
    },

    /**
     * The web layer's part of a keyed delivery, before Core admits and
     * completes it: the request's own authorization context bound to
     * `ownerKey`, the ticket verified for that owner, type and scope, the
     * adapter's canonicalization, and from that one result, in the same
     * synchronous step, a detached frozen intent snapshot and the keyed
     * fingerprint. Returns `{ disposition: 'verified', delivery }`, an opaque
     * handle only `completeNatively` of this orchestrator accepts, or a final
     * disposition (nothing was admitted).
     */
    verifyNativeDelivery({ ticket, ownerKey, operationType, scope, input, context = {} }) {
      const admittedContext = ownedContext(ownerKey, context);
      if (!admittedContext) return { disposition: 'not-found' };
      const adapter = registry.get(operationType);
      if (!adapter) return { disposition: 'unsupported-type' };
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
      const canonicalBytes = Buffer.from(encodeFingerprintFields(canonical.fingerprintFields));
      const fingerprint = service.computeFingerprint(adapter.operationType, canonicalBytes);
      const delivery = Object.freeze(Object.create(null, {
        operationId: { value: claims.operationId, enumerable: true },
        operationType: { value: claims.operationType, enumerable: true },
        scope: { value: claims.targetScope, enumerable: true },
      }));
      nativeDeliveries.set(delivery, Object.freeze({
        adapter,
        claims: Object.freeze({ ...claims }),
        fingerprint: Object.freeze({ version: fingerprint.fingerprintVersion, digest: fingerprint.payloadFingerprint }),
        canonicalBytes,
        intentSnapshot,
      }));
      return { disposition: 'verified', delivery };
    },

    /**
     * Delivers a verified delivery and presents Core's decision as a typed
     * disposition. `deliver` receives `{ claims, fingerprint, intent,
     * canonical }` (the verified claims, the fingerprint, a fresh frozen copy
     * of the intent snapshot and a copy of the canonical bytes the fingerprint
     * is of) and resolves with Core's ledger outcome:
     * `{ disposition, replayed, state, outcomeCode, fields, result }`, where
     * `disposition` is a ledger disposition (`committed`, `rejected`,
     * `closed`, `historical`, `replaced-timeline`, `expired`, `missing`,
     * `payload-mismatch`, `unverified`, `not-found`), a failure known not to
     * have committed (`admission-failed`, `execution-failed`, `not-run`), a
     * job never admitted (`busy`, `unavailable`) or `outcome-unknown`, and
     * `result` is `{ state, entity }` as Core resolved the original result.
     * Nothing here infers a commit.
     */
    async completeNatively(delivery, deliver) {
      const record = (delivery !== null && typeof delivery === 'object') ? nativeDeliveries.get(delivery) : undefined;
      if (!record) throw new CreationAdmissionError();
      const { adapter, claims, fingerprint, canonicalBytes, intentSnapshot } = record;
      let outcome;
      try {
        outcome = await deliver(Object.freeze({
          claims, fingerprint, intent: detachIntent(intentSnapshot, { freeze: true }), canonical: Buffer.from(canonicalBytes),
        }));
      } catch (error) {
        log('error', 'creation.native.delivery_failed', { operationType: claims.operationType, errorName: error?.name });
        return base(claims, { disposition: 'outcome-unknown', retryable: true });
      }
      const present = (result) => orchestrator.presentStoredResult(adapter, result) ?? { state: 'unavailable' };
      const described = (code) => {
        const text = adapter.describeRefusal?.(code)?.message;
        return typeof text === 'string' ? text.slice(0, MAX_REFUSAL_MESSAGE) : null;
      };
      const replayed = outcome?.replayed !== false;
      switch (outcome?.disposition) {
        case 'committed':
          return orchestrator.completeStoredResults(
            adapter, base(claims, { disposition: 'committed', replayed, result: present(outcome.result) }),
          );
        case 'rejected':
          return base(claims, {
            disposition: 'rejected', replayed, outcomeCode: outcome.outcomeCode ?? null,
            message: described(outcome.outcomeCode),
            // Field-level messages exist only in the first response.
            fields: replayed ? null : sanitizeRefusalFields(outcome.fields), fieldsRetained: false,
          });
        case 'closed': return base(claims, { disposition: 'closed', replayed: true, outcomeCode: outcome.outcomeCode ?? null });
        case 'historical':
          return orchestrator.completeStoredResults(adapter, base(claims, {
            disposition: 'historical', executable: false, state: outcome.state ?? null, outcomeCode: outcome.outcomeCode ?? null,
            result: outcome.state === 'committed' ? present(outcome.result) : null,
          }));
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
     * A committed result as Core resolved it (`{ state, entity }`), as a
     * disposition presents it.
     */
    presentStoredResult(adapter, result) {
      if (!result) return null;
      if (result.state !== 'available') return { state: result.state === 'deleted' ? 'deleted' : 'unavailable' };
      const presented = adapter.presentNativeResult({ entity: result.entity });
      return { state: 'available', result: presented, location: adapter.resultLocation?.(presented) ?? null };
    },

    /**
     * Completes the presented results of `told` (a disposition, or a list of
     * operations) with what the worker's receipts leave out of them, where
     * the type reads that (`readNativeResults`). What a receipt told stands
     * while it cannot be read now; a result that is gone by then is deleted,
     * but never the one this very delivery committed.
     */
    async completeStoredResults(adapter, told) {
      if (!adapter.readNativeResults) return told;
      const operations = (Array.isArray(told) ? told : [told]).filter(({ result }) => result?.state === 'available');
      if (operations.length === 0) return told;
      let results;
      try {
        results = await adapter.readNativeResults(operations.map(({ operationId }) => operationId));
      } catch (error) {
        log('warn', 'creation.result.resolve_failed', { operationType: adapter.operationType, errorName: error?.name });
        return told;
      }
      for (const operation of operations) {
        const result = results.get(operation.operationId);
        if (result !== undefined) operation.result = { ...operation.result, result };
        else if (operation.replayed !== false) operation.result = { state: 'deleted' };
      }
      return told;
    },

    /**
     * What a ticket carried by a status read or Close is about, without the
     * ledger: `{ adapter, claims, context }` or a final disposition.
     */
    ticketClaims,

    /**
     * What a recovery request names, without the ledger: `{ adapter, scope,
     * context }` or a final disposition.
     */
    operationTarget: recoveryTarget,

    /** Presentation helpers of a registered adapter (native recovery page). */
    async describeTarget({ operationType, scope, context: rawContext = {} }) {
      const context = snapshotContext(rawContext);
      const adapter = registry.get(operationType);
      if (!adapter) return null;
      let scopeLabel = null;
      try {
        const described = await adapter.describeScope?.({ scope, context });
        if (typeof described === 'string' && described.length > 0) scopeLabel = described.slice(0, 120);
      } catch (error) {
        log('warn', 'creation.scope.describe_failed', { operationType, errorName: error?.name });
      }
      return { label: adapter.label ?? operationType, scopeLabel };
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

  };
  return Object.freeze(orchestrator);
}
