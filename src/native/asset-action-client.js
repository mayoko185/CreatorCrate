/**
 * The asset actions that CreatorCrate Core carries out, in the application's
 * terms: the renaming and movement of one asset's file
 * (native/creatorcrate-native/src/assets.rs), the movement, copy, deletion and
 * renaming of several (native/creatorcrate-native/src/assets/batch.rs), the
 * numbering of a category (auto-rename-client.js) and the removal of the
 * records of missing assets
 * (native/creatorcrate-native/src/persistence/missing.rs). Core alone decides
 * them, changes the files and writes the database; nothing here touches a file
 * or the database, and there is no other implementation to fall back to.
 *
 * What concerns files is one retained operation (retained-operation.js), of
 * several files whole or not at all; a removal is one catalogue change
 * (catalogue-changes.js), measured in a short transaction and then decided and
 * written in a single one. Each is asked for under the calling request's own
 * authority and CSRF evidence, and once.
 */
import { isAssetReviewToken } from '../services/asset-delete-review.js';
import { PROJECT_OWNERSHIP_ERROR_CODES, ProjectOwnershipError } from '../services/project-directory-ownership.js';
import { CatalogueChangeError, CatalogueChangeRefusal, wellFormed } from './catalogue-changes.js';
import { createProjectHold } from './project-hold.js';
import { createRetainedOperation } from './retained-operation.js';

/**
 * Names the project's own directory as where a file is to go. No string or
 * number, so none that was submitted can be taken for it or for a category.
 */
export const UNCATEGORIZED = Symbol('asset-action.uncategorized');

export class AssetActionError extends Error {
  constructor(message, { code } = {}) {
    super(message);
    this.name = 'AssetActionError';
    this.code = code;
  }
}

/** The job kind of what concerns files (crate::assets::KIND), and its label. */
export const ASSET_CHANGE_JOB_KIND = 'asset_change';
export const ASSET_CHANGE_JOB_GRANT = 'asset-change';

const REFUSALS = Object.freeze({
  project_not_found: ['PROJECT_NOT_FOUND', 'Project not found.'],
  project_archived: ['PROJECT_ARCHIVED', 'This project is archived and read-only.'],
});

// Every other refusal of a renaming or movement that Core makes. Users are
// told the application's own message for its code.
const CHANGE_REFUSALS = new Set([
  'PROJECT_NOT_FOUND', 'PROJECT_ARCHIVED', 'PROJECT_BUSY', 'PROJECT_DIRECTORY_UNSAFE', 'ASSET_NOT_FOUND', 'ASSET_MISSING', 'ASSET_REVIEW_STALE',
  'INVALID_FILENAME', 'UNCHANGED_LOCATION', 'CASE_ONLY_RENAME_UNSUPPORTED', 'SOURCE_MISSING', 'SOURCE_SYMLINK', 'SOURCE_NOT_REGULAR',
  'SOURCE_PATH_UNSAFE', 'DESTINATION_CATEGORY_INVALID', 'DESTINATION_CATEGORY_DISABLED', 'DESTINATION_DIRECTORY_MISSING',
  'DESTINATION_DIRECTORY_UNSAFE', 'DESTINATION_CONFLICT', 'NATIVE_PATH_PENDING',
]);

// What Core refuses a batch for, beside what it refuses one asset's change for.
const BATCH_REFUSALS = new Set([
  ...CHANGE_REFUSALS,
  'BATCH_PRECHECK_FAILED', 'BATCH_DESTINATION_CONFLICT', 'BATCH_DUPLICATE_DESTINATION',
  'COPY_PRECHECK_FAILED', 'COPY_DESTINATION_CONFLICT', 'COPY_DUPLICATE_DESTINATION',
  'DELETE_PRECHECK_FAILED', 'DELETE_PUBLISHED_RELEASE_ASSET', 'DELETE_STALE_ASSET',
  'RENAME_PRECHECK_FAILED', 'INTRA_BATCH_DESTINATION_CONFLICT',
]);

// What Core refuses an Auto Rename, or its review, for.
const NUMBERING_REFUSALS = new Set([
  'PROJECT_NOT_FOUND', 'PROJECT_ARCHIVED', 'PROJECT_BUSY', 'PROJECT_DIRECTORY_UNSAFE', 'CATEGORY_INVALID', 'CATEGORY_DISABLED', 'CATEGORY_EMPTY',
  'ORDER_INVALID', 'FILESYSTEM_INSPECTION_FAILED', 'STALE_PLAN', 'PLAN_BLOCKED', 'NO_CHANGES', 'NATIVE_PATH_PENDING',
]);

