/**
 * ID-01 — creation-operation identity: tickets, owners, payload fingerprints
 * and the generation-aware classification of an operation's evidence.
 *
 * Key material. Every key is derived (HKDF-SHA256) from the persistent
 * installation secret, the `csrfPepper` in APP_DATA_ROOT/auth-enablement.json
 * (auth-state.js). That value is generated once per installation, survives
 * restarts and authentication enable/disable, is never sent to a client and is
 * not part of a database backup. Each purpose has its own HKDF `info`, so a
 * ticket MAC, an owner key, a payload fingerprint and the public installation
 * id can never be substituted for one another, nor for the pepper's existing
 * direct uses (disabled-mode CSRF tokens, Page deletion Undo). Replacing the
 * pepper is an installation identity change: every earlier ticket, owner key
 * and fingerprint then fails closed.
 *
 * This module establishes the identity contract only. It does not
 * authenticate, check CSRF, authorize resources or execute creation; ID-02
 * (admission/execution orchestration and HTTP) and the domain integrations do.
 */
import crypto from 'node:crypto';
import {
  isCreationGeneration,
  isCreationOperationId,
  isCreationOperationType,
  isCreationOwnerKey,
  isCreationTargetScope,
} from '../data/creation-operation-repository.js';

export const CREATION_TICKET_PREFIX = 'cco1';
/**
 * ID-F2 — prefix of a *verification-only* recovery ticket. Same claims as the
 * original ticket, but a distinct MAC label, so neither form can be turned
 * into the other. It authorizes status, Close and the delivery of re-entered
 * content that the server checks against an already-bound fingerprint; it can
 * never bind a payload to an operation that has none.
 */
export const CREATION_RECOVERY_TICKET_PREFIX = 'ccr1';
/** Capabilities a verified ticket carries. */
export const CREATION_TICKET_CAPABILITIES = Object.freeze(['deliver', 'verify']);
export const CREATION_TICKET_VERSION = 1;
export const MAX_CREATION_TICKET_LENGTH = 768;
export const DEFAULT_ADMISSION_WINDOW_MS = 7 * 24 * 60 * 60 * 1000;
export const CURRENT_FINGERPRINT_VERSION = 1;
export const CREATION_OWNER_KINDS = Object.freeze(['operator', 'browser']);

const HKDF_SALT = Buffer.from('creatorcrate.creation-operations', 'utf8');
const HKDF_INFO = Object.freeze({
  ticket: 'creatorcrate/creation-operation/ticket-mac/v1',
  owner: 'creatorcrate/creation-operation/owner-key/v1',
  fingerprint: 'creatorcrate/creation-operation/payload-fingerprint/v1',
  installation: 'creatorcrate/creation-operation/installation-id/v1',
});
const TICKET_MAC_LABEL = 'creatorcrate.creation-ticket.v1';
const RECOVERY_TICKET_MAC_LABEL = 'creatorcrate.creation-recovery-ticket.v1';
const OWNER_LABEL = 'creatorcrate.creation-owner.v1';
const FINGERPRINT_LABEL = 'creatorcrate.creation-fingerprint.v1';
const HEX_64 = /^[0-9a-f]{64}$/;
const HEX_32 = /^[0-9a-f]{32}$/;
const BASE64URL = /^[A-Za-z0-9_-]+$/;
const TICKET_FIELDS = ['v', 'i', 'g', 'o', 't', 's', 'd'];
const MAX_OWNER_IDENTITY_LENGTH = 512;

export class CreationOperationConfigurationError extends Error {
  constructor(message = 'Creation operations are not configured.') {
    super(message);
    this.name = 'CreationOperationConfigurationError';
    this.code = 'CREATION_OPERATIONS_NOT_CONFIGURED';
  }
}

export class CreationOperationInputError extends Error {
  constructor(message) {
    super(message);
    this.name = 'CreationOperationInputError';
  }
}

