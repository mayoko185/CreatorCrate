/**
 * The primary image of a project: one of its own assets, or none.
 *
 * CreatorCrate Core tells which it is, and selects and clears it as far as
 * the database alone decides it
 * (native/creatorcrate-native/src/persistence/primary_images.rs). Selecting a
 * Krita document needs its file, which alone tells whether it holds a merged
 * image, and stays one operation of this process, over its own repositories.
 * An image is only ever referred to: nothing here stores or deletes a file.
 */
import { createProjectRepository } from '../data/project-repository.js';
import { createAssetRepository } from '../data/asset-repository.js';
import {
  createProjectPrimaryImageRepository,
  PRIMARY_IMAGE_PROVENANCE,
} from '../data/project-primary-image-repository.js';
import { CatalogueChangeError, CatalogueChangeRefusal } from '../native/catalogue-changes.js';
import { CatalogueReadError } from '../native/catalogue-client.js';
import { refusesAuthority } from '../native/request-authority.js';
import { classifyPreviewable } from './preview-service.js';

export const PRIMARY_IMAGE_ERROR_CODES = Object.freeze({
  INVALID_ID: 'INVALID_ID',
  PROJECT_NOT_FOUND: 'PROJECT_NOT_FOUND',
  PROJECT_ARCHIVED: 'PROJECT_ARCHIVED',
  ASSET_NOT_FOUND: 'ASSET_NOT_FOUND',
  ASSET_MISSING: 'ASSET_MISSING',
  ASSET_UNSUPPORTED: 'ASSET_UNSUPPORTED',
  STALE_CLEAR: 'STALE_CLEAR',
  DATABASE_ERROR: 'DATABASE_ERROR',
});

const ERROR_STATUS = Object.freeze({
  INVALID_ID: 422,
  PROJECT_NOT_FOUND: 404,
  PROJECT_ARCHIVED: 409,
  ASSET_NOT_FOUND: 404,
  ASSET_MISSING: 422,
  ASSET_UNSUPPORTED: 422,
  STALE_CLEAR: 409,
  DATABASE_ERROR: 500,
});

export class ProjectPrimaryImageError extends Error {
  constructor(message, { code, status, cause } = {}) {
    super(message, cause === undefined ? undefined : { cause });
    this.name = 'ProjectPrimaryImageError';
    this.code = code;
    this.status = status ?? ERROR_STATUS[code];
  }
}

function assertCanonicalPositiveId(value, label) {
  if (typeof value !== 'number' || !Number.isSafeInteger(value) || value <= 0) {
    throw new ProjectPrimaryImageError(
      `${label} must be a positive integer.`,
      { code: PRIMARY_IMAGE_ERROR_CODES.INVALID_ID }
    );
  }
}

function isArchived(project) {
  return Boolean(project.archived_at) || project.status === 'archived';
}

const MESSAGES = Object.freeze({
  PROJECT_NOT_FOUND: (projectId) => `Project ${projectId} not found.`,
  PROJECT_ARCHIVED: (projectId) => `Project ${projectId} is archived and cannot be modified.`,
  ASSET_NOT_FOUND: (_, assetId) => `Asset ${assetId} not found.`,
  ASSET_MISSING: (_, assetId) => `Asset ${assetId} is marked missing and cannot be selected.`,
  ASSET_UNSUPPORTED: (_, assetId) => `Asset ${assetId} is not supported as a primary image.`,
  STALE_CLEAR: (projectId, assetId) => `Primary image selection for project ${projectId} no longer matches asset ${assetId}.`,
});

const problem = (code, projectId, assetId, cause) => (
  new ProjectPrimaryImageError(MESSAGES[code](projectId, assetId), { code, cause })
);

// Core's refusals, in this service's terms.
const REFUSALS = Object.freeze({
  project_not_found: 'PROJECT_NOT_FOUND',
  project_archived: 'PROJECT_ARCHIVED',
  ASSET_NOT_FOUND: 'ASSET_NOT_FOUND',
  ASSET_MISSING: 'ASSET_MISSING',
  ASSET_UNSUPPORTED: 'ASSET_UNSUPPORTED',
  STALE_CLEAR: 'STALE_CLEAR',
});

function refused(err, projectId, assetId) {
  if (!(err instanceof CatalogueChangeRefusal) || !Object.hasOwn(REFUSALS, err.code)) return err;
  return problem(REFUSALS[err.code], projectId, assetId, err);
}

// What Core could not answer, or answered about the request itself, keeps its
// own meaning.
function databaseFailure(err) {
  if (err instanceof ProjectPrimaryImageError || err instanceof CatalogueReadError
    || err instanceof CatalogueChangeError || refusesAuthority(err)) return err;
  return new ProjectPrimaryImageError(
    'Primary image operation failed due to a database error.',
    { code: PRIMARY_IMAGE_ERROR_CODES.DATABASE_ERROR, cause: err }
  );
}

/**
 * @param {object} deps
 * @param {object} deps.reads - Core's project reads (catalogue-client.js)
 * @param {object} deps.changes - Core's catalogue changes (catalogue-changes.js)
 * @param {import('better-sqlite3').Database} deps.db - for selecting a Krita document, with the repositories
 * @param {ReturnType<typeof createProjectRepository>} [deps.projectRepository]
 * @param {ReturnType<typeof createAssetRepository>} [deps.assetRepository]
 * @param {ReturnType<typeof createProjectPrimaryImageRepository>} [deps.projectPrimaryImageRepository]
 * @param {(project: object, asset: object) => {quality?: string}|Promise<{quality?: string}>} [deps.previewProbe]
 * @param {object} [deps.applicationLogger]
 */
