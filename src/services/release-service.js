import { AssetCategoryNotFoundError } from './asset-category-service.js';
import { AssetCategoryValidationError } from './asset-category-validation.js';
import { buildReleaseAssetPagePresentation } from './release-asset-presenter.js';
import { projectImagePresentationPolicy } from './project-image-policy.js';
import { getLocalTodayIso } from '../util/date.js';
import { isProjectArchived } from './project-state.js';
import { CatalogueChangeRefusal } from '../native/catalogue-changes.js';

export class ReleaseValidationError extends Error {
  constructor(errors) {
    super('Release validation failed');
    this.name = 'ReleaseValidationError';
    this.errors = errors;
  }
}

export class ReleaseNotFoundError extends Error {
  constructor(id) {
    super(`Release ${id} not found`);
    this.name = 'ReleaseNotFoundError';
    this.status = 404;
  }
}

export class ReleaseArchivedError extends Error {
  constructor(id) {
    super(`Release ${id} is archived and cannot be modified.`);
    this.name = 'ReleaseArchivedError';
    this.status = 422;
  }
}

/**
 * Thrown when a release mutation is attempted for a release whose parent
 * project has been archived. Archived projects are immutable, so any attempt
 * to update, publish, archive, or mutate asset selection on a release inside
 * an archived project must fail with this error.
 */
export class ReleaseParentArchivedError extends Error {
  constructor(projectId) {
    super(`Project ${projectId} is archived and cannot be modified.`);
    this.name = 'ReleaseParentArchivedError';
    this.status = 422;
  }
}

/**
 * Thrown when a release-asset mutation is attempted on a published release.
 * Published releases have locked asset selections — no additions, removals,
 * role changes, or sort-order changes are permitted. Scans may still update
 * asset presence and metadata.
 */
export class ReleasePublishedError extends Error {
  constructor(id) {
    super(`Release ${id} is published and its asset selection is locked.`);
    this.name = 'ReleasePublishedError';
    this.status = 422;
  }
}

/**
 * Thrown when a schedule change names an expected current schedule that no
 * longer matches the stored one, so a newer edit is never overwritten.
 * `currentSchedule` is the stored schedule when the conflict was decided.
 */
export class ReleaseScheduleConflictError extends Error {
  constructor(id, currentSchedule) {
    super(`Release ${id} schedule changed since it was loaded.`);
    this.name = 'ReleaseScheduleConflictError';
    this.status = 409;
    this.code = 'SCHEDULE_CONFLICT';
    this.currentSchedule = currentSchedule;
  }
}

/**
 * Thrown when a Release link change names an expected current link that no
 * longer matches the stored one, so a newer link is never overwritten.
 * `currentReleaseLink` is the stored link observed when the conflict was
 * detected (null when there is none).
 */
export class ReleaseLinkConflictError extends Error {
  constructor(id, currentReleaseLink) {
    super(`Release ${id} link changed since it was loaded.`);
    this.name = 'ReleaseLinkConflictError';
    this.status = 409;
    this.code = 'RELEASE_LINK_CONFLICT';
    this.currentReleaseLink = currentReleaseLink;
  }
}

export class AssetNotFoundError extends Error {
  constructor(id) {
    super(`Asset ${id} not found`);
    this.name = 'AssetNotFoundError';
    this.status = 404;
  }
}

/** The roles an asset can have in a release, in their order. */
export const RELEASE_ASSET_ROLES = Object.freeze(['primary', 'preview', 'attachment']);

/**
 * Strict positive-integer validator. Rejects malformed strings like "1junk",
 * "2.5", "1e2", "+2", "-2", or "0". Returns null for invalid values.
 * @param {unknown} value
 * @returns {number|null}
 */
function parseStrictPositiveInt(value) {
  if (value == null) return null;
  const str = String(value);
  if (!/^[1-9]\d*$/.test(str)) return null;
  const num = Number(str);
  if (!Number.isInteger(num) || num < 1) return null;
  return num;
}

/**
 * Manage Assets page-size catalogue: the exact values both page-size
 * controls offer. 'all' is View All.
 */
const RELEASE_ASSET_PAGE_SIZE_VALUES = Object.freeze([10, 25, 50, 100, 150, 200, 'all']);
const RELEASE_ASSET_DEFAULT_PAGE_SIZE = 25;
const RELEASE_ASSET_PAGE_SIZE_TEXT = new Map(RELEASE_ASSET_PAGE_SIZE_VALUES.map((value) => [String(value), value]));