function lengthPrefixed(...parts) {
  const chunks = [];
  for (const part of parts) {
    const bytes = Buffer.isBuffer(part) ? part : Buffer.from(String(part), 'utf8');
    const length = Buffer.alloc(4);
    length.writeUInt32BE(bytes.length);
    chunks.push(length, bytes);
  }
  return Buffer.concat(chunks);
}

function deriveKey(secret, info, length = 32) {
  return Buffer.from(crypto.hkdfSync('sha256', secret, HKDF_SALT, Buffer.from(info, 'utf8'), length));
}

function hmac(key, data) {
  return crypto.createHmac('sha256', key).update(data).digest();
}

function equalBytes(a, b) {
  return a.length === b.length && crypto.timingSafeEqual(a, b);
}

/**
 * Typed, length-prefixed encoding for a domain's canonical intent. It decides
 * nothing about semantic equivalence: the domain integration chooses which
 * fields exist, their order, and whether a list is ordered (`list`) or an
 * unordered set (`set`, sorted bytewise here). Each value is tagged, so an
 * explicit empty string, an absent value, a dynamic-default sentinel and a
 * file digest never collide.
 *
 * Field value forms:
 *   null                       absent
 *   string                     exact UTF-8 text (e.g. Markdown, byte-exact)
 *   integer | boolean
 *   { list: string[] }         ordered association
 *   { set: string[] }          unordered set (sorted, duplicates refused)
 *   { sentinel: name }         a dynamic default resolved server-side later
 *   { sha256: hex64 }          digest of an uploaded file part
 *
 * @param {Array<[string, unknown]>} fields
 * @returns {Buffer}
 */
export function encodeFingerprintFields(fields) {
  if (!Array.isArray(fields)) throw new CreationOperationInputError('Fingerprint fields must be an array.');
  const names = new Set();
  const parts = [];
  for (const entry of fields) {
    if (!Array.isArray(entry) || entry.length !== 2) throw new CreationOperationInputError('Fingerprint field is malformed.');
    const [name, value] = entry;
    if (typeof name !== 'string' || !/^[a-z][a-zA-Z0-9_.]{0,63}$/.test(name) || names.has(name)) {
      throw new CreationOperationInputError('Fingerprint field name is invalid or repeated.');
    }
    names.add(name);
    parts.push(name, ...encodeFingerprintValue(value));
  }
  return lengthPrefixed(...parts);
}

function encodeStringList(values, tag) {
  if (!Array.isArray(values) || values.some((value) => typeof value !== 'string')) {
    throw new CreationOperationInputError(`Fingerprint ${tag} must contain strings.`);
  }
  return lengthPrefixed(...values);
}

function encodeFingerprintValue(value) {
  if (value === null) return ['n', ''];
  if (typeof value === 'string') return ['s', value];
  if (typeof value === 'boolean') return ['b', value ? '1' : '0'];
  if (typeof value === 'number') {
    if (!Number.isSafeInteger(value)) throw new CreationOperationInputError('Fingerprint numbers must be safe integers.');
    return ['i', String(value)];
  }
  if (value && typeof value === 'object' && !Array.isArray(value)) {
    const keys = Object.keys(value);
    if (keys.length === 1) {
      const [key] = keys;
      if (key === 'list') return ['l', encodeStringList(value.list, 'list')];
      if (key === 'set') {
        const sorted = [...encodeStringListValues(value.set)].sort(Buffer.compare);
        for (let i = 1; i < sorted.length; i += 1) {
          if (sorted[i].equals(sorted[i - 1])) throw new CreationOperationInputError('Fingerprint set has duplicates.');
        }
        return ['u', lengthPrefixed(...sorted)];
      }
      if (key === 'sentinel' && typeof value.sentinel === 'string' && /^[a-z][a-z0-9_.-]{0,63}$/.test(value.sentinel)) {
        return ['d', value.sentinel];
      }
      if (key === 'sha256' && typeof value.sha256 === 'string' && HEX_64.test(value.sha256)) {
        return ['h', value.sha256];
      }
    }
  }
  throw new CreationOperationInputError('Fingerprint value form is not supported.');
}