// The application's codes for a batch that did not come to its end: with every
// file where it was, and with some that could not be put back or taken away.
const BATCH_FAILURES = Object.freeze({
  move_batch: { failed: 'BATCH_PARTIAL_FAILURE', recovery: 'BATCH_RECOVERY_REQUIRED' },
  copy_batch: { failed: 'COPY_FILESYSTEM_OPERATION_FAILED', recovery: 'COPY_RECOVERY_REQUIRED' },
  delete_batch: { failed: 'DELETE_FILESYSTEM_OPERATION_FAILED', recovery: 'DELETE_RECOVERY_REQUIRED' },
  rename_batch: { failed: 'FILESYSTEM_OPERATION_FAILED', recovery: 'RECOVERY_REQUIRED' },
});

/**
 * The most assets one batch may name, as Core counts them
 * (crate::persistence::assets::batch::MEMBERS). Core cannot read a request that
 * names more, and what it answers then does not tell that nothing was changed.
 */
export const MAX_BATCH_ASSETS = 30_000;

const isId = (value) => typeof value === 'number' && Number.isSafeInteger(value) && value > 0;

function assertBatchSize(assetIds) {
  if (assetIds.length > MAX_BATCH_ASSETS) {
    throw new AssetActionError(`At most ${MAX_BATCH_ASSETS} assets can be selected at once.`, { code: 'INVALID_ASSET_SELECTION' });
  }
}

/**
 * The ids of one list as Core tells them: each the difference from the one
 * before, its sign in the lowest bit, seven bits to a byte with the least
 * first. An id may take more bits than a bitwise operation keeps.
 */
function idsOf({ count, ids }) {
  if (ids === null) return null;
  const listed = [];
  let last = 0;
  let value = 0;
  let unit = 1;
  for (const byte of Buffer.from(ids, 'base64')) {
    value += (byte % 128) * unit;
    unit *= 128;
    if (byte < 128) {
      last += value % 2 === 0 ? value / 2 : -(value + 1) / 2;
      listed.push(last);
      value = 0;
      unit = 1;
    }
  }
  if (listed.length !== count) throw new CatalogueChangeError('uncertain', { cause: new Error('the ids told are not as many as removed') });
  return listed;
}

/**
 * @param {object} deps
 * @param {ReturnType<import('./catalogue-changes.js').createCatalogueChanges>} deps.changes
 * @param {object} [deps.connection] - the hosted worker connection
 * @param {() => object} [deps.channel] - its job channel (for tests)
 * @param {ReturnType<import('../services/project-operation-coordinator.js').createProjectOperationCoordinator>} deps.projectOperationCoordinator
 *   The application's one coordinator, which the operations this process still carries out itself hold.
 * @param {ReturnType<import('./project-hold.js').createProjectHold>} [deps.hold]
 *   What Core's actions on a project hold of it together; its own by default.
 */
