/**
 * ID-07.2b — production Tag and Default Asset category creation adapters for
 * the shared idempotent creation foundation (creation-operation-orchestrator.js,
 * ID-01..ID-03).
 *
 *   settings.tag.create                     POST /settings/tags — the Create
 *                                           a tag form of Settings → Tags.
 *                                           Scope: `tags` (the one global
 *                                           Tag catalogue).
 *   settings.asset-category-default.create  POST /settings/asset-categories —
 *                                           the Add form of Settings → Asset
 *                                           Categories. Scope:
 *                                           `asset-category-defaults` (the
 *                                           one global default list).
 *
 * Project-specific category creation is NOT one of these types. Both types
 * require a key: the scripted forms send one through the shared controller,
 * and an unkeyed request is answered 428 CREATION_KEY_REQUIRED before any
 * domain work.
 *
 * Canonical intent (fingerprint, ID-01 typed encoding): the exact submitted
 * strings (no trim, no case folding: the domain's trim and normalization
 * apply to what it stores, so `" A "` and `"A"` are two submissions), and for
 * a category its parsed enabled state (the switch's hidden `0` + checked `1`
 * pair and a lone `1` are the same intent). Refused before admission
 * (`input-invalid`, ticket unused): anything but the form's own fields, a
 * missing, repeated or non-text value, ill-formed UTF-16, and an enabled
 * value the existing parser does not accept. Excluded: transport (CSRF,
 * ticket).
 *
 * Execution: `create` builds the existing Tag service / asset category
 * service and their repositories over the transaction-scoped write handle of
 * that one call (never the app-graph services), so the entity row, its stable
 * result identity (migration 055) and the committed receipt commit in the
 * orchestrator's completion transaction together. Validation and
 * normalized-name / directory-slug uniqueness are the existing domain rules;
 * their refusal becomes a definitive rejected receipt with nothing written
 * (a genuine naming conflict is `TAG_NAME_TAKEN` / `CATEGORY_SLUG_TAKEN`,
 * distinct from a replayed success). Any other error rolls the whole
 * transaction back and the operation stays retryable. Tag activity logging
 * stays at the route's delivery boundary (first confirmed commit only).
 *
 * Trust boundary (ARCHITECTURE.md, "Transaction-scoped adapter access"): no
 * hook in this module captures or reaches an unrestricted connection,
 * repository or service.
 */
import { createAssetCategoryRepository } from '../data/asset-category-repository.js';
import {
  createAssetCategoryDefaultCreationIdentityRecorder,
  createAssetCategoryDefaultCreationResultReader,
  createTagCreationIdentityRecorder,
  createTagCreationResultReader,
} from '../data/settings-creation-identity.js';
import { createTagRepository } from '../data/tag-repository.js';
import { createAssetCategoryService } from './asset-category-service.js';
import { AssetCategoryValidationError, parseEnabledField } from './asset-category-validation.js';
import { createTagService, TagValidationError, TAG_NAME_TAKEN_MESSAGE } from './tag-service.js';
import {
  CreationInputError,
  CreationRefusal,
  defineCreationAdapter,
} from './creation-operation-orchestrator.js';

export const TAG_CREATE_OPERATION = 'settings.tag.create';
export const TAG_CREATION_SCOPE = 'tags';
/** Result reference kind: `{ kind: 'tag', id: tags.id, key: operation id }`. */
export const TAG_RESULT_KIND = 'tag';

export const ASSET_CATEGORY_DEFAULT_CREATE_OPERATION = 'settings.asset-category-default.create';
export const ASSET_CATEGORY_DEFAULT_CREATION_SCOPE = 'asset-category-defaults';
/** Result reference kind: `{ kind, id: asset_category_defaults.id, key: operation id }`. */
export const ASSET_CATEGORY_DEFAULT_RESULT_KIND = 'asset_category_default';

/** The existing route's directory-slug conflict message. */
export const CATEGORY_SLUG_TAKEN_MESSAGE = 'A category with this directory slug already exists.';

