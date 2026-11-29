/**
 * ID-07.2d — production Project Status and Project Type option creation
 * adapter for the shared idempotent creation foundation
 * (creation-operation-orchestrator.js, ID-01..ID-03).
 *
 *   settings.project-option.create   POST /settings/defaults/project-options/
 *                                    :catalogue/add — the Add row of the
 *                                    Project Status and Project Type editors
 *                                    of Settings → Defaults.
 *                                    Scope: `project-options:status` or
 *                                    `project-options:project-type` (one
 *                                    installation-wide catalogue each, named
 *                                    by the route's catalogue id).
 *
 * Key enforcement is `required`: the scripted Add row sends a key through the
 * shared controller, and an unkeyed request is answered 428
 * CREATION_KEY_REQUIRED before any domain work.
 *
 * Canonical intent (fingerprint, ID-01 typed encoding): the exact submitted
 * `name` and `color` strings (no trim, no case folding: the catalogue's trim,
 * slug derivation and color normalization apply to what it stores, so
 * `" A "` and `"A"` are two submissions). Refused before admission
 * (`input-invalid`, ticket unused): anything but the form's own two fields, a
 * missing, repeated or non-text value, and ill-formed UTF-16. Excluded:
 * transport (CSRF, ticket). Identical content in two separate operations is
 * two intentional submissions (two tickets); the second is the existing
 * duplicate-name refusal.
 *
 * Execution: `create` builds the existing catalogue service and its
 * repositories over the transaction-scoped write handle of that one call
 * (never the app-graph service), so the catalogue document (the new entry
 * appended exactly as `addOption` always does), its stable result identity
 * (migration 057) and the committed receipt commit in the orchestrator's
 * completion transaction together. Validation, normalization, ordering and
 * name/value uniqueness are the existing `addOption` rules; their refusal
 * becomes a definitive rejected receipt with nothing written. A genuine
 * duplicate is `OPTION_NAME_TAKEN` with the existing field message — distinct
 * from a replayed success, which returns the original option. A stored
 * catalogue that fails integrity validation is not a refusal: the
 * transaction rolls back and the operation stays retryable.
 *
 * Trust boundary (ARCHITECTURE.md, "Transaction-scoped adapter access"): no
 * hook in this module captures or reaches an unrestricted connection,
 * repository or service.
 */
import { createAppMetaRepository } from '../data/app-meta-repository.js';
import {
  createProjectOptionCreationIdentityRecorder,
  createProjectOptionCreationResultReader,
} from '../data/project-option-creation-identity.js';
import { createProjectPageDefaultRepository } from '../data/project-page-default-repository.js';
import { createProjectRepository } from '../data/project-repository.js';
import {
  createProjectOptionCatalogueService,
  ProjectOptionCatalogueValidationError,
  PROJECT_OPTION_NAME_TAKEN,
  PROJECT_STATUS_CATALOGUE_KEY,
  PROJECT_TYPE_CATALOGUE_KEY,
} from './project-option-catalogue-service.js';
import { isProjectOptionCatalogueV1DocumentValid } from './project-option-catalogue-v1.js';
import {
  CreationInputError,
  CreationRefusal,
  defineCreationAdapter,
} from './creation-operation-orchestrator.js';

export const PROJECT_OPTION_CREATE_OPERATION = 'settings.project-option.create';
/** Result reference kind: `{ kind, id: identity row id, key: operation id }`. */
export const PROJECT_OPTION_RESULT_KIND = 'project_option';

// Route catalogue id → catalogue kind and stored document key.
const CATALOGUES = Object.freeze({
  status: Object.freeze({ kind: 'status', key: PROJECT_STATUS_CATALOGUE_KEY, label: 'Project Status options' }),
  'project-type': Object.freeze({ kind: 'projectType', key: PROJECT_TYPE_CATALOGUE_KEY, label: 'Project Type options' }),
});
const SCOPE_PREFIX = 'project-options:';

/** The creation scope of a route catalogue id (`status`, `project-type`). */
export function projectOptionCreationScope(routeId) {
  if (!Object.hasOwn(CATALOGUES, routeId)) throw new TypeError('Unknown Project option catalogue.');
  return `${SCOPE_PREFIX}${routeId}`;
}

function catalogueOfScope(scope) {
  if (typeof scope !== 'string' || !scope.startsWith(SCOPE_PREFIX)) return null;
  const routeId = scope.slice(SCOPE_PREFIX.length);
  return Object.hasOwn(CATALOGUES, routeId) ? CATALOGUES[routeId] : null;
}

/** Versioned by name: a released code never changes meaning. */
export const PROJECT_OPTION_CREATION_REFUSALS = Object.freeze({
  OPTION_INVALID: 'The option was not added because some of its values were not accepted.',
  OPTION_NAME_TAKEN: 'The option was not added because an option with this name already exists.',
});

const MALFORMED_MESSAGE = 'The submission is malformed.';

// ─── Canonicalization (pure; no database access) ───────────────────────────

function malformed(fields) {
  return new CreationInputError(MALFORMED_MESSAGE, fields ? { fields } : undefined);
}