/**
 * P3-C4: the one effective Manage Assets page size. A value is honoured only
 * when it is exactly one supported catalogue string; anything else (an
 * unsupported or oversized number, zero, negative, decimal, leading-zero,
 * malformed or differently-cased All, empty, missing or repeated) is the
 * default 25 — never rounded to a neighbouring size and never View All.
 * @param {unknown} value
 * @returns {number|'all'}
 */
function normalizeReleaseAssetPageSize(value) {
  if (typeof value !== 'string') return RELEASE_ASSET_DEFAULT_PAGE_SIZE;
  return RELEASE_ASSET_PAGE_SIZE_TEXT.has(value)
    ? RELEASE_ASSET_PAGE_SIZE_TEXT.get(value)
    : RELEASE_ASSET_DEFAULT_PAGE_SIZE;
}

function normalizeOptionalCategoryId(value) {
  if (value === undefined || value === null || value === '') return null;

  const text = typeof value === 'string' ? value.trim() : String(value);
  if (!/^[1-9]\d*$/.test(text)) {
    const error = new AssetCategoryValidationError({ categoryId: 'categoryId must be a positive integer.' });
    error.status = 422;
    throw error;
  }

  const id = Number(text);
  if (!Number.isSafeInteger(id) || id <= 0) {
    const error = new AssetCategoryValidationError({ categoryId: 'categoryId must be a positive integer.' });
    error.status = 422;
    throw error;
  }
  return id;
}

function readCategoryFilter(rawQuery) {
  if (!rawQuery || typeof rawQuery !== 'object' || Array.isArray(rawQuery)) return undefined;
  if (Object.hasOwn(rawQuery, 'categoryId')) return rawQuery.categoryId;
  if (Object.hasOwn(rawQuery, 'category')) return rawQuery.category;
  return undefined;
}

// A submitted value as the change is asked with it: null for none, and
// undefined (the stored value stays) only for what was not submitted.
const submittedValue = (input, name) => (Object.hasOwn(input, name) ? input[name] ?? null : undefined);

// Platforms no form submits: one that is configured nowhere.
const UNREADABLE_PLATFORMS = Object.freeze(['']);

/**
 * The releases as the application's pages use them. CreatorCrate Core alone
 * reads them (`catalogueReads`, src/native/catalogue-client.js) and decides
 * and writes their changes (`changes`, src/native/catalogue-changes.js); each
 * change is one transaction there, decided against what is stored then. Here
 * is what comes before and after: the shape of a submission, the messages,
 * the activity log and the notification hook, both only for a change that
 * committed.
 */
