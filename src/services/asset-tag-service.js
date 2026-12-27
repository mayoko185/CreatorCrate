import crypto from 'node:crypto';
import { CatalogueChangeRefusal } from '../native/catalogue-changes.js';
import { AssetNotFoundError } from './release-service.js';
import { TagNotFoundError } from './tag-service.js';

export { AssetNotFoundError, TagNotFoundError };

/**
 * Reviewed-state witness for a complete-set tag replacement (WP10A1-F3).
 *
 * A tag form renders this token for the tag set it shows as saved; the save
 * carries it back next to the desired selection. CreatorCrate Core recomputes
 * it from the assignments it reads inside the replacement's own transaction
 * (native/creatorcrate-native/src/persistence/tagging.rs, `review`) and refuses
 * the save before anything changes when they differ: a replacement reviewed against one saved set can never
 * overwrite a different, newer set — however late it reaches the service, and
 * from whichever document it was sent.
 *
 * The token is a domain-separated SHA-256 digest of the project ID, the asset
 * ID and the canonical saved set (unique tag IDs, ascending, comma-joined; the
 * empty set is the empty list). It is independent of the desired selection,
 * binds the Project and Asset, and is only ever compared, never parsed. A
 * forged, tampered or foreign token is simply a mismatch.
 *
 * Known limit (no tag revision exists in the schema): a set changed and then
 * changed back to exactly the reviewed set produces the same token. That set
 * is then the one the user reviewed, so replacing it is what was asked for.
 */
const TAG_REVIEW_DOMAIN = 'creatorcrate.asset-tag-review.v1';
const TAG_REVIEW_PREFIX = 't1.';
const TAG_REVIEW_PATTERN = /^t1\.[A-Za-z0-9_-]{43}$/;

function canonicalTagSet(tagIds) {
  return [...new Set(tagIds.map(Number))].sort((left, right) => left - right).join(',');
}

/**
 * @param {{ projectId: number, assetId: number, tagIds: Array<number|string> }} saved
 * @returns {string|null} null when the state cannot be witnessed
 */
export function assetTagReviewToken({ projectId, assetId, tagIds } = {}) {
  const project = Number(projectId);
  const asset = Number(assetId);
  if (!Number.isSafeInteger(project) || project < 1 || !Number.isSafeInteger(asset) || asset < 1
    || !Array.isArray(tagIds) || tagIds.some((id) => !Number.isSafeInteger(Number(id)) || Number(id) < 1)) {
    return null;
  }
  const digest = crypto.createHash('sha256')
    .update([TAG_REVIEW_DOMAIN, String(project), String(asset), canonicalTagSet(tagIds)].join('\0'), 'utf8')
    .digest('base64url');
  return `${TAG_REVIEW_PREFIX}${digest}`;
}

/** True when `value` has the exact shape of a token (one string, nothing else). */
export function isAssetTagReviewToken(value) {
  return typeof value === 'string' && TAG_REVIEW_PATTERN.test(value);
}

/** The reviewed-state witness was missing or not a well-formed token. */
export class AssetTagReviewInvalidError extends Error {
  constructor() {
    super('Asset tag review is missing or malformed');
    this.name = 'AssetTagReviewInvalidError';
  }
}

/** The stored tag set is not the one the save was reviewed against. Nothing changed. */
export class AssetTagSetStaleError extends Error {
  constructor(assetId) {
    super('Asset tag set changed since it was reviewed');
    this.name = 'AssetTagSetStaleError';
    this.assetId = assetId;
  }
}

/** The asset's project is archived, so its tags cannot change. Nothing changed. */
export class AssetTagsArchivedError extends Error {
  constructor(assetId) {
    super(`The project of asset ${assetId} is archived`);
    this.name = 'AssetTagsArchivedError';
  }
}

export class AssetTagValidationError extends Error {
  constructor(errors) {
    super('Asset tag validation failed');
    this.name = 'AssetTagValidationError';
    this.errors = errors;
  }
}

function assertPositiveIntegerId(value, fieldLabel) {
  if (typeof value !== 'number' || !Number.isSafeInteger(value) || value <= 0) {
    throw new AssetTagValidationError({
      [fieldLabel]: `${fieldLabel} must be a positive integer.`,
    });
  }
}

/**
 * The tags of assets as the pages use them. CreatorCrate Core reads them and
 * decides every replacement in one transaction.
 *
 * @param {object} deps
 * @param {object} deps.tags - the catalogue's tag reads (src/native/catalogue-client.js)
 * @param {object} deps.changes - src/native/catalogue-changes.js
 */
export function createAssetTagService({ tags, changes, applicationLogger = null } = {}) {
  if (!tags || !changes) {
    throw new Error('createAssetTagService requires its tags and changes dependencies.');
  }

  function logActivity(event, projectId, assignmentCount) {
    try {
      applicationLogger?.info?.({
        event,
        kind: 'activity',
        subsystem: 'tags',
        message: 'Asset tag activity completed.',
        projectId,
        context: { tagId: null, assetCount: 1, assignmentCount },
      });
    } catch {
      // Activity logging must never alter a completed asset-tag mutation.
    }
  }

  return {
    async listAssetTags(assetId) {
      assertPositiveIntegerId(assetId, 'assetId');
      const assigned = await tags.ofAsset(assetId);
      if (!assigned) throw new AssetNotFoundError(assetId);
      return assigned;
    },

    /**
     * Gives the project's asset exactly these tags; an empty list removes
     * every one. `expectedReview` is the witness of the set the selection was
     * reviewed against (assetTagReviewToken): a stored set it does not witness
     * refuses the replacement (AssetTagSetStaleError) before any assignment
     * changes. Once this resolves, the stored set is exactly `tagIds`.
     */
    async replaceAssetTags({ projectId, assetId, tagIds, expectedReview }) {
      assertPositiveIntegerId(projectId, 'projectId');
      assertPositiveIntegerId(assetId, 'assetId');
      if (!Array.isArray(tagIds)) throw new AssetTagValidationError({ tagIds: 'tagIds must be an array.' });
      tagIds.forEach((tagId) => assertPositiveIntegerId(tagId, 'tagId'));
      if (!isAssetTagReviewToken(expectedReview)) throw new AssetTagReviewInvalidError();
      let applied;
      try {
        applied = await changes.replaceAssetTags(projectId, assetId, [...new Set(tagIds)], expectedReview);
      } catch (error) {
        if (error instanceof CatalogueChangeRefusal) {
          if (error.code === 'asset_not_found' || error.code === 'project_not_found') throw new AssetNotFoundError(assetId);
          if (error.code === 'project_archived') throw new AssetTagsArchivedError(assetId);
          if (error.code === 'tag_not_found') throw new TagNotFoundError(tagIds.join(', '));
          if (error.code === 'tag_set_stale') throw new AssetTagSetStaleError(assetId);
        }
        throw error;
      }
      if (applied.assigned > 0) logActivity('asset.tags.assigned', projectId, applied.assigned);
      if (applied.removed > 0) logActivity('asset.tags.removed', projectId, applied.removed);
    },
  };
}