function encodeStringListValues(values) {
  encodeStringList(values, 'set');
  return values.map((value) => Buffer.from(value, 'utf8'));
}

/**
 * Pseudonymous-owner subject from the server-established request identity,
 * without changing authentication or CSRF behavior:
 *   - authentication enabled and authenticated: the operator's stable
 *     username (the session row's credential username), so signing in again
 *     recovers the same operations; the transient session secret is not used;
 *   - authentication disabled: the existing disabled-mode CSRF visitor cookie.
 * Neither mode falls back to the other. Returns null when no owner exists.
 *
 * @param {{ auth?: object, visitorSecret?: string|null }} state
 */
export function creationOwnerSubject({ auth, visitorSecret } = {}) {
  if (auth?.enabled === true) {
    if (auth.authenticated === true && typeof auth.username === 'string' && auth.username.length > 0) {
      return { kind: 'operator', identity: auth.username };
    }
    return null;
  }
  if (auth?.enabled === false && typeof visitorSecret === 'string' && visitorSecret.length > 0) {
    return { kind: 'browser', identity: visitorSecret };
  }
  return null;
}

function encodeTicketPayload(claims) {
  // Fixed field order; the MAC covers these exact bytes.
  return Buffer.from(JSON.stringify([
    claims.v, claims.i, claims.g, claims.o, claims.t, claims.s, claims.d,
  ]), 'utf8');
}

function decodeTicketPayload(bytes) {
  let parsed;
  try {
    parsed = JSON.parse(bytes.toString('utf8'));
  } catch {
    return null;
  }
  if (!Array.isArray(parsed) || parsed.length !== TICKET_FIELDS.length) return null;
  const claims = Object.fromEntries(TICKET_FIELDS.map((field, index) => [field, parsed[index]]));
  if (!encodeTicketPayload(claims).equals(bytes)) return null;
  return claims;
}

function decodeBase64Url(text) {
  if (!BASE64URL.test(text)) return null;
  const bytes = Buffer.from(text, 'base64url');
  return bytes.toString('base64url') === text ? bytes : null;
}

/**
 * @param {object} deps
 * @param {string|null|undefined} deps.installationSecret - persistent 256-bit
 *   hex secret (auth-state csrfPepper). Absent → the service reports
 *   `isConfigured() === false` and every keyed primitive throws.
 * @param {ReturnType<import('../data/creation-operation-repository.js').createCreationOperationRepository>} [deps.repository]
 * @param {() => number} [deps.now] - epoch milliseconds
 * @param {(size: number) => Buffer} [deps.randomBytes]
 * @param {number} [deps.admissionWindowMs]
 */
