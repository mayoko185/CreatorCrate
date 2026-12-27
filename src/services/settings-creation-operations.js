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
 * Both are created by CreatorCrate Core (`completion` and `ledger` 'native'):
 * its admission and completion transactions write the entity, its stable
 * result identity (migration 055) and the receipt, and it alone reads that
 * ledger afterwards. Validation and uniqueness are its decisions; a refusal is
 * a definitive rejected receipt with nothing else written (a genuine naming
 * conflict is `TAG_NAME_TAKEN` or `CATEGORY_SLUG_TAKEN`, distinct from a
 * replayed success). This module only recognizes a submission, words a
 * refusal and presents what Core reports. Tag activity logging stays at the
 * route's delivery boundary (first confirmed commit only).
 */
import { AssetCategoryValidationError, parseEnabledField } from './asset-category-validation.js';
import {
  CreationInputError,
  defineCreationAdapter,
} from './creation-operation-orchestrator.js';

export const TAG_CREATE_OPERATION = 'settings.tag.create';
export const TAG_CREATION_SCOPE = 'tags';

export const ASSET_CATEGORY_DEFAULT_CREATE_OPERATION = 'settings.asset-category-default.create';
export const ASSET_CATEGORY_DEFAULT_CREATION_SCOPE = 'asset-category-defaults';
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
      completion: 'native',
      ledger: 'native',
      presentNativeResult: ({ entity }) => ({ id: entity.id, displayName: entity.display_name }),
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
      completion: 'native',
      ledger: 'native',
      presentNativeResult: ({ entity }) => ({
        id: entity.id, displayName: entity.display_name, directorySlug: entity.directory_slug, enabled: entity.enabled,
      }),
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