export function createAssetActionClient({
  changes, connection = null, channel = null, projectOperationCoordinator, hold = null, pollMs,
} = {}) {
  if (!changes) throw new TypeError('createAssetActionClient requires the catalogue changes of CreatorCrate Core.');
  if (!projectOperationCoordinator) throw new TypeError('createAssetActionClient requires the projectOperationCoordinator.');
  // Without a connection there are no renames and moves, and nothing in their place.
  const ask = connection || channel
    ? createRetainedOperation({ connection, channel, kind: ASSET_CHANGE_JOB_KIND, grant: ASSET_CHANGE_JOB_GRANT, pollMs })
    : async () => { throw new CatalogueChangeError('not_performed'); };
  const shared = hold ?? createProjectHold(projectOperationCoordinator);
  const removing = new Set();

  const busy = (projectId) => new AssetActionError(
    `An operation is already in progress for project ${projectId}. Try again shortly.`,
    { code: 'PROJECT_BUSY' },
  );

  // Core's actions on a project's files hold it together, and are refused at
  // once where anything else of this process has it (project-hold.js).
  async function together(projectId, action) {
    if (!isId(projectId)) throw new AssetActionError('projectId must be a positive integer.', { code: 'INVALID_PROJECT_ID' });
    return shared.together(projectId, action, () => busy(projectId));
  }

  async function removal(projectId) {
    try {
      return await changes.removeMissingAssets(projectId);
    } catch (err) {
      if (err instanceof CatalogueChangeRefusal && Object.hasOwn(REFUSALS, err.code)) {
        const [code, message] = REFUSALS[err.code];
        throw new AssetActionError(message, { code });
      }
      if (err instanceof CatalogueChangeError && err.failed) {
        throw new AssetActionError('CreatorCrate could not remove the missing asset records.', { code: 'REMOVE_MISSING_DATABASE_OPERATION_FAILED' });
      }
      throw err;
    }
  }

  // Carries out one renaming or movement; resolves with the asset's record.
  async function change(operation, projectId, assetId, fields, options = {}) {
    if (!isId(assetId)) throw new AssetActionError('assetId must be a positive integer.', { code: 'INVALID_ASSET_ID' });
    const reviewed = {};
    if (options && Object.hasOwn(options, 'reviewed')) {
      if (!isAssetReviewToken(options.reviewed)) {
        throw new AssetActionError('The request carries no valid reviewed asset state.', { code: 'ASSET_REVIEW_INVALID' });
      }
      reviewed.reviewed = options.reviewed;
    }
    const specification = { operation, project: projectId, asset: assetId, ...fields, ...reviewed };
    const { outcome, code, asset } = await together(
      projectId,
      () => ask(specification, (told) => told.operation === operation && told.id === assetId),
    );
    switch (outcome) {
      case 'done':
        if (asset?.id === assetId) return asset;
        break;
      case 'refused':
        if (PROJECT_OWNERSHIP_ERROR_CODES.includes(code)) throw new ProjectOwnershipError(code);
        if (CHANGE_REFUSALS.has(code)) throw new AssetActionError(`The file of asset ${assetId} was not changed (${code}).`, { code });
        break;
      case 'failed':
        throw new AssetActionError('The file could not be moved, and is where it was.', { code: 'FILESYSTEM_OPERATION_FAILED' });
      case 'recovery_required':
        throw new AssetActionError('The file was moved, but its asset could not be recorded there, nor the file put back.', { code: 'RECOVERY_REQUIRED' });
      default:
    }
    throw new CatalogueChangeError('uncertain', { cause: new Error(`${outcome} ${code}`) });
  }

  // Asks for one operation on the files of several assets, which are named in
  // `fields` in the order of `assetIds`; resolves with what Core did.
  async function batch(operation, projectId, assetIds, fields, { observe } = {}) {
    const specification = { operation, project: projectId, assets: assetIds, ...fields };
    const told = await ask(
      specification,
      (reply) => reply.operation === operation && (reply.outcome !== 'done' || reply.count === assetIds.length),
      { observe },
    );
    const { outcome, code } = told;
    if (outcome === 'done') return told;
    if (outcome === 'refused') {
      if (PROJECT_OWNERSHIP_ERROR_CODES.includes(code)) throw new ProjectOwnershipError(code);
      if (BATCH_REFUSALS.has(code)) throw new AssetActionError(`No file of the ${assetIds.length} selected assets was changed (${code}).`, { code });
    }
    const codes = BATCH_FAILURES[operation];
    if (codes && (outcome === 'failed' || outcome === 'recovery_required')) {
      const error = outcome === 'failed'
        ? new AssetActionError('The files could not all be changed, and each is where it was.', { code: code ?? codes.failed })
        : new AssetActionError('Some of the files could not be put back, or taken away for good.', { code: codes.recovery });
      // Nothing of a movement is ever recorded in part.
      if (operation === 'move_batch') error.batchContext = { movedCount: 0, requestedCount: assetIds.length, completedAssetIds: [] };
      throw error;
    }
    throw outcome === 'failed'
      ? new CatalogueChangeError('not_performed') : new CatalogueChangeError('uncertain', { cause: new Error(`${outcome} ${code}`) });
  }

  function assertSelection(projectId, assetIds) {
    if (!isId(projectId)) throw new AssetActionError('projectId must be a positive integer.', { code: 'INVALID_PROJECT_ID' });
    if (!Array.isArray(assetIds)) throw new AssetActionError('assetIds must be an array.', { code: 'INVALID_ASSET_SELECTION' });
    if (assetIds.length === 0) throw new AssetActionError('No assets selected.', { code: 'NO_ASSETS_SELECTED' });
    assertBatchSize(assetIds);
    if (!assetIds.every(isId)) throw new AssetActionError('assetIds must contain only positive integer IDs.', { code: 'INVALID_ASSET_SELECTION' });
  }

  function categoryOf(destination, code) {
    if (destination === UNCATEGORIZED) return null;
    if (isId(destination)) return destination;
    throw new AssetActionError('Destination must be a valid enabled category ID or the Uncategorized sentinel.', { code });
  }

  // The new basename of each of `assetIds`, which `options.renames` names once each.
  function basenamesOf(assetIds, options) {
    const invalid = (message) => new AssetActionError(message, { code: 'INVALID_RENAME_MAPPING' });
    if (!Array.isArray(assetIds) || assetIds.length === 0) throw invalid('Queued Rename requires selected asset IDs.');
    assertBatchSize(assetIds);
    const renames = options?.renames;
    if (!Array.isArray(renames)) throw invalid('Queued Rename requires a renames mapping.');
    const byAsset = new Map(renames.map((entry) => [entry?.assetId, entry?.basename]));
    const matches = renames.length === assetIds.length && byAsset.size === assetIds.length && new Set(assetIds).size === assetIds.length
      && assetIds.every((id) => isId(id) && typeof byAsset.get(id) === 'string');
    if (!matches) throw invalid('Queued Rename mapping does not match the selected assets.');
    return assetIds.map((id) => wellFormed(byAsset.get(id)));
  }

  const nameOf = (name) => (typeof name === 'string' ? wellFormed(name) : '');

  return {
    /**
     * Permanently removes the records of the project's missing assets. No
     * file is looked for or deleted. A record whose path native work or
     * processing recovery evidence still protects is left alone and not
     * counted; one of a published release is kept and reported as protected.
     *
     * Both lists of ids are in the order the assets went missing, the latest
     * first, or both null where they are too many for one reply.
     *
     * @param {number} projectId
     * @returns {Promise<{ removedCount: number, protectedCount: number, totalMissingCandidates: number,
     *   removedAssetIds: number[]|null, protectedAssetIds: number[]|null }>}
     * @throws {AssetActionError} codes: PROJECT_BUSY (Core was not asked, as
     *   another removal or an operation of this process has the project),
     *   PROJECT_NOT_FOUND, PROJECT_ARCHIVED, REMOVE_MISSING_DATABASE_OPERATION_FAILED (rolled back)
     * @throws {CatalogueChangeError} Core could not be asked, or what it did is unknown
     */
    async removeMissingAssets(projectId) {
      // Two at once would each tell of a part of what one request asked for.
      if (removing.has(projectId)) throw busy(projectId);
      removing.add(projectId);
      try {
        const { removed, published } = await together(projectId, () => removal(projectId));
        return {
          removedCount: removed.count,
          protectedCount: published.count,
          totalMissingCandidates: removed.count + published.count,
          removedAssetIds: idsOf(removed),
          protectedAssetIds: idsOf(published),
        };
      } finally {
        removing.delete(projectId);
      }
    },

    /**
     * Renames an asset's file in the directory it is in; resolves with the
     * asset's record. The asset keeps its id, so everything that refers to it
     * stays.
     *
     * @param {number} projectId
     * @param {number} assetId
     * @param {string} filename - the whole new name
     * @param {{ reviewed?: string }} [options]
     *   reviewed: the witness (asset-delete-review.js) of the state of the asset
     *   the request was made against. Where the key is present it must be one
     *   (ASSET_REVIEW_INVALID) and the asset must still be in that state
     *   (ASSET_REVIEW_STALE).
     * @throws {AssetActionError} RECOVERY_REQUIRED: the file is not where its
     *   record says; every other code: nothing was changed
     * @throws {ProjectOwnershipError} the project's directory is not proven its own
     * @throws {CatalogueChangeError} Core was not asked, or what it did is unknown
     */
    renameAsset: (projectId, assetId, filename, options) => change('rename', projectId, assetId, { name: nameOf(filename) }, options),

    /** Renames it as `renameAsset` does, to `basename` with the extension it has. */
    renameAssetBasename: (projectId, assetId, basename) => change('rename_basename', projectId, assetId, { name: nameOf(basename) }),

    /**
     * Moves an asset's file directly into the directory of an enabled category
     * of its project, or of the project itself (`UNCATEGORIZED`), under the
     * name it has; otherwise as `renameAsset`.
     *
     * @param {number|typeof UNCATEGORIZED} destination
     */
    async moveAsset(projectId, assetId, destination, options) {
      if (destination !== UNCATEGORIZED && !isId(destination)) {
        throw new AssetActionError('Destination must be a valid enabled category ID or the Uncategorized sentinel.', { code: 'DESTINATION_CATEGORY_INVALID' });
      }
      return change('move', projectId, assetId, { category: destination === UNCATEGORIZED ? null : destination }, options);
    },

    /**
     * Moves the files of present assets directly into the directory of an
     * enabled category, or of the project (`UNCATEGORIZED`): all of them or
     * none.
     *
     * @param {number} projectId
     * @param {number[]} assetIds
     * @param {number|typeof UNCATEGORIZED} destination
     * @returns {Promise<{ movedCount: number, requestedCount: number, completedAssetIds: number[] }>}
     * @throws {AssetActionError} BATCH_PARTIAL_FAILURE: every file is where it
     *   was; BATCH_RECOVERY_REQUIRED: one is not where its record says; every
     *   other code: refused, with nothing changed
     * @throws {ProjectOwnershipError} the project's directory is not proven its own
     * @throws {CatalogueChangeError} Core was not asked, or what it did is unknown
     */
    async moveAssets(projectId, assetIds, destination) {
      assertSelection(projectId, assetIds);
      const category = categoryOf(destination, 'BATCH_PRECHECK_FAILED');
      const { count } = await together(projectId, () => batch('move_batch', projectId, assetIds, { category }));
      return { movedCount: count, requestedCount: assetIds.length, completedAssetIds: [...assetIds] };
    },

    /**
     * Copies them there, as new assets; otherwise as `moveAssets`.
     * COPY_FILESYSTEM_OPERATION_FAILED: no copy is left;
     * COPY_RECOVERY_REQUIRED: one could not be taken away.
     *
     * @returns {Promise<{ copiedCount: number, requestedCount: number, copiedAssetIds: number[]|null }>}
     *   the new assets in the order of `assetIds`, or null where they are too
     *   many for one reply
     */
    async copyAssets(projectId, assetIds, destination) {
      assertSelection(projectId, assetIds);
      const category = categoryOf(destination, 'COPY_PRECHECK_FAILED');
      const { count, ids } = await together(projectId, () => batch('copy_batch', projectId, assetIds, { category }));
      return { copiedCount: count, requestedCount: assetIds.length, copiedAssetIds: idsOf({ count, ids }) };
    },

    /**
     * Permanently deletes the files of present assets, and the assets with
     * everything that refers to them; otherwise as `moveAssets`.
     * DELETE_FILESYSTEM_OPERATION_FAILED and DELETE_DATABASE_OPERATION_FAILED:
     * nothing was deleted; DELETE_RECOVERY_REQUIRED: a file could not be put
     * back, or the assets are deleted and a file of theirs is not.
     *
     * @param {{ reviewed?: Map<number, string> }} [options]
     *   reviewed: the witness (asset-delete-review.js) of the state each asset
     *   was in when its deletion was confirmed. Where it is given, every asset
     *   must have one and still be in that state (DELETE_STALE_ASSET).
     * @returns {Promise<{ deletedCount: number, requestedCount: number, deletedAssetIds: number[] }>}
     */
    async deleteAssets(projectId, assetIds, { reviewed } = {}) {
      assertSelection(projectId, assetIds);
      if (reviewed !== undefined
        && (!(reviewed instanceof Map) || reviewed.size !== assetIds.length || !assetIds.every((id) => isAssetReviewToken(reviewed.get(id))))) {
        throw new AssetActionError('Every reviewed asset needs exactly one reviewed state.', { code: 'DELETE_REVIEW_INVALID' });
      }
      const fields = reviewed === undefined ? {} : { reviewed: assetIds.map((id) => reviewed.get(id)) };
      const { count } = await together(projectId, () => batch('delete_batch', projectId, assetIds, fields));
      return { deletedCount: count, requestedCount: assetIds.length, deletedAssetIds: [...assetIds] };
    },

    /**
     * What keeps the file of each asset from having the basename in its place
     * of `basenames`, with the extension it has: a code, or null for nothing.
     * Two may have each other's names. Nothing is changed.
     *
     * @returns {Promise<Array<string|null>>}
     */
    async inspectRenames(projectId, assetIds, basenames) {
      assertSelection(projectId, assetIds);
      const { codes, legend } = await batch('plan_rename', projectId, assetIds, { names: basenames.map(wellFormed) });
      const places = Buffer.from(codes ?? '', 'base64');
      if (places.length !== assetIds.length || !Array.isArray(legend) || places.some((place) => place > legend.length)) {
        throw new CatalogueChangeError('not_performed');
      }
      return Array.from(places, (place) => (place === 0 ? null : legend[place - 1]));
    },

    /**
     * Gives each asset's file its new basename: all of them or none. It is what
     * a queued Rename does, whose job holds the project's coordination already,
     * so it does not take it.
     *
     * @param {{ renames: Array<{ assetId: number, basename: string }> }} options
     * @param {(progress: { completed: number, total: number }) => void} [onProgress]
     * @throws {AssetActionError} RECOVERY_REQUIRED: a file is not where its
     *   record says, or whether it is could not be confirmed; every other code:
     *   nothing was changed
     */
    async renameAssets(projectId, assetIds, options, onProgress) {
      if (!isId(projectId)) throw new AssetActionError('projectId must be a positive integer.', { code: 'INVALID_PROJECT_ID' });
      const names = basenamesOf(assetIds, options);
      const total = assetIds.length;
      onProgress?.({ completed: 0, total });
      try {
        await batch('rename_batch', projectId, assetIds, { names }, {
          observe: ({ progress }) => {
            if (progress?.total === total && progress.completed > 0) onProgress?.({ completed: progress.completed, total });
          },
        });
      } catch (err) {
        if (!(err instanceof CatalogueChangeError) || err.disposition !== 'uncertain') throw err;
        throw Object.assign(new AssetActionError('Whether the files were renamed could not be confirmed.', { code: 'RECOVERY_REQUIRED' }), { cause: err });
      }
      onProgress?.({ completed: total, total });
      return { requestedCount: total, changedCount: total };
    },

    /**
     * Has Core review the numbering of a category ('plan_auto_rename'), or
     * apply what it reviewed ('auto_rename'), and resolves with what it told
     * (auto-rename-client.js, which alone asks for this).
     *
     * A review changes nothing, so it holds up nothing: it is only refused
     * while this process itself changes files of the project.
     *
     * @throws {AssetActionError} AUTO_RENAME_RECOVERY_REQUIRED: a file is not
     *   where its record says; every other code: nothing was changed
     * @throws {ProjectOwnershipError} the project's directory is not proven its own
     * @throws {CatalogueChangeError} Core was not asked, or what it did is unknown
     */
    async numberAssets(operation, {
      projectId, categoryId, orderedAssetIds, selectedAssetIds, review,
    }) {
      const applying = operation === 'auto_rename';
      const specification = {
        operation,
        project: projectId,
        category: categoryId,
        assets: orderedAssetIds,
        ...(selectedAssetIds ? { selected: selectedAssetIds } : {}),
        ...(applying ? { reviewed: review } : {}),
      };
      if (!applying && shared.isHeldElsewhere(projectId)) throw busy(projectId);
      const asking = () => ask(specification, (reply) => reply.operation === operation && (reply.outcome !== 'done' || Boolean(reply.numbered)));
      const told = await (applying ? together(projectId, asking) : asking());
      const { outcome, code } = told;
      if (outcome === 'done') return told;
      if (outcome === 'refused') {
        if (PROJECT_OWNERSHIP_ERROR_CODES.includes(code)) throw new ProjectOwnershipError(code);
        if (NUMBERING_REFUSALS.has(code)) throw new AssetActionError(`No file of the category was renamed (${code}).`, { code });
      }
      if (outcome === 'failed') {
        throw new AssetActionError('The files could not be renamed, and each is where it was.', { code: applying ? 'AUTO_RENAME_FAILED' : 'DATABASE_ERROR' });
      }
      if (outcome === 'recovery_required') {
        throw new AssetActionError('Some of the renamed files could not be put back.', { code: 'AUTO_RENAME_RECOVERY_REQUIRED' });
      }
      throw new CatalogueChangeError('uncertain', { cause: new Error(`${outcome} ${code}`) });
    },
  };
}