export function createCreationOperationService({
  installationSecret,
  repository = null,
  now = () => Date.now(),
  randomBytes = crypto.randomBytes,
  admissionWindowMs = DEFAULT_ADMISSION_WINDOW_MS,
} = {}) {
  const configured = typeof installationSecret === 'string' && HEX_64.test(installationSecret);
  if (!Number.isSafeInteger(admissionWindowMs) || admissionWindowMs < 1) {
    throw new CreationOperationInputError('admissionWindowMs must be a positive integer.');
  }
  let keys = null;
  if (configured) {
    const secret = Buffer.from(installationSecret, 'hex');
    keys = Object.freeze({
      ticket: deriveKey(secret, HKDF_INFO.ticket),
      owner: deriveKey(secret, HKDF_INFO.owner),
      fingerprint: deriveKey(secret, HKDF_INFO.fingerprint),
      installationId: deriveKey(secret, HKDF_INFO.installation, 16).toString('hex'),
    });
  }

  function requireKeys() {
    if (!keys) throw new CreationOperationConfigurationError();
    return keys;
  }

  function requireRepository() {
    if (!repository) throw new CreationOperationConfigurationError('Creation operations have no ledger repository.');
    return repository;
  }

  function currentTime() {
    const value = now();
    if (!Number.isSafeInteger(value) || value < 0) throw new CreationOperationInputError('Clock returned an invalid time.');
    return value;
  }

  function ticketMac(payloadBytes, ownerKey, capability = 'deliver') {
    const label = capability === 'verify' ? RECOVERY_TICKET_MAC_LABEL : TICKET_MAC_LABEL;
    return hmac(requireKeys().ticket, lengthPrefixed(label, payloadBytes, ownerKey));
  }

  function signTicket({ installationId, generation, operationId, operationType, targetScope, admissionDeadline, ownerKey }, capability = 'deliver') {
    const payload = encodeTicketPayload({
      v: CREATION_TICKET_VERSION, i: installationId, g: generation, o: operationId,
      t: operationType, s: targetScope, d: admissionDeadline,
    });
    const prefix = capability === 'verify' ? CREATION_RECOVERY_TICKET_PREFIX : CREATION_TICKET_PREFIX;
    return `${prefix}.${payload.toString('base64url')}.${ticketMac(payload, ownerKey, capability).toString('base64url')}`;
  }

  function requireRowIdentity({ operationId, generation, ownerKey, operationType, targetScope, admissionDeadline } = {}) {
    if (!isCreationOperationId(operationId) || !isCreationGeneration(generation) || !isCreationOwnerKey(ownerKey)
      || !isCreationOperationType(operationType) || !isCreationTargetScope(targetScope)
      || !Number.isSafeInteger(admissionDeadline) || admissionDeadline < 1) {
      throw new CreationOperationInputError('Operation identity is invalid.');
    }
    return { generation, operationId, operationType, targetScope, admissionDeadline, ownerKey };
  }

  function fingerprintWithVersion(version, operationType, canonicalBytes) {
    if (version !== 1) throw new CreationOperationInputError('Fingerprint version is not supported.');
    if (!isCreationOperationType(operationType)) throw new CreationOperationInputError('operationType is invalid.');
    if (!Buffer.isBuffer(canonicalBytes)) {
      throw new CreationOperationInputError('Fingerprint input must be canonical bytes (see encodeFingerprintFields).');
    }
    return hmac(requireKeys().fingerprint, lengthPrefixed(FINGERPRINT_LABEL, String(version), operationType, canonicalBytes))
      .toString('hex');
  }

  const service = {
    isConfigured() {
      return configured;
    },

    /**
     * ID-02: this service's clock (epoch ms), so orchestration decides
     * admission deadlines, ledger timestamps and assess() classifications
     * from one time source. Read-only; validated like every internal read.
     */
    now() {
      return currentTime();
    },

    /** Public, non-secret identifier of this installation's key material. */
    get installationId() {
      return requireKeys().installationId;
    },

    /**
     * Stable pseudonymous owner key (64 hex) for an owner subject (see
     * creationOwnerSubject). Owner kinds are domain-separated, and the key is
     * keyed by this installation, so a foreign database's owner keys never
     * match a local owner.
     */
    deriveOwnerKey({ kind, identity } = {}) {
      if (!CREATION_OWNER_KINDS.includes(kind)
        || typeof identity !== 'string' || identity.length === 0 || identity.length > MAX_OWNER_IDENTITY_LENGTH) {
        throw new CreationOperationInputError('Creation owner is invalid.');
      }
      return hmac(requireKeys().owner, lengthPrefixed(OWNER_LABEL, kind, identity)).toString('hex');
    },

    /**
     * Issue a new operation in the current generation and return its ticket.
     * Inserts one 'issued' row (atomic on its own); no payload, no creation.
     * @returns {{ ticket, operationId, generation, admissionDeadline, issuedAt }}
     */
    issue({ ownerKey, operationType, targetScope }) {
      const { installationId } = requireKeys();
      const ledger = requireRepository();
      if (!isCreationOwnerKey(ownerKey)) throw new CreationOperationInputError('ownerKey is invalid.');
      if (!isCreationOperationType(operationType)) throw new CreationOperationInputError('operationType is invalid.');
      if (!isCreationTargetScope(targetScope)) throw new CreationOperationInputError('targetScope is invalid.');
      const issuedAt = currentTime();
      const admissionDeadline = issuedAt + admissionWindowMs;
      const generation = ledger.getCurrentGeneration();
      const operationId = randomBytes(16).toString('hex');
      if (!HEX_32.test(operationId)) throw new CreationOperationInputError('Random operation id is invalid.');
      const inserted = ledger.insertIssued({
        operationId, generation, ownerKey, operationType, targetScope, issuedAt, admissionDeadline,
      });
      if (inserted.status !== 'issued') {
        // The generation rotated between the read and the insert (restore).
        throw new CreationOperationConfigurationError('The database generation changed while issuing an operation.');
      }
      const ticket = signTicket({
        installationId, generation, operationId, operationType, targetScope, admissionDeadline, ownerKey,
      });
      return { ticket, operationId, generation, admissionDeadline, issuedAt };
    },

    /**
     * ID-03 — reconstruct the exact *original* (`cco1`, deliver-capable)
     * ticket that `issue` returned for an operation row this owner holds. A
     * ticket is a deterministic MAC over immutable row identity
     * (installation, generation, operation id, type, scope, admission
     * deadline) bound to the owner key, so no ticket secret is stored.
     *
     * ID-F2: server-internal only. It is never handed to a client that has
     * lost the original submission (that client gets `recoveryTicket`
     * instead): a deliver-capable ticket lets whatever content arrives first
     * bind the operation, which would let a newer draft displace the original.
     */
    reconstructTicket(row) {
      const { installationId } = requireKeys();
      return signTicket({ installationId, ...requireRowIdentity(row) });
    },

    /**
     * ID-F2 — the verification-only recovery ticket (`ccr1`) of an operation
     * row this owner holds: same deterministic claims, distinct MAC label.
     * `verifyTicket` reports it with `capability: 'verify'`; admission then
     * refuses to bind it to an operation whose payload is not yet bound, and
     * otherwise compares the delivered content with the bound fingerprint.
     */
    recoveryTicket(row) {
      const { installationId } = requireKeys();
      return signTicket({ installationId, ...requireRowIdentity(row) }, 'verify');
    },

    /**
     * Verify a ticket for this owner, operation type and target scope.
     *
     * `purpose: 'admit'` (first admission of a payload) additionally requires
     * the ticket's generation to be the database's current generation and the
     * admission deadline not to have passed. `purpose: 'recover'` (status,
     * replay of an admitted or terminal operation, historical evidence)
     * accepts any generation and an expired deadline; the ledger row then
     * decides (see assess).
     *
     * ID-F2: `claims.capability` is 'deliver' for an original ticket and
     * 'verify' for a recovery ticket (see `recoveryTicket`).
     *
     * @returns {{ ok: true, claims } | { ok: false, code }} — codes carry no
     *   secret, ticket bytes or owner identity.
     */
    verifyTicket(ticket, { ownerKey, operationType, targetScope, purpose } = {}) {
      const { installationId } = requireKeys();
      if (purpose !== 'admit' && purpose !== 'recover') throw new CreationOperationInputError('purpose is invalid.');
      if (!isCreationOwnerKey(ownerKey)) throw new CreationOperationInputError('ownerKey is invalid.');
      if (typeof ticket !== 'string' || ticket.length === 0 || ticket.length > MAX_CREATION_TICKET_LENGTH) {
        return { ok: false, code: 'TICKET_MALFORMED' };
      }
      const parts = ticket.split('.');
      if (parts.length !== 3) return { ok: false, code: 'TICKET_MALFORMED' };
      let capability;
      if (parts[0] === CREATION_TICKET_PREFIX) capability = 'deliver';
      else if (parts[0] === CREATION_RECOVERY_TICKET_PREFIX) capability = 'verify';
      else return { ok: false, code: /^cc[or]\d+$/.test(parts[0]) ? 'TICKET_UNSUPPORTED_VERSION' : 'TICKET_MALFORMED' };
      const payload = decodeBase64Url(parts[1]);
      const mac = decodeBase64Url(parts[2]);
      if (!payload || !mac || mac.length !== 32) return { ok: false, code: 'TICKET_MALFORMED' };
      const claims = decodeTicketPayload(payload);
      if (!claims) return { ok: false, code: 'TICKET_MALFORMED' };
      if (claims.v !== CREATION_TICKET_VERSION) return { ok: false, code: 'TICKET_UNSUPPORTED_VERSION' };
      if (typeof claims.i !== 'string' || !HEX_32.test(claims.i)
        || !isCreationGeneration(claims.g) || !isCreationOperationId(claims.o)
        || !isCreationOperationType(claims.t) || !isCreationTargetScope(claims.s)
        || !Number.isSafeInteger(claims.d) || claims.d < 1) {
        return { ok: false, code: 'TICKET_MALFORMED' };
      }
      if (claims.i !== installationId) return { ok: false, code: 'TICKET_FOREIGN_INSTALLATION' };
      // The owner is bound into the MAC, not disclosed in the ticket: a
      // different owner's verification is indistinguishable from a forgery.
      if (!equalBytes(ticketMac(payload, ownerKey, capability), mac)) return { ok: false, code: 'TICKET_INVALID' };
      if (claims.t !== operationType) return { ok: false, code: 'TICKET_TYPE_MISMATCH' };
      if (claims.s !== targetScope) return { ok: false, code: 'TICKET_SCOPE_MISMATCH' };
      const verified = Object.freeze({
        version: claims.v, installationId: claims.i, generation: claims.g, operationId: claims.o,
        operationType: claims.t, targetScope: claims.s, admissionDeadline: claims.d, ownerKey, capability,
      });
      if (purpose === 'admit') {
        // First admission binds a payload: a verification-only ticket never can.
        if (capability !== 'deliver') return { ok: false, code: 'TICKET_VERIFY_ONLY' };
        if (claims.g !== requireRepository().getCurrentGeneration()) return { ok: false, code: 'TICKET_GENERATION_FENCED' };
        if (currentTime() >= claims.d) return { ok: false, code: 'TICKET_ADMISSION_EXPIRED' };
      }
      return { ok: true, claims: verified };
    },

    /**
     * Classify what this database can prove about a verified ticket's
     * operation (read-only). `executable` is true only for a current-
     * generation row the caller may still admit or resume.
     *   'issued'                current generation, unadmitted, before deadline
     *   'expired'               unadmitted and past its deadline (row present
     *                           or already cleaned up): never executable again
     *   'accepted'              payload bound, no committed result yet
     *   'committed'|'rejected'|'closed'   terminal receipt (current generation)
     *   'historical'            receipt from an earlier timeline found in this
     *                           database: evidence only, never authorizes writes
     *   'replaced-timeline'     earlier-generation ticket with no receipt here:
     *                           its outcome belongs to a replaced timeline and
     *                           cannot be confirmed (and is not a fresh operation)
     *   'missing'               current-generation ticket, unexpired, no row:
     *                           an anomaly; refuse, never treat as fresh
     */
    assess(claims) {
      return assessClaims(requireRepository(), currentTime(), claims);
    },

    /**
     * Keyed payload fingerprint (64 hex) of a domain's canonical bytes, under
     * the current fingerprint version. Distinct key and label from tickets.
     * @returns {{ fingerprintVersion: number, payloadFingerprint: string }}
     */
    computeFingerprint(operationType, canonicalBytes) {
      return {
        fingerprintVersion: CURRENT_FINGERPRINT_VERSION,
        payloadFingerprint: fingerprintWithVersion(CURRENT_FINGERPRINT_VERSION, operationType, canonicalBytes),
      };
    },

    /**
     * Compare a candidate payload with a stored fingerprint using the stored
     * version's algorithm (supports replay of operations admitted under an
     * older version). Constant-time comparison.
     */
    fingerprintMatches({ fingerprintVersion, payloadFingerprint }, operationType, canonicalBytes) {
      if (typeof payloadFingerprint !== 'string' || !HEX_64.test(payloadFingerprint)) return false;
      const candidate = fingerprintWithVersion(fingerprintVersion, operationType, canonicalBytes);
      return equalBytes(Buffer.from(candidate, 'hex'), Buffer.from(payloadFingerprint, 'hex'));
    },
  };
  return Object.freeze(service);
}

