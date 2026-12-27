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
 * Execution: CreatorCrate Core creates the option (`completion` and `ledger`
 * 'native'). Its admission and completion transactions append the entry to the
 * catalogue document, record its stable result identity (migration 057) and
 * the receipt together, and it alone reads that ledger afterwards. Validation,
 * normalization, ordering and name/value uniqueness are its own; a refusal is
 * a definitive rejected receipt with nothing written, and a genuine duplicate
 * (`OPTION_NAME_TAKEN`) is distinct from a replayed success, which returns the
 * original option. A stored catalogue that fails integrity validation is not a
 * refusal: the operation stays retryable. This module only recognizes a
 * submission, words a refusal and presents the option Core reports.
 */
import {
  CreationInputError,
  defineCreationAdapter,
} from './creation-operation-orchestrator.js';

export const PROJECT_OPTION_CREATE_OPERATION = 'settings.project-option.create';

// By route catalogue id.
const CATALOGUES = Object.freeze({
  status: Object.freeze({ label: 'Project Status options' }),
  'project-type': Object.freeze({ label: 'Project Type options' }),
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
    completion: 'native',
    ledger: 'native',
    presentNativeResult: ({ entity }) => ({ value: entity.value, label: entity.label, color: entity.color }),
    describeRefusal(code) {
      return PROJECT_OPTION_CREATION_REFUSALS[code] ? { message: PROJECT_OPTION_CREATION_REFUSALS[code] } : null;
    },
    describeScope({ scope }) {
      return catalogueOfScope(scope)?.label || 'Project options';
    },
  })];
}