export function createReleaseService({
  catalogueReads, changes, applicationLogger = null, projectImageSettingsService,
}) {
  const reads = catalogueReads.releases;
  const imageFingerprint = () => projectImageSettingsService.getPresentationPolicy?.()
    ?? projectImagePresentationPolicy(projectImageSettingsService.getPolicy());

  /**
   * Pure presentation of one Manage Assets snapshot (no database access).
   * Visible cards come only from the bounded SQL page rows; saved role and
   * order come from the complete persisted membership of the same snapshot.
   */
  function buildReleaseAssetManagementViewModel(snapshot, clockFormat = '24h') {
    const {
      release, project, readOnly, categories, activeCategoryId, assetFilters,
      releaseAssets, aggregates, pageResult, assetExtensions,
    } = snapshot;
    const assetPage = pageResult.rows;
    const savedIds = new Set(releaseAssets.map((member) => member.asset_id));
    const pageCandidates = assetPage.filter((row) => !savedIds.has(row.id));

    let selectedAssets = releaseAssets;
    if (!readOnly) {
      const pageRowsById = new Map(assetPage.map((row) => [row.id, row]));
      selectedAssets = releaseAssets
        .filter((member) => pageRowsById.has(member.asset_id))
        .map((member) => ({
          ...pageRowsById.get(member.asset_id),
          asset_id: member.asset_id,
          role: member.role,
          sort_order: member.sort_order,
        }));
    }

    const assetPresentation = buildReleaseAssetPagePresentation({
      policyFingerprint: imageFingerprint(),
      selectedAssets,
      assets: assetPage,
      candidateAssets: pageCandidates,
      categories,
      clockFormat,
    });

    return {
      release,
      project,
      readOnly,
      releaseAssets,
      categories,
      categoryNavigation: aggregates.categoryNavigation,
      activeCategoryId,
      assetPage,
      assetTotal: pageResult.total,
      assetPageNumber: pageResult.page,
      assetPageSize: pageResult.pageSize,
      assetPageCount: pageResult.pageCount,
      assetFilters: {
        search: assetFilters.search,
        extension: assetFilters.extension,
        selection: pageResult.selection,
      },
      assetExtensions,
      candidates: pageCandidates,
      candidateTotal: pageResult.candidateTotal,
      candidatePage: pageResult.page,
      candidatePageSize: pageResult.pageSize,
      candidatePageCount: pageResult.pageCount,
      candidateFilters: {
        search: assetFilters.search,
        extension: assetFilters.extension,
      },
      candidateExtensions: assetExtensions,
      eligibleAssetCount: aggregates.eligibleAssetCount,
      eligibleCandidateCount: aggregates.eligibleCandidateCount,
      assetPresentation,
    };
  }

  function logActivity(event, release, context = {}) {
    try {
      applicationLogger?.info?.({
        event,
        kind: 'activity',
        subsystem: 'releases',
        message: 'Release activity completed.',
        projectId: release.project_id,
        context: {
          releaseId: release.id,
          ...context,
        },
      });
    } catch {
      // Activity logging must never alter the completed release operation.
    }
  }

  // Published with another status for its project: the project's own activity.
  function logProjectStatus({ project_id: projectId, project_status: status, project_type: projectType }, previousStatus) {
    try {
      applicationLogger?.info?.({
        event: 'project.updated',
        kind: 'activity',
        subsystem: 'projects',
        message: 'Project activity completed.',
        projectId,
        context: { previousStatus, status, previousProjectType: projectType, projectType },
      });
    } catch {
      // Activity logging must never alter the completed publication.
    }
  }

  // What a refused change of the release `id` means to its callers.
  async function meaningOf(refusal, id) {
    const { code } = refusal;
    const fields = refusal.fields ?? {};
    switch (code) {
      case 'RELEASE_NOT_FOUND': return new ReleaseNotFoundError(id);
      case 'RELEASE_ARCHIVED': return new ReleaseArchivedError(id);
      case 'RELEASE_PUBLISHED': return new ReleasePublishedError(id);
      case 'RELEASE_PARENT_ARCHIVED': return new ReleaseParentArchivedError(Number(fields.project));
      case 'RELEASE_ASSET_NOT_FOUND': return new AssetNotFoundError(Number(fields.asset));
      case 'SCHEDULE_CONFLICT':
        return new ReleaseScheduleConflictError(id, {
          plannedDate: fields.plannedDate ?? null, plannedTime: fields.plannedTime ?? null,
        });
      case 'RELEASE_LINK_CONFLICT':
        // Core leaves out a link too long to tell with a refusal.
        return new ReleaseLinkConflictError(id, fields.releaseLink ?? ((await reads.find(id))?.patreon_url || null));
      case 'RELEASE_INVALID': return new ReleaseValidationError({ ...fields });
      default: return refusal;
    }
  }

  async function changed(id, change) {
    try {
      return await change;
    } catch (err) {
      throw err instanceof CatalogueChangeRefusal ? await meaningOf(err, id) : err;
    }
  }

  // What is told of a release whose assets cannot be changed at all comes
  // before what is wrong with the assets submitted for it.
  async function guardAssetsChangeable(id) {
    const found = await reads.release(id);
    if (!found) throw new ReleaseNotFoundError(id);
    const { release, project } = found;
    if (release.archived_at) throw new ReleaseArchivedError(id);
    if (isProjectArchived(project)) throw new ReleaseParentArchivedError(project.id);
    if (release.published_date != null) throw new ReleasePublishedError(id);
  }

  function logMembership(id, { project_id: projectId, added, removed, roles }) {
    const release = { id, project_id: projectId };
    if (added > 0) logActivity('release.assets.added', release, { affectedCount: added });
    if (removed > 0) logActivity('release.assets.removed', release, { affectedCount: removed });
    for (const [role, affectedCount] of Object.entries(roles)) {
      if (affectedCount > 0) logActivity('release.asset_role.changed', release, { role, affectedCount });
    }
  }

  async function changeMembership(id, change) {
    const done = await changed(id, change);
    logMembership(id, done);
    return done;
  }

  /**
   * The submitted selections with their defaults.
   * @param {Array<{assetId: number, role?: string, sortOrder?: number}>} selections
   * @throws {ReleaseValidationError}
   * @returns {Array<{assetId: number, role: string, sortOrder: number}>}
   */
  function validateSelections(selections) {
    const errors = {};
    const assetIds = [];

    if (!Array.isArray(selections)) {
      errors.selections = 'Selections must be an array.';
      throw new ReleaseValidationError(errors);
    }

    const cleaned = [];

    for (let i = 0; i < selections.length; i++) {
      const sel = selections[i];

      if (typeof sel.assetId !== 'number' || !Number.isInteger(sel.assetId) || sel.assetId < 1) {
        errors[`selections[${i}].assetId`] = 'assetId must be a positive integer.';
      } else {
        assetIds.push(sel.assetId);
      }

      const role = typeof sel.role === 'string' ? sel.role.trim().toLowerCase() : 'attachment';
      if (!RELEASE_ASSET_ROLES.includes(role)) {
        errors[`selections[${i}].role`] = `Role must be one of: ${RELEASE_ASSET_ROLES.join(', ')}.`;
      }

      const sortOrder = typeof sel.sortOrder === 'number' && Number.isInteger(sel.sortOrder) ? sel.sortOrder : 0;
      if (sortOrder < 0) {
        errors[`selections[${i}].sortOrder`] = 'sortOrder cannot be negative.';
      }

      cleaned.push({ assetId: sel.assetId, role, sortOrder });
    }

    if (assetIds.length !== new Set(assetIds).size) {
      errors.assets = 'Duplicate asset IDs are not allowed.';
    }

    if (Object.keys(errors).length > 0) {
      throw new ReleaseValidationError(errors);
    }

    return cleaned;
  }

  // Distinct positive ids, refused rather than dropped where one is none.
  function submittedAssetIds(assetIds, { repeated }) {
    if (!Array.isArray(assetIds) || assetIds.length === 0) {
      throw new ReleaseValidationError({ assetIds: 'At least one asset must be selected.' });
    }
    const ids = assetIds.map(parseStrictPositiveInt);
    if (ids.includes(null)) throw new ReleaseValidationError({ assetIds: 'Asset IDs must be positive integers.' });
    const distinct = [...new Set(ids)];
    const unknown = distinct.find((id) => !Number.isSafeInteger(id));
    if (unknown !== undefined) throw new AssetNotFoundError(unknown);
    if (!repeated && distinct.length !== ids.length) {
      throw new ReleaseValidationError({ assetIds: 'Duplicate asset IDs are not allowed.' });
    }
    return distinct;
  }

  return {
    /** Records `release.created` once, for the delivery of a keyed creation that itself committed. */
    recordReleaseCreatedActivity(release, { assetCount = 0 } = {}) {
      logActivity('release.created', { id: release.id, project_id: release.projectId }, { assetCount });
    },

    /**
     * The submitted assets of a project, distinct and in their order, if a
     * release can be created with them as they are now. Nothing is created,
     * and the creation decides it again.
     */
    async validateAndNormalizeSelectedAssetIds(projectId, assetIds) {
      const normalizedProjectId = parseStrictPositiveInt(projectId);
      if (normalizedProjectId === null) {
        throw new ReleaseValidationError({ projectId: 'projectId must be a positive integer.' });
      }
      const project = await catalogueReads.projects.find(normalizedProjectId);
      if (!project) throw new ReleaseValidationError({ projectId: 'Project not found.' });
      if (isProjectArchived(project)) {
        throw new ReleaseValidationError({ projectId: 'Cannot create release for archived project.' });
      }
      const ids = submittedAssetIds(assetIds, { repeated: true });
      const states = await reads.assetStates(ids);
      for (const id of ids) {
        const asset = states.get(id);
        if (!asset) throw new AssetNotFoundError(id);
        if (asset.project_id !== project.id) {
          throw new ReleaseValidationError({ assets: `Asset ${id} does not belong to the specified project.` });
        }
        if (asset.is_present !== 1) {
          throw new ReleaseValidationError({ assets: `Asset ${id} is currently missing and cannot be selected.` });
        }
      }
      return ids;
    },

    /**
     * Saves what `input` submits of a release; what it leaves out stays.
     * With `expectedPatreonUrl` only while that is the stored link. The
     * release as it is afterwards (its dates, times and title, not its texts).
     */
    async updateRelease(id, input) {
      const platforms = Object.hasOwn(input, 'selectedPlatforms') ? input.selectedPlatforms : undefined;
      const readable = platforms === undefined
        || (Array.isArray(platforms) && platforms.every((platform) => typeof platform === 'string'));
      const done = await changed(id, changes.updateRelease(id, {
        title: submittedValue(input, 'title'),
        description: submittedValue(input, 'description'),
        notes: submittedValue(input, 'notes'),
        plannedDate: submittedValue(input, 'plannedDate'),
        plannedTime: submittedValue(input, 'plannedTime'),
        publishedDate: submittedValue(input, 'publishedDate'),
        link: submittedValue(input, 'patreonUrl'),
        // Submitted without a value, it names no link at all.
        expectedLink: Object.hasOwn(input, 'expectedPatreonUrl') && input.expectedPatreonUrl === undefined
          ? false : input.expectedPatreonUrl,
        platforms: readable ? platforms : UNREADABLE_PLATFORMS,
      }));
      if (done.changed) logActivity('release.updated', done.release);
      return done.release;
    },

    /**
     * Date-only quick schedule (or Undo to undated) guarded by the caller's
     * view of the current schedule. Only planned_date, planned_time, and
     * updated_at change; the resulting planned_time is always null.
     *
     * @param {number} id
     * @param {{ plannedDate: string|null, expectedPlannedDate: string|null,
     *   expectedPlannedTime: string|null, plannedTime?: null|'' }} input
     *   all fields but `plannedTime` must be present; null/blank means none
     * @returns {Promise<{ release: object, changed: boolean,
     *   previousSchedule: { plannedDate: string|null, plannedTime: string|null },
     *   schedule: { plannedDate: string|null, plannedTime: string|null } }>}
     * @throws {ReleaseNotFoundError|ReleaseParentArchivedError|ReleaseArchivedError|
     *   ReleaseValidationError|ReleaseScheduleConflictError}
     */
    async scheduleRelease(id, input) {
      const {
        plannedDate, plannedTime, expectedPlannedDate, expectedPlannedTime,
      } = input ?? {};
      const { release, changed: rescheduled, previous } = await changed(id, changes.scheduleRelease(
        id, { date: plannedDate, time: plannedTime }, { date: expectedPlannedDate, time: expectedPlannedTime },
      ));
      if (rescheduled) logActivity('release.updated', release);
      const schedule = (of) => ({ plannedDate: of.planned_date || null, plannedTime: of.planned_time || null });
      return { release, changed: rescheduled, previousSchedule: schedule(previous), schedule: schedule(release) };
    },

    /**
     * Publishes a release, on `publishedDate` or else today, with the
     * platforms chosen for it, and gives its project `projectStatus` if one is
     * asked for: all of it or nothing.
     * @returns {Promise<{ release: object, preparable: boolean }>} the
     *   release, and whether posts can be prepared for it now
     */
    async publishRelease(id, publishedDate = null, { projectStatus = null } = {}) {
      const done = await changed(id, changes.publishRelease(id, publishedDate || getLocalTodayIso(), projectStatus));
      const { release } = done;
      if (done.status_asked && done.previous_status !== release.project_status) {
        logProjectStatus(release, done.previous_status);
      }
      logActivity('release.published', release, { assetCount: done.asset_count });
      return { release, preparable: done.preparable };
    },

    /** Archives a release: the release as it is then. */
    async archiveRelease(id) {
      const { release } = await changed(id, changes.archiveRelease(id));
      logActivity('release.archived', release);
      return release;
    },

    /**
     * Permanently deletes a release with its asset selection, its platforms,
     * its preparations and its notifications; the project's assets stay. A
     * published release may be deleted, one that is archived or in an
     * archived project may not. The release as it was.
     */
    async deleteRelease(id) {
      const { release, asset_count: assetCount } = await changed(id, changes.deleteRelease(id));
      logActivity('release.deleted', release, { assetCount });
      return release;
    },

    /** A release's record, or null. */
    findRelease: (id) => reads.find(id),

    /** `{ release, project, platforms }`, or null. */
    getRelease: (id) => reads.release(id),

    /** With its `assets`, its project's `categories` and what can be done about its preparation (`action`). */
    getReleaseDetail: (id) => reads.detail(id),

    /** The assets of a release (`getReleaseDetail`) as its page shows them. */
    presentReleaseAssets({ assets, categories }, clockFormat = '24h') {
      return buildReleaseAssetPagePresentation({
        policyFingerprint: imageFingerprint(),
        selectedAssets: assets,
        assets: [],
        candidateAssets: [],
        categories,
        clockFormat,
      });
    },

    /**
     * Gives a release exactly the submitted assets. Every one must be of its
     * project and present, or already the release's. With `membershipOnly` each
     * kept one keeps its role and place and the others come after them.
     */
    async selectAssets(id, submitted, { membershipOnly = false } = {}) {
      let cleaned;
      try {
        cleaned = validateSelections(submitted);
      } catch (err) {
        await guardAssetsChangeable(id);
        throw err;
      }
      const unknown = cleaned.find(({ assetId }) => !Number.isSafeInteger(assetId));
      if (unknown) {
        await guardAssetsChangeable(id);
        throw new AssetNotFoundError(unknown.assetId);
      }
      const assets = cleaned.map(({ assetId, role, sortOrder }) => ({ asset: assetId, role, order: sortOrder }));
      await changeMembership(id, changes.selectReleaseAssets(id, assets, { membership: membershipOnly }));
    },

    /** Removes an asset whose file is missing. */
    async removeAssetFromRelease(id, assetId) {
      await changeMembership(id, changes.removeReleaseAsset(id, assetId, { missing: true }));
    },

    /** Appends one asset, which must not be the release's already. */
    async addCandidateAsset(id, assetId) {
      await changeMembership(id, changes.addReleaseAssets(id, [assetId], { once: true }));
    },

    async removeSelectedAsset(id, assetId) {
      await changeMembership(id, changes.removeReleaseAsset(id, assetId, { missing: false }));
    },

    async updateAssetRole(id, assetId, role) {
      await changeMembership(id, changes.setReleaseAssetRole(id, assetId, role));
    },

    /** Moves an asset one place up; whether it was not the first. */
    moveAssetUp: async (id, assetId) => (await changeMembership(id, changes.moveReleaseAsset(id, assetId, { up: true }))).changed,

    /** Moves an asset one place down; whether it was not the last. */
    moveAssetDown: async (id, assetId) => (await changeMembership(id, changes.moveReleaseAsset(id, assetId, { up: false }))).changed,

    /**
     * Normalize and validate release candidate query parameters.
     *
     * @param {Object} raw - raw query parameters
     * @returns {{ search: string|null, extension: string|null, selection: 'selected'|'all', page: number, pageSize: number|'all' }}
     */
    normalizeCandidateQuery(raw) {
      const search = typeof raw.search === 'string' && raw.search.trim() !== ''
        ? raw.search.trim()
        : null;

      // Extension: allow-list via simple safe check — only alphanumeric and dots
      let extension = null;
      if (typeof raw.extension === 'string' && raw.extension.trim() !== '') {
        const trimmed = raw.extension.trim().toLowerCase();
        // Allow only safe characters: letters, digits, dots, hyphens, underscores
        if (/^[a-z0-9._-]+$/.test(trimmed)) {
          extension = trimmed;
        }
      }

      const pageRaw = parseStrictPositiveInt(raw.page);
      const page = pageRaw !== null ? pageRaw : 1;

      // Only the sizes both page-size controls offer are honoured; any
      // other value (unsupported number, malformed, repeated) falls back to
      // the default 25 so the query, pagination and controls agree on one size.
      const pageSize = normalizeReleaseAssetPageSize(raw.pageSize);

      // Selection: saved selected assets by default; only an explicit 'all'
      // shows the whole eligible project collection.
      const selection = raw.selection === 'all' ? 'all' : 'selected';

      return { search, extension, selection, page, pageSize };
    },

    /**
     * Every database fact one Manage Assets page model needs, in one read
     * (`releases.managedAssets` in src/native/catalogue-client.js), so the
     * release, parent project, category catalogue, extension choices, saved
     * membership, whole-project aggregates and the filtered totals and page
     * rows all come from one snapshot. No presentation work happens here.
     *
     * Raw request values are normalized HERE (the service is the input
     * authority) before they are asked for.
     *
     * An editable release has its complete saved membership as lightweight
     * records (IDs, roles, order, presence — no asset metadata) and one page
     * of asset rows. A read-only release shows its complete saved collection,
     * so its members carry their metadata and no page is read: its page is one
     * empty unpaginated page with the normalized size and selection for URL
     * preservation, and its filtered totals are null, not invented.
     *
     * `hydrateAssetIds` (Save validation recovery only) are submitted asset
     * IDs whose metadata is needed although the page does not hold them. A
     * foreign ID never yields metadata, and a read-only release none.
     *
     * @param {number} releaseId
     * @param {Object} rawQuery
     * @param {{ hydrateAssetIds?: number[] }} [options]
     */
    async readReleaseAssetManagementSnapshot(releaseId, rawQuery = {}, { hydrateAssetIds = [] } = {}) {
      const assetFilters = this.normalizeCandidateQuery(rawQuery);
      let activeCategoryId;
      try {
        activeCategoryId = normalizeOptionalCategoryId(readCategoryFilter(rawQuery));
      } catch (invalidCategory) {
        // A missing release is told before an invalid category is. Whether it
        // exists is all that matters then, so no more than one page row is
        // asked for, whatever page size and assets were submitted.
        const found = await catalogueReads.releases.managedAssets(releaseId, { page: 1, pageSize: 1 });
        throw found ? invalidCategory : new ReleaseNotFoundError(releaseId);
      }
      const taken = await catalogueReads.releases.managedAssets(releaseId, {
        ...assetFilters,
        categoryId: activeCategoryId,
      }, { describe: Array.isArray(hydrateAssetIds) ? hydrateAssetIds : [] });
      if (!taken) throw new ReleaseNotFoundError(releaseId);

      // Invalid category syntax is 422 (above); a well-formed ID that is unknown
      // or owned by another project is 404. Category access is never widened.
      if (activeCategoryId !== null && !taken.categories.some((category) => category.id === activeCategoryId)) {
        throw new AssetCategoryNotFoundError(activeCategoryId);
      }

      return {
        release: taken.release,
        project: taken.project,
        readOnly: taken.readOnly,
        categories: taken.categories,
        activeCategoryId,
        assetFilters,
        // Complete saved membership in stored order (sort_order, asset_id),
        // including missing and off-page members.
        releaseAssets: taken.members,
        aggregates: taken.aggregates,
        pageResult: {
          rows: taken.rows,
          total: taken.total,
          candidateTotal: taken.candidateTotal,
          page: taken.page,
          pageCount: taken.pageCount,
          pageSize: assetFilters.pageSize,
          selection: assetFilters.selection,
        },
        assetExtensions: taken.extensions,
        hydratedAssets: taken.described,
      };
    },

    /**
     * Compose the release asset-management page view-model.
     *
     * Returns:
     *   - release
     *   - project
     *   - readOnly — published/archived release or archived parent project
     *   - releaseAssets — complete saved membership in stored order, including
     *     missing and off-page members. Editable: lightweight records
     *     { asset_id, role, sort_order, is_present }. Read-only: complete saved
     *     asset rows with metadata (the read-only display collection).
     *   - categories — all project-owned categories for the filter control
     *   - categoryNavigation — whole-project category counts for the disclosure
     *   - activeCategoryId — selected project category ID, or null
     *   - assetPage — current filtered page rows (SQL LIMIT/OFFSET; every
     *     filtered row only for explicit View All)
     *   - assetTotal — total filtered project asset collection
     *   - assetPageNumber — clamped page number
     *   - assetPageSize — effective page size (a supported number or 'all')
     *   - assetPageCount — total pages
     *   - assetFilters — normalized filter values; selection is 'selected'
     *     (saved membership, the default) or 'all'
     *   - assetExtensions — available project extension values
     *   - candidateTotal — filtered rows that are not saved members
     *     Read-only: the editable page is not queried, so assetPage and
     *     candidates are empty, page/pageCount are 1, the size and selection
     *     are the normalized request values and assetTotal/candidateTotal
     *     are null (not computed; the read-only page renders none of them).
     *   - eligibleAssetCount — present project assets, selected or not
     *   - eligibleCandidateCount — present project assets not selected
     *   - assetPresentation — `assets` (page cards merged with saved
     *     role/order), `candidates` (page non-members) and `selected`.
     *     Read-only: `selected` is the complete saved collection (the
     *     display). Editable: `selected` holds only the saved members on the
     *     current page, in saved order; the complete saved base is
     *     `releaseAssets`.
     *
     * There is no whole-project asset array: no consumer may assume one.
     *
     * @param {number} releaseId
     * @param {Object} rawQuery - raw query parameters for candidate filters
     * @param {'12h'|'24h'} [clockFormat]
     */
    async getReleaseAssetManagementPage(releaseId, rawQuery = {}, clockFormat = '24h') {
      const snapshot = await this.readReleaseAssetManagementSnapshot(releaseId, rawQuery);
      return buildReleaseAssetManagementViewModel(snapshot, clockFormat);
    },

    /**
     * Manage Assets view-model for a rejected Save (422). The page, counts
     * and persisted membership are the same snapshot as a normal GET; the
     * SUBMITTED selection (IDs, roles, relative order — including off-page
     * additions/removals and hidden selections) is kept separate from the
     * persisted membership and presented with metadata from the visible page
     * rows plus one batched, project-scoped lookup of the remaining submitted
     * IDs. A foreign or unknown submitted ID keeps only its submitted fields.
     *
     * @param {number} releaseId
     * @param {Object} rawQuery
     * @param {Array<{ asset_id: number, role: string, sort_order: number }>} submittedAssets
     * @param {'12h'|'24h'} [clockFormat]
     */
    async getReleaseAssetSaveErrorPage(releaseId, rawQuery = {}, submittedAssets = [], clockFormat = '24h') {
      const submitted = Array.isArray(submittedAssets) ? submittedAssets : [];
      const snapshot = await this.readReleaseAssetManagementSnapshot(releaseId, rawQuery, {
        hydrateAssetIds: submitted.map((entry) => entry?.asset_id),
      });
      const viewModel = buildReleaseAssetManagementViewModel(snapshot, clockFormat);

      const sourceById = new Map();
      const projectId = snapshot.release.project_id;
      for (const row of [
        ...snapshot.pageResult.rows,
        ...(snapshot.readOnly ? snapshot.releaseAssets : []),
        ...snapshot.hydratedAssets,
      ]) {
        const id = row?.asset_id ?? row?.id;
        // Defence in depth: only same-project rows may supply metadata.
        if (id !== undefined && id !== null && row.project_id === projectId) sourceById.set(String(id), row);
      }

      const selectedAssets = submitted.map((entry) => {
        const source = sourceById.get(String(entry.asset_id));
        return source
          ? { ...source, asset_id: entry.asset_id, role: entry.role, sort_order: entry.sort_order }
          : entry;
      });
      const selectedIds = new Set(selectedAssets.map((asset) => String(asset.asset_id)));
      const assetPage = snapshot.pageResult.rows;

      return {
        ...viewModel,
        submittedReleaseAssets: submitted,
        submittedAssetPresentation: buildReleaseAssetPagePresentation({
          policyFingerprint: imageFingerprint(),
          selectedAssets,
          assets: assetPage,
          candidateAssets: assetPage.filter((asset) => !selectedIds.has(String(asset.id))),
          categories: snapshot.categories,
          clockFormat,
        }),
      };
    },

    /**
     * Appends assets of `projectId` to one of its releases, after the last
     * one and in the submitted order. Those the release already has stay as
     * they are and are counted. A release of another project is not found.
     *
     * @param {number} releaseId
     * @param {number} projectId - the project the browser page belongs to
     * @param {Array<number|string>} assetIds - distinct asset IDs
     * @returns {Promise<{ added: number, alreadyAssociated: number }>}
     */
    async addAssetsToRelease(releaseId, projectId, assetIds) {
      const project = parseStrictPositiveInt(projectId);
      if (project === null) throw new ReleaseValidationError({ projectId: 'projectId must be a positive integer.' });
      const id = parseStrictPositiveInt(releaseId);
      if (id === null) throw new ReleaseValidationError({ releaseId: 'releaseId must be a positive integer.' });
      const ids = submittedAssetIds(assetIds, { repeated: false });
      const { added, already } = await changeMembership(id, changes.addReleaseAssets(id, ids, { project, once: false }));
      return { added, alreadyAssociated: already };
    },
  };
}