/** Versioned by name: a released code never changes meaning. */
export const TAG_CREATION_REFUSALS = Object.freeze({
  TAG_INVALID: 'The tag was not created because its name was not accepted.',
  TAG_NAME_TAKEN: 'The tag was not created because a tag with this name already exists.',
});

export const ASSET_CATEGORY_DEFAULT_CREATION_REFUSALS = Object.freeze({
  CATEGORY_INVALID: 'The asset category default was not added because some of its values were not accepted.',
  CATEGORY_SLUG_TAKEN: 'The asset category default was not added because a category with this directory slug already exists.',
});

const MALFORMED_MESSAGE = 'The submission is malformed.';

// ─── Canonicalization (pure; no database access) ───────────────────────────

function malformed(fields) {
  return new CreationInputError(MALFORMED_MESSAGE, fields ? { fields } : undefined);
}

function requireObject(input) {
  if (input === null || typeof input !== 'object' || Array.isArray(input)) throw malformed();
}

function refuseUnknownFields(input, allowed) {
  // Anything the form does not send is refused rather than silently dropped
  // from the identity.
  if (Object.keys(input).some((key) => !allowed.includes(key))) throw malformed();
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

function canonicalizeTag(input) {
  requireObject(input);
  refuseUnknownFields(input, ['name']);
  const name = requireText(input, 'name', 'Tag name');
  return { intent: { name }, fingerprintFields: [['name', name]] };
}

function canonicalizeCategoryDefault(input) {
  requireObject(input);
  refuseUnknownFields(input, ['displayName', 'directorySlug', 'enabled']);
  const displayName = requireText(input, 'displayName', 'Display name');
  const directorySlug = requireText(input, 'directorySlug', 'Directory slug');
  let enabled;
  try {
    // The existing parser: a missing switch keeps the form's default (on).
    enabled = parseEnabledField(input.enabled, { defaultValue: true });
  } catch (error) {
    if (error instanceof AssetCategoryValidationError) throw malformed({ ...error.errors });
    throw error;
  }
  return {
    intent: { displayName, directorySlug, enabled },
    fingerprintFields: [['displayName', displayName], ['directorySlug', directorySlug], ['enabled', enabled]],
  };
}

// ─── Execution over the transaction-scoped handle ──────────────────────────

function fieldsOf(error) {
  return error.errors && typeof error.errors === 'object' ? { ...error.errors } : {};
}

function createTag({ db, intent, operationId }) {
  let tag;
  try {
    // No logger: activity is recorded at the delivery boundary.
    tag = createTagService({ tagRepository: createTagRepository(db) }).createTag({ name: intent.name });
  } catch (error) {
    if (error instanceof TagValidationError) {
      const fields = fieldsOf(error);
      const code = fields.name === TAG_NAME_TAKEN_MESSAGE ? 'TAG_NAME_TAKEN' : 'TAG_INVALID';
      throw new CreationRefusal(code, { fields, message: Object.values(fields).join(' ') || TAG_CREATION_REFUSALS[code] });
    }
    // Anything else is not a definitive refusal: the whole transaction rolls
    // back and the accepted operation stays retryable.
    throw error;
  }
  createTagCreationIdentityRecorder(db).record(tag.id, operationId);
  return { resultRefs: [{ kind: TAG_RESULT_KIND, id: tag.id, key: operationId }] };
}

// The route's own duplicate-slug classification (idx_asset_category_defaults_slug).
function isDuplicateSlugError(error) {
  return error?.code === 'SQLITE_CONSTRAINT_UNIQUE'
    && typeof error.message === 'string'
    && error.message.includes('asset_category_defaults');
}

function createCategoryDefault({ db, intent, operationId }) {
  let category;
  try {
    category = createAssetCategoryService(createAssetCategoryRepository(db)).addDefault({
      displayName: intent.displayName,
      directorySlug: intent.directorySlug,
      enabled: intent.enabled,
    });
  } catch (error) {
    if (error instanceof AssetCategoryValidationError) {
      const fields = fieldsOf(error);
      throw new CreationRefusal('CATEGORY_INVALID', {
        fields, message: ASSET_CATEGORY_DEFAULT_CREATION_REFUSALS.CATEGORY_INVALID,
      });
    }
    if (isDuplicateSlugError(error)) {
      throw new CreationRefusal('CATEGORY_SLUG_TAKEN', {
        fields: { directorySlug: CATEGORY_SLUG_TAKEN_MESSAGE },
        message: ASSET_CATEGORY_DEFAULT_CREATION_REFUSALS.CATEGORY_SLUG_TAKEN,
      });
    }
    throw error;
  }
  createAssetCategoryDefaultCreationIdentityRecorder(db).record(category.id, operationId);
  return { resultRefs: [{ kind: ASSET_CATEGORY_DEFAULT_RESULT_KIND, id: category.id, key: operationId }] };
}

function findRef(refs, kind) {
  const ref = Array.isArray(refs) ? refs.find((candidate) => candidate?.kind === kind) : null;
  return ref && Number.isSafeInteger(ref.id) && typeof ref.key === 'string' ? ref : null;
}

// A committed receipt resolves to its entity only while the identity row
// pairs the referenced id with the receipt's own operation id. A deleted
// entity (its row cascaded away), or another one under a reused id or name,
// is the original result being deleted. Neither has per-resource visibility
// beyond the owner the ledger already enforces.
function resolveTagResult({ db, resultRefs }) {
  const ref = findRef(resultRefs, TAG_RESULT_KIND);
  if (!ref) return { state: 'unauthorized' };
  const tag = createTagCreationResultReader(db).findCreatedTag(ref.id, ref.key);
  if (!tag) return { state: 'deleted' };
  return { state: 'available', result: { id: tag.id, displayName: tag.display_name } };
}

function resolveCategoryDefaultResult({ db, resultRefs }) {
  const ref = findRef(resultRefs, ASSET_CATEGORY_DEFAULT_RESULT_KIND);
  if (!ref) return { state: 'unauthorized' };
  const category = createAssetCategoryDefaultCreationResultReader(db).findCreatedCategory(ref.id, ref.key);
  if (!category) return { state: 'deleted' };
  return {
    state: 'available',
    result: {
      id: category.id,
      displayName: category.display_name,
      directorySlug: category.directory_slug,
      enabled: category.enabled === 1,
    },
  };
}

function fixedScope(value) {
  return {
    parseScope(raw) {
      return raw === value ? value : null;
    },
    // Issuance is open: both catalogues are installation-wide.
    authorizeScope({ scope }) {
      return scope === value;
    },
  };
}

/** The production Settings Tag and Default Asset category creation adapters. */
export function createSettingsCreationAdapters() {
  return [
    defineCreationAdapter({
      operationType: TAG_CREATE_OPERATION,
      label: 'Create tag',
      execution: 'database',
      keyEnforcement: 'required',
      refusalCodes: Object.keys(TAG_CREATION_REFUSALS),
      ...fixedScope(TAG_CREATION_SCOPE),
      canonicalize: canonicalizeTag,
      create: createTag,
      resolveResult: resolveTagResult,
      describeRefusal(code) {
        return TAG_CREATION_REFUSALS[code] ? { message: TAG_CREATION_REFUSALS[code] } : null;
      },
      describeScope() {
        return 'Tags';
      },
    }),
    defineCreationAdapter({
      operationType: ASSET_CATEGORY_DEFAULT_CREATE_OPERATION,
      label: 'Add asset category default',
      execution: 'database',
      keyEnforcement: 'required',
      refusalCodes: Object.keys(ASSET_CATEGORY_DEFAULT_CREATION_REFUSALS),
      ...fixedScope(ASSET_CATEGORY_DEFAULT_CREATION_SCOPE),
      canonicalize: canonicalizeCategoryDefault,
      create: createCategoryDefault,
      resolveResult: resolveCategoryDefaultResult,
      describeRefusal(code) {
        return ASSET_CATEGORY_DEFAULT_CREATION_REFUSALS[code]
          ? { message: ASSET_CATEGORY_DEFAULT_CREATION_REFUSALS[code] } : null;
      },
      describeScope() {
        return 'Asset category defaults';
      },
    }),
  ];
}
