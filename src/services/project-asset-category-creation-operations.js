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
 * Execution: `create` builds the existing Project category service and its
 * repositories over the transaction-scoped write handle of that one call
 * (never the app-graph services) and calls its existing `add`, so
 * validation, archived/missing Project checks, case-insensitive slug
 * uniqueness within the Project and display ordering (appended last) are the
 * existing domain rules, and the category row, its stable result identity
 * (migration 056) and the committed receipt commit in the orchestrator's
 * completion transaction together. A domain refusal becomes a definitive
 * rejected receipt with nothing written (a genuine naming conflict is
 * `CATEGORY_SLUG_TAKEN`, distinct from a replayed success). Any other error
 * rolls the whole transaction back and the operation stays retryable. The
 * activity is recorded at the route's delivery boundary (first confirmed
 * commit only).
 *
 * Native composition (L3-D2): the native worker owns the type's admission
 * and completion (`category_catalogue`, `create_disabled`): its two ledger
 * transactions, the category business rules, the append, the result
 * identity and the receipt. The adapter is then registered with
 * `completion: 'native'` and no `create`; the canonicalization, scope
 * authorization, result resolution and refusal texts above stay the web
 * layer's, and `presentNativeDisabledCategoryResult` presents what the
 * worker resolved.
 *
 * Trust boundary (ARCHITECTURE.md, "Transaction-scoped adapter access"): no
 * hook in this module captures or reaches an unrestricted connection,
 * repository or service.
 */
import { createAssetBrowserPreferenceRepository } from '../data/asset-browser-preference-repository.js';
import { createAssetCategoryRepository } from '../data/asset-category-repository.js';
import { createAssetRepository } from '../data/asset-repository.js';
import {
  createProjectAssetCategoryCreationIdentityRecorder,
  createProjectAssetCategoryCreationResultReader,
} from '../data/project-asset-category-creation-identity.js';
import { createProjectDirectoryOwnershipRepository } from '../data/project-directory-ownership-repository.js';
import { createProjectRepository } from '../data/project-repository.js';
import { AssetCategoryValidationError, parseEnabledField } from './asset-category-validation.js';
import {
  createProjectAssetCategoryService,
  ProjectArchivedError,
  ProjectAssetCategoryError,
  ProjectNotFoundError,
} from './project-asset-category-service.js';
import {
  CreationInputError,
  CreationRefusal,
  defineCreationAdapter,
} from './creation-operation-orchestrator.js';

export const PROJECT_DISABLED_CATEGORY_CREATE_OPERATION = 'projects.asset-category.disabled.create';
/** Result reference kind: `{ kind, id: project_asset_categories.id, key: operation id }`. */
export const PROJECT_ASSET_CATEGORY_RESULT_KIND = 'project_asset_category';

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

/** The existing route's directory-slug conflict message. */
export const PROJECT_CATEGORY_SLUG_TAKEN_MESSAGE = 'A category with this directory slug already exists in this project.';
/** The keyed form never sends this: an enabled category stays unkeyed. */
export const PROJECT_CATEGORY_ENABLED_KEYED_MESSAGE = 'Only a disabled category can be added with a creation key.';
const ADD_FAILED_MESSAGE = 'Could not add the category. Fix the fields below and try again.';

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

// ─── Execution over the transaction-scoped handle ──────────────────────────

/**
 * The existing Project category service over one scoped write handle. No
 * application logger (activity is recorded at the delivery boundary). The
 * Projects root is required by its constructor only: a disabled `add` never
 * resolves, verifies or touches the Project directory.
 */
function scopedCategoryService(db, projectsRoot) {
  return createProjectAssetCategoryService({
    db,
    projectRepository: createProjectRepository(db),
    assetCategoryRepository: createAssetCategoryRepository(db),
    assetRepository: createAssetRepository(db),
    assetBrowserPreferenceRepository: createAssetBrowserPreferenceRepository(db),
    projectDirectoryOwnershipRepository: createProjectDirectoryOwnershipRepository(db),
    projectsRoot,
    logger: { error() {} },
  });
}

// The unique index idx_project_asset_categories_project_slug (NOCASE).
function isDuplicateSlugError(error) {
  return error?.code === 'SQLITE_CONSTRAINT_UNIQUE'
    && typeof error.message === 'string'
    && error.message.includes('project_asset_categories');
}

function refusalFor(error) {
  if (error instanceof ProjectNotFoundError) {
    return new CreationRefusal('PROJECT_NOT_FOUND', { message: PROJECT_DISABLED_CATEGORY_CREATION_REFUSALS.PROJECT_NOT_FOUND });
  }
  if (error instanceof ProjectArchivedError) {
    return new CreationRefusal('PROJECT_ARCHIVED', { message: PROJECT_DISABLED_CATEGORY_CREATION_REFUSALS.PROJECT_ARCHIVED });
  }
  if (error instanceof AssetCategoryValidationError) {
    const fields = error.errors && typeof error.errors === 'object' ? { ...error.errors } : {};
    return new CreationRefusal('CATEGORY_INVALID', { fields, message: ADD_FAILED_MESSAGE });
  }
  if ((error instanceof ProjectAssetCategoryError && error.code === 'SLUG_CONFLICT') || isDuplicateSlugError(error)) {
    return new CreationRefusal('CATEGORY_SLUG_TAKEN', {
      fields: { directorySlug: PROJECT_CATEGORY_SLUG_TAKEN_MESSAGE },
      message: ADD_FAILED_MESSAGE,
    });
  }
  // Anything else is not a definitive refusal: the whole transaction rolls
  // back and the accepted operation stays retryable.
  return error;
}