function requireText(input, field, label) {
  if (!Object.hasOwn(input, field)) throw malformed({ [field]: `${label} is required.` });
  const value = input[field];
  // A repeated field (array), a parser-built object or a non-string is
  // ambiguous and refused rather than coerced.
  if (typeof value !== 'string') throw malformed({ [field]: `${label} must be a single text value.` });
  if (!value.isWellFormed()) throw malformed({ [field]: `${label} contains invalid characters.` });
  return value;
}

function canonicalizeOption(input) {
  if (input === null || typeof input !== 'object' || Array.isArray(input)) throw malformed();
  // Anything the form does not send is refused rather than silently dropped
  // from the identity.
  if (Object.keys(input).some((key) => key !== 'name' && key !== 'color')) throw malformed();
  const name = requireText(input, 'name', 'Name');
  const color = requireText(input, 'color', 'Color');
  return { intent: { name, color }, fingerprintFields: [['name', name], ['color', color]] };
}

// ─── Execution over the transaction-scoped handle ──────────────────────────

function createOption({ db, scope, intent, operationId }) {
  const catalogue = catalogueOfScope(scope);
  if (!catalogue) throw new Error('Project option creation scope is invalid.');
  const service = createProjectOptionCatalogueService({
    db,
    appMetaRepository: createAppMetaRepository(db),
    projectRepository: createProjectRepository(db),
    projectPageDefaultRepository: createProjectPageDefaultRepository(db),
  });
  let option;
  try {
    option = service.addOption(catalogue.kind, { name: intent.name, color: intent.color });
  } catch (error) {
    if (error instanceof ProjectOptionCatalogueValidationError) {
      const fields = error.errors && typeof error.errors === 'object' ? { ...error.errors } : {};
      const code = error.code === PROJECT_OPTION_NAME_TAKEN ? 'OPTION_NAME_TAKEN' : 'OPTION_INVALID';
      throw new CreationRefusal(code, {
        fields, message: Object.values(fields).join(' ') || PROJECT_OPTION_CREATION_REFUSALS[code],
      });
    }
    // Anything else (including a stored catalogue failing integrity
    // validation) rolls the whole transaction back; the operation stays
    // retryable.
    throw error;
  }
  const id = createProjectOptionCreationIdentityRecorder(db).record(catalogue.kind, option.value, operationId);
  return { resultRefs: [{ kind: PROJECT_OPTION_RESULT_KIND, id, key: operationId }] };
}

// A committed receipt resolves to its option only while the identity row
// pairs the referenced id with the receipt's own operation id (the row is
// retired with its value, migration 057) and the catalogue of this scope
// still lists that value. An option deleted, replaced, or re-added later
// under the same name is the original result being deleted. Options have no
// per-resource visibility beyond the owner the ledger already enforces.
function resolveOptionResult({ db, scope, resultRefs: refs }) {
  const catalogue = catalogueOfScope(scope);
  const ref = Array.isArray(refs) ? refs.find((candidate) => candidate?.kind === PROJECT_OPTION_RESULT_KIND) : null;
  if (!catalogue || !ref || !Number.isSafeInteger(ref.id) || typeof ref.key !== 'string') return { state: 'unauthorized' };
  const created = createProjectOptionCreationResultReader(db).findCreatedOption(ref.id, ref.key);
  if (!created || created.catalogue !== catalogue.kind) return { state: 'deleted' };
  const stored = db.prepare('SELECT value FROM app_meta WHERE key = ?').get(catalogue.key)?.value;
  const document = JSON.parse(stored);
  // A stored catalogue failing integrity validation is not a deletion: the
  // result is reported unavailable.
  if (!isProjectOptionCatalogueV1DocumentValid(document)) throw new Error('Project option catalogue is invalid.');
  const option = document.entries.find((entry) => entry.value === created.value);
  if (!option) return { state: 'deleted' };
  return { state: 'available', result: { value: option.value, label: option.label, color: option.color } };
}

/** The production Project Status / Project Type option creation adapter. */
export function createProjectOptionCreationAdapters() {
  return [defineCreationAdapter({
    operationType: PROJECT_OPTION_CREATE_OPERATION,
    label: 'Add Project option',
    execution: 'database',
    keyEnforcement: 'required',
    refusalCodes: Object.keys(PROJECT_OPTION_CREATION_REFUSALS),
    parseScope(raw) {
      return catalogueOfScope(raw) ? raw : null;
    },
    // Issuance is open: both catalogues are installation-wide.
    authorizeScope({ scope }) {
      return catalogueOfScope(scope) !== null;
    },
    canonicalize: canonicalizeOption,
    create: createOption,
    resolveResult: resolveOptionResult,
    describeRefusal(code) {
      return PROJECT_OPTION_CREATION_REFUSALS[code] ? { message: PROJECT_OPTION_CREATION_REFUSALS[code] } : null;
    },
    describeScope({ scope }) {
      return catalogueOfScope(scope)?.label || 'Project options';
    },
  })];
}
