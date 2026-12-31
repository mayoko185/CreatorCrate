/**
 * Production creation adapter for disabled Project asset categories on the
 * shared idempotent creation foundation (creation-operation-orchestrator.js).
 *
 *   projects.asset-category.disabled.create
 *       POST /projects/:projectId/asset-categories — the Add form of a
 *       Project's Manage Categories dialog, with its Enabled switch off.
 *       Scope: `project:<projectId>:asset-categories` (that Project's own
 *       category list).
 *
 * Only a DISABLED category is keyed. A disabled category is database-only:
 * nothing in the Project directory is resolved, inspected or created, so the
 * operation works while Project storage is unavailable. An enabled category
 * creates its directory (filesystem work the completion transaction cannot
 * hold); it is not part of this type and stays the existing unkeyed route
 * code. A keyed submission with the switch on is refused before
 * admission (`input-invalid`, ticket unused). The type requires a key: an
 * unkeyed POST whose parsed Enabled value is off is answered 428
 * CREATION_KEY_REQUIRED by the route and creates nothing; an unkeyed enabled
 * Add keeps the existing route code.
 *
 * Canonical intent (fingerprint, ID-01 typed encoding): the exact submitted
 * display name and directory slug (no trim, no case folding: the domain's
 * normalization applies to what it stores) and the parsed enabled state
 * (always `false`: the switch's lone hidden `0`). Refused before admission:
 * anything but the form's own fields, a missing, repeated or non-text value,
 * ill-formed UTF-16, an enabled value the existing parser does not accept,
 * and an enabled category. Excluded: transport (CSRF, ticket) and `returnTo`
 * (where the dialog answers, never what is created).
 *
 * The category is created by CreatorCrate Core, in two transactions of its own
 * job (`category_catalogue`, `create_disabled`): its admission and its
 * completion write the category (appended last), its stable result identity
 * (migration 056) and the receipt, and it alone reads that ledger afterwards.
 * Validation, the project's standing and the slug's case-insensitive
 * uniqueness within it are its decisions; a refusal is a definitive rejected
 * receipt with nothing written (a genuine naming conflict is
 * `CATEGORY_SLUG_TAKEN`, distinct from a replayed success). The activity is
 * recorded at the route's delivery boundary (first confirmed commit only).
 */
import { AssetCategoryValidationError, parseEnabledField } from './asset-category-validation.js';
import { CreationInputError, defineCreationAdapter } from './creation-operation-orchestrator.js';

export const PROJECT_DISABLED_CATEGORY_CREATE_OPERATION = 'projects.asset-category.disabled.create';

const SCOPE = /^project:([1-9][0-9]*):asset-categories$/;

/** The creation scope of a disabled category of Project `projectId`. */
export function projectDisabledCategoryCreationScope(projectId) {
  return `project:${projectId}:asset-categories`;
}

function parseScope(raw) {
  if (typeof raw !== 'string') return null;
  const match = SCOPE.exec(raw);
  if (!match) return null;
  const id = Number(match[1]);
  return Number.isSafeInteger(id) ? id : null;
}

/** The keyed form never sends this: an enabled category stays unkeyed. */
export const PROJECT_CATEGORY_ENABLED_KEYED_MESSAGE = 'Only a disabled category can be added with a creation key.';

/** Versioned by name: a released code never changes meaning. */
export const PROJECT_DISABLED_CATEGORY_CREATION_REFUSALS = Object.freeze({
  PROJECT_NOT_FOUND: 'The category was not added because its project is no longer available.',
  PROJECT_ARCHIVED: 'The category was not added because its project is archived.',
  CATEGORY_INVALID: 'The category was not added because some of its values were not accepted.',
  CATEGORY_SLUG_TAKEN: 'The category was not added because a category with this directory slug already exists in this project.',
});

const MALFORMED_MESSAGE = 'The submission is malformed.';
const ALLOWED_FIELDS = ['displayName', 'directorySlug', 'enabled', 'returnTo'];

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

function canonicalizeDisabledCategory(input, { scope }) {
  if (parseScope(scope) === null) throw new CreationInputError('The creation target is invalid.');
  if (input === null || typeof input !== 'object' || Array.isArray(input)) throw malformed();
  // Anything the form does not send is refused rather than silently dropped
  // from the identity.
  if (Object.keys(input).some((key) => !ALLOWED_FIELDS.includes(key))) throw malformed();
  if (Object.hasOwn(input, 'returnTo') && typeof input.returnTo !== 'string') throw malformed();
  const displayName = requireText(input, 'displayName', 'Display name');
  const directorySlug = requireText(input, 'directorySlug', 'Directory slug');
  let enabled;
  try {
    // The existing parser and default: a missing switch is the form's
    // default (on), which is not a disabled category.
    enabled = parseEnabledField(input.enabled, { defaultValue: true });
  } catch (error) {
    if (error instanceof AssetCategoryValidationError) throw malformed({ ...error.errors });
    throw error;
  }
  if (enabled !== false) throw malformed({ enabled: PROJECT_CATEGORY_ENABLED_KEYED_MESSAGE });
  return {
    intent: { displayName, directorySlug, enabled },
    fingerprintFields: [['displayName', displayName], ['directorySlug', directorySlug], ['enabled', enabled]],
  };
}

/**
 * The production disabled Project category creation adapter. `reads` are the
 * catalogue's of projects (catalogue-client.js), for what a scope is named
 * after. Core issues a ticket only while the Project exists; whether it is
 * archived and the slug is free is decided at execution, and status, recovery
 * and listing stay available for the owner's history after it is gone.
 */
export function createProjectAssetCategoryCreationAdapters({ reads }) {
  return [defineCreationAdapter({
    operationType: PROJECT_DISABLED_CATEGORY_CREATE_OPERATION,
    label: 'Add disabled category',
    // Shares POST /projects/:id/asset-categories with the unkeyed enabled
    // Add, which the route keeps apart from this type.
    keyEnforcement: 'required',
    refusalCodes: Object.keys(PROJECT_DISABLED_CATEGORY_CREATION_REFUSALS),
    parseScope(raw) {
      const projectId = parseScope(raw);
      return projectId === null ? null : projectDisabledCategoryCreationScope(projectId);
    },
    authorizeScope: ({ scope }) => parseScope(scope) !== null,
    canonicalize: canonicalizeDisabledCategory,
    presentNativeResult: ({ entity }) => ({
      id: entity.id,
      projectId: entity.project_id,
      displayName: entity.display_name,
      directorySlug: entity.directory_slug,
      enabled: entity.enabled,
    }),
    describeRefusal(code) {
      return PROJECT_DISABLED_CATEGORY_CREATION_REFUSALS[code]
        ? { message: PROJECT_DISABLED_CATEGORY_CREATION_REFUSALS[code] } : null;
    },
    async describeScope({ scope }) {
      const project = await reads.find(parseScope(scope));
      return project ? `Asset categories of Project “${project.title}”` : null;
    },
  })];
}
