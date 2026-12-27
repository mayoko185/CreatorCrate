/**
 * Production Release signature creation adapter for the shared idempotent
 * creation foundation (creation-operation-orchestrator.js).
 *
 *   releases.signature.create   POST /settings/release-signatures: the Add
 *                               signature form of the Manage Signatures
 *                               dialog, on every page that renders it (JSON).
 *                               Scope: `release-signatures`, the one
 *                               installation-wide catalogue.
 *
 * Key enforcement is `optional`: an unkeyed JSON POST keeps its own route
 * code and its full-catalogue response.
 *
 * Canonical intent (fingerprint): the exact submitted name and body strings.
 * Refused before admission (`input-invalid`, ticket unused): anything but a
 * JSON object of exactly `name` and `body` text values, and ill-formed
 * UTF-16. Excluded: transport (CSRF, ticket). Identical content in two
 * separate operations is two intentional signatures (two tickets), never
 * deduplicated.
 *
 * The signature is added by CreatorCrate Core (`completion` and `ledger`
 * 'native'): the catalogue document with the new entry, its stable result
 * identity and the committed receipt are one transaction. A name or body it
 * does not accept is a definitive rejected receipt with nothing written; a
 * stored catalogue that is itself invalid is no refusal, and the operation
 * stays retryable.
 */
import { CreationInputError, defineCreationAdapter } from './creation-operation-orchestrator.js';

export const RELEASE_SIGNATURE_CREATE_OPERATION = 'releases.signature.create';
/** The one catalogue every signature belongs to. */
export const RELEASE_SIGNATURE_CREATION_SCOPE = 'release-signatures';

/** Versioned by name: a released code never changes meaning. */
export const RELEASE_SIGNATURE_CREATION_REFUSALS = Object.freeze({
  SIGNATURE_INVALID: 'The signature was not added because some of its values were not accepted.',
});

const MALFORMED_MESSAGE = 'The submission is malformed.';

// ─── Canonicalization (pure; no database access) ───────────────────────────

function malformed(fields) {
  return new CreationInputError(MALFORMED_MESSAGE, fields ? { fields } : undefined);
}

function canonicalizeSignature(input) {
  if (input === null || typeof input !== 'object' || Array.isArray(input)) throw malformed();
  const keys = Object.keys(input);
  // The existing route accepts exactly these two fields; anything else is
  // refused rather than silently dropped from the identity.
  if (keys.length !== 2 || !Object.hasOwn(input, 'name') || !Object.hasOwn(input, 'body')) {
    throw malformed({ signature: 'Name and body are required.' });
  }
  const { name, body } = input;
  if (typeof name !== 'string') throw malformed({ name: 'Name must be a single text value.' });
  if (typeof body !== 'string') throw malformed({ body: 'Body must be a single text value.' });
  if (!name.isWellFormed()) throw malformed({ name: 'Name contains invalid characters.' });
  if (!body.isWellFormed()) throw malformed({ body: 'Body contains invalid characters.' });
  return {
    intent: { name, body },
    fingerprintFields: [['name', name], ['body', body]],
  };
}

/** The production Release signature creation adapter. */
export function createReleaseSignatureCreationAdapters() {
  return [defineCreationAdapter({
    operationType: RELEASE_SIGNATURE_CREATE_OPERATION,
    label: 'Add signature',
    execution: 'database',
    keyEnforcement: 'optional',
    refusalCodes: Object.keys(RELEASE_SIGNATURE_CREATION_REFUSALS),
    parseScope(raw) {
      return raw === RELEASE_SIGNATURE_CREATION_SCOPE ? RELEASE_SIGNATURE_CREATION_SCOPE : null;
    },
    authorizeScope({ scope }) {
      return scope === RELEASE_SIGNATURE_CREATION_SCOPE;
    },
    canonicalize: canonicalizeSignature,
    completion: 'native',
    ledger: 'native',
    presentNativeResult: ({ entity }) => ({ id: entity.id, name: entity.name, body: entity.body }),
    describeRefusal(code) {
      return RELEASE_SIGNATURE_CREATION_REFUSALS[code] ? { message: RELEASE_SIGNATURE_CREATION_REFUSALS[code] } : null;
    },
    describeScope() {
      return 'Release signatures';
    },
  })];
}
