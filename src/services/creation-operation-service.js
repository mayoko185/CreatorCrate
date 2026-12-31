/**
 * Creation-operation identity: request owners, the canonical encoding of a
 * payload's fields, and the generation-aware classification of an operation's
 * evidence.
 *
 * No key exists in this process. Owner keys, tickets and keyed fingerprints
 * are the native authentication owner's; this module applies the ledger and
 * admission rules to the values that owner established for one request. It
 * does not authenticate, check CSRF, authorize resources or execute creation.
 */
import crypto from 'node:crypto';
import {
  isCreationOperationType,
  isCreationOwnerKey,
} from '../data/creation-operation-repository.js';

export const MAX_CREATION_TICKET_LENGTH = 768;
export const CURRENT_FINGERPRINT_VERSION = 1;
const CREATION_OWNER_KINDS = Object.freeze(['operator', 'browser']);

const HEX_64 = /^[0-9a-f]{64}$/;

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

/**
 * The key a native request service files a fingerprint under: the operation
 * type and the exact canonical bytes.
 */
export function nativeFingerprintKey(operationType, canonicalBytes) {
  return `${operationType}\n${canonicalBytes.toString('base64')}`;
}

/**
 * The creation-operation service of one web request. It holds no key and
 * derives nothing: the request's
 * owner key, the verification of each ticket it carries and the keyed
 * fingerprint of each canonical payload it delivers were established by the
 * native authentication owner from the request's own evidence before the
 * orchestrator runs (services/native-creation-operations.js), and are given
 * here. Its synchronous surface is the orchestrator's (`deriveOwnerKey`,
 * `verifyTicket`, `computeFingerprint`). Tickets are never signed here:
 * issuance and recovery tickets come only from native `creation_ticket` jobs.
 *
 * `verifications` maps a ticket to the native owner's `recover`-purpose
 * verification of it against its own named type and scope (`{ ok, claims }`
 * or `{ ok: false, code }`); the type and scope the orchestrator asks for are
 * compared here with those claims, in that order. What the operation came to
 * is the ledger's to decide. `fingerprints` maps `nativeFingerprintKey` to `{ fingerprintVersion,
 * payloadFingerprint }`.
 */
export function createNativeRequestCreationService({ ownerKey = null, verifications = new Map(), fingerprints = new Map() }) {
  return Object.freeze({
    deriveOwnerKey({ kind, identity } = {}) {
      if (!CREATION_OWNER_KINDS.includes(kind) || typeof identity !== 'string' || identity.length === 0
        || !isCreationOwnerKey(ownerKey)) {
        throw new CreationOperationInputError('Creation owner is invalid.');
      }
      return ownerKey;
    },
    verifyTicket(ticket, { ownerKey: candidate, operationType, targetScope } = {}) {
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
      return { ok: true, claims: Object.freeze({ ...claims, ownerKey: candidate }) };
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
  });
}