/**
 * Classify what the ledger can prove about verified `claims` at `at`
 * (read-only); see the service's `assess`.
 */
function assessClaims(ledger, at, claims) {
  const currentGeneration = ledger.getCurrentGeneration();
  const operation = ledger.findOwnedOperation({
    operationId: claims.operationId, generation: claims.generation, ownerKey: claims.ownerKey,
  });
  if (operation && (operation.operationType !== claims.operationType || operation.targetScope !== claims.targetScope)) {
    return { status: 'missing', executable: false, operation: null };
  }
  if (claims.generation !== currentGeneration) {
    return operation
      ? { status: 'historical', executable: false, operation }
      : { status: 'replaced-timeline', executable: false, operation: null };
  }
  if (!operation) {
    return { status: at >= claims.admissionDeadline ? 'expired' : 'missing', executable: false, operation: null };
  }
  if (operation.state === 'issued') {
    return at >= operation.admissionDeadline
      ? { status: 'expired', executable: false, operation }
      : { status: 'issued', executable: true, operation };
  }
  return { status: operation.state, executable: operation.state === 'accepted', operation };
}

/**
 * The key a native request service files a fingerprint under: the operation
 * type and the exact canonical bytes.
 */
export function nativeFingerprintKey(operationType, canonicalBytes) {
  return `${operationType}\n${canonicalBytes.toString('base64')}`;
}

