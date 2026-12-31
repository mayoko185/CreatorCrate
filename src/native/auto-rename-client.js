/**
 * Auto Rename as CreatorCrate Core reviews it and carries it out
 * (native/creatorcrate-native/src/assets/numbering.rs), in the application's
 * terms. Core alone looks at the files, makes the names, signs the review and
 * applies it; there is no other implementation to fall back to.
 *
 * A review of a category may be of more files than one answer of Core's has
 * room for paths. So Core tells what the names are made of and what became of
 * each file, and the paths are written out here from the category as Core
 * reads it. Core's witness of what it signed proves that they are the same;
 * where they are not, there is no review to show.
 *
 * The plan token names the reviewed files in their order beside Core's
 * signature. It is no authority by itself: Core surveys the files again and
 * compares, so a token that was altered, or whose files, records or names are
 * no longer what they were, applies nothing.
 */
import crypto from 'node:crypto';
import path from 'node:path';
import { ProjectOwnershipError } from '../services/project-directory-ownership.js';
import { AssetActionError, MAX_BATCH_ASSETS } from './asset-action-client.js';

export const AUTO_RENAME_ERROR_CODES = Object.freeze({
  INVALID_PROJECT_ID: 'INVALID_PROJECT_ID',
  PROJECT_NOT_FOUND: 'PROJECT_NOT_FOUND',
  PROJECT_ARCHIVED: 'PROJECT_ARCHIVED',
  CATEGORY_REQUIRED: 'CATEGORY_REQUIRED',
  CATEGORY_INVALID: 'CATEGORY_INVALID',
  CATEGORY_DISABLED: 'CATEGORY_DISABLED',
  CATEGORY_EMPTY: 'CATEGORY_EMPTY',
  PROJECT_BUSY: 'PROJECT_BUSY',
  PROJECT_DIRECTORY_UNSAFE: 'PROJECT_DIRECTORY_UNSAFE',
  PROJECT_OWNERSHIP_UNAVAILABLE: 'PROJECT_OWNERSHIP_UNAVAILABLE',
  DATABASE_ERROR: 'DATABASE_ERROR',
  FILESYSTEM_INSPECTION_FAILED: 'FILESYSTEM_INSPECTION_FAILED',
  ORDER_INVALID: 'ORDER_INVALID',
  STALE_PLAN: 'STALE_PLAN',
  PLAN_BLOCKED: 'PLAN_BLOCKED',
  NO_CHANGES: 'NO_CHANGES',
  NATIVE_PATH_PENDING: 'NATIVE_PATH_PENDING',
  AUTO_RENAME_FAILED: 'AUTO_RENAME_FAILED',
  AUTO_RENAME_RECOVERY_REQUIRED: 'AUTO_RENAME_RECOVERY_REQUIRED',
});

const CODES = AUTO_RENAME_ERROR_CODES;
const TOKEN_PREFIX = 'cc-auto-rename-h2';
// The highest bit of what is told of a file: it took a number.
const NUMBERED = 0x80;

export class AutoRenameError extends Error {
  constructor(message, { code, cause, details } = {}) {
    super(message, cause === undefined ? undefined : { cause });
    this.name = 'AutoRenameError';
    this.code = code;
    if (details !== undefined) this.details = details;
  }
}

const failure = (code, message, options = {}) => new AutoRenameError(message, { code, ...options });
const orderInvalid = () => failure(CODES.ORDER_INVALID, 'Ordered asset IDs must be an exact permutation of the complete category.');
const stale = () => failure(CODES.STALE_PLAN, 'Auto Rename preview is stale and must be regenerated.');

const isId = (value) => Number.isSafeInteger(value) && value > 0;
const isOrder = (ids) => Array.isArray(ids) && ids.length > 0 && ids.every(isId) && new Set(ids).size === ids.length;

function assertProjectId(projectId) {
  if (!isId(projectId)) throw failure(CODES.INVALID_PROJECT_ID, 'projectId must be a positive integer.');
}

function tokenOf({ projectId, categoryId, orderedAssetIds, selectedAssetIds }, review) {
  const named = JSON.stringify([projectId, categoryId, orderedAssetIds, selectedAssetIds]);
  return `${TOKEN_PREFIX}.${Buffer.from(named, 'utf8').toString('base64url')}.${review}`;
}