function createDisabledCategory(projectsRoot) {
  return ({ db, intent, scope, operationId }) => {
    const projectId = parseScope(scope);
    let category;
    try {
      category = scopedCategoryService(db, projectsRoot).add(projectId, {
        displayName: intent.displayName,
        directorySlug: intent.directorySlug,
        enabled: false,
      });
    } catch (error) {
      throw refusalFor(error);
    }
    createProjectAssetCategoryCreationIdentityRecorder(db).record(category.id, operationId);
    return { resultRefs: [{ kind: PROJECT_ASSET_CATEGORY_RESULT_KIND, id: category.id, key: operationId }] };
  };
}

// ─── Read hooks (read-only scoped handles) ─────────────────────────────────

// A committed receipt resolves to its category only while the identity row
// pairs the referenced id with the receipt's own operation id, in the scope's
// Project. A deleted category (its row cascaded away), or another one under a
// reused id or slug, is the original result being deleted.
function resolveDisabledCategoryResult({ db, scope, resultRefs }) {
  const projectId = parseScope(scope);
  const ref = Array.isArray(resultRefs)
    ? resultRefs.find((candidate) => candidate?.kind === PROJECT_ASSET_CATEGORY_RESULT_KIND)
    : null;
  if (projectId === null || !ref || !Number.isSafeInteger(ref.id) || typeof ref.key !== 'string') {
    return { state: 'unauthorized' };
  }
  const category = createProjectAssetCategoryCreationResultReader(db).findCreatedCategory(ref.id, projectId, ref.key);
  if (!category) return { state: 'deleted' };
  return {
    state: 'available',
    result: {
      id: category.id,
      projectId: category.project_id,
      displayName: category.display_name,
      directorySlug: category.directory_slug,
      enabled: category.enabled === 1,
    },
  };
}

// A committed result as the native worker resolved it (L3-D2). The
// delivered intent's slug presents a category only where the worker
// established that intent's fingerprint agreement (`exact`), as the native
// result reports no slug; otherwise, and for anything more, the
// identity-paired reader is asked, which never substitutes another category.
// Neither is evidence of the commit, which the worker alone reported.
function presentNativeDisabledCategoryResult({ db, scope, operationId, result, intent, exact }) {
  if (result?.state === 'deleted') return { state: 'deleted' };
  const projectId = parseScope(scope);
  if (result?.state !== 'available' || projectId === null || !Number.isSafeInteger(result.id)) {
    return { state: 'unavailable' };
  }
  const record = result.record;
  if (exact && record && record.id === result.id && record.project_id === projectId) {
    return {
      state: 'available',
      result: {
        id: record.id,
        projectId: record.project_id,
        displayName: record.display_name,
        directorySlug: intent.directorySlug,
        enabled: record.enabled === true,
      },
    };
  }
  const category = createProjectAssetCategoryCreationResultReader(db).findCreatedCategory(result.id, projectId, operationId);
  if (!category) return { state: 'deleted' };
  return {
    state: 'available',
    result: {
      id: category.id,
      projectId: category.project_id,
      displayName: category.display_name,
      directorySlug: category.directory_slug,
      enabled: category.enabled === 1,
    },
  };
}

/**
 * The production disabled Project category creation adapter.
 * @param {{ projectsRoot: string, completion?: 'node'|'native' }} deps - the
 *   configured Projects root, for the existing service's constructor only
 *   (never accessed); `completion: 'native'` in the native composition,
 *   whose worker admits and completes the type (L3-D2): the adapter then has
 *   no `create`, so the outgoing completion below is unreachable there.
 */
export function createProjectAssetCategoryCreationAdapters({ projectsRoot, completion = 'node' } = {}) {
  if (typeof projectsRoot !== 'string' || projectsRoot.length === 0) {
    throw new Error('createProjectAssetCategoryCreationAdapters requires a projectsRoot.');
  }
  const execution = completion === 'native'
    ? { completion: 'native', presentNativeResult: presentNativeDisabledCategoryResult }
    : { create: createDisabledCategory(projectsRoot) };
  return [defineCreationAdapter({
    operationType: PROJECT_DISABLED_CATEGORY_CREATE_OPERATION,
    label: 'Add disabled category',
    execution: 'database',
    // Shares POST /projects/:id/asset-categories with the unkeyed enabled
    // Add, which the route keeps apart from this type.
    keyEnforcement: 'required',
    refusalCodes: Object.keys(PROJECT_DISABLED_CATEGORY_CREATION_REFUSALS),
    ...execution,
    parseScope(raw) {
      const projectId = parseScope(raw);
      return projectId === null ? null : projectDisabledCategoryCreationScope(projectId);
    },
    // Issuance requires the Project to exist now; eligibility (archived,
    // slug availability) is decided at execution. Status, recovery and
    // listing stay available for the owner's history after it is gone.
    authorizeScope({ db, scope, purpose }) {
      const projectId = parseScope(scope);
      if (projectId === null) return false;
      if (purpose !== 'issue') return true;
      return Boolean(db.prepare('SELECT 1 FROM projects WHERE id = ?').get(projectId));
    },
    canonicalize: canonicalizeDisabledCategory,
    resolveResult: resolveDisabledCategoryResult,
    describeRefusal(code) {
      return PROJECT_DISABLED_CATEGORY_CREATION_REFUSALS[code]
        ? { message: PROJECT_DISABLED_CATEGORY_CREATION_REFUSALS[code] } : null;
    },
    describeScope({ db, scope }) {
      const projectId = parseScope(scope);
      if (projectId === null) return null;
      const project = db.prepare('SELECT title FROM projects WHERE id = ?').get(projectId);
      return project ? `Asset categories of Project “${project.title}”` : null;
    },
  })];
}
