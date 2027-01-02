/**
 * The Preview of a queued Rename, and what its Apply is admitted by, in the
 * terms of every processing plan (asset-processing-planner.js). CreatorCrate
 * Core alone decides whether a file can have its new name
 * (native/creatorcrate-native/src/assets/batch.rs); this names the scope,
 * matches the submitted names to it and says in words what Core tells by code.
 */
import { CatalogueChangeError } from '../native/catalogue-changes.js';
import { validateAssetFilename } from './asset-filename-validation.js';
import { deriveExtensionFromFilename } from './asset-metadata.js';
import { baseItem, completePlan, itemConflict, itemError, plannerError } from './asset-processing-planner.js';
import { PROCESSING_PATH_PENDING_UNCHANGED_FAILURE } from './processing-job-contract.js';

const PLAN_ERRORS = Object.freeze({
  PROJECT_NOT_FOUND: 'Project not found.',
  PROJECT_ARCHIVED: 'The project is archived and cannot be modified.',
  PROJECT_BUSY: 'Another project operation is already in progress. Try again.',
  INVALID_ASSET_SELECTION: 'Invalid asset selection.',
  PROJECT_DIRECTORY_UNSAFE: 'The project has no usable directory.',
});

const ITEM_REASONS = Object.freeze({
  ASSET_NOT_FOUND: 'The asset was not found.',
  ASSET_MISSING: 'The asset is marked missing and cannot be moved or renamed.',
  UNCHANGED_LOCATION: 'New filename is unchanged.',
  CASE_ONLY_RENAME_UNSUPPORTED: 'Case-only rename is not supported.',
  SOURCE_SYMLINK: 'Source file is a symbolic link.',
  SOURCE_NOT_REGULAR: 'Source path does not point to a regular file.',
  DESTINATION_DIRECTORY_UNSAFE: 'Destination path is unsafe.',
  DESTINATION_CONFLICT: 'Destination path already exists.',
  NATIVE_PATH_PENDING: PROCESSING_PATH_PENDING_UNCHANGED_FAILURE.message,
});
const DUPLICATE = 'INTRA_BATCH_DESTINATION_CONFLICT';
const DUPLICATE_REASON = 'Two or more selected assets would have the same Rename destination.';

const invalidMapping = (message) => plannerError(message, 'INVALID_RENAME_MAPPING');

function normalizePositiveId(value, field) {
  const id = (typeof value === 'string' || typeof value === 'number') && /^[1-9]\d*$/.test(String(value)) ? Number(value) : 0;
  if (!Number.isSafeInteger(id) || id <= 0) throw invalidMapping(`${field} must be a positive integer.`);
  return id;
}

// The submitted basenames by asset.
function submittedNames(rawOptions) {
  if (!rawOptions || typeof rawOptions !== 'object' || Array.isArray(rawOptions)
    || Object.keys(rawOptions).some((key) => key !== 'renames')
    || !Array.isArray(rawOptions.renames)
    || rawOptions.renames.length === 0) {
    throw invalidMapping('Rename options must contain a non-empty renames array.');
  }
  const names = new Map();
  rawOptions.renames.forEach((entry, index) => {
    if (!entry || typeof entry !== 'object' || Array.isArray(entry)
      || Object.keys(entry).some((key) => key !== 'assetId' && key !== 'basename')
      || typeof entry.basename !== 'string') {
      throw invalidMapping(`renames[${index}] must contain only assetId and basename.`);
    }
    const assetId = normalizePositiveId(entry.assetId, `renames[${index}].assetId`);
    if (names.has(assetId)) throw plannerError(`Duplicate Rename mapping for asset ${assetId}.`, 'DUPLICATE_RENAME_MAPPING');
    names.set(assetId, entry.basename);
  });
  return names;
}

// The name an asset is to have: `basename` with the extension it has, as it is
// written there.
function newFilename(currentFilename, basename) {
  const dot = currentFilename.lastIndexOf('.');
  return dot > 0 && dot + 1 < currentFilename.length ? `${basename}${currentFilename.slice(dot)}` : basename;
}

