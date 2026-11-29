/**
 * ID-07.2a — production Release signature creation adapter for the shared
 * idempotent creation foundation (creation-operation-orchestrator.js,
 * ID-01..ID-03).
 *
 *   releases.signature.create   POST /settings/release-signatures — the Add
 *                               signature form of the Manage Signatures
 *                               dialog, on every page that renders it (JSON).
 *                               Scope: `release-signatures`, the one
 *                               installation-wide catalogue.
 *
 * Key enforcement stays `optional`: an unkeyed JSON POST keeps the existing
 * route code (and its full-catalogue response) unchanged.
 *
 * Canonical intent (fingerprint, ID-01 typed encoding): the exact submitted
 * `name` and `body` strings. As for Books and Chapters, the name identity is
 * the submitted string (no trim): the domain's trim applies to what it
 * stores, so `" A "` and `"A"` are two submissions. Refused before admission
 * (`input-invalid`, ticket unused): anything but a JSON object of exactly
 * `name` and `body` text values, and ill-formed UTF-16. Excluded: transport
 * (CSRF, ticket). Identical content in two separate operations is two
 * intentional signatures (two tickets), never deduplicated.
 *
 * Execution: `create` builds the existing Release signature settings service
 * and app metadata repository over the transaction-scoped write handle of
 * that one call (never the app-graph service), so the catalogue document
 * (the new entry appended with a fresh random UUID, exactly as `add` always
 * does), its stable result identity (release_signature_creation_operations)
 * and the committed receipt commit in the orchestrator's completion
 * transaction together. Name/body validation is the existing `add`
 * validation; its refusal becomes a definitive rejected receipt with nothing
 * written. A stored catalogue that fails integrity validation is not a
 * refusal: the transaction rolls back and the operation stays retryable.
 *
 * Trust boundary (ARCHITECTURE.md, "Transaction-scoped adapter access"): no
 * hook in this module captures or reaches an unrestricted connection,
 * repository or service.
 */
import { createAppMetaRepository } from '../data/app-meta-repository.js';
import {
  createReleaseSignatureCreationIdentityRecorder,
  createReleaseSignatureCreationResultReader,
} from '../data/release-signature-creation-identity.js';
import {
  createReleaseSignatureSettingsService,
  parseReleaseSignatureDocument,
  ReleaseSignatureValidationError,
  RELEASE_SIGNATURES_KEY,
} from './release-signature-settings-service.js';
import {
  CreationInputError,
  CreationRefusal,
  defineCreationAdapter,
} from './creation-operation-orchestrator.js';

export const RELEASE_SIGNATURE_CREATE_OPERATION = 'releases.signature.create';
/** Result reference kind: `{ kind, id: identity row id, key: operation id }`. */
export const RELEASE_SIGNATURE_RESULT_KIND = 'release_signature';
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

// ─── Execution over the transaction-scoped handle ──────────────────────────

function createSignature({ db, intent, operationId }) {
  const service = createReleaseSignatureSettingsService({ db, appMetaRepository: createAppMetaRepository(db) });
  const existing = new Set(service.getConfiguration().entries.map((entry) => entry.id));
  let document;
  try {
    document = service.add({ name: intent.name, body: intent.body });
  } catch (error) {
    if (error instanceof ReleaseSignatureValidationError) {
      const fields = error.errors && typeof error.errors === 'object' ? { ...error.errors } : {};
      throw new CreationRefusal('SIGNATURE_INVALID', {
        fields, message: Object.values(fields).join(' ') || RELEASE_SIGNATURE_CREATION_REFUSALS.SIGNATURE_INVALID,
      });
    }
    // Anything else (including a stored catalogue failing integrity
    // validation) rolls the whole transaction back; the operation stays
    // retryable.
    throw error;
  }
  const added = document.entries.filter((entry) => !existing.has(entry.id));
  if (added.length !== 1) throw new Error('Release signature addition did not produce exactly one signature.');
  const id = createReleaseSignatureCreationIdentityRecorder(db).record(added[0].id, operationId);
  return { resultRefs: [{ kind: RELEASE_SIGNATURE_RESULT_KIND, id, key: operationId }] };
}

// A committed receipt resolves to its signature only while the identity row
// pairs the referenced id with the receipt's own operation id and the
// catalogue still holds that signature UUID. Signatures have no per-resource
// visibility beyond the owner the ledger already enforces.
function resolveSignatureResult({ db, resultRefs: refs }) {
  const ref = Array.isArray(refs) ? refs.find((candidate) => candidate?.kind === RELEASE_SIGNATURE_RESULT_KIND) : null;
  if (!ref || !Number.isSafeInteger(ref.id) || typeof ref.key !== 'string') return { state: 'unauthorized' };
  const signatureId = createReleaseSignatureCreationResultReader(db).findCreatedSignatureId(ref.id, ref.key);
  if (!signatureId) return { state: 'deleted' };
  const stored = db.prepare('SELECT value FROM app_meta WHERE key = ?').get(RELEASE_SIGNATURES_KEY)?.value;
  const signature = parseReleaseSignatureDocument(stored).entries.find((entry) => entry.id === signatureId);
  if (!signature) return { state: 'deleted' };
  return { state: 'available', result: { id: signature.id, name: signature.name, body: signature.body } };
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
    create: createSignature,
    resolveResult: resolveSignatureResult,
    describeRefusal(code) {
      return RELEASE_SIGNATURE_CREATION_REFUSALS[code] ? { message: RELEASE_SIGNATURE_CREATION_REFUSALS[code] } : null;
    },
    describeScope() {
      return 'Release signatures';
    },
  })];
}