/**
 * The creation-operation service of one web request in the Rust-led
 * connected composition. It holds no key and derives nothing: the request's
 * owner key, the verification of each ticket it carries and the keyed
 * fingerprint of each canonical payload it delivers were established by the
 * native authentication owner from the request's own evidence before the
 * orchestrator runs (services/native-creation-operations.js), and are given
 * here. Its synchronous surface is the orchestrator's (`deriveOwnerKey`,
 * `verifyTicket`, `assess`, `computeFingerprint`, `fingerprintMatches`, `now`),
 * so the orchestrator's transactions stay synchronous and no native request
 * runs inside one. Tickets are never signed here: issuance and recovery
 * tickets come only from native `creation_ticket` jobs.
 *
 * `verifications` maps a ticket to the native owner's `recover`-purpose
 * verification of it against its own named type and scope (`{ ok, claims }`
 * or `{ ok: false, code }`); the type, scope and admission rules the
 * orchestrator asks for are applied here to those claims, in the outgoing
 * order. `fingerprints` maps `nativeFingerprintKey` to `{ fingerprintVersion,
 * payloadFingerprint }`.
 */
export function createNativeRequestCreationService({
  repository, ownerKey = null, verifications = new Map(), fingerprints = new Map(), now = () => Date.now(),
}) {
  function currentTime() {
    const value = now();
    if (!Number.isSafeInteger(value) || value < 0) throw new CreationOperationInputError('Clock returned an invalid time.');
    return value;
  }
  function natively() {
    return new CreationOperationConfigurationError('Creation tickets are issued only by the native authority.');
  }
  const service = {
    isConfigured() {
      return true;
    },
    now() {
      return currentTime();
    },
    get installationId() {
      throw natively();
    },
    deriveOwnerKey({ kind, identity } = {}) {
      if (!CREATION_OWNER_KINDS.includes(kind) || typeof identity !== 'string' || identity.length === 0
        || !isCreationOwnerKey(ownerKey)) {
        throw new CreationOperationInputError('Creation owner is invalid.');
      }
      return ownerKey;
    },
    issue() {
      throw natively();
    },
    reconstructTicket() {
      throw natively();
    },
    recoveryTicket() {
      throw natively();
    },
    verifyTicket(ticket, { ownerKey: candidate, operationType, targetScope, purpose } = {}) {
      if (purpose !== 'admit' && purpose !== 'recover') throw new CreationOperationInputError('purpose is invalid.');
      if (!isCreationOwnerKey(candidate)) throw new CreationOperationInputError('ownerKey is invalid.');
      if (typeof ticket !== 'string' || ticket.length === 0 || ticket.length > MAX_CREATION_TICKET_LENGTH) {
        return { ok: false, code: 'TICKET_MALFORMED' };
      }
      const verified = verifications.get(ticket);
      if (verified === undefined) {
        throw new CreationOperationConfigurationError('The ticket was not verified natively for this request.');
      }
      // The native verification bound the ticket to this request's own owner;
      // any other owner's is indistinguishable from a forgery.
      if (!verified.ok) return { ok: false, code: verified.code };
      if (candidate !== ownerKey) return { ok: false, code: 'TICKET_INVALID' };
      const { claims } = verified;
      if (claims.operationType !== operationType) return { ok: false, code: 'TICKET_TYPE_MISMATCH' };
      if (claims.targetScope !== targetScope) return { ok: false, code: 'TICKET_SCOPE_MISMATCH' };
      const result = Object.freeze({ ...claims, ownerKey: candidate });
      if (purpose === 'admit') {
        if (result.capability !== 'deliver') return { ok: false, code: 'TICKET_VERIFY_ONLY' };
        if (result.generation !== repository.getCurrentGeneration()) return { ok: false, code: 'TICKET_GENERATION_FENCED' };
        if (currentTime() >= result.admissionDeadline) return { ok: false, code: 'TICKET_ADMISSION_EXPIRED' };
      }
      return { ok: true, claims: result };
    },
    assess(claims) {
      return assessClaims(repository, currentTime(), claims);
    },
    computeFingerprint(operationType, canonicalBytes) {
      if (!isCreationOperationType(operationType)) throw new CreationOperationInputError('operationType is invalid.');
      if (!Buffer.isBuffer(canonicalBytes)) {
        throw new CreationOperationInputError('Fingerprint input must be canonical bytes (see encodeFingerprintFields).');
      }
      const fingerprint = fingerprints.get(nativeFingerprintKey(operationType, canonicalBytes));
      if (!fingerprint) throw new CreationOperationConfigurationError('The payload was not fingerprinted natively for this request.');
      return fingerprint;
    },
    fingerprintMatches({ fingerprintVersion, payloadFingerprint }, operationType, canonicalBytes) {
      if (fingerprintVersion !== CURRENT_FINGERPRINT_VERSION) throw new CreationOperationInputError('Fingerprint version is not supported.');
      if (typeof payloadFingerprint !== 'string' || !HEX_64.test(payloadFingerprint)) return false;
      const candidate = service.computeFingerprint(operationType, canonicalBytes);
      return equalBytes(Buffer.from(candidate.payloadFingerprint, 'hex'), Buffer.from(payloadFingerprint, 'hex'));
    },
  };
  return Object.freeze(service);
}