// What a token names, or null where it is none this application writes.
function namedBy(token) {
  const [prefix, named, review, ...rest] = typeof token === 'string' ? token.split('.') : [];
  if (prefix !== TOKEN_PREFIX || !named || !review || rest.length > 0) return null;
  try {
    const [projectId, categoryId, orderedAssetIds, selectedAssetIds] = JSON.parse(Buffer.from(named, 'base64url').toString('utf8'));
    const plan = { projectId, categoryId, orderedAssetIds, selectedAssetIds };
    const valid = isId(projectId) && isId(categoryId) && isOrder(orderedAssetIds) && orderedAssetIds.length <= MAX_BATCH_ASSETS
      && (selectedAssetIds === null || isOrder(selectedAssetIds)) && tokenOf(plan, review) === token;
    return valid ? { ...plan, review } : null;
  } catch {
    return null;
  }
}

function extensionOf(filename) {
  const dot = filename.lastIndexOf('.');
  return dot > 0 && dot < filename.length - 1 ? filename.slice(dot) : '';
}

/**
 * Writes out what Core told (`numbered`) of the assets `order`, whose records
 * `rows` are. Null where that is not what Core signed: the records changed
 * between its survey and their reading.
 */
function itemsOf(order, rows, numbered, selected) {
  const places = Buffer.from(numbered?.places ?? '', 'base64');
  if (places.length !== order.length) return null;
  const byId = new Map(rows.map((row) => [row.id, row]));
  const witness = crypto.createHash('sha256');
  const items = [];
  let number = 0;
  for (const [index, assetId] of order.entries()) {
    const row = byId.get(assetId);
    if (!row) return null;
    const place = places[index];
    const state = ['rename', 'unchanged', ...numbered.legend][place & ~NUMBERED];
    if (place & NUMBERED) number += 1;
    const from = row.relative_path;
    const filename = path.posix.basename(from);
    const renamed = state === 'rename' || state === 'unchanged';
    let proposedFilename = null;
    let to = '';
    if (renamed) {
      proposedFilename = place & NUMBERED
        ? `${numbered.stem}${String(number).padStart(numbered.width, '0')}${extensionOf(filename)}`.normalize('NFC') : filename;
      to = from.slice(0, from.length - filename.length) + proposedFilename;
    }
    for (const text of [String(assetId), String(state), from, to]) witness.update(text).update('\0');
    const absolute = path.posix.isAbsolute(from) || path.win32.isAbsolute(from);
    items.push({
      assetId,
      status: renamed ? state : 'blocked',
      reason: renamed ? null : state,
      isSelected: selected === null || selected.has(assetId),
      currentRelativePath: absolute ? null : from,
      proposedRelativePath: renamed ? to : null,
      currentFilename: absolute ? null : filename,
      proposedFilename,
      presenceState: row.is_present ? 'present' : 'missing',
      sizeBytes: row.size_bytes,
      modifiedAt: row.modified_at,
      sourceAnimated: row.source_animated ?? null,
      sourceGeneration: row.source_generation ?? 0,
      extension: row.extension ?? null,
      mimeType: row.mime_type ?? null,
      categoryId: row.category_id,
      categoryDisplayName: row.category_display_name,
      categoryDirectorySlug: row.category_directory_slug,
    });
  }
  return witness.digest('hex') === numbered.witness ? items : null;
}

/**
 * @param {object} deps
 * @param {ReturnType<import('./asset-action-client.js').createAssetActionClient>} deps.actions
 * @param {object} deps.reads - the catalogue's asset reads (catalogue-client.js)
 */