function invalidReason(basename, filename) {
  return validateAssetFilename(basename) || validateAssetFilename(filename) || 'This filename is reserved by CreatorCrate in the project folder.';
}

/**
 * @param {object} deps
 * @param {ReturnType<import('./asset-processing-scope-service.js').createAssetProcessingScopeService>} deps.scopeService
 * @param {ReturnType<import('../native/asset-action-client.js').createAssetActionClient>['inspectRenames']} deps.inspectRenames
 */
export function createAssetRenamePlanner({ scopeService, inspectRenames } = {}) {
  if (typeof scopeService?.resolveAssetProcessingScope !== 'function') {
    throw new Error('createAssetRenamePlanner requires an asset processing scope service.');
  }
  if (typeof inspectRenames !== 'function') throw new Error('createAssetRenamePlanner requires inspectRenames.');

  async function inspect(projectId, assetIds, basenames) {
    try {
      return await inspectRenames(projectId, assetIds, basenames);
    } catch (err) {
      if (Object.hasOwn(PLAN_ERRORS, err?.code)) throw plannerError(PLAN_ERRORS[err.code], err.code, err);
      // A plan changes nothing, so one that was not told of did nothing.
      if (err instanceof CatalogueChangeError && err.disposition === 'uncertain') throw new CatalogueChangeError('not_performed', { cause: err });
      throw err;
    }
  }

  return {
    async planRename(projectId, scope, rawOptions) {
      if (scope?.type !== 'selected') {
        throw plannerError('Rename requires an explicit selected asset scope.', 'RENAME_REQUIRES_SELECTED_SCOPE');
      }
      const names = submittedNames(rawOptions);
      const resolved = await scopeService.resolveAssetProcessingScope(projectId, scope);
      const missingId = resolved.assetIds.find((assetId) => !names.has(assetId));
      const extraId = [...names.keys()].find((assetId) => !resolved.assetIds.includes(assetId));
      if (missingId !== undefined || extraId !== undefined) {
        throw plannerError(
          missingId !== undefined
            ? `Rename mapping is missing selected asset ${missingId}.`
            : `Rename mapping contains out-of-scope asset ${extraId}.`,
          'RENAME_MAPPING_SCOPE_MISMATCH',
        );
      }

      const basenames = resolved.assetIds.map((assetId) => names.get(assetId));
      const codes = await inspect(projectId, resolved.assetIds, basenames);
      const byName = new Map();
      const items = resolved.assets.map((asset, index) => {
        const basename = basenames[index];
        const item = { ...baseItem(asset), proposedBasename: basename, eligible: true, operationEligibility: 'supported' };
        const filename = newFilename(item.filename, basename);
        const code = codes[index];
        if (code === DUPLICATE) return itemConflict(item, DUPLICATE, DUPLICATE_REASON);
        if (code === 'DESTINATION_CONFLICT') return itemConflict(item, code, ITEM_REASONS[code]);
        if (code !== null) {
          return itemError(item, { code }, code, code === 'INVALID_FILENAME' ? invalidReason(basename, filename) : ITEM_REASONS[code]);
        }
        const relativePath = `${item.relativePath.slice(0, item.relativePath.length - item.filename.length)}${filename}`;
        // Storage may take the two forms one accented letter can have for one
        // name, which Core, comparing them as they are written, does not.
        const key = relativePath.normalize('NFC').toLowerCase();
        byName.set(key, [...(byName.get(key) ?? []), index]);
        return {
          ...item,
          status: 'ready',
          reasonCode: null,
          reason: null,
          changed: true,
          plannedDestination: {
            relativePath, filename, extension: deriveExtensionFromFilename(filename), action: 'rename-in-place',
          },
        };
      });
      for (const indexes of byName.values()) {
        if (indexes.length < 2) continue;
        for (const index of indexes) items[index] = itemConflict(items[index], DUPLICATE, DUPLICATE_REASON);
      }

      const options = { renames: resolved.assetIds.map((assetId, index) => ({ assetId, basename: basenames[index] })) };
      return completePlan('rename', projectId, resolved.scope, resolved.assetIds, items, options);
    },
  };
}