export function createProjectPrimaryImageService({
  reads,
  changes,
  db,
  projectRepository,
  assetRepository,
  projectPrimaryImageRepository,
  previewProbe,
  applicationLogger = null,
} = {}) {
  if (typeof reads?.primaryImage !== 'function' || typeof changes?.selectPrimaryImage !== 'function') {
    throw new Error('createProjectPrimaryImageService requires the Core project reads and changes.');
  }
  if (!db || typeof db.transaction !== 'function') {
    throw new Error('createProjectPrimaryImageService requires a db dependency.');
  }

  const projects = projectRepository ?? createProjectRepository(db);
  const assets = assetRepository ?? createAssetRepository(db);
  const primaryImages = projectPrimaryImageRepository ?? createProjectPrimaryImageRepository(db);

  function logActivity(event, projectId, context = {}) {
    try {
      applicationLogger?.info?.({
        event,
        kind: 'activity',
        subsystem: 'assets',
        message: 'Primary image activity completed.',
        projectId,
        context,
      });
    } catch {
      // Activity logging must never alter a completed primary-image mutation.
    }
  }

  // The project and its present Krita document, as recorded now.
  function requireKrita(projectId, assetId) {
    const project = projects.findById(projectId);
    if (!project) throw problem('PROJECT_NOT_FOUND', projectId, assetId);
    if (isArchived(project)) throw problem('PROJECT_ARCHIVED', projectId, assetId);
    const asset = assets.findById(assetId);
    if (!asset || asset.project_id !== projectId) throw problem('ASSET_NOT_FOUND', projectId, assetId);
    if (asset.is_present !== 1 && asset.is_present !== true) throw problem('ASSET_MISSING', projectId, assetId);
    const { supported, kind, extension } = classifyPreviewable(asset);
    if (!supported || kind !== 'krita' || extension !== 'kra') throw problem('ASSET_UNSUPPORTED', projectId, assetId);
    return { project, asset };
  }

  // The probe took its time: what it was asked about is decided again in the
  // transaction that selects it.
  const selectKritaTx = db.transaction((projectId, assetId) => {
    requireKrita(projectId, assetId);
    const previous = primaryImages.findByProjectId(projectId);
    const stored = primaryImages.setPrimaryImage(projectId, assetId, PRIMARY_IMAGE_PROVENANCE.MANUAL);
    if (
      !stored
      || stored.project_id !== projectId
      || stored.asset_id !== assetId
      || stored.provenance !== PRIMARY_IMAGE_PROVENANCE.MANUAL
    ) {
      throw new Error('Primary image repository returned an invalid selection.');
    }
    return previous?.asset_id !== assetId || previous?.provenance !== PRIMARY_IMAGE_PROVENANCE.MANUAL;
  });

  async function selectKrita(projectId, assetId) {
    if (typeof previewProbe !== 'function') throw problem('ASSET_UNSUPPORTED', projectId, assetId);
    const { project, asset } = requireKrita(projectId, assetId);
    let probed;
    try {
      probed = await previewProbe(project, asset);
    } catch (err) {
      throw err instanceof ProjectPrimaryImageError ? err : problem('ASSET_UNSUPPORTED', projectId, assetId, err);
    }
    if (probed?.quality !== 'merged') throw problem('ASSET_UNSUPPORTED', projectId, assetId);
    return selectKritaTx(projectId, assetId);
  }

  // Core refuses a Krita document, which it cannot read, and nothing else of
  // what this process could select. Whether the selection is another one.
  async function select(projectId, assetId) {
    try {
      return (await changes.selectPrimaryImage(projectId, assetId)).changed;
    } catch (err) {
      if (err instanceof CatalogueChangeRefusal && err.code === 'ASSET_NEEDS_PROBE') return selectKrita(projectId, assetId);
      throw refused(err, projectId, assetId);
    }
  }

  return {
    /**
     * The selected asset with the `provenance` of its selection, also when
     * the asset is marked missing; undefined without one.
     * @param {number} projectId
     * @returns {Promise<object|undefined>}
     */
    async getPrimaryImage(projectId) {
      assertCanonicalPositiveId(projectId, 'projectId');
      try {
        const found = await reads.primaryImage(projectId);
        if (!found) throw problem('PROJECT_NOT_FOUND', projectId);
        return found.selection ? { ...found.asset, provenance: found.selection.provenance } : undefined;
      } catch (err) {
        throw databaseFailure(err);
      }
    },

    /**
     * Make an asset the project's primary image, chosen by hand.
     * @param {number} projectId
     * @param {number} assetId
     * @returns {Promise<{project_id: number, asset_id: number, provenance: 'manual'}>}
     */
    async setPrimaryImage(projectId, assetId) {
      assertCanonicalPositiveId(projectId, 'projectId');
      assertCanonicalPositiveId(assetId, 'assetId');
      let changed;
      try {
        changed = await select(projectId, assetId);
      } catch (err) {
        throw databaseFailure(err);
      }
      if (changed) logActivity('asset.primary_image.changed', projectId, { primaryImageSet: true });
      return { project_id: projectId, asset_id: assetId, provenance: PRIMARY_IMAGE_PROVENANCE.MANUAL };
    },

    /**
     * Clear only the still-current expected selection.
     * @param {number} projectId
     * @param {number} expectedAssetId
     * @returns {Promise<true>}
     */
    async clearPrimaryImage(projectId, expectedAssetId) {
      assertCanonicalPositiveId(projectId, 'projectId');
      assertCanonicalPositiveId(expectedAssetId, 'expectedAssetId');
      try {
        await changes.clearPrimaryImage(projectId, expectedAssetId);
      } catch (err) {
        throw databaseFailure(refused(err, projectId, expectedAssetId));
      }
      logActivity('asset.primary_image.cleared', projectId, { primaryImageSet: false });
      return true;
    },
  };
}