export function createAutoRenameClient({ actions, reads } = {}) {
  if (!actions) throw new TypeError('createAutoRenameClient requires the asset actions of CreatorCrate Core.');
  if (typeof reads?.category !== 'function') throw new TypeError('createAutoRenameClient requires the catalogue reads of assets.');

  const rowsOf = async ({ projectId, categoryId }) => (await reads.category({ id: projectId }, categoryId)).rows;

  // Every refusal of Core's is told as the application's error for it.
  async function number(operation, named) {
    try {
      return await actions.numberAssets(operation, named);
    } catch (err) {
      if (err instanceof ProjectOwnershipError) {
        throw failure(CODES.PROJECT_OWNERSHIP_UNAVAILABLE, err.message, { cause: err, details: { ownershipCode: err.code } });
      }
      if (err instanceof AssetActionError) throw failure(err.code, err.message, { cause: err });
      throw err;
    }
  }

  return {
    /**
     * Reviews what the files of a whole category, or the selected ones of it,
     * would be named: numbered in the order given. Nothing is changed.
     *
     * @param {object} input
     * @param {number} input.projectId
     * @param {number} input.categoryId
     * @param {number[]} input.orderedAssetIds - every asset of the category once
     * @param {number[]} [input.selectedAssetIds] - none, or an empty list: all of them
     * @throws {AutoRenameError} there is nothing to review
     * @throws {CatalogueChangeError} Core could not be asked
     */
    async buildPlan({ projectId, categoryId, orderedAssetIds, selectedAssetIds = null } = {}) {
      assertProjectId(projectId);
      if (categoryId === undefined || categoryId === null) throw failure(CODES.CATEGORY_REQUIRED, 'A concrete category is required for Auto Rename.');
      if (!isId(categoryId)) throw failure(CODES.CATEGORY_INVALID, 'The Auto Rename category is invalid or does not belong to the project.');
      const chosen = selectedAssetIds?.length === 0 ? null : selectedAssetIds;
      if (!isOrder(orderedAssetIds) || orderedAssetIds.length > MAX_BATCH_ASSETS || (chosen !== null && !isOrder(chosen))) throw orderInvalid();
      const named = {
        projectId,
        categoryId,
        orderedAssetIds: [...orderedAssetIds],
        selectedAssetIds: chosen && [...chosen].sort((left, right) => left - right),
      };
      const { numbered } = await number('plan_auto_rename', named);
      const selected = named.selectedAssetIds && new Set(named.selectedAssetIds);
      const items = itemsOf(named.orderedAssetIds, await rowsOf(named), numbered, selected);
      if (!items) throw failure(CODES.PROJECT_BUSY, 'The category changed while it was reviewed.');
      const counted = items.filter((item) => item.isSelected);
      const count = (status) => counted.filter((item) => item.status === status).length;
      const counts = { selected: counted.length, rename: count('rename'), unchanged: count('unchanged'), blocked: count('blocked') };
      return {
        ...named,
        category: { id: categoryId, displayName: items[0].categoryDisplayName, directorySlug: items[0].categoryDirectorySlug },
        token: tokenOf(named, numbered.review),
        canApply: counts.rename > 0 && counts.blocked === 0,
        counts,
        items,
      };
    },

    /**
     * Gives the files the names a review told: all of them or none, and only
     * while everything it told is still so.
     *
     * @param {number} projectId
     * @param {string} token - the plan's
     * @returns {Promise<{ renamed: number, unchanged: number, selected: number, items: Array<{ assetId: number,
     *   previousRelativePath: string, relativePath: string, status: string }> }>}
     *   items: every asset of the category; none where its records could not
     *   be read as they were
     * @throws {AutoRenameError} AUTO_RENAME_RECOVERY_REQUIRED: a file is not
     *   where its record says; every other code: no file was renamed
     * @throws {CatalogueChangeError} Core was not asked, or what it did is unknown
     */
    async applyPlan(projectId, token) {
      assertProjectId(projectId);
      const named = namedBy(token);
      if (!named || named.projectId !== projectId) throw stale();
      // Read first: afterwards the records tell only the new names. They are
      // told to the caller alone, so the files are renamed without them too.
      const rows = await rowsOf(named).catch(() => []);
      const { numbered } = await number('auto_rename', named);
      const selected = named.selectedAssetIds && new Set(named.selectedAssetIds);
      const items = itemsOf(named.orderedAssetIds, rows, numbered, selected) ?? [];
      const places = Buffer.from(numbered.places, 'base64');
      const renamed = places.reduce((sum, place) => sum + Number((place & ~NUMBERED) === 0), 0);
      const total = named.selectedAssetIds?.length ?? named.orderedAssetIds.length;
      return {
        renamed,
        unchanged: total - renamed,
        selected: total,
        items: items.map(({ assetId, currentRelativePath, proposedRelativePath, status }) => ({
          assetId, previousRelativePath: currentRelativePath, relativePath: proposedRelativePath, status,
        })),
      };
    },
  };
}
